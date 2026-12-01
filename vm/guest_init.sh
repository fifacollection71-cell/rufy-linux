#!/bin/sh
export PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin

mount -t proc proc /proc
mount -t sysfs sysfs /sys
mount -t devtmpfs devtmpfs /dev
mkdir -p /dev/pts /dev/shm /run /tmp /mnt/host /mnt/sys /var/log
mount -t devpts devpts /dev/pts
mount -t tmpfs tmpfs /run
mount -t tmpfs tmpfs /tmp

# Load required modules (xhci_hcd/xhci_pci/sd_mod/virtio_blk are built-in)
for mod in usb-storage uas loop dm-mod 9pnet_virtio 9p isofs udf fat vfat ntfs3 nls_utf8; do
    modprobe "$mod" 2>/dev/null || true
done

# Start real systemd-udevd so ID_BUS=usb, DEVTYPE=disk, parent/child, and flock(LOCK_EX) are genuine
mkdir -p /run/udev
/usr/lib/systemd/systemd-udevd --daemon
udevadm trigger --type=subsystems --action=add
udevadm trigger --type=devices --action=add
udevadm settle --timeout=15
sleep 1
udevadm settle --timeout=10

mount -t 9p -o trans=virtio,version=9p2000.L hostshare /mnt/host
if [ -x /mnt/host/run_inside_vm.sh ]; then
    /mnt/host/run_inside_vm.sh
    RC=$?
    echo "GUEST_SUITE_EXIT_CODE=$RC"
else
    echo "ERROR: /mnt/host/run_inside_vm.sh not found"
fi

sync
umount /mnt/host 2>/dev/null || true
/bin/busybox poweroff -f
