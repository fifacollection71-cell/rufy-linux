#!/usr/bin/env python3
"""
Builds two small test images in vm/cache/ with zero external ISO tools:
  1. test_hybrid_uefi.iso (40 MiB): valid GPT + FAT32 ESP + systemd-boot + Linux EFI stub
     kernel + minimal initrd printing RUFY_LINUX_UEFI_BOOT_VERIFIED to ttyS0, PLUS
     ISO 9660 PVD (sector 16), Joliet SVD (sector 17), El Torito BRVD (sector 18), and
     Terminator (sector 19) for multi-descriptor inspect/flash/OVMF boot testing.
  2. test_nonhybrid.iso (256 KiB): optical-only ISO 9660 + El Torito (no MBR/GPT)
     to verify non-hybrid rejection guardrails.
"""

import argparse
import gzip
import io
import os
import shutil
import struct
import subprocess
import tempfile
import uuid
import zlib
from pathlib import Path

EFI_SYSTEM_GUID = uuid.UUID("C12A7328-F81F-11D2-BA4B-00A0C93EC93B").bytes_le


def cpio_newc_entry(name: str, mode: int, data: bytes) -> bytes:
    name_bytes = name.encode("utf-8") + b"\x00"
    hdr = (
        f"070701"
        f"{0:08x}{mode:08x}{0:08x}{0:08x}"
        f"{1:08x}{0:08x}{len(data):08x}"
        f"{0:08x}{0:08x}{0:08x}{0:08x}"
        f"{len(name_bytes):08x}{0:08x}"
    ).encode("ascii")
    out = hdr + name_bytes
    while len(out) % 4 != 0:
        out += b"\x00"
    out += data
    while len(out) % 4 != 0:
        out += b"\x00"
    return out


def build_tiny_uefi_initrd(busybox_path: Path) -> bytes:
    # Check shared libs required by busybox
    ldd_out = subprocess.check_output(["ldd", str(busybox_path)], text=True)
    libs = []
    for line in ldd_out.splitlines():
        parts = line.strip().split()
        for tok in parts:
            if tok.startswith("/") and os.path.exists(tok):
                libs.append(tok)

    buf = io.BytesIO()
    for d in ["bin", "dev", "lib", "lib64", "proc", "sys", "usr", "usr/lib"]:
        buf.write(cpio_newc_entry(d, 0o040755, b""))

    bb_data = busybox_path.read_bytes()
    buf.write(cpio_newc_entry("bin/busybox", 0o100755, bb_data))
    buf.write(cpio_newc_entry("bin/sh", 0o120777, b"busybox"))

    for lib_path in sorted(set(libs)):
        p = Path(lib_path)
        arc = lib_path.lstrip("/")
        buf.write(cpio_newc_entry(arc, 0o100755, p.read_bytes()))

    init_script = (
        b"#!/bin/sh\n"
        b"/bin/busybox echo 'RUFY_LINUX_UEFI_BOOT_VERIFIED'\n"
        b"/bin/busybox sync\n"
        b"/bin/busybox poweroff -f\n"
    )
    buf.write(cpio_newc_entry("init", 0o100755, init_script))
    buf.write(cpio_newc_entry("TRAILER!!!", 0o000000, b""))

    gz_buf = io.BytesIO()
    with gzip.GzipFile(fileobj=gz_buf, mode="wb") as gz:
        gz.write(buf.getvalue())
    return gz_buf.getvalue()


def build_gpt_header(
    my_lba: int,
    alt_lba: int,
    first_usable: int,
    last_usable: int,
    disk_guid: bytes,
    part_entry_lba: int,
    part_array_crc: int,
) -> bytes:
    hdr = bytearray(92)
    hdr[0:8] = b"EFI PART"
    struct.pack_into("<II", hdr, 8, 0x00010000, 92)
    struct.pack_into("<I", hdr, 20, 0)
    struct.pack_into("<QQQQ", hdr, 24, my_lba, alt_lba, first_usable, last_usable)
    hdr[56:72] = disk_guid
    struct.pack_into("<QIII", hdr, 72, part_entry_lba, 128, 128, part_array_crc)
    crc = zlib.crc32(hdr) & 0xFFFFFFFF
    struct.pack_into("<I", hdr, 16, crc)
    return bytes(hdr).ljust(512, b"\x00")


