# Persistent KVM USB-Emulated Sandbox for `rufy-linux`

All tests run **100% unprivileged** against isolated virtual images inside `vm/disks/` and local userspace NBD backends on `127.0.0.1` — **no host block devices or `sudo` are ever used**.

## Architecture

* `vm/cache/`: Persistent guest kernel (`vmlinuz`), minimal `systemd-udevd` + `busybox` + disk-tools initramfs (`initramfs.cpio.gz`), and cached test ISOs (`test_hybrid_uefi.iso`, `test_nonhybrid.iso`). Built once and kept across future `rufy-linux` updates.
* `vm/share/`: Mounted inside the VM via VirtIO-9p at `/mnt/host`. Receives the newly built `rufy-linux` binary and `run_inside_vm.sh` on each run without rebuilding the VM.
* `vm/fake_nbd.py`: Simulates counterfeit USB sticks (`wrap` modulo 32 MiB and `blackhole` cutoff at 48 MiB) attached directly behind QEMU's `-device usb-storage`.
* `vm/run_vm_suite.sh`: Builds `rufy-linux`, runs unit tests, executes the full inside-VM suite (with `ID_BUS=usb`, `udev`, `dmsetup` holders, odd-LBA tail GPT scrub, fake drives, and `O_DIRECT` SHA-256 read-back), and then boots the flashed `usb_good.img` under **OVMF UEFI** to verify real bootability.
* `vm/logs/` & `vm/share/results/`: Captures full VM serial console output, kernel `dmesg`, `udevadm` dumps, NDJSON event logs, NBD stats, and UEFI boot output.
