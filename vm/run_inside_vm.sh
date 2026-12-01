#!/bin/sh
set -u

BIN="/mnt/host/rufy-linux"
HYBRID_ISO="/mnt/host/test_hybrid_uefi.iso"
HYBRID_ISO_XZ="/mnt/host/test_hybrid_uefi.iso.xz"
NONHYBRID_ISO="/mnt/host/test_nonhybrid.iso"
WIN_MOCK_ISO="/mnt/host/test_windows_mock.iso"
MOCK_UEFI_NTFS="/mnt/host/mock_uefi_ntfs.img"
OUT_DIR="/mnt/host/results"
mkdir -p "$OUT_DIR"

PASS_COUNT=0
FAIL_COUNT=0

log() {
    echo "$*"
}

pass() {
    PASS_COUNT=$((PASS_COUNT + 1))
    echo "[PASS] $*"
}

fail() {
    FAIL_COUNT=$((FAIL_COUNT + 1))
    echo "[FAIL] $*"
}

log "=== 1. GUEST ENVIRONMENT TELEMETRY ==="
uname -a
cat /proc/cmdline
find_usb_by_serial() {
    want="$1"
    for d in /sys/block/sd*; do
        [ -e "$d" ] || continue
        b="$(basename "$d")"
        props="$(udevadm info --query=property --name="/dev/$b" 2>/dev/null)"
        if echo "$props" | grep -qE "^ID_SERIAL(_SHORT)?=.*$want"; then
            echo "/dev/$b"
            return 0
        fi
    done
    return 1
}

# Wait up to 10s for kernel usb-storage async SCSI scan + udev to settle all 6 test USB drives
for _i in $(seq 1 40); do
    if [ -n "$(find_usb_by_serial GOODUSB0001 || true)" ] && \
       [ -n "$(find_usb_by_serial FAKEWRAP002 || true)" ] && \
       [ -n "$(find_usb_by_serial FAKEHOLE003 || true)" ] && \
       [ -n "$(find_usb_by_serial FAKEDYN005 || true)" ] && \
       [ -n "$(find_usb_by_serial SLOWCAN006 || true)" ] && \
       [ -n "$(find_usb_by_serial READONLY004 || true)" ]; then
        break
    fi
    udevadm settle --timeout=2 >/dev/null 2>&1 || true
    sleep 0.25
done

