# Changelog

All notable changes to `rufy-linux` are documented in this file.

## [1.2.0] - 2026-12-01

### Fixed
* **GUI job cancellation (`rufy-linux-gui`):** Reuse the job's own D-Bus connection when calling `cancel()` so `rufy-linuxd` recognizes the caller as `job.owner` instead of rejecting with `AccessDenied`, and reset `cancel_requested` if a cancel call fails.
* **Fedora SELinux & Polkit tarball/RPM installation:** Prevent `install-tarball.sh` from copying `/tmp`'s `user_tmp_t` extended attributes onto `/usr/share/polkit-1` (`cp -r --preserve=mode,links --no-preserve=ownership,context,xattr`), expand `restorecon -RF` to all installed directories, and run `systemctl try-restart polkit.service` in `install-tarball.sh`, `Makefile`, and `rufy-linux.spec`.

## [1.1.1] - 2026-12-01

### Added
* Universal POSIX `packaging/web-install.sh` one-line installer with SHA-256 verification and automatic runtime formatting tool setup (`e2fsprogs`, `ntfsprogs`, `ntfs-3g`).
* Fedora Copr `.copr/Makefile` (`make_srpm` with offline `cargo vendor`) and GitHub Actions release workflow targeting Debian 12 (`glibc 2.36`) portable tarballs plus Fedora 43/44 RPMs.

### Fixed
* Fedora SELinux `restorecon -RF` and `--no-preserve=context` handling in `Makefile` and `install-tarball.sh`, plus explicit `ntfsprogs` runtime dependencies for Fedora and Arch/CachyOS.
* Pre-wipe `mkfs.ext4` and `mkfs.ntfs` checks before locking/scrubbing target drives, expanded `ntfs3` → `ntfs-3g` fallback (`ENODEV`/`EINVAL`/`EOPNOTSUPP`), and executable permission checks in `find_executable`.
* Cancellable non-blocking `flock` during Windows Phase 2, pre-Polkit target/ISO validation in `rufy-linuxd`, `udev` `Change` event handling in `watch_usb_devices`, and portable `$HOME` paths in `vm/*.sh`.

## [1.1.0] - 2026-12-01

