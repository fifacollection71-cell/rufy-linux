#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJ_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
CACHE_DIR="$SCRIPT_DIR/cache"
SHARE_DIR="$SCRIPT_DIR/share_win11"
DISKS_DIR="$SCRIPT_DIR/disks"
LOGS_DIR="$SCRIPT_DIR/logs"

ISO_PATH=""
KEEP_DISK=0
for arg in "$@"; do
    case "$arg" in
        --keep-disk) KEEP_DISK=1 ;;
        -h|--help)
            echo "Usage: $0 [--keep-disk] [/path/to/Windows11.iso]"
            exit 0
            ;;
        *)
            if [[ -z "$ISO_PATH" ]]; then
                ISO_PATH="$arg"
            else
                echo "Unexpected argument: $arg" >&2
                exit 1
            fi
            ;;
    esac
done

if [[ -z "$ISO_PATH" ]]; then
    shopt -s nullglob
    CANDS=(/home/sugata/Downloads/Windows11*.iso /home/sugata/Downloads/Win11*.iso)
    shopt -u nullglob
    if [[ ${#CANDS[@]} -eq 0 ]]; then
        echo "No Windows 11 ISO supplied and none found in /home/sugata/Downloads/Windows11*.iso" >&2
        exit 1
    fi
    ISO_PATH="${CANDS[0]}"
fi

if [[ ! -f "$ISO_PATH" ]]; then
    echo "ISO file not found: $ISO_PATH" >&2
    exit 1
fi
ISO_PATH="$(readlink -f "$ISO_PATH")"
ISO_DIR="$(dirname "$ISO_PATH")"
ISO_NAME="$(basename "$ISO_PATH")"
ISO_BYTES="$(stat -c '%s' "$ISO_PATH")"

for cmd in cargo qemu-system-x86_64 python3 mkfs.ntfs; do
    if ! command -v "$cmd" >/dev/null 2>&1; then
        echo "Missing required tool: $cmd (install ntfs-3g for mkfs.ntfs)" >&2
        exit 1
    fi
done

OVMF_CODE=""
for cand in /usr/share/edk2/x64/OVMF.4m.fd /usr/share/edk2/x64/OVMF_CODE.4m.fd /usr/share/OVMF/OVMF_CODE.fd /usr/share/edk2-ovmf/x64/OVMF.fd; do
    if [[ -f "$cand" ]]; then
        OVMF_CODE="$cand"
        break
    fi
done
if [[ -z "$OVMF_CODE" ]]; then
    echo "OVMF firmware not found (install edk2-ovmf)" >&2
    exit 1
fi

echo "=== 1. Ensuring release binary & cached KVM kernel/initramfs ==="
(cd "$PROJ_DIR" && cargo build --release)
if [[ ! -f "$CACHE_DIR/.vm_schema_v07" || ! -f "$CACHE_DIR/initramfs.cpio.gz" || ! -f "$CACHE_DIR/vmlinuz" ]]; then
    "$SCRIPT_DIR/build_vm.sh"
fi

# Allocate ISO_SIZE + 20% + 2 GiB rounded up to 1 GiB, plus 512 B (odd sector count for backup GPT LBA -1 check)
DISK_GIB=$(( (ISO_BYTES + ISO_BYTES / 5 + 2 * 1024 * 1024 * 1024) / (1024 * 1024 * 1024) ))
if [[ "$DISK_GIB" -lt 12 ]]; then
    DISK_GIB=12
fi
DISK_BYTES=$(( DISK_GIB * 1024 * 1024 * 1024 + 512 ))
LAST_LBA=$(( DISK_BYTES / 512 - 1 ))

mkdir -p "$SHARE_DIR/results" "$DISKS_DIR" "$LOGS_DIR"
rm -rf "$SHARE_DIR"/* "$DISKS_DIR/usb_win11.img" "$DISKS_DIR/sys_win11.img"
mkdir -p "$SHARE_DIR/results"

cp "$PROJ_DIR/target/release/rufy-linux" "$SHARE_DIR/rufy-linux"
cp "$PROJ_DIR/target/release/rufy-linuxd" "$SHARE_DIR/rufy-linuxd"
chmod +x "$SHARE_DIR/rufy-linux" "$SHARE_DIR/rufy-linuxd"

EXPECTED_UEFI_NTFS_SHA=""
if [[ -f "$PROJ_DIR/assets/uefi-ntfs.img" ]]; then
    EXPECTED_UEFI_NTFS_SHA="$(sha256sum "$PROJ_DIR/assets/uefi-ntfs.img" | awk '{print $1}')"
fi

truncate -s "$DISK_BYTES" "$DISKS_DIR/usb_win11.img"
truncate -s $((64 * 1024 * 1024)) "$DISKS_DIR/sys_win11.img"

cat > "$SHARE_DIR/run_inside_vm.sh" << EOF
#!/bin/sh
set -u
export HOME=/tmp
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

BIN="/mnt/host/rufy-linux"
DAEMON_BIN="/mnt/host/rufy-linuxd"
OUT_DIR="/mnt/host/results"
ISO_FILE="/mnt/iso/$ISO_NAME"
EXPECTED_UEFI_SHA="$EXPECTED_UEFI_NTFS_SHA"
LAST_LBA="$LAST_LBA"

PASS=0
FAIL=0
pass() { echo "[PASS] \$1"; PASS=\$((PASS + 1)); }
fail() { echo "[FAIL] \$1"; FAIL=\$((FAIL + 1)); }

for mod in nls_cp437 nls_iso8859-1 udf ntfs3 loop usb-storage; do
    modprobe "\$mod" 2>/dev/null || true
done

mkdir -p /mnt/iso
if ! mount -t 9p -o trans=virtio,version=9p2000.L,ro isoshare /mnt/iso; then
    echo "FATAL: failed mounting read-only host ISO 9p share"
    exit 1
fi

if [ ! -f "\$ISO_FILE" ]; then
    echo "FATAL: ISO not visible at \$ISO_FILE"
    exit 1
fi

udevadm settle --timeout=10
USB_WIN11=""
for p in /dev/disk/by-id/*; do
    [ -e "\$p" ] || continue
    case "\$p" in
        *-part*) continue ;;
        *WIN11USB001*) USB_WIN11="\$(readlink -f "\$p")" ;;
    esac
done

echo "ISO_FILE=\$ISO_FILE (\$(stat -c '%s' "\$ISO_FILE") bytes)"
echo "USB_WIN11=\$USB_WIN11"
if [ -z "\$USB_WIN11" ]; then
    echo "FATAL: WIN11USB001 block device not found"
    exit 1
fi

"\$BIN" --json inspect "\$ISO_FILE" > "\$OUT_DIR/win11_inspect.json"
cat "\$OUT_DIR/win11_inspect.json"
if grep -q '"has_udf":true' "\$OUT_DIR/win11_inspect.json" && grep -q '"kind":"non_hybrid_iso"' "\$OUT_DIR/win11_inspect.json"; then
    pass "Windows 11 ISO detected cleanly (has_udf=true, non_hybrid_iso)"
else
    fail "Unexpected inspect output for Windows 11 ISO"
fi

rm -f /tmp/vm-dbus.sock
DBUS_PID="\$(dbus-daemon --config-file=/etc/dbus-session.conf --fork --print-pid)"
export DBUS_SESSION_BUS_ADDRESS="unix:path=/tmp/vm-dbus.sock"
"\$DAEMON_BIN" --bus session --insecure-no-polkit --allow-loop > "\$OUT_DIR/rufy_linuxd.log" 2>&1 &
DAEMON_PID=\$!

DWAIT=0
while [ "\$DWAIT" -lt 100 ]; do
    if "\$BIN" --daemon --bus session list >/dev/null 2>&1; then
        break
    fi
    sleep 0.05
    DWAIT=\$((DWAIT + 1))
done

START_SEC="\$(cut -d. -f1 /proc/uptime)"
"\$BIN" --json --daemon --bus session flash --yes \\
    --windows \\
    --win-bypass-reqs --win-bypass-nro --win-local-user sugata \\
    --reread "\$ISO_FILE" "\$USB_WIN11" > "\$OUT_DIR/win11_flash.ndjson" 2>&1
RC_FLASH=\$?
END_SEC="\$(cut -d. -f1 /proc/uptime)"
ELAPSED=\$((END_SEC - START_SEC))
echo "Flash elapsed seconds: \${ELAPSED}s (rc=\$RC_FLASH)"
tail -n 15 "\$OUT_DIR/win11_flash.ndjson"

if [ "\$RC_FLASH" -eq 0 ] && \\
   grep -q '"event":"windows_flash_complete"' "\$OUT_DIR/win11_flash.ndjson" && \\
   grep -q '"layout":"gpt_ntfs_uefi_ntfs"' "\$OUT_DIR/win11_flash.ndjson" && \\
   grep -q '"verified":true' "\$OUT_DIR/win11_flash.ndjson" && \\
   grep -q '"autounattend_written":true' "\$OUT_DIR/win11_flash.ndjson"; then
    if [ -n "\$EXPECTED_UEFI_SHA" ] && grep -q "\"uefi_ntfs_sha256\":\"\$EXPECTED_UEFI_SHA\"" "\$OUT_DIR/win11_flash.ndjson"; then
        pass "D-Bus UnixFD Windows 11 flash succeeded with embedded UEFI:NTFS in \${ELAPSED}s"
    elif [ -z "\$EXPECTED_UEFI_SHA" ]; then
        pass "D-Bus UnixFD Windows 11 flash succeeded in \${ELAPSED}s"
    else
        fail "Embedded uefi_ntfs_sha256 mismatch in windows_flash_complete event"
    fi
else
    fail "Windows 11 real ISO flash failed (rc=\$RC_FLASH)"
fi

if dd if="\$USB_WIN11" bs=512 skip="\$LAST_LBA" count=1 2>/dev/null | grep -q "EFI PART"; then
    pass "Backup GPT verified at odd LBA \$LAST_LBA"
else
    fail "Backup GPT missing at odd LBA \$LAST_LBA"
fi

udevadm settle --timeout=10
P1_BLKID="\$(blkid "\${USB_WIN11}1" 2>/dev/null || true)"
P2_BLKID="\$(blkid "\${USB_WIN11}2" 2>/dev/null || true)"
echo "Part 1: \$P1_BLKID"
echo "Part 2: \$P2_BLKID"
if echo "\$P1_BLKID" | grep -q 'TYPE="ntfs"' && echo "\$P2_BLKID" | grep -q 'TYPE="vfat"' && echo "\$P2_BLKID" | grep -q 'PARTLABEL="UEFI_NTFS"'; then
    pass "Partition table verified: NTFS Part 1 + VFAT UEFI_NTFS Part 2"
else
    fail "Partition metadata mismatch on Windows 11 USB"
fi

mkdir -p /tmp/win11_src /tmp/win11_dst
if mount -t ntfs3 -o ro "\${USB_WIN11}1" /tmp/win11_dst; then
    if [ -f /tmp/win11_dst/bootmgr.efi ] && \\
       [ -f /tmp/win11_dst/efi/boot/bootx64.efi ] && \\
       [ -f /tmp/win11_dst/sources/boot.wim ] && \\
       [ -f /tmp/win11_dst/sources/install.wim ]; then
        WIM_BYTES="\$(stat -c '%s' /tmp/win11_dst/sources/install.wim)"
        echo "Copied sources/install.wim size on NTFS: \$WIM_BYTES bytes"
        if [ "\$WIM_BYTES" -gt 4294967296 ]; then
            pass "Copied >4 GiB sources/install.wim (\$WIM_BYTES bytes) intact onto NTFS"
        else
            fail "sources/install.wim unexpectedly <=4 GiB (\$WIM_BYTES bytes)"
        fi
    else
        fail "Missing core Windows boot/install files on NTFS partition"
    fi

    if grep -q 'BypassTPMCheck' /tmp/win11_dst/autounattend.xml && \\
       grep -q 'BypassNRO' /tmp/win11_dst/autounattend.xml && \\
       grep -q '<Name>sugata</Name>' /tmp/win11_dst/autounattend.xml; then
        pass "Verified Rufus autounattend.xml (BypassTPMCheck + BypassNRO + local user sugata)"
    else
        fail "autounattend.xml missing expected entries"
    fi
    umount /tmp/win11_dst
else
    fail "Failed to mount flashed NTFS Partition 1"
fi

kill "\$DAEMON_PID" "\$DBUS_PID" 2>/dev/null || true
sync
umount /mnt/iso 2>/dev/null || true

echo "WIN11_SANITY_SUMMARY: PASS=\$PASS FAIL=\$FAIL"
[ "\$FAIL" -eq 0 ]
EOF
chmod +x "$SHARE_DIR/run_inside_vm.sh"

echo "=== 2. Flashing real Windows 11 ISO ($ISO_NAME, ${DISK_GIB} GiB virtual USB) inside KVM ==="
qemu-system-x86_64 \
    -enable-kvm \
    -cpu host \
    -m 2048 \
    -smp 4 \
    -nographic \
    -no-reboot \
    -kernel "$CACHE_DIR/vmlinuz" \
    -initrd "$CACHE_DIR/initramfs.cpio.gz" \
    -append "console=ttyS0,115200 panic=1 rdinit=/init quiet" \
    -virtfs "local,path=$SHARE_DIR,mount_tag=hostshare,security_model=none" \
    -virtfs "local,path=$ISO_DIR,mount_tag=isoshare,security_model=none,readonly=on" \
    -drive "if=virtio,file=$DISKS_DIR/sys_win11.img,format=raw,cache=writeback" \
    -device qemu-xhci,id=xhci \
    -drive "if=none,id=usbwin11,file=$DISKS_DIR/usb_win11.img,format=raw,cache=writeback" \
    -device "usb-storage,bus=xhci.0,drive=usbwin11,removable=on,serial=WIN11USB001" \
    | tee "$LOGS_DIR/win11_vm_console.log"

if ! grep -q "GUEST_SUITE_EXIT_CODE=0" "$LOGS_DIR/win11_vm_console.log"; then
    echo "Windows 11 KVM flash sanity FAILED — inspect $LOGS_DIR/win11_vm_console.log" >&2
    exit 1
fi

echo "=== 3. Booting flashed Windows 11 virtual USB under OVMF UEFI (serial + VGA screendumps) ==="
rm -f "$LOGS_DIR/win11_uefi_boot.log" "$LOGS_DIR"/win11_boot_*.ppm "$LOGS_DIR"/win11_boot_*.png "$LOGS_DIR/win11_mon.sock"

qemu-system-x86_64 \
    -enable-kvm \
    -cpu host \
    -m 4096 \
    -smp 2 \
    -vga std \
    -display none \
    -monitor "unix:$LOGS_DIR/win11_mon.sock,server,nowait" \
    -serial "file:$LOGS_DIR/win11_uefi_boot.log" \
    -no-reboot \
    -bios "$OVMF_CODE" \
    -device qemu-xhci,id=xhci \
    -drive "if=none,id=bootusb,file=$DISKS_DIR/usb_win11.img,format=raw,cache=writeback" \
    -device "usb-storage,bus=xhci.0,drive=bootusb,removable=on,bootindex=1" &
QEMU_BOOT_PID=$!

python3 - "$LOGS_DIR" "$QEMU_BOOT_PID" << 'PY'
import os, socket, sys, time
from PIL import Image

logs_dir = sys.argv[1]
pid = int(sys.argv[2])
sock_path = os.path.join(logs_dir, "win11_mon.sock")

for _ in range(50):
    if os.path.exists(sock_path):
        break
    time.sleep(0.1)

def hmp(cmd):
    s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    s.settimeout(5)
    s.connect(sock_path)
    try:
        s.recv(4096)
    except Exception:
        pass
    s.sendall((cmd + "\n").encode())
    time.sleep(0.3)
    s.close()

for sec in (5, 10, 18, 28):
    target = sec
    time.sleep(sec if sec == 5 else (5 if sec == 10 else (8 if sec == 18 else 10)))
    try:
        os.kill(pid, 0)
    except OSError:
        break
    ppm = os.path.join(logs_dir, f"win11_boot_{target:02d}s.ppm")
    png = os.path.join(logs_dir, f"win11_boot_{target:02d}s.png")
    try:
        hmp(f"screendump {ppm}")
        if os.path.exists(ppm) and os.path.getsize(ppm) > 0:
            Image.open(ppm).save(png)
            os.remove(ppm)
    except Exception as e:
        print(f"screendump @{target}s failed: {e}")

try:
    hmp("quit")
except Exception:
    pass
PY
wait "$QEMU_BOOT_PID" 2>/dev/null || true

echo "=== OVMF serial output ==="
cat "$LOGS_DIR/win11_uefi_boot.log" || true
ls -lh "$LOGS_DIR"/win11_boot_*.png 2>/dev/null || true

if [[ "$KEEP_DISK" -eq 0 ]]; then
    echo "=== Cleaning temporary 12 GiB sparse virtual disk ==="
    rm -f "$DISKS_DIR/usb_win11.img" "$DISKS_DIR/sys_win11.img"
fi

echo "=== WIN11 REAL ISO SANITY TEST COMPLETE ==="