lsblk_info() {
    for d in /sys/block/*; do
        b="$(basename "$d")"
        sz="$(cat "$d/size" 2>/dev/null || echo 0)"
        ro="$(cat "$d/ro" 2>/dev/null || echo ?)"
        rmv="$(cat "$d/removable" 2>/dev/null || echo ?)"
        lsec="$(cat "$d/queue/logical_block_size" 2>/dev/null || echo ?)"
        psec="$(cat "$d/queue/physical_block_size" 2>/dev/null || echo ?)"
        bus="$(udevadm info --query=property --name="/dev/$b" 2>/dev/null | grep -E '^(DEVTYPE|ID_BUS|ID_VENDOR|ID_MODEL|ID_SERIAL_SHORT)=' | awk '{printf "%s ", $0}')"
        echo "  /dev/$b sectors=$sz ro=$ro removable=$rmv lsec=$lsec psec=$psec :: $bus"
    done
}
lsblk_info

USB_GOOD="$(find_usb_by_serial GOODUSB0001 || true)"
USB_FAKE_WRAP="$(find_usb_by_serial FAKEWRAP002 || true)"
USB_FAKE_HOLE="$(find_usb_by_serial FAKEHOLE003 || true)"
USB_FAKE_DYN="$(find_usb_by_serial FAKEDYN005 || true)"
USB_SLOW_CANCEL="$(find_usb_by_serial SLOWCAN006 || true)"
USB_RO="$(find_usb_by_serial READONLY004 || true)"
SYS_DISK="/dev/vda"
DAEMON_BIN="$(dirname "$BIN")/rufy-linuxd"

echo "Resolved devices: GOOD=$USB_GOOD WRAP=$USB_FAKE_WRAP HOLE=$USB_FAKE_HOLE DYN=$USB_FAKE_DYN SLOW=$USB_SLOW_CANCEL RO=$USB_RO SYS=$SYS_DISK"
if [ -z "$USB_GOOD" ] || [ -z "$USB_FAKE_WRAP" ] || [ -z "$USB_FAKE_HOLE" ] || [ -z "$USB_FAKE_DYN" ] || [ -z "$USB_SLOW_CANCEL" ] || [ -z "$USB_RO" ]; then
    fail "Expected virtual USB devices were not all enumerated by udev"
    exit 1
fi
pass "All 6 emulated USB drives resolved via udev ID_SERIAL_SHORT"

log ""
log "=== 2. LIST & INSPECT TESTS ==="
"$BIN" list
"$BIN" --json list > "$OUT_DIR/list.json"
cat "$OUT_DIR/list.json"
if grep -q "$SYS_DISK" "$OUT_DIR/list.json"; then
    fail "list exposed non-USB virtio disk $SYS_DISK"
else
    pass "list excluded non-USB $SYS_DISK and showed USB drives"
fi

"$BIN" inspect "$HYBRID_ISO"
"$BIN" --json inspect "$HYBRID_ISO" > "$OUT_DIR/inspect_hybrid.json"
cat "$OUT_DIR/inspect_hybrid.json"
if grep -q '"kind":"hybrid_linux_iso"' "$OUT_DIR/inspect_hybrid.json" && grep -q '"has_el_torito":true' "$OUT_DIR/inspect_hybrid.json"; then
    pass "inspect detected hybrid_linux_iso + El Torito after Joliet SVD"
else
    fail "inspect failed to classify test_hybrid_uefi.iso properly"
fi

"$BIN" --json inspect "$HYBRID_ISO_XZ" > "$OUT_DIR/inspect_hybrid_xz.json"
cat "$OUT_DIR/inspect_hybrid_xz.json"
if grep -q '"compression":"xz"' "$OUT_DIR/inspect_hybrid_xz.json" && grep -q '"kind":"hybrid_linux_iso"' "$OUT_DIR/inspect_hybrid_xz.json"; then
    pass "inspect transparently classified xz-compressed hybrid_linux_iso"
else
    fail "inspect failed on xz-compressed ISO"
fi

"$BIN" --json inspect "$NONHYBRID_ISO" > "$OUT_DIR/inspect_nonhybrid.json"
cat "$OUT_DIR/inspect_nonhybrid.json"
if grep -q '"kind":"non_hybrid_iso"' "$OUT_DIR/inspect_nonhybrid.json"; then
    pass "inspect classified non_hybrid_iso properly"
else
    fail "inspect misclassified test_nonhybrid.iso"
fi

log ""
log "=== 3. GUARDRAIL NEGATIVE TESTS ==="
if "$BIN" flash --yes "$NONHYBRID_ISO" "$USB_GOOD" 2>&1; then
    fail "non-hybrid ISO flash should have failed without --force"
else
    pass "non-hybrid ISO rejected without --force"
fi

if "$BIN" flash --yes --force --persistence "$NONHYBRID_ISO" "$USB_GOOD" 2>&1; then
    fail "non-hybrid ISO with --force --persistence should have failed pre-flight"
else
    pass "non-hybrid ISO with --force --persistence rejected pre-flight"
fi

if "$BIN" flash --yes --persistence --persistence-size 9999 "$HYBRID_ISO" "$USB_GOOD" 2>&1; then
    fail "oversized --persistence-size 9999 should have failed pre-flight"
else
    pass "oversized --persistence-size rejected pre-flight before disk wipe"
fi

BAD_SHA="0000000000000000000000000000000000000000000000000000000000000000"
if "$BIN" flash --yes --sha256 "$BAD_SHA" "$HYBRID_ISO" "$USB_GOOD" > "$OUT_DIR/bad_sha_err.txt" 2>&1; then
    fail "mismatched --sha256 should have failed before wiping USB"
elif grep -q "SOURCE CHECKSUM MISMATCH" "$OUT_DIR/bad_sha_err.txt"; then
    pass "mismatched --sha256 rejected pre-flight before touching USB"
else
    fail "mismatched --sha256 failed without SOURCE CHECKSUM MISMATCH"
fi

if "$BIN" flash --yes "$HYBRID_ISO" "$SYS_DISK" 2>&1; then
    fail "non-USB virtio disk $SYS_DISK should have been rejected"
else
    pass "non-USB disk $SYS_DISK rejected"
fi

if "$BIN" probe --yes "$USB_RO" 2>&1; then
    fail "read-only USB $USB_RO should have been rejected"
else
    pass "read-only USB $USB_RO rejected via sysfs ro=1"
fi

# System mount guardrail check on /dev/vda -> /mnt/sys
mkfs.ext4 -q -F "$SYS_DISK"
mount "$SYS_DISK" /mnt/sys
if "$BIN" probe --allow-loop --yes "$SYS_DISK" 2>&1; then
    fail "mounted system disk $SYS_DISK should never pass"
else
    pass "system disk rejected"
fi
umount /mnt/sys

# Loopback + dmsetup holder + /dev/loop1 vs /dev/loop10 test
dd if=/dev/zero of=/tmp/l1.img bs=1M count=8 2>/dev/null
dd if=/dev/zero of=/tmp/l10.img bs=1M count=8 2>/dev/null
losetup -D 2>/dev/null || true
udevadm settle --timeout=5
for n in 0 1 2 3 4 5 6 7 8 9 10; do
    [ -b "/dev/loop$n" ] || mknod "/dev/loop$n" b 7 "$n"
done
losetup /dev/loop1 /tmp/l1.img
losetup /dev/loop10 /tmp/l10.img
udevadm trigger --action=add /dev/loop1 /dev/loop10
udevadm settle --timeout=5

mkfs.ext4 -q -F /dev/loop10
mkdir -p /tmp/loop10_mnt
mount /dev/loop10 /tmp/loop10_mnt
"$BIN" --json probe --allow-loop --yes /dev/loop1 > "$OUT_DIR/loop1_probe.ndjson"
if grep -q " /tmp/loop10_mnt " /proc/mounts; then
    pass "/dev/loop1 probe did NOT unmount /dev/loop10"
else
    fail "/dev/loop10 was erroneously unmounted when probing /dev/loop1"
fi
umount /tmp/loop10_mnt

# Critical mount guardrail test on /dev/loop10 mounted under /home/vmtest
mkdir -p /home/vmtest
mount /dev/loop10 /home/vmtest
if "$BIN" probe --allow-loop --yes /dev/loop10 > "$OUT_DIR/critical_mount_err.txt" 2>&1; then
    cat "$OUT_DIR/critical_mount_err.txt"
    fail "critical mount /home/vmtest on /dev/loop10 should have triggered CRITICAL SAFETY STOP"
else
    cat "$OUT_DIR/critical_mount_err.txt"
    if grep -q "CRITICAL SAFETY STOP" "$OUT_DIR/critical_mount_err.txt"; then
        pass "critical mount /home/vmtest triggered CRITICAL SAFETY STOP"
    else
        fail "critical mount test failed without CRITICAL SAFETY STOP"
    fi
fi
umount /home/vmtest

# Active dm-linear holder guardrail test on /dev/loop1 (--noudevsync because initramfs omits dm udev rules)
SECTORS_L1="$(cat /sys/block/loop1/size)"
echo "0 $SECTORS_L1 linear /dev/loop1 0" | dmsetup create --noudevsync test_holder
if "$BIN" probe --allow-loop --yes /dev/loop1 > "$OUT_DIR/holder_err.txt" 2>&1; then
    cat "$OUT_DIR/holder_err.txt"
    fail "dm holder on /dev/loop1 should have triggered CRITICAL SAFETY STOP"
else
    cat "$OUT_DIR/holder_err.txt"
    if grep -q "active kernel holders" "$OUT_DIR/holder_err.txt"; then
        pass "dm holder triggered CRITICAL SAFETY STOP"
    else
        fail "dm holder failed without expected message"
    fi
fi
dmsetup remove --noudevsync test_holder
losetup -D 2>/dev/null || true

# End-to-end streaming gzip + MBR-only persistence + --no-persistence-conf test on /dev/loop1
dd if=/dev/zero of=/tmp/mbr_boot.img bs=1M count=4 2>/dev/null
printf "label: dos\nstart=2048, size=6144, type=83, bootable\n" | sfdisk -q /tmp/mbr_boot.img
gzip -c /tmp/mbr_boot.img > /tmp/mbr_boot.img.gz
dd if=/dev/zero of=/tmp/mbr_disk.img bs=1M count=40 2>/dev/null
losetup /dev/loop1 /tmp/mbr_disk.img
udevadm trigger --action=add /dev/loop1
udevadm settle --timeout=5
"$BIN" --json flash --allow-loop --yes \
    --persistence --persistence-size 24 --persistence-label casper-rw --no-persistence-conf \
    /tmp/mbr_boot.img.gz /dev/loop1 > "$OUT_DIR/flash_mbr_persist.ndjson"
RC_MBR=$?
tail -n 5 "$OUT_DIR/flash_mbr_persist.ndjson"
if [ "$RC_MBR" -eq 0 ] && \
   grep -q '"compression":"gzip"' "$OUT_DIR/flash_mbr_persist.ndjson" && \
   grep -q '"scheme":"mbr"' "$OUT_DIR/flash_mbr_persist.ndjson" && \
   grep -q '"partition_number":2' "$OUT_DIR/flash_mbr_persist.ndjson" && \
   grep -q '"persistence_conf_written":false' "$OUT_DIR/flash_mbr_persist.ndjson"; then
    pass "Streaming gzip + MBR persistence created partition #2 (casper-rw, 24 MiB, no persistence.conf)"
else
    fail "MBR-only persistence failed (rc=$RC_MBR)"
fi
losetup -d /dev/loop1 2>/dev/null || true
losetup -o 4194304 --sizelimit 25165824 /dev/loop2 /tmp/mbr_disk.img
MBR_BLKID="$(blkid /dev/loop2 2>/dev/null || true)"
mkdir -p /tmp/mbr_persist_mnt
if echo "$MBR_BLKID" | grep -q 'LABEL="casper-rw"' && echo "$MBR_BLKID" | grep -q 'TYPE="ext4"' && \
   mount -o ro /dev/loop2 /tmp/mbr_persist_mnt && [ ! -e /tmp/mbr_persist_mnt/persistence.conf ]; then
    pass "MBR persistence ext4 verified (LABEL=casper-rw, persistence.conf omitted)"
else
    fail "MBR persistence ext4/label verification failed ($MBR_BLKID)"
fi
umount /tmp/mbr_persist_mnt 2>/dev/null || true
losetup -D 2>/dev/null || true

# Deterministic live udev hotplug watch test (wait for initial snapshot, then attach + detach /dev/loop1)
"$BIN" --json watch --allow-loop > "$OUT_DIR/watch_hotplug.ndjson" 2>&1 &
WATCH_PID=$!
WWAIT=0
while [ "$WWAIT" -lt 40 ]; do
    if grep -q '"action":"present"' "$OUT_DIR/watch_hotplug.ndjson" 2>/dev/null; then
        break
    fi
    sleep 0.05
    WWAIT=$((WWAIT + 1))
done
losetup /dev/loop1 /tmp/l1.img
udevadm settle --timeout=5
for _w in $(seq 1 40); do
    grep -q '"action":"added"' "$OUT_DIR/watch_hotplug.ndjson" 2>/dev/null && break
    sleep 0.05
done
losetup -d /dev/loop1
udevadm settle --timeout=5
for _w in $(seq 1 40); do
    grep -q '"action":"removed"' "$OUT_DIR/watch_hotplug.ndjson" 2>/dev/null && break
    sleep 0.05
done
kill -INT "$WATCH_PID" 2>/dev/null || true
wait "$WATCH_PID" 2>/dev/null || true
if grep -q '"action":"added"' "$OUT_DIR/watch_hotplug.ndjson" && grep -q '"action":"removed"' "$OUT_DIR/watch_hotplug.ndjson"; then
    pass "udev watch streamed live added and removed hotplug events for /dev/loop1"
else
    cat "$OUT_DIR/watch_hotplug.ndjson"
    fail "udev watch missed expected added/removed events"
fi

log ""
log "=== 4. ODD-LBA BACKUP GPT SCRUB & AUTO-UNMOUNT ON $USB_GOOD ==="
# Create GPT + partition on 256 MiB + 512 B disk, verify LBA -1 has EFI PART, mount it
printf "label: gpt\n,16M,L\n" | sfdisk -q "$USB_GOOD"
udevadm settle --timeout=5
TOTAL_SECTORS="$(cat "/sys/block/$(basename "$USB_GOOD")/size")"
LAST_LBA=$((TOTAL_SECTORS - 1))
echo "Good USB total sectors=$TOTAL_SECTORS (mod 8 = $((TOTAL_SECTORS % 8)))"
SIG_BEFORE="$(dd if="$USB_GOOD" bs=512 skip="$LAST_LBA" count=1 2>/dev/null | dd bs=8 count=1 2>/dev/null | awk '{printf "%s", $0}')"
echo "Backup GPT header at LBA $LAST_LBA before scrub: '$SIG_BEFORE'"

mkfs.ext4 -q -F "${USB_GOOD}1"
mkdir -p /tmp/usb_good_mnt
mount "${USB_GOOD}1" /tmp/usb_good_mnt

if "$BIN" flash --yes "$HYBRID_ISO" "${USB_GOOD}1" 2>&1; then
    fail "partition ${USB_GOOD}1 should have been rejected"
else
    pass "partition ${USB_GOOD}1 rejected (requires whole disk)"
fi

"$BIN" --json probe --yes "$USB_GOOD" > "$OUT_DIR/probe_good_fast.ndjson"
RC_GOOD=$?
cat "$OUT_DIR/probe_good_fast.ndjson"
if [ "$RC_GOOD" -eq 0 ] && ! grep -q " /tmp/usb_good_mnt " /proc/mounts; then
    pass "fast probe passed and auto-unmounted ${USB_GOOD}1"
else
    fail "fast probe failed (rc=$RC_GOOD) or left /tmp/usb_good_mnt mounted"
fi

SIG_AFTER="$(dd if="$USB_GOOD" bs=512 skip="$LAST_LBA" count=1 2>/dev/null | hexdump -C | head -n 1)"
echo "Last sector LBA $LAST_LBA after scrub: $SIG_AFTER"
if dd if="$USB_GOOD" bs=512 skip="$LAST_LBA" count=1 2>/dev/null | grep -q "EFI PART"; then
    fail "backup GPT EFI PART survived at odd LBA $LAST_LBA!"
else
    pass "odd-LBA backup GPT wiped cleanly at LBA $LAST_LBA"
fi

log ""
log "=== 5. FAKE WRAP-AROUND USB PROBE ON $USB_FAKE_WRAP ==="
"$BIN" --json probe --yes "$USB_FAKE_WRAP" > "$OUT_DIR/probe_fake_wrap.ndjson"
RC_WRAP=$?
cat "$OUT_DIR/probe_fake_wrap.ndjson"
if [ "$RC_WRAP" -eq 2 ] && grep -q '"verdict":"fake_wrap_around"' "$OUT_DIR/probe_fake_wrap.ndjson" && grep -q '"usable_bytes":33554432' "$OUT_DIR/probe_fake_wrap.ndjson"; then
    pass "fake wrap-around drive detected (exit 2, usable_bytes=33554432)"
else
    fail "fake wrap-around detection failed (rc=$RC_WRAP)"
fi

log ""
log "=== 6. FAKE BLACKHOLE USB PROBE ON $USB_FAKE_HOLE ==="
"$BIN" --json probe --yes "$USB_FAKE_HOLE" > "$OUT_DIR/probe_fake_hole.ndjson"
RC_HOLE=$?
cat "$OUT_DIR/probe_fake_hole.ndjson"
if [ "$RC_HOLE" -eq 2 ] && grep -q '"verdict":"fake_or_bad_blocks"' "$OUT_DIR/probe_fake_hole.ndjson"; then
    pass "fake blackhole drive detected (exit 2, verdict=fake_or_bad_blocks)"
else
    fail "fake blackhole detection failed (rc=$RC_HOLE)"
fi

log ""
log "=== 7. FULL PROBE + FLASH + O_DIRECT SHA-256 VERIFY ON $USB_GOOD ==="
"$BIN" --json probe --full --yes "$USB_GOOD" > "$OUT_DIR/probe_good_full.ndjson"
RC_FULL=$?
tail -n 5 "$OUT_DIR/probe_good_full.ndjson"
if [ "$RC_FULL" -eq 0 ] && grep -q '"verdict":"genuine_full"' "$OUT_DIR/probe_good_full.ndjson"; then
    pass "probe --full verified 100% of sectors on $USB_GOOD"
else
    fail "probe --full failed (rc=$RC_FULL)"
fi

"$BIN" --json flash --yes "$HYBRID_ISO" "$USB_GOOD" > "$OUT_DIR/flash_good.ndjson"
RC_FLASH=$?
tail -n 5 "$OUT_DIR/flash_good.ndjson"
EXPECTED_SHA="$(sha256sum "$HYBRID_ISO" | awk '{print $1}')"
if [ "$RC_FLASH" -eq 0 ] && grep -q "\"sha256\":\"$EXPECTED_SHA\"" "$OUT_DIR/flash_good.ndjson" && grep -q '"verified":true' "$OUT_DIR/flash_good.ndjson"; then
    pass "flash + O_DIRECT SHA-256 read-back matched ($EXPECTED_SHA)"
else
    fail "flash or SHA-256 mismatch (rc=$RC_FLASH, expected=$EXPECTED_SHA)"
fi

log ""
log "=== 8. DYNAMIC-FTL FAKE USB TEST ON $USB_FAKE_DYN (SPARSE PASS VS --full CATCH) ==="
"$BIN" --json probe --yes "$USB_FAKE_DYN" > "$OUT_DIR/probe_dyn_fast.ndjson"
RC_DYN_FAST=$?
cat "$OUT_DIR/probe_dyn_fast.ndjson"
if [ "$RC_DYN_FAST" -eq 0 ] && grep -q '"verdict":"likely_genuine_sparse"' "$OUT_DIR/probe_dyn_fast.ndjson"; then
    pass "dynamic-ftl bypassed sparse probe as expected (exit 0, likely_genuine_sparse)"
else
    fail "dynamic-ftl sparse probe unexpected result (rc=$RC_DYN_FAST)"
fi

"$BIN" --json probe --full --yes "$USB_FAKE_DYN" > "$OUT_DIR/probe_dyn_full.ndjson"
RC_DYN_FULL=$?
tail -n 5 "$OUT_DIR/probe_dyn_full.ndjson"
if [ "$RC_DYN_FULL" -eq 2 ] && grep -q '"verdict":"fake_or_bad_blocks"' "$OUT_DIR/probe_dyn_full.ndjson"; then
    pass "probe --full caught dynamic-ftl counterfeit USB (exit 2, verdict=fake_or_bad_blocks)"
else
    fail "probe --full failed to catch dynamic-ftl (rc=$RC_DYN_FULL)"
fi

log ""
log "=== 9. SIGINT CANCELLATION & LBA 0/GPT WIPE ON $USB_SLOW_CANCEL ==="
"$BIN" --json flash --yes "$HYBRID_ISO" "$USB_SLOW_CANCEL" > "$OUT_DIR/cancel_cli.ndjson" 2>&1 &
CANCEL_PID=$!
WAITED=0
while [ "$WAITED" -lt 100 ]; do
    if grep -q '"stage":"write"' "$OUT_DIR/cancel_cli.ndjson" 2>/dev/null; then
        sleep 0.25
        break
    fi
    kill -0 "$CANCEL_PID" 2>/dev/null || break
    sleep 0.05
    WAITED=$((WAITED + 1))
done
kill -INT "$CANCEL_PID" 2>/dev/null || true
wait "$CANCEL_PID"
RC_CANCEL=$?
tail -n 10 "$OUT_DIR/cancel_cli.ndjson"

sync
echo 3 > /proc/sys/vm/drop_caches
ZERO_4K_SHA="$(dd if=/dev/zero bs=4096 count=1 2>/dev/null | sha256sum | awk '{print $1}')"
LBA0_CLI_SHA="$(dd if="$USB_SLOW_CANCEL" bs=4096 count=1 2>/dev/null | sha256sum | awk '{print $1}')"
if [ "$RC_CANCEL" -eq 130 ] && grep -q '"event":"cancelled"' "$OUT_DIR/cancel_cli.ndjson" && [ "$LBA0_CLI_SHA" = "$ZERO_4K_SHA" ]; then
    pass "CLI SIGINT exited 130, emitted cancelled event, and wiped LBA 0 ($LBA0_CLI_SHA)"
else
    fail "CLI SIGINT cancel failed (rc=$RC_CANCEL, lba0_sha=$LBA0_CLI_SHA, zero_sha=$ZERO_4K_SHA)"
fi

log ""
log "=== 10. LIVE DBUS + RUFY-LINUXD UNIXFD FLASH & CANCEL TESTS ==="
rm -f /tmp/vm-dbus.sock
DBUS_PID="$(dbus-daemon --config-file=/etc/dbus-session.conf --fork --print-pid)"
export DBUS_SESSION_BUS_ADDRESS="unix:path=/tmp/vm-dbus.sock"
"$DAEMON_BIN" --bus session --insecure-no-polkit --allow-loop > "$OUT_DIR/rufy_linuxd.log" 2>&1 &
DAEMON_PID=$!

DWAIT=0
while [ "$DWAIT" -lt 100 ]; do
    if "$BIN" --daemon --bus session list >/dev/null 2>&1; then
        break
    fi
    sleep 0.05
    DWAIT=$((DWAIT + 1))
done

"$BIN" --json --daemon --bus session list > "$OUT_DIR/daemon_list.json"
if grep -q "$SYS_DISK" "$OUT_DIR/daemon_list.json" || ! grep -q "GOODUSB0001" "$OUT_DIR/daemon_list.json"; then
    fail "daemon list unexpected output"
else
    pass "daemon list over D-Bus returned USB drives and excluded $SYS_DISK"
fi

"$BIN" --json --daemon --bus session inspect "$HYBRID_ISO" > "$OUT_DIR/daemon_inspect.json"
cat "$OUT_DIR/daemon_inspect.json"
if grep -q '"kind":"hybrid_linux_iso"' "$OUT_DIR/daemon_inspect.json"; then
    pass "daemon inspect_image via UnixFD classified hybrid_linux_iso"
else
    fail "daemon inspect_image via UnixFD failed"
fi

# D-Bus Cancel(job_id) via SIGINT on client
"$BIN" --json --daemon --bus session flash --yes "$HYBRID_ISO" "$USB_SLOW_CANCEL" > "$OUT_DIR/cancel_daemon.ndjson" 2>&1 &
DCANCEL_PID=$!
DWAITED=0
while [ "$DWAITED" -lt 100 ]; do
    if grep -q '"stage":"write"' "$OUT_DIR/cancel_daemon.ndjson" 2>/dev/null; then
        sleep 0.25
        break
    fi
    kill -0 "$DCANCEL_PID" 2>/dev/null || break
    sleep 0.05
    DWAITED=$((DWAITED + 1))
done
kill -INT "$DCANCEL_PID" 2>/dev/null || true
wait "$DCANCEL_PID"
RC_DCANCEL=$?
tail -n 10 "$OUT_DIR/cancel_daemon.ndjson"

sync
echo 3 > /proc/sys/vm/drop_caches
LBA0_DAEMON_SHA="$(dd if="$USB_SLOW_CANCEL" bs=4096 count=1 2>/dev/null | sha256sum | awk '{print $1}')"
if [ "$RC_DCANCEL" -eq 130 ] && grep -q '"event":"cancelled"' "$OUT_DIR/cancel_daemon.ndjson" && [ "$LBA0_DAEMON_SHA" = "$ZERO_4K_SHA" ]; then
    pass "D-Bus Cancel(job_id) exited 130, streamed cancelled event, and wiped LBA 0"
else
    fail "D-Bus Cancel(job_id) failed (rc=$RC_DCANCEL, lba0_sha=$LBA0_DAEMON_SHA)"
fi

# D-Bus UnixFD Windows Rufus-layout flash (NTFS + UEFI:NTFS + autounattend.xml) onto odd-sector GOODUSB0001
if [ -f /mnt/host/real_uefi_ntfs.img ]; then
    # Omit --uefi-ntfs to prove the compile-time embedded Rufus uefi-ntfs.img streams via memfd + D-Bus UnixFD
    UEFI_NTFS_SHA="$(sha256sum /mnt/host/real_uefi_ntfs.img | awk '{print $1}')"
    "$BIN" --json --daemon --bus session flash --yes \
        --windows \
        --win-label WIN11_TEST --win-bypass-reqs --win-bypass-nro --win-local-user sugata \
        --reread "$WIN_MOCK_ISO" "$USB_GOOD" > "$OUT_DIR/flash_windows_daemon.ndjson"
else
    UEFI_NTFS_SHA="$(sha256sum "$MOCK_UEFI_NTFS" | awk '{print $1}')"
    "$BIN" --json --daemon --bus session flash --yes \
        --windows --uefi-ntfs "$MOCK_UEFI_NTFS" \
        --win-label WIN11_TEST --win-bypass-reqs --win-bypass-nro --win-local-user sugata \
        --reread "$WIN_MOCK_ISO" "$USB_GOOD" > "$OUT_DIR/flash_windows_daemon.ndjson"
fi
RC_WIN=$?
tail -n 5 "$OUT_DIR/flash_windows_daemon.ndjson"
if [ "$RC_WIN" -eq 0 ] && \
   grep -q '"event":"windows_flash_complete"' "$OUT_DIR/flash_windows_daemon.ndjson" && \
   grep -q '"layout":"gpt_ntfs_uefi_ntfs"' "$OUT_DIR/flash_windows_daemon.ndjson" && \
   grep -q "\"uefi_ntfs_sha256\":\"$UEFI_NTFS_SHA\"" "$OUT_DIR/flash_windows_daemon.ndjson" && \
   grep -q '"autounattend_written":true' "$OUT_DIR/flash_windows_daemon.ndjson"; then
    pass "D-Bus UnixFD Windows Rufus layout flashed NTFS + UEFI:NTFS + autounattend.xml ($UEFI_NTFS_SHA)"
else
    fail "D-Bus UnixFD Windows Rufus layout flash failed (rc=$RC_WIN)"
fi

if dd if="$USB_GOOD" bs=512 skip="$LAST_LBA" count=1 2>/dev/null | grep -q "EFI PART"; then
    pass "Windows Rufus layout wrote backup GPT cleanly at odd LBA $LAST_LBA"
else
    fail "Windows Rufus layout missing backup GPT at odd LBA $LAST_LBA"
fi

udevadm settle --timeout=5
WIN_P1_BLKID="$(blkid "${USB_GOOD}1" 2>/dev/null || true)"
WIN_P2_BLKID="$(blkid "${USB_GOOD}2" 2>/dev/null || true)"
echo "Windows Part 1 blkid: $WIN_P1_BLKID"
echo "Windows Part 2 blkid: $WIN_P2_BLKID"
if echo "$WIN_P1_BLKID" | grep -q 'TYPE="ntfs"' && echo "$WIN_P1_BLKID" | grep -q 'LABEL="WIN11_TEST"' && \
   echo "$WIN_P2_BLKID" | grep -q 'TYPE="vfat"' && echo "$WIN_P2_BLKID" | grep -q 'PARTLABEL="UEFI_NTFS"'; then
    pass "Windows USB partitions verified: Part 1 NTFS (WIN11_TEST) + Part 2 VFAT (UEFI_NTFS)"
else
    fail "Windows USB partition metadata mismatch"
fi

mkdir -p /tmp/win_ntfs_mnt
if mount -t ntfs3 -o ro "${USB_GOOD}1" /tmp/win_ntfs_mnt && \
   [ -f /tmp/win_ntfs_mnt/bootmgr.efi ] && \
   [ -f /tmp/win_ntfs_mnt/sources/install.wim ] && \
   grep -q 'BypassTPMCheck' /tmp/win_ntfs_mnt/autounattend.xml && \
   grep -q 'BypassNRO' /tmp/win_ntfs_mnt/autounattend.xml && \
   grep -q '<Name>sugata</Name>' /tmp/win_ntfs_mnt/autounattend.xml; then
    pass "Mounted NTFS Part 1 verified bootmgr.efi, sources/install.wim, and autounattend.xml"
    umount /tmp/win_ntfs_mnt
else
    umount /tmp/win_ntfs_mnt 2>/dev/null || true
    fail "Failed mounting NTFS Part 1 or verifying Windows payload + autounattend.xml"
fi

# Full D-Bus UnixFD streaming .xz flash + --sha256-file + 64 MiB ext4 persistence onto GOODUSB0001
# (leaves it cleanly flashed + GPT-relocated for OVMF UEFI boot verification)
XZ_SHA="$(sha256sum "$HYBRID_ISO_XZ" | awk '{print $1}')"
printf "%s  %s\n" "$XZ_SHA" "$(basename "$HYBRID_ISO_XZ")" > /tmp/SHA256SUMS
"$BIN" --json --daemon --bus session flash --yes \
    --sha256-file /tmp/SHA256SUMS \
    --persistence --persistence-size 64 --persistence-label persistence --reread \
    "$HYBRID_ISO_XZ" "$USB_GOOD" > "$OUT_DIR/flash_daemon.ndjson"
RC_DFLASH=$?
tail -n 5 "$OUT_DIR/flash_daemon.ndjson"
if [ "$RC_DFLASH" -eq 0 ] && \
   grep -q '"compression":"xz"' "$OUT_DIR/flash_daemon.ndjson" && \
   grep -q "\"source_sha256\":\"$XZ_SHA\"" "$OUT_DIR/flash_daemon.ndjson" && \
   grep -q "\"sha256\":\"$EXPECTED_SHA\"" "$OUT_DIR/flash_daemon.ndjson" && \
   grep -q '"verified":true' "$OUT_DIR/flash_daemon.ndjson" && \
   grep -q '"label":"persistence"' "$OUT_DIR/flash_daemon.ndjson" && \
   grep -q '"partition_number":2' "$OUT_DIR/flash_daemon.ndjson"; then
    pass "D-Bus UnixFD streaming .xz + SHA256SUMS + O_DIRECT verify + 64 MiB persistence matched ($EXPECTED_SHA)"
else
    fail "D-Bus UnixFD flash + persistence failed (rc=$RC_DFLASH, expected=$EXPECTED_SHA)"
fi

if dd if="$USB_GOOD" bs=512 skip="$LAST_LBA" count=1 2>/dev/null | grep -q "EFI PART"; then
    pass "Backup GPT header relocated cleanly to odd LBA $LAST_LBA"
else
    fail "Backup GPT header missing at odd LBA $LAST_LBA after persistence"
fi

udevadm settle --timeout=5
PERSIST_BLKID="$(blkid "${USB_GOOD}2" 2>/dev/null || true)"
echo "Persistence partition blkid: $PERSIST_BLKID"
if echo "$PERSIST_BLKID" | grep -q 'LABEL="persistence"' && echo "$PERSIST_BLKID" | grep -q 'TYPE="ext4"'; then
    pass "Persistence partition ${USB_GOOD}2 formatted ext4 with LABEL=persistence"
else
    fail "Persistence partition ${USB_GOOD}2 missing expected ext4/label metadata"
fi

mkdir -p /tmp/persist_mnt
if mount -o ro "${USB_GOOD}2" /tmp/persist_mnt && grep -qx '/ union' /tmp/persist_mnt/persistence.conf; then
    pass "Persistence partition contains /persistence.conf ('/ union')"
    "$BIN" --json --daemon --bus session list > "$OUT_DIR/daemon_list_mounted.json"
    if grep -q '"/tmp/persist_mnt"' "$OUT_DIR/daemon_list_mounted.json"; then
        pass "daemon list exposed active mount /tmp/persist_mnt on UsbDevice.mounts"
    else
        fail "daemon list omitted active mount /tmp/persist_mnt"
    fi
    umount /tmp/persist_mnt
else
    umount /tmp/persist_mnt 2>/dev/null || true
    fail "Failed mounting ${USB_GOOD}2 or verifying /persistence.conf"
fi

kill -TERM "$DAEMON_PID" 2>/dev/null || true
wait "$DAEMON_PID" 2>/dev/null
RC_DAEMON_EXIT=$?
kill "$DBUS_PID" 2>/dev/null || true
if [ "$RC_DAEMON_EXIT" -eq 0 ]; then
    pass "rufy-linuxd shut down cleanly on SIGTERM (exit 0)"
else
    fail "rufy-linuxd exited non-zero on SIGTERM (rc=$RC_DAEMON_EXIT)"
fi

log ""
log "=== 11. KERNEL DMESG TAIL & FINAL SUMMARY ==="
dmesg | tail -n 25
echo "SUMMARY: PASS=$PASS_COUNT FAIL=$FAIL_COUNT"
[ "$FAIL_COUNT" -eq 0 ]
