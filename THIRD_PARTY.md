# Third-Party Components & Licensing

`rufy-linux` is licensed under the **GNU General Public License v3.0 or later (`GPL-3.0-or-later`)**. See `LICENSE` for the full license text.

## Bundled Bootloader Image: `assets/uefi-ntfs.img`

* **Upstream Project:** [pbatard/uefi-ntfs](https://github.com/pbatard/uefi-ntfs) / [pbatard/rufus](https://github.com/pbatard/rufus) by Pete Batard
* **License:** GNU General Public License v3.0 or later (`GPL-3.0-or-later`)
* **Purpose:** Provides the minimal 1.0 MiB FAT12 UEFI bootloader (`UEFI:NTFS`) flashed to GPT Partition 2 when creating Windows 10/11 USB installers with `install.wim` files larger than 4 GiB.
* **Verified SHA-256 (`assets/uefi-ntfs.img`):** `72683fa1250eeea772d3399277b434d4e55ba8dd0dc926e52d817e701fc2eb9e`

### Building Without Embedding `uefi-ntfs.img`

Distro maintainers or clean-room builds that prefer not to embed the prebuilt `assets/uefi-ntfs.img` binary inside the compiled executables can disable embedding in either of two ways:

```bash
# Option 1: Disable the default Cargo feature
cargo build --release --no-default-features
cargo build --release --no-default-features --features gui

# Option 2: Environment override (keeps Cargo features unchanged)
RUFY_LINUX_NO_EMBED_UEFI_NTFS=1 cargo build --release --features gui
```

When compiled without embedded `uefi-ntfs.img`, Windows ISO flashing (`--windows` or GUI Windows mode) automatically looks for an external image at:

1. Explicit `--uefi-ntfs <PATH>` (or GUI "Override uefi-ntfs.img")
2. `/usr/share/rufy-linux/uefi-ntfs.img`
3. `/usr/local/share/rufy-linux/uefi-ntfs.img`
4. `assets/uefi-ntfs.img`

## External Runtime Tools

* `mkfs.ext4` (`e2fsprogs`, GPL-2.0) — invoked for Linux `--persistence` ext4 formatting
* `mkfs.ntfs` (`ntfs-3g`, GPL-2.0) — invoked for Windows `--windows` NTFS formatting
* Rust crate dependencies are listed in `Cargo.toml` / `Cargo.lock` and remain under their respective open-source licenses (MIT / Apache-2.0 / BSD / Zlib).