def write_hybrid_uefi_iso(out_path: Path, kernel_path: Path, sdboot_path: Path, busybox_path: Path) -> None:
    total_mb = 40
    total_bytes = total_mb * 1024 * 1024
    total_lbas = total_bytes // 512
    esp_start_lba = 2048  # 1 MiB (leaves 0x8000..0xFFFF untouched for ISO descriptors)
    esp_end_lba = total_lbas - 34
    esp_sectors = esp_end_lba - esp_start_lba + 1
    esp_bytes = esp_sectors * 512

    img = bytearray(total_bytes)

    # 1. Protective MBR (LBA 0)
    mbr_part = struct.pack(
        "<BBBBBBBBII",
        0x00, 0x00, 0x02, 0x00,
        0xEE, 0xFF, 0xFF, 0xFF,
        1, min(total_lbas - 1, 0xFFFFFFFF),
    )
    img[446:462] = mbr_part
    img[510] = 0x55
    img[511] = 0xAA

    # 2. ISO 9660 PVD (sector 16), Joliet SVD (sector 17), El Torito (sector 18), Terminator (sector 19)
    pvd = 16 * 2048
    img[pvd] = 0x01
    img[pvd + 1 : pvd + 6] = b"CD001"
    img[pvd + 6] = 0x01
    img[pvd + 40 : pvd + 72] = b"RUFY_LINUX_TEST".ljust(32, b" ")

    svd = 17 * 2048
    img[svd] = 0x02
    img[svd + 1 : svd + 6] = b"CD001"
    img[svd + 6] = 0x01

    brvd = 18 * 2048
    img[brvd] = 0x00
    img[brvd + 1 : brvd + 6] = b"CD001"
    img[brvd + 6] = 0x01
    img[brvd + 7 : brvd + 30] = b"EL TORITO SPECIFICATION"

    term = 19 * 2048
    img[term] = 0xFF
    img[term + 1 : term + 6] = b"CD001"
    img[term + 6] = 0x01

    # 3. FAT32 ESP image populated via mkfs.fat + mtools
    with tempfile.TemporaryDirectory() as tmp:
        tmp_dir = Path(tmp)
        esp_img = tmp_dir / "esp.img"
        with open(esp_img, "wb") as f:
            f.truncate(esp_bytes)

        subprocess.run(
            ["mkfs.fat", "-F", "32", "-s", "1", "-n", "RUFUSTEST", str(esp_img)],
            check=True,
            stdout=subprocess.DEVNULL,
        )

        initrd_bytes = build_tiny_uefi_initrd(busybox_path)
        initrd_path = tmp_dir / "initrd.img"
        initrd_path.write_bytes(initrd_bytes)

        loader_conf = tmp_dir / "loader.conf"
        loader_conf.write_text("timeout 0\ndefault testboot.conf\n", encoding="utf-8")

        entry_conf = tmp_dir / "testboot.conf"
        entry_conf.write_text(
            "title Rufy-Linux UEFI Boot Test\n"
            "linux /vmlinuz\n"
            "initrd /initrd.img\n"
            "options console=ttyS0,115200 rdinit=/init quiet\n",
            encoding="utf-8",
        )

        for d in ["::/EFI", "::/EFI/BOOT", "::/loader", "::/loader/entries"]:
            subprocess.run(["mmd", "-i", str(esp_img), d], check=True)

        subprocess.run(["mcopy", "-i", str(esp_img), str(sdboot_path), "::/EFI/BOOT/BOOTX64.EFI"], check=True)
        subprocess.run(["mcopy", "-i", str(esp_img), str(loader_conf), "::/loader/loader.conf"], check=True)
        subprocess.run(["mcopy", "-i", str(esp_img), str(entry_conf), "::/loader/entries/testboot.conf"], check=True)
        subprocess.run(["mcopy", "-i", str(esp_img), str(kernel_path), "::/vmlinuz"], check=True)
        subprocess.run(["mcopy", "-i", str(esp_img), str(initrd_path), "::/initrd.img"], check=True)

        esp_data = esp_img.read_bytes()
        img[esp_start_lba * 512 : esp_start_lba * 512 + len(esp_data)] = esp_data

    # 4. Primary + Backup GPT tables
    part_table = bytearray(128 * 128)
    part_guid = uuid.uuid4().bytes_le
    part_name = "EFI System".encode("utf-16-le")
    struct.pack_into("<16s16sQQQ", part_table, 0, EFI_SYSTEM_GUID, part_guid, esp_start_lba, esp_end_lba, 0)
    part_table[56 : 56 + len(part_name)] = part_name
    part_crc = zlib.crc32(part_table) & 0xFFFFFFFF

    disk_guid = uuid.uuid4().bytes_le
    pri_hdr = build_gpt_header(1, total_lbas - 1, 34, esp_end_lba, disk_guid, 2, part_crc)
    bak_hdr = build_gpt_header(total_lbas - 1, 1, 34, esp_end_lba, disk_guid, total_lbas - 33, part_crc)

    img[512:1024] = pri_hdr
    img[1024 : 1024 + len(part_table)] = part_table
    img[(total_lbas - 33) * 512 : (total_lbas - 33) * 512 + len(part_table)] = part_table
    img[(total_lbas - 1) * 512 : total_lbas * 512] = bak_hdr

    out_path.write_bytes(img)


