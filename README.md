# Rufy Linux

Rufus-grade reliable Linux & Windows ISO flasher, counterfeit USB drive verifier, Polkit/D-Bus `UnixFD` daemon, and native Wayland/X11 desktop GUI written in Rust (Edition 2024, MSRV 1.89+).

## Safety & Reliability Architecture

* **True flash I/O (`O_DIRECT | O_EXCL` + `flock(LOCK_EX)`):** Bypasses the Linux page cache for writes and read-back verification, coordinates with `systemd-udevd`/`blkid`, and refuses to proceed if another process holds the disk.
* **Host-disk protection:** Only whole-disk USB devices (`ID_BUS=usb`, `DEVTYPE=disk`) are permitted unless `--allow-loop` is explicitly enabled. Blocks targets with active `dm-crypt`/LUKS, LVM, RAID holders, active swap, read-only flags, or critical OS mounts (`/`, `/boot`, `/efi`, `/home`, `/usr`, `/var`, etc.).
* **Dual-end wipe:** Scrubs the first 4 MiB and trailing ~2 MiB reaching the exact final logical sector (including odd-LBA drives) so stale backup GPT tables never break firmware boot. Mid-flight cancellations scrub LBA 0 and backup GPT before exiting.
* **Least-privilege daemon split:** `rufy-linuxd` runs as root on the system D-Bus (`io.github.rufylinux.Daemon1`), enforces Polkit authorization, and accepts user-opened ISOs strictly as Linux file descriptors (`UnixFD`). It auto-exits when idle (`--idle-timeout 300`).

## Features

* **Linux ISO / Raw IMG flashing:** Double-buffered 4 MiB `O_DIRECT` pipeline with concurrent SHA-256 hashing and cache-bypassing read-back verification.
* **Streaming decompression:** On-the-fly `.gz`, `.xz`, and `.zst` decompression straight into `O_DIRECT` (detected by magic bytes, zero temp files).
* **Pre-wipe checksum guard:** `--sha256` or `--sha256-file` (GNU `sha256sum`, BSD `SHA256 (...) = ...`, or bare digest) verified before locking or wiping the USB drive.
* **Trailing Linux persistence (`--persistence`):** Appends an `ext4` partition after verified flashing, relocates backup GPT to true `LBA - 1` (expanding compact `xorriso` GPT tables if needed) or patches MBR, and populates `/persistence.conf` without mounting.
* **Windows 10/11 Rufus GPT layout (`--windows`):** Creates GPT Partition 1 (`NTFS` for `install.wim` > 4 GiB) + Partition 2 (`UEFI:NTFS`, embedded via `memfd_create` or external `--uefi-ntfs`), with optional `autounattend.xml` (`--win-bypass-reqs`, `--win-bypass-nro`, `--win-local-user`).
* **Counterfeit USB drive verifier (`probe`):** Destructive LBA-tagged SplitMix64 PRNG probing in fast sparse mode (catches wrap-around & blackhole fakes in seconds) or `--full` mode (catches dynamic-FTL remapping & every bad NAND block).
* **Native desktop GUI (`rufy-linux-gui`):** Built with `iced 0.13` and XDG Portal file pickers (`rfd`), live `udev` hotplug watch, drag-and-drop ISO loading, and destructive confirmation modal.

## Installation

### Arch Linux / CachyOS (Recommended)

```bash
# Native-optimized local build & install:
./packaging/install.sh --rebuild

# Portable baseline x86-64/generic package (safe to copy to older 64-bit PCs):
./packaging/install.sh --portable
```

This builds and installs `rufy-linux`, `rufy-linuxd`, `rufy-linux-gui`, systemd/D-Bus/Polkit units, desktop entry, SVG icon, `bash`/`zsh`/`fish` completions, and `man1`/`man8` pages.

### Fedora Workstation (Copr / Release RPM)

Once published to Fedora Copr or GitHub Releases:

```bash
# Option 1: Fedora Copr (automatic dnf updates)
sudo dnf copr enable fifacollection71-cell/rufy-linux -y && sudo dnf install -y rufy-linux

# Option 2: Direct GitHub Release RPM (check exact fcXX tag on the release page)
sudo dnf install -y https://github.com/fifacollection71-cell/rufy-linux/releases/download/v1.1.0/rufy-linux-1.1.0-1.fc45.x86_64.rpm
```

### Universal One-Line Installer (Fedora, Ubuntu, Debian, Arch)

```bash
curl -fsSL https://github.com/fifacollection71-cell/rufy-linux/releases/latest/download/web-install.sh | sudo sh
```

### Debian, Ubuntu, Mint, Fedora & openSUSE (`Makefile` / Portable Tarball)

Install directly from source on any systemd-based Linux distro:

```bash
make build-portable   # baseline x86-64/generic instructions (no AVX/AVX2 requirement)
make check-isa        # optional: verify zero non-baseline instructions outside runtime CPUID paths
sudo make install     # uninstall anytime with: sudo make uninstall
```

To build a redistributable cross-distro release tarball (`glibc 2.36` via Debian 12 Bookworm + baseline `x86-64`, compatible with Debian 12+, Ubuntu 24.04+, Fedora, openSUSE, and Arch):

```bash
./packaging/build-portable-tarball.sh            # uses podman/docker (or --local on host)
# On the target machine:
tar -xzf rufy-linux-1.1.0-linux-x86_64.tar.gz
cd rufy-linux-1.1.0-linux-x86_64 && sudo ./install-tarball.sh
```

### Building from Source

Runtime tools required for persistence and Windows mode: `e2fsprogs` (`mkfs.ext4`), `ntfsprogs` on Fedora & Arch / `ntfs-3g` on Debian & Ubuntu (`mkfs.ntfs`), `systemd-libs` (`libudev`), `polkit`, and `dbus`.