### Added
* Legacy GPU software rendering flag (`rufy-linux-gui --software-render`, selecting `iced`'s `tiny-skia` CPU backend) and matching desktop entry action.
* Startup image argument (`rufy-linux-gui [ISO_PATH]`), `.desktop` `MimeType` file-manager integration (`%f`), and clear missing-`xdg-desktop-portal` diagnostics in the GUI file pickers.
* Cross-distro root `Makefile` (`build`, `build-portable`, `check-isa`, `install`, `uninstall` with `PREFIX`/`DESTDIR`).
* Portable baseline CPU builds (`RUSTFLAGS="-C target-cpu=x86-64"` / `generic`) via `packaging/install.sh --portable` and `RUFY_LINUX_PORTABLE=1` in `packaging/PKGBUILD`.
* Debian 12 (`glibc 2.36`) reproducible container builder (`packaging/Containerfile.portable`) and self-contained cross-distro release packager (`packaging/build-portable-tarball.sh` with `install-tarball.sh`, `uninstall-tarball.sh`, and `MANIFEST.txt`).

### Fixed
* `v1.0.0` audit & edge-case fixes: `/proc/self/mountinfo` GUI automount watcher, `watch` partition-mount detection via `match_parent`, ARM64 `autounattend.xml` architecture detection, targeted `libc::syncfs` NTFS flush, stale Windows label clearing, and GUI confirmation modal disconnect/Escape safety.

## [1.0.0] - 2026-12-01

### Added
* Frozen `io.github.rufylinux.Daemon1` D-Bus v1 API (`API_VERSION = 1`) documented in `DBUS_API.md` with backward-compatibility unit tests.
* Optional `embed-uefi-ntfs` default Cargo feature and `RUFY_LINUX_NO_EMBED_UEFI_NTFS=1` build-script override for clean builds without embedded `assets/uefi-ntfs.img`.
* Canonical `GPL-3.0-or-later` `LICENSE`, `THIRD_PARTY.md` (`pbatard/uefi-ntfs` attribution & SHA-256), complete `README.md` with Real-Hardware Sign-Off Matrix, and `CHANGELOG.md`.
* `packaging/install.sh --rebuild` support and license/documentation installation in `packaging/PKGBUILD`.

### Changed
* GUI Windows badge dynamically reflects embedded vs. external `UEFI:NTFS` builds.

## [0.9.0] - 2026-11-30

### Added
* Shared `src/cli.rs` across `rufy-linux`, `rufy-linuxd`, and `rufy-linux-gui`, plus `completions` (`bash`/`zsh`/`fish`) and `manpages` (`man1` + `man8`) subcommands.
* Race-free `rufy-linuxd --idle-timeout <SECS>` auto-exit tracking in-flight D-Bus/Polkit calls and active device jobs.
* Actionable Polkit denial messages (`format_polkit_denial`) distinguishing user cancellations, missing desktop authentication agents, and policy blocks.
* GUI drag-and-drop ISO loading (`window::Event::FileDropped`), explicit Wayland `application_id = "rufy-linux-gui"`, and procedural 64×64 RGBA window icon.
* Arch/CachyOS `packaging/PKGBUILD`, `packaging/install.sh`, scalable `packaging/rufy-linux.svg`, and updated D-Bus/systemd/desktop units.

## [0.8.0] - 2026-11-30

### Added
* Optional native Wayland/X11 desktop GUI (`rufy-linux-gui`, `--features gui`) built with `iced 0.13` and `rfd 0.17` XDG Portal pickers.
* Live `udev` hotplug subscription with `CancelOnDrop`, Flash Image (Linux & Windows) and Verify Drive tabs, proportional probe capacity bar, collapsible log drawer, and destructive confirmation modal.
* Desktop entry `packaging/rufy-linux.desktop`.

## [0.7.0] - 2026-11-30

### Added
* Windows 10/11 Rufus GPT layout (`--windows`): Partition 1 `NTFS` + Partition 2 `UEFI:NTFS`, embedded `assets/uefi-ntfs.img` streamed via `memfd_create` + D-Bus `UnixFD`, and Rufus-style `autounattend.xml` (`--win-bypass-reqs`, `--win-bypass-nro`, `--win-local-user`).
* UDF bridge ISO detection (`BEA01`/`NSR02`/`NSR03`) in `src/iso.rs`.
* Shared low-level helpers in `src/util.rs` and 4 MiB buffered ISO tree copy.
* End-to-end KVM + OVMF verification with real 8.43 GiB Windows 11 and 3.30 GiB Fedora 45 ISOs.

## [0.6.0] - 2026-11-30

### Added
* Magic-byte streaming decompression for `.gz`, `.xz`, and `.zst` directly into `O_DIRECT`.
* Pre-wipe source SHA-256 verification (`--sha256` and `--sha256-file` supporting GNU, BSD, and bare digests).
* Unprivileged live `udev` hotplug monitoring (`rufy-linux watch`).
* Automatic LBA 0 and backup GPT cleanup scrub on mid-stream decompression failures.

## [0.5.1] - 2026-11-30

### Added
* `UsbDevice.mounts` visibility in CLI, JSON, and D-Bus listings.
* JSON `FlashRequest` D-Bus payload schema and pre-flight MBR/GPT + 33-sector GPT backup capacity checks before wiping target drives.

## [0.5.0] - 2026-11-30

### Added
* Trailing `ext4` Linux persistence (`--persistence`, `--persistence-size`, `--persistence-label`, `--no-persistence-conf`) with backup GPT relocation to true `LBA - 1`, compact `xorriso` GPT expansion, MBR fallback, and `O_DIRECT` ext4 superblock verification.

## [0.4.0] - 2026-11-29

### Added
* Privileged Polkit + D-Bus `UnixFD` worker daemon (`rufy-linuxd`) and `--daemon` client mode.
* Clean `CancelToken` handling across flash, persistence, and probe with automatic LBA 0 + backup GPT scrub on cancellation.
* `PairOutcome` wrap-around vs. blackhole pinpointing for hybrid counterfeit drives, plus systemd/D-Bus/Polkit packaging files.

## [0.1.0 - 0.3.0] - 2026-11-28 to 2026-11-29

### Added
* Core `O_DIRECT | O_EXCL` + `flock(LOCK_EX)` double-buffered ISO flasher with read-back SHA-256 verification and dual-end odd-LBA GPT scrubbing.
* Sparse and full-capacity `O_DIRECT` PRNG counterfeit USB drive verifier (`probe`).
* Host-disk safety guardrails (`udev` USB filtering, active `dm-crypt`/LVM/RAID holder checks, swap & critical OS mount protection).
* Persistent unprivileged KVM/QEMU + OVMF + NBD counterfeit-drive test harness (`vm/`).