def write_nonhybrid_iso(out_path: Path) -> None:
    img = bytearray(256 * 1024)
    pvd = 16 * 2048
    img[pvd] = 0x01
    img[pvd + 1 : pvd + 6] = b"CD001"
    img[pvd + 6] = 0x01
    img[pvd + 40 : pvd + 72] = b"NONHYBRID_OPTICAL".ljust(32, b" ")

    brvd = 17 * 2048
    img[brvd] = 0x00
    img[brvd + 1 : brvd + 6] = b"CD001"
    img[brvd + 6] = 0x01
    img[brvd + 7 : brvd + 30] = b"EL TORITO SPECIFICATION"

    term = 18 * 2048
    img[term] = 0xFF
    img[term + 1 : term + 6] = b"CD001"
    img[term + 6] = 0x01
    out_path.write_bytes(img)


def iso_both_u16(val: int) -> bytes:
    return struct.pack("<H", val) + struct.pack(">H", val)


def iso_both_u32(val: int) -> bytes:
    return struct.pack("<I", val) + struct.pack(">I", val)


def iso_dir_record(ident: bytes, extent_lba: int, data_len: int, is_dir: bool) -> bytes:
    pad = b"\x00" if (len(ident) % 2 == 0) else b""
    rec_len = 33 + len(ident) + len(pad)
    date7 = bytes([126, 11, 30, 0, 0, 0, 0])
    return (
        bytes([rec_len, 0])
        + iso_both_u32(extent_lba)
        + iso_both_u32(data_len)
        + date7
        + bytes([0x02 if is_dir else 0x00, 0, 0])
        + iso_both_u16(1)
        + bytes([len(ident)])
        + ident
        + pad
    )


