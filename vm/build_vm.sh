#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJ_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
CACHE_DIR="$SCRIPT_DIR/cache"
KVER="${KVER:-7.3.6-3-cachyos}"
KERNEL_PATH="/usr/lib/modules/$KVER/vmlinuz"

if [[ ! -f "$KERNEL_PATH" ]]; then
    echo "Kernel image not found at $KERNEL_PATH" >&2
    exit 1
fi

mkdir -p "$CACHE_DIR"
ROOTFS="$(mktemp -d)"
trap 'rm -rf "$ROOTFS"' EXIT

echo "[build_vm] Building persistent KVM guest rootfs for kernel $KVER..."

mkdir -p "$ROOTFS"/{bin,sbin,etc/udev,lib,lib64,usr/bin,usr/sbin,usr/lib/systemd,usr/lib/udev/rules.d,proc,sys,dev,run,tmp,mnt/host,mnt/sys}

copy_bin_and_libs() {
    local src="$1"
    local dst="$2"
    mkdir -p "$(dirname "$ROOTFS/$dst")"
    cp -L "$src" "$ROOTFS/$dst"
    chmod +x "$ROOTFS/$dst"

    while IFS= read -r lib; do
        [[ -z "$lib" || ! -e "$lib" ]] && continue
        local rel="${lib#/}"
        if [[ ! -e "$ROOTFS/$rel" ]]; then
            mkdir -p "$(dirname "$ROOTFS/$rel")"
            cp -L "$lib" "$ROOTFS/$rel"
        fi
    done < <(ldd "$src" | awk '{for(i=1;i<=NF;i++) if($i ~ /^\//) print $i}')
}

# Core userland + disk tools
copy_bin_and_libs /usr/lib/initcpio/busybox bin/busybox
while IFS= read -r applet; do
    [[ -z "$applet" || "$applet" == "[" || "$applet" == "[[" ]] && continue
    [[ "$applet" == "losetup" ]] && continue
    ln -sf /bin/busybox "$ROOTFS/bin/$applet"
done < <(/usr/lib/initcpio/busybox --list)
ln -sf /bin/busybox "$ROOTFS/bin/["
ln -sf /bin/busybox "$ROOTFS/bin/[["

copy_bin_and_libs /usr/bin/kmod bin/kmod
ln -sf /bin/kmod "$ROOTFS/bin/modprobe"
ln -sf /bin/kmod "$ROOTFS/bin/insmod"
ln -sf /bin/kmod "$ROOTFS/sbin/modprobe"

copy_bin_and_libs /usr/bin/udevadm usr/bin/udevadm
ln -sf /usr/bin/udevadm "$ROOTFS/usr/lib/systemd/systemd-udevd"
copy_bin_and_libs /usr/lib/udev/scsi_id usr/lib/udev/scsi_id
copy_bin_and_libs /usr/lib/udev/ata_id usr/lib/udev/ata_id

for tool in /usr/bin/mount /usr/bin/umount /usr/bin/losetup /usr/bin/sfdisk /usr/bin/blkid /usr/bin/wipefs /usr/bin/dmsetup /usr/bin/mkfs.ext4 /usr/bin/mkfs.ntfs /usr/bin/dbus-daemon; do
    if [[ -x "$tool" ]]; then
        copy_bin_and_libs "$tool" "usr/bin/$(basename "$tool")"
    fi
done

cat > "$ROOTFS/etc/passwd" << 'EOF'
root:x:0:0:root:/root:/bin/sh
EOF
cat > "$ROOTFS/etc/group" << 'EOF'
root:x:0:
EOF
cat > "$ROOTFS/etc/dbus-session.conf" << 'EOF'
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path=/tmp/vm-dbus.sock</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
    <allow user="*"/>
  </policy>
</busconfig>
EOF

# Ensure libudev.so.1 is present in guest for dynamically linked rufy-linux binary
for libudev in /usr/lib/libudev.so*; do
    [[ -e "$libudev" ]] && cp -a "$libudev" "$ROOTFS/usr/lib/"
done
if [[ -e /usr/lib/libcap.so.2 ]]; then
    cp -a /usr/lib/libcap.so* "$ROOTFS/usr/lib/" || true
fi

# Copy essential udev rules
for rule in 50-udev-default.rules 60-persistent-storage.rules 80-drivers.rules; do
    if [[ -f "/usr/lib/udev/rules.d/$rule" ]]; then
        cp "/usr/lib/udev/rules.d/$rule" "$ROOTFS/usr/lib/udev/rules.d/"
    fi
done
echo 'ACTION=="add|change", SUBSYSTEM=="block", ENV{ID_BUS}=="", IMPORT{program}="/usr/lib/udev/ata_id --export $devnode"' > "$ROOTFS/usr/lib/udev/rules.d/61-vm-fallback.rules"

# Copy needed kernel modules and run depmod inside rootfs
MOD_DST="$ROOTFS/lib/modules/$KVER"
mkdir -p "$MOD_DST"
for mod in usb-storage uas 9p 9pnet_virtio loop dm-mod dm-crypt isofs udf vfat ntfs3 nls_utf8 nls_cp437 nls_iso8859-1; do
    while IFS= read -r line; do
        if [[ "$line" == insmod\ * ]]; then
            mod_path="${line#insmod }"
            mod_path="${mod_path%% *}"
            if [[ -f "$mod_path" ]]; then
                rel="${mod_path#/lib/modules/$KVER/}"
                mkdir -p "$MOD_DST/$(dirname "$rel")"
                cp "$mod_path" "$MOD_DST/$rel"
            fi
        fi
    done < <(modprobe -S "$KVER" --show-depends "$mod" 2>/dev/null || true)
done
cp "/lib/modules/$KVER"/modules.{order,builtin,builtin.modinfo} "$MOD_DST/" 2>/dev/null || true
depmod -b "$ROOTFS" "$KVER"

# Install PID 1 init script
cp "$SCRIPT_DIR/guest_init.sh" "$ROOTFS/init"
chmod +x "$ROOTFS/init"

# Copy kernel and pack compressed initramfs into vm/cache/
cp "$KERNEL_PATH" "$CACHE_DIR/vmlinuz"
(
    cd "$ROOTFS"
    find . -print0 | cpio --null -o --format=newc 2>/dev/null | gzip -1 > "$CACHE_DIR/initramfs.cpio.gz"
)
touch "$CACHE_DIR/.vm_schema_v07"

echo "[build_vm] Cached kernel + initramfs in $CACHE_DIR:"
ls -lh "$CACHE_DIR/vmlinuz" "$CACHE_DIR/initramfs.cpio.gz"

# Build cached test ISOs once if missing
if [[ ! -f "$CACHE_DIR/test_hybrid_uefi.iso" || ! -f "$CACHE_DIR/test_nonhybrid.iso" || ! -f "$CACHE_DIR/test_windows_mock.iso" || ! -f "$CACHE_DIR/mock_uefi_ntfs.img" ]]; then
    echo "[build_vm] Generating cached test ISOs..."
    python3 "$SCRIPT_DIR/mk_test_iso.py" --out-dir "$CACHE_DIR" --kernel "$KERNEL_PATH"
    ls -lh "$CACHE_DIR/test_hybrid_uefi.iso" "$CACHE_DIR/test_nonhybrid.iso" "$CACHE_DIR/test_windows_mock.iso" "$CACHE_DIR/mock_uefi_ntfs.img"
fi
