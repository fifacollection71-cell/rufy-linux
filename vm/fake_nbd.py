#!/usr/bin/env python3
"""
Unprivileged userspace NBD server for closed-environment testing of rufy-linux.
Simulates counterfeit USB drives:
  - wrap      : advertises virtual_mb while wrapping offsets modulo real_mb
  - blackhole : stores [0..real_mb), drops writes and returns zeros past real_mb
"""

import argparse
import os
import signal
import socket
from collections import OrderedDict
import struct
import sys
import threading
import time

NBDMAGIC = b"NBDMAGIC"
IHAVEOPT = b"IHAVEOPT"
NBD_REPLY_MAGIC = 0x0003E889045565A9
NBD_REQUEST_MAGIC = 0x25609513
NBD_SIMPLE_REPLY_MAGIC = 0x67446698

NBD_FLAG_FIXED_NEWSTYLE = 1 << 0
NBD_FLAG_NO_ZEROES = 1 << 1

NBD_OPT_EXPORT_NAME = 1
NBD_OPT_ABORT = 2
NBD_OPT_INFO = 6
NBD_OPT_GO = 7

NBD_REP_ACK = 1
NBD_REP_INFO = 3
NBD_REP_ERR_UNSUP = (1 << 31) | 1

NBD_INFO_EXPORT = 0
NBD_INFO_BLOCK_SIZE = 3

NBD_FLAG_HAS_FLAGS = 1 << 0
NBD_FLAG_SEND_FLUSH = 1 << 2
NBD_FLAG_SEND_TRIM = 1 << 5
NBD_FLAG_SEND_WRITE_ZEROES = 1 << 6

NBD_CMD_READ = 0
NBD_CMD_WRITE = 1
NBD_CMD_DISC = 2
NBD_CMD_FLUSH = 3
NBD_CMD_TRIM = 4
NBD_CMD_WRITE_ZEROES = 6