def write_mock_windows_iso(out_path: Path) -> None:
    """Writes a mountable ISO 9660 Windows mock image with bootmgr.efi + 1 MiB sources/install.wim."""
    bootmgr_data = b"MOCK_WINDOWS_BOOTMGR_EFI_PAYLOAD\n" * 16
    wim_data = bytes((i * 37 + 13) & 0xFF for i in range(1024 * 1024))

    root_lba, sources_lba = 20, 21
    bootmgr_lba = 22
    wim_lba = bootmgr_lba + (len(bootmgr_data) + 2047) // 2048
    total_lbas = wim_lba + (len(wim_data) + 2047) // 2048 + 4
    img = bytearray(total_lbas * 2048)

    # Path tables (L-table at LBA 18, M-table at LBA 19)
    l_pt = struct.pack("<BBIH", 1, 0, root_lba, 1) + b"\x00\x00"
    l_pt += struct.pack("<BBIH", 7, 0, sources_lba, 1) + b"SOURCES\x00"
    m_pt = struct.pack(">BBIH", 1, 0, root_lba, 1) + b"\x00\x00"
    m_pt += struct.pack(">BBIH", 7, 0, sources_lba, 1) + b"SOURCES\x00"
    img[18 * 2048 : 18 * 2048 + len(l_pt)] = l_pt
    img[19 * 2048 : 19 * 2048 + len(m_pt)] = m_pt

    # Primary Volume Descriptor (LBA 16) + Terminator (LBA 17)
    pvd = bytearray(2048)
    pvd[0] = 0x01
    pvd[1:6] = b"CD001"
    pvd[6] = 0x01
    pvd[8:40] = b"WINDOWS".ljust(32, b" ")
    pvd[40:72] = b"CCCOMA_X64FRE_EN-US_DV9".ljust(32, b" ")
    pvd[80:88] = iso_both_u32(total_lbas)
    pvd[120:124] = iso_both_u16(1)
    pvd[124:128] = iso_both_u16(1)
    pvd[128:132] = iso_both_u16(2048)
    pvd[132:140] = iso_both_u32(len(l_pt))
    struct.pack_into("<I", pvd, 140, 18)
    struct.pack_into(">I", pvd, 148, 19)
    pvd[156:190] = iso_dir_record(b"\x00", root_lba, 2048, True)
    pvd[881] = 0x01
    img[16 * 2048 : 17 * 2048] = pvd

    term = 17 * 2048
    img[term] = 0xFF
    img[term + 1 : term + 6] = b"CD001"
    img[term + 6] = 0x01

    root_dir = (
        iso_dir_record(b"\x00", root_lba, 2048, True)
        + iso_dir_record(b"\x01", root_lba, 2048, True)
        + iso_dir_record(b"BOOTMGR.EFI;1", bootmgr_lba, len(bootmgr_data), False)
        + iso_dir_record(b"SOURCES", sources_lba, 2048, True)
    )
    img[root_lba * 2048 : root_lba * 2048 + len(root_dir)] = root_dir

    sources_dir = (
        iso_dir_record(b"\x00", sources_lba, 2048, True)
        + iso_dir_record(b"\x01", root_lba, 2048, True)
        + iso_dir_record(b"INSTALL.WIM;1", wim_lba, len(wim_data), False)
    )
    img[sources_lba * 2048 : sources_lba * 2048 + len(sources_dir)] = sources_dir
    img[bootmgr_lba * 2048 : bootmgr_lba * 2048 + len(bootmgr_data)] = bootmgr_data
    img[wim_lba * 2048 : wim_lba * 2048 + len(wim_data)] = wim_data
    out_path.write_bytes(img)


def write_mock_uefi_ntfs_img(out_path: Path) -> None:
    """Creates a 1 MiB FAT UEFI:NTFS mock bootloader image for closed VM testing."""
    with open(out_path, "wb") as f:
        f.truncate(1024 * 1024)
    subprocess.run(
        ["mkfs.fat", "-n", "UEFI_NTFS", str(out_path)],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    for d in ["::/EFI", "::/EFI/BOOT"]:
        subprocess.run(["mmd", "-i", str(out_path), d], check=True)
    with tempfile.NamedTemporaryFile(delete=False) as tf:
        tf.write(b"MOCK_UEFI_NTFS_BOOTX64_EFI")
        tmp_efi = Path(tf.name)
    try:
        subprocess.run(["mcopy", "-i", str(out_path), str(tmp_efi), "::/EFI/BOOT/BOOTX64.EFI"], check=True)
    finally:
        tmp_efi.unlink(missing_ok=True)


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out-dir", type=Path, required=True)
    parser.add_argument("--kernel", type=Path, required=True)
    parser.add_argument("--sdboot", type=Path, default=Path("/usr/lib/systemd/boot/efi/systemd-bootx64.efi"))
    parser.add_argument("--busybox", type=Path, default=Path("/usr/lib/initcpio/busybox"))
    args = parser.parse_args()

    args.out_dir.mkdir(parents=True, exist_ok=True)
    write_hybrid_uefi_iso(args.out_dir / "test_hybrid_uefi.iso", args.kernel, args.sdboot, args.busybox)
    write_nonhybrid_iso(args.out_dir / "test_nonhybrid.iso")
    write_mock_windows_iso(args.out_dir / "test_windows_mock.iso")
    write_mock_uefi_ntfs_img(args.out_dir / "mock_uefi_ntfs.img")


if __name__ == "__main__":
    main()
