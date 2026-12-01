#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJ_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
CACHE_DIR="$SCRIPT_DIR/cache"
SHARE_DIR="$SCRIPT_DIR/share"
DISKS_DIR="$SCRIPT_DIR/disks"
LOGS_DIR="$SCRIPT_DIR/logs"

REBUILD_VM=0
for arg in "$@"; do
    case "$arg" in
        --rebuild-vm) REBUILD_VM=1 ;;
        *) echo "Unknown flag: $arg" >&2; exit 1 ;;
    esac
done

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

# Auto-stage real Rufus uefi-ntfs.img from ~/Downloads into assets/ before building
if [[ ! -f "$PROJ_DIR/assets/uefi-ntfs.img" ]]; then
    shopt -s nullglob
    DL_CANDS=(/home/sugata/Downloads/uefi-ntfs*.img)
    shopt -u nullglob
    if [[ ${#DL_CANDS[@]} -gt 0 ]]; then
        mkdir -p "$PROJ_DIR/assets"
        cp "${DL_CANDS[0]}" "$PROJ_DIR/assets/uefi-ntfs.img"
        echo "=== 0. Staged real UEFI:NTFS image from ${DL_CANDS[0]} -> assets/uefi-ntfs.img ==="
    fi
fi

echo "=== 1. Running cargo test + cargo build --release ==="
(cd "$PROJ_DIR" && cargo test && cargo build --release)

if [[ "$REBUILD_VM" -eq 1 || ! -f "$CACHE_DIR/.vm_schema_v07" || ! -f "$CACHE_DIR/initramfs.cpio.gz" || ! -f "$CACHE_DIR/vmlinuz" || ! -f "$CACHE_DIR/test_hybrid_uefi.iso" || ! -f "$CACHE_DIR/test_windows_mock.iso" || ! -f "$CACHE_DIR/mock_uefi_ntfs.img" ]]; then
    "$SCRIPT_DIR/build_vm.sh"
else
    echo "=== 2. Reusing cached KVM VM in $CACHE_DIR (pass --rebuild-vm to regenerate) ==="
fi

if [[ ! -f "$CACHE_DIR/test_hybrid_uefi.iso.xz" || "$CACHE_DIR/test_hybrid_uefi.iso" -nt "$CACHE_DIR/test_hybrid_uefi.iso.xz" ]]; then
    echo "=== 2b. Caching xz-compressed hybrid UEFI ISO for streaming decompression tests ==="
    python3 -c 'import lzma, pathlib, sys; pathlib.Path(sys.argv[2]).write_bytes(lzma.compress(pathlib.Path(sys.argv[1]).read_bytes(), preset=1))' \
        "$CACHE_DIR/test_hybrid_uefi.iso" "$CACHE_DIR/test_hybrid_uefi.iso.xz"
    ls -lh "$CACHE_DIR/test_hybrid_uefi.iso.xz"
fi

mkdir -p "$SHARE_DIR/results" "$DISKS_DIR" "$LOGS_DIR"
rm -rf "$SHARE_DIR/results"/*
cp "$PROJ_DIR/target/release/rufy-linux" "$SHARE_DIR/rufy-linux"
cp "$PROJ_DIR/target/release/rufy-linuxd" "$SHARE_DIR/rufy-linuxd"
cp "$CACHE_DIR/test_hybrid_uefi.iso" "$SHARE_DIR/test_hybrid_uefi.iso"
cp "$CACHE_DIR/test_hybrid_uefi.iso.xz" "$SHARE_DIR/test_hybrid_uefi.iso.xz"
cp "$CACHE_DIR/test_nonhybrid.iso" "$SHARE_DIR/test_nonhybrid.iso"
cp "$CACHE_DIR/test_windows_mock.iso" "$SHARE_DIR/test_windows_mock.iso"
cp "$CACHE_DIR/mock_uefi_ntfs.img" "$SHARE_DIR/mock_uefi_ntfs.img"
if [[ -f "$PROJ_DIR/assets/uefi-ntfs.img" ]]; then
    cp "$PROJ_DIR/assets/uefi-ntfs.img" "$SHARE_DIR/real_uefi_ntfs.img"
else
    rm -f "$SHARE_DIR/real_uefi_ntfs.img"
fi
cp "$SCRIPT_DIR/run_inside_vm.sh" "$SHARE_DIR/run_inside_vm.sh"
chmod +x "$SHARE_DIR/rufy-linux" "$SHARE_DIR/rufy-linuxd" "$SHARE_DIR/run_inside_vm.sh"

echo "=== 3. Preparing isolated virtual disks in $DISKS_DIR ==="
rm -f "$DISKS_DIR"/*.img "$LOGS_DIR"/*.log
# 256 MiB + 512 B (odd sector count to exercise LBA -1 backup GPT scrub)
truncate -s $((256 * 1024 * 1024 + 512)) "$DISKS_DIR/usb_good.img"
truncate -s $((64 * 1024 * 1024)) "$DISKS_DIR/usb_ro.img"
truncate -s $((64 * 1024 * 1024)) "$DISKS_DIR/sys_virtio.img"

NBD_WRAP_PID=""
NBD_HOLE_PID=""
NBD_DYN_PID=""
NBD_SLOW_PID=""
cleanup() {
    for pid in "$NBD_WRAP_PID" "$NBD_HOLE_PID" "$NBD_DYN_PID" "$NBD_SLOW_PID"; do
        if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
            kill "$pid" 2>/dev/null || true
            wait "$pid" 2>/dev/null || true
        fi
    done
}
trap cleanup EXIT

echo "=== 4. Starting unprivileged fake-NBD USB backends on 127.0.0.1 ==="
python3 "$SCRIPT_DIR/fake_nbd.py" \
    --port 10809 --mode wrap --virtual-mb 256 --real-mb 32 \
    --log "$LOGS_DIR/nbd_wrap.log" &
NBD_WRAP_PID=$!

python3 "$SCRIPT_DIR/fake_nbd.py" \
    --port 10810 --mode blackhole --virtual-mb 256 --real-mb 48 \
    --log "$LOGS_DIR/nbd_hole.log" &
NBD_HOLE_PID=$!

python3 "$SCRIPT_DIR/fake_nbd.py" \
    --port 10811 --mode dynamic-ftl --virtual-mb 64 --real-mb 16 \
    --log "$LOGS_DIR/nbd_dyn.log" &
NBD_DYN_PID=$!

python3 "$SCRIPT_DIR/fake_nbd.py" \
    --port 10812 --mode blackhole --virtual-mb 64 --real-mb 64 --write-delay-ms 40 \
    --log "$LOGS_DIR/nbd_slow.log" &
NBD_SLOW_PID=$!

sleep 0.5

echo "=== 5. Booting closed KVM USB-emulated VM ==="
qemu-system-x86_64 \
    -enable-kvm \
    -cpu host \
    -m 1024 \
    -smp 2 \
    -nographic \
    -no-reboot \
    -kernel "$CACHE_DIR/vmlinuz" \
    -initrd "$CACHE_DIR/initramfs.cpio.gz" \
    -append "console=ttyS0,115200 panic=1 rdinit=/init quiet" \
    -virtfs "local,path=$SHARE_DIR,mount_tag=hostshare,security_model=none" \
    -drive "if=virtio,file=$DISKS_DIR/sys_virtio.img,format=raw,cache=none" \
    -device qemu-xhci,id=xhci,p2=8,p3=8 \
    -drive "if=none,id=usbgood,file=$DISKS_DIR/usb_good.img,format=raw,cache=writethrough" \
    -device "usb-storage,bus=xhci.0,drive=usbgood,removable=on,serial=GOODUSB0001" \
    -drive "if=none,id=usbfakewrap,file=nbd://127.0.0.1:10809,format=raw,cache=none" \
    -device "usb-storage,bus=xhci.0,drive=usbfakewrap,removable=on,serial=FAKEWRAP002" \
    -drive "if=none,id=usbfakehole,file=nbd://127.0.0.1:10810,format=raw,cache=none" \
    -device "usb-storage,bus=xhci.0,drive=usbfakehole,removable=on,serial=FAKEHOLE003" \
    -drive "if=none,id=usbfakedyn,file=nbd://127.0.0.1:10811,format=raw,cache=none" \
    -device "usb-storage,bus=xhci.0,drive=usbfakedyn,removable=on,serial=FAKEDYN005" \
    -drive "if=none,id=usbslowcan,file=nbd://127.0.0.1:10812,format=raw,cache=none" \
    -device "usb-storage,bus=xhci.0,drive=usbslowcan,removable=on,serial=SLOWCAN006" \
    -drive "if=none,id=usbro,file=$DISKS_DIR/usb_ro.img,format=raw,readonly=on" \
    -device "usb-storage,bus=xhci.0,drive=usbro,removable=on,serial=READONLY004" \
    | tee "$LOGS_DIR/last_vm_console.log"

if ! grep -q "GUEST_SUITE_EXIT_CODE=0" "$LOGS_DIR/last_vm_console.log"; then
    echo "Guest test suite FAILED — inspect $LOGS_DIR/last_vm_console.log" >&2
    exit 1
fi

echo "=== 6. Verifying UEFI boot of flashed usb_good.img under OVMF ==="
timeout 30 qemu-system-x86_64 \
    -enable-kvm \
    -cpu host \
    -m 1024 \
    -smp 2 \
    -display none \
    -serial "file:$LOGS_DIR/last_uefi_boot.log" \
    -no-reboot \
    -bios "$OVMF_CODE" \
    -device qemu-xhci,id=xhci \
    -drive "if=none,id=bootusb,file=$DISKS_DIR/usb_good.img,format=raw,cache=writethrough" \
    -device "usb-storage,bus=xhci.0,drive=bootusb,removable=on,bootindex=1"

cat "$LOGS_DIR/last_uefi_boot.log"
if grep -q "RUFY_LINUX_UEFI_BOOT_VERIFIED" "$LOGS_DIR/last_uefi_boot.log"; then
    echo "=== 7. Exporting verified versioned bundle ==="
    python3 "$SCRIPT_DIR/export_bundle.py"
    echo "=== ALL VM + UEFI BOOT CHECKS PASSED ==="
else
    echo "UEFI boot verification marker missing — inspect $LOGS_DIR/last_uefi_boot.log" >&2
    exit 1
fi