```bash
# CLI + daemon + GUI (default embeds assets/uefi-ntfs.img)
cargo build --release --features gui

# Headless CLI + daemon only
cargo build --release

# Clean build without embedding assets/uefi-ntfs.img (uses /usr/share/rufy-linux/uefi-ntfs.img or --uefi-ntfs)
cargo build --release --no-default-features --features gui
# or: RUFY_LINUX_NO_EMBED_UEFI_NTFS=1 cargo build --release --features gui
```

### Wayland Polkit Agent Setup (Niri / Hyprland / Sway)

KDE Plasma starts a Polkit authentication agent automatically. On standalone compositors such as **Niri**, start an agent in your session config (e.g. `~/.config/niri/config.kdl`):

```kdl
spawn-at-startup "/usr/lib/polkit-kde-authentication-agent-1"
```

### Older GPUs & Minimal Desktops (No Vulkan / No Portal)

* **Older GPUs without working Vulkan:** Launch with CPU software rendering (`tiny-skia`) via the app menu action **"Launch with Software Rendering (Older GPUs)"** or:
  ```bash
  rufy-linux-gui --software-render
  ```
* **Minimal desktops without `xdg-desktop-portal`:** Pass the image directly on the command line (or use "Open With Rufy Linux" in your file manager / drag-and-drop onto the window):
  ```bash
  rufy-linux-gui /path/to/image.iso
  ```

## Usage

```bash
# List connected USB drives (unprivileged)
rufy-linux list

# Stream live udev USB hotplug events
rufy-linux watch

# Inspect an ISO or compressed disk image
rufy-linux inspect Fedora-KDE-Desktop-Live.iso

# Flash a Linux ISO via Polkit/D-Bus daemon (unprivileged) with pre-flash SHA-256 & persistence
rufy-linux --daemon flash \
  --sha256-file SHA256SUMS \
  --persistence --persistence-size 2048 \
  debian-live.iso /dev/sdX

# Flash a Windows 11 ISO with Rufus GPT NTFS + UEFI:NTFS and Win11 OOBE bypasses
rufy-linux --daemon flash \
  --windows --win-bypass-reqs --win-bypass-nro --win-local-user admin \
  Windows11.iso /dev/sdX

# Probe a USB drive for fake capacity or bad blocks
rufy-linux --daemon probe /dev/sdX          # fast sparse probe
rufy-linux --daemon probe --full /dev/sdX   # 100% full-media probe

# Launch the native desktop GUI
rufy-linux-gui
rufy-linux-gui --software-render /path/to/image.iso

# Shell completions & man pages
rufy-linux completions zsh --bin rufy-linux
rufy-linux manpages ./man-out
```

Add `--json` (with `--yes` on destructive operations) for NDJSON output suitable for scripts or frontends. See `DBUS_API.md` for the frozen `io.github.rufylinux.Daemon1` D-Bus interface specification.

## Automated Testing (Unprivileged KVM + OVMF)

```bash
cargo clippy --all-targets --all-features -- -D warnings
cargo test --all-features
./vm/run_vm_suite.sh
```

`vm/run_vm_suite.sh` runs the full regression suite inside an isolated QEMU/KVM guest with emulated USB mass-storage drives, NBD counterfeit-drive simulators (`wrap`, `blackhole`, `dynamic-ftl`), real `systemd-udevd`, `dmsetup` holder tests, D-Bus `UnixFD` daemon jobs, and OVMF UEFI boot verification.

## Real-Hardware Sign-Off Matrix (`v1.0.0`)

Use a spare physical USB flash drive before tagging a production release:

| # | Check | Command / Action | Expected Result | Status |
| --- | --- | --- | --- | --- |
| 1 | Package & D-Bus Activation | `./packaging/install.sh --rebuild && rufy-linux --daemon list` | `rufy-linuxd.service` auto-activates on system bus with `--idle-timeout 300` | [ ] |
| 2 | Live Polkit Cancel & Approve | `rufy-linux --daemon probe --yes /dev/rufy-polkit-dryrun` (cancel once, approve once) | Cancel reports `Polkit authentication cancelled`; approve safely stops at `Target device not found` | [ ] |
| 3 | Linux ISO + SHA-256 Verify | Flash real Linux ISO to physical USB, boot target PC via UEFI | `O_DIRECT` SHA-256 read-back passes; physical PC boots cleanly | [ ] |
| 4 | Linux `--persistence` | Flash live ISO with `--persistence`, create a file in live session, reboot | File persists across reboot; backup GPT clean at `LBA - 1` | [ ] |
| 5 | Windows 11 `--windows` | Flash real Windows 11 ISO (`--win-bypass-reqs --win-bypass-nro`), boot UEFI | `UEFI:NTFS` loads NTFS driver and boots into Windows 11 Setup | [ ] |
| 6 | Counterfeit / Health `probe` | Run fast + `--full` probe on physical USB; test mid-flight Cancel once | Clean verdict on healthy stick; Cancel scrubs LBA 0 + backup GPT cleanly | [ ] |
| 7 | Desktop GUI (`rufy-linux-gui`) | Launch from app menu, drag-and-drop ISO, verify Wayland icon + live hotplug | Window icon + `rufy-linuxd · Connected` pill + drop highlight work | [ ] |
| 8 | Daemon Idle Auto-Exit | Close GUI/CLI and wait 5 minutes | `journalctl -u rufy-linuxd.service` logs clean idle exit | [ ] |

## Licensing & Attribution

Licensed under **GPL-3.0-or-later** — see `LICENSE` and `THIRD_PARTY.md` (including attribution for Pete Batard's GPLv3 `pbatard/uefi-ntfs` bootloader image).
