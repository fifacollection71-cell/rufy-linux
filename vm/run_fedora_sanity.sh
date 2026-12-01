#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJ_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
CACHE_DIR="$SCRIPT_DIR/cache"
SHARE_DIR="$SCRIPT_DIR/share_fedora"
DISKS_DIR="$SCRIPT_DIR/disks"
LOGS_DIR="$SCRIPT_DIR/logs"

ISO_PATH=""
KEEP_DISK=0
RAW_ONLY=0
for arg in "$@"; do
    case "$arg" in
        --keep-disk) KEEP_DISK=1 ;;
        --raw) RAW_ONLY=1 ;;
        -h|--help)
            echo "Usage: $0 [--keep-disk] [--raw] [/path/to/Fedora.iso]"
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
    CANDS=(/home/sugata/Downloads/Fedora*.iso)
    shopt -u nullglob
    if [[ ${#CANDS[@]} -eq 0 ]]; then
        echo "No Fedora ISO supplied and none found in /home/sugata/Downloads/Fedora*.iso" >&2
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

for cmd in cargo qemu-system-x86_64 python3 mkfs.ext4; do
    if ! command -v "$cmd" >/dev/null 2>&1; then
        echo "Missing required tool: $cmd" >&2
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

# Allocate ISO_SIZE + 2 GiB rounded up to 1 GiB, plus 512 B (odd sector count for backup GPT relocation)
DISK_GIB=$(( (ISO_BYTES + 2 * 1024 * 1024 * 1024 + 1024 * 1024 * 1024 - 1) / (1024 * 1024 * 1024) ))
if [[ "$DISK_GIB" -lt 6 ]]; then
    DISK_GIB=6
fi
DISK_BYTES=$(( DISK_GIB * 1024 * 1024 * 1024 + 512 ))
LAST_LBA=$(( DISK_BYTES / 512 - 1 ))

mkdir -p "$SHARE_DIR/results" "$DISKS_DIR" "$LOGS_DIR"
rm -rf "$SHARE_DIR"/* "$DISKS_DIR/usb_fedora.img" "$DISKS_DIR/sys_fedora.img"
mkdir -p "$SHARE_DIR/results"

cp "$PROJ_DIR/target/release/rufy-linux" "$SHARE_DIR/rufy-linux"
cp "$PROJ_DIR/target/release/rufy-linuxd" "$SHARE_DIR/rufy-linuxd"
chmod +x "$SHARE_DIR/rufy-linux" "$SHARE_DIR/rufy-linuxd"

truncate -s "$DISK_BYTES" "$DISKS_DIR/usb_fedora.img"
truncate -s $((64 * 1024 * 1024)) "$DISKS_DIR/sys_fedora.img"

cat > "$SHARE_DIR/run_inside_vm.sh" << EOF
#!/bin/sh
set -u
export HOME=/tmp
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

BIN="/mnt/host/rufy-linux"
DAEMON_BIN="/mnt/host/rufy-linuxd"
OUT_DIR="/mnt/host/results"
ISO_FILE="/mnt/iso/$ISO_NAME"
LAST_LBA="$LAST_LBA"

PASS=0
FAIL=0
pass() { echo "[PASS] \$1"; PASS=\$((PASS + 1)); }
fail() { echo "[FAIL] \$1"; FAIL=\$((FAIL + 1)); }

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
USB_FEDORA=""
for p in /dev/disk/by-id/*; do
    [ -e "\$p" ] || continue
    case "\$p" in
        *-part*) continue ;;
        *FEDORAUSB01*) USB_FEDORA="\$(readlink -f "\$p")" ;;
    esac
done

ISO_BYTES="\$(stat -c '%s' "\$ISO_FILE")"
echo "ISO_FILE=\$ISO_FILE (\$ISO_BYTES bytes)"
echo "USB_FEDORA=\$USB_FEDORA"
if [ -z "\$USB_FEDORA" ]; then
    echo "FATAL: FEDORAUSB01 block device not found"
    exit 1
fi

"\$BIN" --json inspect "\$ISO_FILE" > "\$OUT_DIR/fedora_inspect.json"
cat "\$OUT_DIR/fedora_inspect.json"
if grep -q '"kind":"hybrid_linux_iso"' "\$OUT_DIR/fedora_inspect.json" && \
   grep -q '"has_gpt_header":true' "\$OUT_DIR/fedora_inspect.json" && \
   grep -q '"has_el_torito":true' "\$OUT_DIR/fedora_inspect.json"; then
    pass "Fedora ISO detected cleanly (hybrid_linux_iso + GPT + El Torito)"
else
    fail "Unexpected inspect output for Fedora ISO"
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
if [ "$RAW_ONLY" -eq 1 ]; then
    "\$BIN" --json --daemon --bus session flash --yes \\
        --reread "\$ISO_FILE" "\$USB_FEDORA" > "\$OUT_DIR/fedora_flash.ndjson" 2>&1
else
    "\$BIN" --json --daemon --bus session flash --yes \\
        --persistence --persistence-size 512 --persistence-label persistence \\
        --reread "\$ISO_FILE" "\$USB_FEDORA" > "\$OUT_DIR/fedora_flash.ndjson" 2>&1
fi
RC_FLASH=\$?
END_SEC="\$(cut -d. -f1 /proc/uptime)"
ELAPSED=\$((END_SEC - START_SEC))
echo "Flash elapsed seconds: \${ELAPSED}s (rc=\$RC_FLASH)"
tail -n 15 "\$OUT_DIR/fedora_flash.ndjson"

if [ "\$RC_FLASH" -eq 0 ] && \\
   grep -q '"event":"flash_complete"' "\$OUT_DIR/fedora_flash.ndjson" && \\
   grep -q '"verified":true' "\$OUT_DIR/fedora_flash.ndjson"; then
    if [ "$RAW_ONLY" -eq 1 ]; then
        pass "D-Bus UnixFD Fedora raw flash + O_DIRECT SHA-256 verify succeeded in \${ELAPSED}s"
    elif grep -q '"scheme":"gpt"' "\$OUT_DIR/fedora_flash.ndjson" && \\
         grep -q '"persistence_conf_written":true' "\$OUT_DIR/fedora_flash.ndjson"; then
        pass "D-Bus UnixFD Fedora flash + O_DIRECT SHA-256 verify + GPT ext4 persistence succeeded in \${ELAPSED}s"
    else
        fail "Missing GPT persistence summary in flash_complete"
    fi
else
    fail "Fedora real ISO flash failed (rc=\$RC_FLASH)"
fi

if [ "$RAW_ONLY" -eq 0 ]; then
    if dd if="\$USB_FEDORA" bs=512 skip="\$LAST_LBA" count=1 2>/dev/null | grep -q "EFI PART"; then
        pass "Relocated GPT backup header verified at odd LBA \$LAST_LBA"
    else
        fail "Relocated GPT backup header missing at odd LBA \$LAST_LBA"
    fi
fi

udevadm settle --timeout=10
sfdisk -l "\$USB_FEDORA" || true
P1_BLKID="\$(blkid "\${USB_FEDORA}1" 2>/dev/null || true)"
P2_BLKID="\$(blkid "\${USB_FEDORA}2" 2>/dev/null || true)"
P3_BLKID="\$(blkid "\${USB_FEDORA}3" 2>/dev/null || true)"
echo "Part 1: \$P1_BLKID"
echo "Part 2: \$P2_BLKID"
echo "Part 3: \$P3_BLKID"
if [ "$RAW_ONLY" -eq 1 ]; then
    if echo "\$P2_BLKID" | grep -q 'TYPE="vfat"'; then
        pass "Verified Fedora GPT Part 2 ESP (vfat)"
    else
        fail "Fedora ESP partition mismatch"
    fi
elif echo "\$P2_BLKID" | grep -q 'TYPE="vfat"' && \\
   echo "\$P3_BLKID" | grep -q 'TYPE="ext4"' && \\
   echo "\$P3_BLKID" | grep -q 'LABEL="persistence"'; then
    pass "Verified Fedora GPT partitions: Part 2 ESP (vfat) + appended Part 3 ext4 persistence"
else
    fail "Fedora partition metadata mismatch"
fi

mkdir -p /tmp/fed_p2 /tmp/fed_p3
if mount -t vfat -o ro "\${USB_FEDORA}2" /tmp/fed_p2 && [ -f /tmp/fed_p2/EFI/BOOT/BOOTX64.EFI ]; then
    pass "Mounted Fedora ESP Part 2 and verified /EFI/BOOT/BOOTX64.EFI"
    umount /tmp/fed_p2
else
    umount /tmp/fed_p2 2>/dev/null || true
    fail "Missing /EFI/BOOT/BOOTX64.EFI on Fedora ESP Part 2"
fi

if [ "$RAW_ONLY" -eq 0 ]; then
    if mount -t ext4 -o ro "\${USB_FEDORA}3" /tmp/fed_p3 && grep -q '^/ union\$' /tmp/fed_p3/persistence.conf; then
        pass "Mounted ext4 Part 3 and verified /persistence.conf ('/ union')"
        umount /tmp/fed_p3
    else
        umount /tmp/fed_p3 2>/dev/null || true
        fail "Failed verifying /persistence.conf on ext4 Part 3"
    fi
fi

kill "\$DAEMON_PID" "\$DBUS_PID" 2>/dev/null || true
sync
umount /mnt/iso 2>/dev/null || true

echo "FEDORA_SANITY_SUMMARY: PASS=\$PASS FAIL=\$FAIL"
[ "\$FAIL" -eq 0 ]
EOF
chmod +x "$SHARE_DIR/run_inside_vm.sh"

echo "=== 2. Flashing real Fedora ISO ($ISO_NAME, ${DISK_GIB} GiB virtual USB) inside KVM ==="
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
    -drive "if=virtio,file=$DISKS_DIR/sys_fedora.img,format=raw,cache=writeback" \
    -device qemu-xhci,id=xhci \
    -drive "if=none,id=usbfedora,file=$DISKS_DIR/usb_fedora.img,format=raw,cache=writeback" \
    -device "usb-storage,bus=xhci.0,drive=usbfedora,removable=on,serial=FEDORAUSB01" \
    | tee "$LOGS_DIR/fedora_vm_console.log"

if ! grep -q "GUEST_SUITE_EXIT_CODE=0" "$LOGS_DIR/fedora_vm_console.log"; then
    echo "Fedora KVM flash sanity FAILED — inspect $LOGS_DIR/fedora_vm_console.log" >&2
    exit 1
fi

echo "=== 3. Booting flashed Fedora virtual USB under OVMF UEFI (serial + VGA screendumps) ==="
rm -f "$LOGS_DIR/fedora_uefi_boot.log" "$LOGS_DIR"/fedora_boot_*.ppm "$LOGS_DIR"/fedora_boot_*.png "$LOGS_DIR/fedora_mon.sock"

qemu-system-x86_64 \
    -enable-kvm \
    -cpu host \
    -m 4096 \
    -smp 2 \
    -vga std \
    -display none \
    -monitor "unix:$LOGS_DIR/fedora_mon.sock,server,nowait" \
    -serial "file:$LOGS_DIR/fedora_uefi_boot.log" \
    -no-reboot \
    -bios "$OVMF_CODE" \
    -device qemu-xhci,id=xhci \
    -drive "if=none,id=bootusb,file=$DISKS_DIR/usb_fedora.img,format=raw,cache=writeback" \
    -device "usb-storage,bus=xhci.0,drive=bootusb,removable=on,bootindex=1" &
QEMU_BOOT_PID=$!

python3 - "$LOGS_DIR" "$QEMU_BOOT_PID" "$RAW_ONLY" << 'PY'
import os, socket, sys, time
from PIL import Image

logs_dir = sys.argv[1]
pid = int(sys.argv[2])
raw_only = int(sys.argv[3]) == 1
sock_path = os.path.join(logs_dir, "fedora_mon.sock")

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

# Raw mode tests Fedora's default "Test this media & start" (checkisomd5); persistence mode selects "Start Fedora-KDE-Desktop-Live"
schedule = ((5, None), (8, ["ret"]), (20, None), (35, None)) if raw_only else ((5, None), (8, ["up", "ret"]), (18, None), (30, None))
prev = 0
for sec, keys in schedule:
    time.sleep(sec - prev)
    prev = sec
    try:
        os.kill(pid, 0)
    except OSError:
        break
    if keys:
        for k in keys:
            try:
                hmp(f"sendkey {k}")
            except Exception:
                pass
    ppm = os.path.join(logs_dir, f"fedora_boot_{sec:02d}s.ppm")
    png = os.path.join(logs_dir, f"fedora_boot_{sec:02d}s.png")
    try:
        hmp(f"screendump {ppm}")
        if os.path.exists(ppm) and os.path.getsize(ppm) > 0:
            Image.open(ppm).save(png)
            os.remove(ppm)
    except Exception as e:
        print(f"screendump @{sec}s failed: {e}")

try:
    hmp("quit")
except Exception:
    pass
PY
wait "$QEMU_BOOT_PID" 2>/dev/null || true

echo "=== OVMF serial output ==="
cat "$LOGS_DIR/fedora_uefi_boot.log" || true
ls -lh "$LOGS_DIR"/fedora_boot_*.png 2>/dev/null || true

rm -rf "$SHARE_DIR/rufy-linux" "$SHARE_DIR/rufy-linuxd"
if [[ "$KEEP_DISK" -eq 0 ]]; then
    echo "=== Cleaning temporary ${DISK_GIB} GiB sparse virtual disk ==="
    rm -f "$DISKS_DIR/usb_fedora.img" "$DISKS_DIR/sys_fedora.img"
fi

echo "=== FEDORA REAL ISO SANITY TEST COMPLETE ==="