def recv_exact(sock: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise EOFError("Client disconnected")
        buf.extend(chunk)
    return bytes(buf)


def send_rep(sock: socket.socket, opt: int, rep_type: int, payload: bytes = b"") -> None:
    hdr = struct.pack(">QIII", NBD_REPLY_MAGIC, opt, rep_type, len(payload))
    sock.sendall(hdr + payload)


class SimulatedDisk:
    def __init__(self, mode: str, virtual_bytes: int, real_bytes: int, write_delay_ms: int = 0):
        self.mode = mode
        self.virtual_bytes = virtual_bytes
        self.real_bytes = real_bytes
        self.write_delay_s = write_delay_ms / 1000.0
        self.block_size = 4096
        self.max_ftl_blocks = max(1, real_bytes // self.block_size)
        self.ftl: OrderedDict[int, bytearray] = OrderedDict()
        self.evictions = 0
        self.storage = bytearray(0 if mode == "dynamic-ftl" else real_bytes)
        self.lock = threading.Lock()
        self.reads = 0
        self.writes = 0
        self.flushes = 0
        self.oob_writes = 0
        self.oob_reads = 0

    def read(self, offset: int, length: int) -> bytes:
        with self.lock:
            self.reads += 1
            if self.mode == "wrap":
                out = bytearray(length)
                pos = 0
                while pos < length:
                    phys = (offset + pos) % self.real_bytes
                    take = min(length - pos, self.real_bytes - phys)
                    out[pos : pos + take] = self.storage[phys : phys + take]
                    pos += take
                if offset + length > self.real_bytes:
                    self.oob_reads += 1
                return bytes(out)

            if self.mode == "dynamic-ftl":
                out = bytearray(length)
                pos = 0
                bs = self.block_size
                miss = False
                while pos < length:
                    cur = offset + pos
                    blk_idx = cur // bs
                    in_blk = cur % bs
                    take = min(length - pos, bs - in_blk)
                    blk = self.ftl.get(blk_idx)
                    if blk is not None:
                        self.ftl.move_to_end(blk_idx)
                        out[pos : pos + take] = blk[in_blk : in_blk + take]
                    else:
                        miss = True
                    pos += take
                if miss and offset + length > self.real_bytes:
                    self.oob_reads += 1
                return bytes(out)

            # blackhole
            if offset >= self.real_bytes:
                self.oob_reads += 1
                return bytes(length)
            valid = min(length, self.real_bytes - offset)
            if valid == length:
                return bytes(self.storage[offset : offset + length])
            self.oob_reads += 1
            return bytes(self.storage[offset : offset + valid]) + bytes(length - valid)

    def write(self, offset: int, data: bytes) -> None:
        length = len(data)
        with self.lock:
            self.writes += 1
            if self.mode == "wrap":
                if offset + length > self.real_bytes:
                    self.oob_writes += 1
                pos = 0
                while pos < length:
                    phys = (offset + pos) % self.real_bytes
                    take = min(length - pos, self.real_bytes - phys)
                    self.storage[phys : phys + take] = data[pos : pos + take]
                    pos += take
            elif self.mode == "dynamic-ftl":
                pos = 0
                bs = self.block_size
                evicted_here = False
                while pos < length:
                    cur = offset + pos
                    blk_idx = cur // bs
                    in_blk = cur % bs
                    take = min(length - pos, bs - in_blk)
                    blk = self.ftl.get(blk_idx)
                    if blk is None:
                        blk = bytearray(bs)
                    else:
                        self.ftl.move_to_end(blk_idx)
                    blk[in_blk : in_blk + take] = data[pos : pos + take]
                    self.ftl[blk_idx] = blk
                    if len(self.ftl) > self.max_ftl_blocks:
                        self.ftl.popitem(last=False)
                        self.evictions += 1
                        evicted_here = True
                    pos += take
                if evicted_here:
                    self.oob_writes += 1
            else:
                # blackhole
                if offset >= self.real_bytes:
                    self.oob_writes += 1
                else:
                    valid = min(length, self.real_bytes - offset)
                    self.storage[offset : offset + valid] = data[:valid]
                    if valid < length:
                        self.oob_writes += 1
        if self.write_delay_s > 0:
            time.sleep(self.write_delay_s)

    def flush(self) -> None:
        with self.lock:
            self.flushes += 1


def handle_client(conn: socket.socket, disk: SimulatedDisk, log_fp) -> None:
    try:
        # Initial handshake
        conn.sendall(
            NBDMAGIC
            + IHAVEOPT
            + struct.pack(">H", NBD_FLAG_FIXED_NEWSTYLE | NBD_FLAG_NO_ZEROES)
        )
        cflags = struct.unpack(">I", recv_exact(conn, 4))[0]
        no_zeroes = bool(cflags & NBD_FLAG_NO_ZEROES)
        tx_flags = (
            NBD_FLAG_HAS_FLAGS
            | NBD_FLAG_SEND_FLUSH
            | NBD_FLAG_SEND_TRIM
            | NBD_FLAG_SEND_WRITE_ZEROES
        )

        # Option haggling
        while True:
            magic, opt, length = struct.unpack(">QII", recv_exact(conn, 16))
            if magic != int.from_bytes(IHAVEOPT, "big"):
                return
            data = recv_exact(conn, length) if length else b""

            if opt == NBD_OPT_EXPORT_NAME:
                reply = struct.pack(">QH", disk.virtual_bytes, tx_flags)
                if not no_zeroes:
                    reply += b"\x00" * 124
                conn.sendall(reply)
                break
            elif opt in (NBD_OPT_INFO, NBD_OPT_GO):
                export_info = struct.pack(">HQH", NBD_INFO_EXPORT, disk.virtual_bytes, tx_flags)
                send_rep(conn, opt, NBD_REP_INFO, export_info)
                blk_info = struct.pack(">HIII", NBD_INFO_BLOCK_SIZE, 512, 4096, 32 * 1024 * 1024)
                send_rep(conn, opt, NBD_REP_INFO, blk_info)
                send_rep(conn, opt, NBD_REP_ACK)
                if opt == NBD_OPT_GO:
                    break
            elif opt == NBD_OPT_ABORT:
                send_rep(conn, opt, NBD_REP_ACK)
                return
            else:
                send_rep(conn, opt, NBD_REP_ERR_UNSUP)

        # Transmission phase
        while True:
            req_hdr = recv_exact(conn, 28)
            magic, _flags, cmd, cookie, offset, length = struct.unpack(">IHHQQI", req_hdr)
            if magic != NBD_REQUEST_MAGIC:
                return

            if cmd == NBD_CMD_READ:
                data = disk.read(offset, length)
                conn.sendall(struct.pack(">IIQ", NBD_SIMPLE_REPLY_MAGIC, 0, cookie) + data)
            elif cmd == NBD_CMD_WRITE:
                payload = recv_exact(conn, length)
                disk.write(offset, payload)
                conn.sendall(struct.pack(">IIQ", NBD_SIMPLE_REPLY_MAGIC, 0, cookie))
            elif cmd == NBD_CMD_FLUSH:
                disk.flush()
                conn.sendall(struct.pack(">IIQ", NBD_SIMPLE_REPLY_MAGIC, 0, cookie))
            elif cmd == NBD_CMD_TRIM:
                conn.sendall(struct.pack(">IIQ", NBD_SIMPLE_REPLY_MAGIC, 0, cookie))
            elif cmd == NBD_CMD_WRITE_ZEROES:
                disk.write(offset, bytes(length))
                conn.sendall(struct.pack(">IIQ", NBD_SIMPLE_REPLY_MAGIC, 0, cookie))
            elif cmd == NBD_CMD_DISC:
                break
            else:
                conn.sendall(struct.pack(">IIQ", NBD_SIMPLE_REPLY_MAGIC, 22, cookie))
    except EOFError:
        pass
    finally:
        conn.close()
        if log_fp:
            log_fp.write(
                f"stats mode={disk.mode} virtual={disk.virtual_bytes} real={disk.real_bytes} "
                f"reads={disk.reads} writes={disk.writes} flushes={disk.flushes} "
                f"oob_reads={disk.oob_reads} oob_writes={disk.oob_writes}\n"
            )
            log_fp.flush()


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--port", type=int, required=True)
    parser.add_argument("--mode", choices=["wrap", "blackhole", "dynamic-ftl"], required=True)
    parser.add_argument("--virtual-mb", type=int, required=True)
    parser.add_argument("--real-mb", type=int, required=True)
    parser.add_argument("--write-delay-ms", type=int, default=0)
    parser.add_argument("--pid-file")
    parser.add_argument("--log")
    args = parser.parse_args()

    disk = SimulatedDisk(
        mode=args.mode,
        virtual_bytes=args.virtual_mb * 1024 * 1024,
        real_bytes=args.real_mb * 1024 * 1024,
        write_delay_ms=args.write_delay_ms,
    )

    log_fp = open(args.log, "a", encoding="utf-8") if args.log else None

    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.bind(("127.0.0.1", args.port))
    srv.listen(4)

    if args.pid_file:
        with open(args.pid_file, "w", encoding="utf-8") as pf:
            pf.write(str(os.getpid()))

    def stop_handler(_sig, _frame):
        srv.close()
        if log_fp:
            log_fp.close()
        sys.exit(0)

    signal.signal(signal.SIGTERM, stop_handler)
    signal.signal(signal.SIGINT, stop_handler)

    try:
        while True:
            try:
                conn, _ = srv.accept()
            except OSError:
                break
            t = threading.Thread(target=handle_client, args=(conn, disk, log_fp), daemon=True)
            t.start()
    finally:
        if log_fp:
            log_fp.close()


if __name__ == "__main__":
    main()
