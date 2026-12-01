use crate::aligned::{
    AlignedBuffer, CHUNK_SIZE, MEM_ALIGN, align_up, read_direct_exact, write_direct_exact,
};
use crate::block::{BlockDevice, acquire_flock_ex_cancellable};
use crate::cancel::{CancelToken, CancelledError, is_cancelled_err};
use crate::events::Reporter;
use crate::image;
use crate::util::{
    crc32, create_temp_dir, find_executable, generate_v4_guid_mixed_endian, gpt_header_crc32,
    run_command_cancellable, to_hex, write_u32_le, write_u64_le, write_utf16le_name,
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

const MIB: u64 = 1024 * 1024;
const MIN_UEFI_NTFS_BYTES: u64 = 64 * 1024;
const MAX_UEFI_NTFS_BYTES: u64 = 64 * MIB;
const MIN_NTFS_PART_BYTES: u64 = 32 * MIB;

// Microsoft Basic Data GUID: EBD0A0A2-B9E5-4433-87C0-68B6B72699C7 (mixed-endian GPT format)
const MS_BASIC_DATA_GUID: [u8; 16] = [
    0xA2, 0xA0, 0xD0, 0xEB, 0xE5, 0xB9, 0x33, 0x44, 0x87, 0xC0, 0x68, 0xB6, 0xB7, 0x26, 0x99, 0xC7,
];

// Rufus UEFI:NTFS GPT Basic Data attributes: Read-Only (60) | Hidden (62) | No Drive Letter (63)
const UEFI_NTFS_GPT_ATTRS: u64 = (1u64 << 60) | (1u64 << 62) | (1u64 << 63);

// Linux <linux/loop.h> ioctl constants
const LOOP_SET_FD: libc::Ioctl = 0x4C00;
const LOOP_CLR_FD: libc::Ioctl = 0x4C01;
const LOOP_SET_STATUS64: libc::Ioctl = 0x4C04;
const LOOP_CTL_GET_FREE: libc::Ioctl = 0x4C82;
const LO_FLAGS_READ_ONLY: u32 = 1;
const LO_FLAGS_AUTOCLEAR: u32 = 4;

const DEFAULT_UEFI_NTFS_PATHS: &[&str] = &[
    "/usr/share/rufy-linux/uefi-ntfs.img",
    "/usr/local/share/rufy-linux/uefi-ntfs.img",
    "assets/uefi-ntfs.img",
];

/// True when `assets/uefi-ntfs.img` was embedded at compile time (`embed-uefi-ntfs` feature).
pub const HAS_EMBEDDED_UEFI_NTFS: bool = cfg!(has_embedded_uefi_ntfs);

#[cfg(has_embedded_uefi_ntfs)]
const EMBEDDED_UEFI_NTFS: &[u8] = include_bytes!("../assets/uefi-ntfs.img");

#[repr(C)]
struct LoopInfo64 {
    lo_device: u64,
    lo_inode: u64,
    lo_rdevice: u64,
    lo_offset: u64,
    lo_sizelimit: u64,
    lo_number: u32,
    lo_encrypt_type: u32,
    lo_encrypt_key_size: u32,
    lo_flags: u32,
    lo_file_name: [u8; 64],
    lo_crypt_name: [u8; 64],
    lo_encrypt_key: [u8; 32],
    lo_init: [u64; 2],
}

impl Default for LoopInfo64 {
    fn default() -> Self {
        Self {
            lo_device: 0,
            lo_inode: 0,
            lo_rdevice: 0,
            lo_offset: 0,
            lo_sizelimit: 0,
            lo_number: 0,
            lo_encrypt_type: 0,
            lo_encrypt_key_size: 0,
            lo_flags: 0,
            lo_file_name: [0; 64],
            lo_crypt_name: [0; 64],
            lo_encrypt_key: [0; 32],
            lo_init: [0; 2],
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WindowsUnattendOptions {
    /// Bypass Windows 11 TPM 2.0, Secure Boot, RAM, CPU, and Storage checks (LabConfig).
    #[serde(default)]
    pub bypass_requirements: bool,
    /// Set BypassNRO=1 to skip mandatory Microsoft Account / internet connection in OOBE.
    #[serde(default)]
    pub bypass_nro: bool,
    /// Optional local Administrator account name to pre-create in OOBE.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_user: Option<String>,
}

impl WindowsUnattendOptions {
    pub fn is_enabled(&self) -> bool {
        self.bypass_requirements || self.bypass_nro || self.local_user.is_some()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsFlashOptions {
    pub label: Option<String>,
    pub verify: bool,
    pub reread_part_table: bool,
    pub force: bool,
    #[serde(default)]
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub unattend: WindowsUnattendOptions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsFlashSummary {
    pub device: String,
    pub layout: String,
    pub label: String,
    pub ntfs_start_bytes: u64,
    pub ntfs_size_bytes: u64,
    pub uefi_ntfs_start_bytes: u64,
    pub uefi_ntfs_size_bytes: u64,
    pub uefi_ntfs_sha256: String,
    pub files_copied: u64,
    pub bytes_copied: u64,
    pub verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_sha256: Option<String>,
    pub autounattend_written: bool,
}

#[derive(Debug, Clone, Copy)]
struct RufusGptLayout {
    part1_start_lba: u64,
    part1_end_lba: u64,
    part2_start_lba: u64,
    part2_end_lba: u64,
    backup_entries_lba: u64,
    last_lba: u64,
}

impl RufusGptLayout {
    fn part1_sectors(&self) -> u64 {
        self.part1_end_lba - self.part1_start_lba + 1
    }

    fn part2_sectors(&self) -> u64 {
        self.part2_end_lba - self.part2_start_lba + 1
    }
}

struct LoopGuard {
    file: Option<File>,
    path: PathBuf,
}

impl LoopGuard {
    fn attach_backing(backing_fd: libc::c_int, offset: u64, sizelimit: u64, ro: bool) -> Result<Self> {
        let ctl = OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/loop-control")
            .context("Failed to open /dev/loop-control (ensure loop kernel module is loaded)")?;

        for _attempt in 0..8 {
            // SAFETY: valid open /dev/loop-control fd.
            let num = unsafe { libc::ioctl(ctl.as_raw_fd(), LOOP_CTL_GET_FREE) };
            if num < 0 {
                return Err(std::io::Error::last_os_error())
                    .context("LOOP_CTL_GET_FREE ioctl failed");
            }
            let path = PathBuf::from(format!("/dev/loop{num}"));
            let loop_file = open_loop_node(&path, ro)
                .with_context(|| format!("Failed to open {}", path.display()))?;

            // SAFETY: passing open backing fd to LOOP_SET_FD.
            let rc = unsafe { libc::ioctl(loop_file.as_raw_fd(), LOOP_SET_FD, backing_fd) };
            if rc < 0 {
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() == Some(libc::EBUSY) {
                    continue;
                }
                return Err(err).with_context(|| format!("LOOP_SET_FD failed on {}", path.display()));
            }

            let mut info = LoopInfo64 {
                lo_offset: offset,
                lo_sizelimit: sizelimit,
                lo_flags: LO_FLAGS_AUTOCLEAR | if ro { LO_FLAGS_READ_ONLY } else { 0 },
                ..Default::default()
            };
            // SAFETY: valid LoopInfo64 pointer for LOOP_SET_STATUS64.
            let rc_st = unsafe {
                libc::ioctl(
                    loop_file.as_raw_fd(),
                    LOOP_SET_STATUS64,
                    &mut info as *mut LoopInfo64,
                )
            };
            if rc_st < 0 {
                let err = std::io::Error::last_os_error();
                // SAFETY: clean up attached loop fd on status error.
                unsafe { libc::ioctl(loop_file.as_raw_fd(), LOOP_CLR_FD, 0) };
                return Err(err)
                    .with_context(|| format!("LOOP_SET_STATUS64 failed on {}", path.display()));
            }

            return Ok(Self {
                file: Some(loop_file),
                path,
            });
        }
        bail!("Failed to acquire a free /dev/loop* device after retries.");
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn detach(&mut self) {
        if let Some(f) = self.file.take() {
            for _ in 0..5 {
                // SAFETY: detaching loop device owned by this guard.
                let rc = unsafe { libc::ioctl(f.as_raw_fd(), LOOP_CLR_FD, 0) };
                if rc == 0 {
                    break;
                }
                let err = std::io::Error::last_os_error();
                if err.raw_os_error() != Some(libc::EBUSY) {
                    break;
                }
                thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

impl Drop for LoopGuard {
    fn drop(&mut self) {
        self.detach();
    }
}

fn open_loop_node(path: &Path, ro: bool) -> std::io::Result<File> {
    let mut retries = 4u8;
    loop {
        match OpenOptions::new().read(true).write(!ro).open(path) {
            Ok(f) => return Ok(f),
            Err(e) if e.kind() == ErrorKind::NotFound && retries > 0 => {
                retries -= 1;
                thread::sleep(Duration::from_millis(20));
            }
            Err(e) => return Err(e),
        }
    }
}

struct MountGuard {
    mountpoint: PathBuf,
    mounted: bool,
}

impl MountGuard {
    fn mount_iso_ro(dev: &Path) -> Result<Self> {
        let dir = create_temp_dir("win_iso")?;
        let c_dev = CString::new(dev.to_string_lossy().as_bytes())?;
        let c_dir = CString::new(dir.to_string_lossy().as_bytes())?;

        for fs_type in ["udf", "iso9660"] {
            let c_fs = CString::new(fs_type)?;
            // SAFETY: valid NUL-terminated strings for read-only mount(2).
            let rc = unsafe {
                libc::mount(
                    c_dev.as_ptr(),
                    c_dir.as_ptr(),
                    c_fs.as_ptr(),
                    libc::MS_RDONLY | libc::MS_NODEV | libc::MS_NOEXEC | libc::MS_NOSUID,
                    std::ptr::null(),
                )
            };
            if rc == 0 {
                return Ok(Self {
                    mountpoint: dir,
                    mounted: true,
                });
            }
        }

        let err = std::io::Error::last_os_error();
        let _ = fs::remove_dir(&dir);
        Err(err).with_context(|| {
            format!(
                "Failed to mount Windows ISO {} as udf or iso9660 (ensure udf/isofs kernel modules are available)",
                dev.display()
            )
        })
    }

    fn mount_ntfs_rw(dev: &Path) -> Result<Self> {
        let dir = create_temp_dir("win_ntfs")?;
        let c_dev = CString::new(dev.to_string_lossy().as_bytes())?;
        let c_dir = CString::new(dir.to_string_lossy().as_bytes())?;
        let c_fs = CString::new("ntfs3")?;
        let c_opts = CString::new("iocharset=utf8")?;

        // SAFETY: valid NUL-terminated pointers for kernel ntfs3 mount(2).
        let rc = unsafe {
            libc::mount(
                c_dev.as_ptr(),
                c_dir.as_ptr(),
                c_fs.as_ptr(),
                libc::MS_NODEV | libc::MS_NOEXEC | libc::MS_NOSUID,
                c_opts.as_ptr().cast::<libc::c_void>(),
            )
        };
        if rc == 0 {
            return Ok(Self {
                mountpoint: dir,
                mounted: true,
            });
        }

        let err = std::io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(libc::ENODEV | libc::EINVAL | libc::EOPNOTSUPP)
        ) && let Ok(ntfs3g) = find_executable(
            &[
                "/usr/bin/ntfs-3g",
                "/sbin/mount.ntfs-3g",
                "/usr/sbin/mount.ntfs-3g",
            ],
            "ntfs-3g not found",
        ) {
            let output = Command::new(&ntfs3g)
                .arg(dev)
                .arg(&dir)
                .stdin(Stdio::null())
                .output()
                .with_context(|| format!("Failed to spawn {}", ntfs3g.display()))?;
            if output.status.success() {
                return Ok(Self {
                    mountpoint: dir,
                    mounted: true,
                });
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            let _ = fs::remove_dir(&dir);
            bail!(
                "Failed to mount NTFS partition {} via {} ({}): {}",
                dev.display(),
                ntfs3g.display(),
                output.status,
                stderr.trim()
            );
        }

        let _ = fs::remove_dir(&dir);
        Err(err).with_context(|| {
            format!(
                "Failed to mount NTFS partition {} via ntfs3 (ensure kernel ntfs3 module or ntfs-3g is available)",
                dev.display()
            )
        })
    }

    fn path(&self) -> &Path {
        &self.mountpoint
    }

    fn unmount(&mut self) -> Result<()> {
        if !self.mounted {
            return Ok(());
        }
        let c_mp = CString::new(self.mountpoint.to_string_lossy().as_bytes())?;
        for attempt in 0..10 {
            // SAFETY: valid NUL-terminated mountpoint path.
            let rc = unsafe { libc::umount2(c_mp.as_ptr(), 0) };
            if rc == 0 {
                self.mounted = false;
                let _ = fs::remove_dir(&self.mountpoint);
                return Ok(());
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EBUSY) || attempt == 9 {
                return Err(err).with_context(|| {
                    format!("Failed to unmount temporary mount {}", self.mountpoint.display())
                });
            }
            thread::sleep(Duration::from_millis(100));
        }
        Ok(())
    }
}

impl Drop for MountGuard {
    fn drop(&mut self) {
        let _ = self.unmount();
        let _ = fs::remove_dir(&self.mountpoint);
    }
}

/// Resolves the `uefi-ntfs.img` bootloader image from an explicit path or standard locations.
pub fn resolve_uefi_ntfs_image(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(p) = explicit {
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
        bail!("UEFI:NTFS image not found: {}", p.display());
    }
    for cand in DEFAULT_UEFI_NTFS_PATHS {
        let p = Path::new(cand);
        if p.is_file() {
            return Ok(p.to_path_buf());
        }
    }
    bail!(
        "UEFI:NTFS bootloader image (uefi-ntfs.img) not found in default paths ({}). \
         Pass --uefi-ntfs <PATH> (download Rufus's official GPLv3 uefi-ntfs.img from pbatard/rufus).",
        DEFAULT_UEFI_NTFS_PATHS.join(", ")
    )
}

/// Opens the `uefi-ntfs.img` bootloader image as a regular `File` descriptor:
/// 1. Explicit `--uefi-ntfs <PATH>` override if supplied.
/// 2. Standard system/local paths (`DEFAULT_UEFI_NTFS_PATHS`).
/// 3. Compile-time embedded `assets/uefi-ntfs.img` via Linux `memfd_create` (zero temp files).
pub fn open_uefi_ntfs_file(explicit: Option<&Path>) -> Result<File> {
    if let Some(p) = explicit {
        return File::open(p)
            .with_context(|| format!("Failed to open UEFI:NTFS image: {}", p.display()));
    }
    match resolve_uefi_ntfs_image(None) {
        Ok(path) => File::open(&path)
            .with_context(|| format!("Failed to open UEFI:NTFS image: {}", path.display())),
        Err(err) => {
            #[cfg(has_embedded_uefi_ntfs)]
            {
                let _ = err;
                open_embedded_uefi_ntfs()
            }
            #[cfg(not(has_embedded_uefi_ntfs))]
            {
                Err(err)
            }
        }
    }
}

#[cfg(has_embedded_uefi_ntfs)]
fn open_embedded_uefi_ntfs() -> Result<File> {
    use std::os::fd::FromRawFd;
    let name = CString::new("rufy-linux-uefi-ntfs.img")?;
    // SAFETY: valid NUL-terminated name and MFD_CLOEXEC flag.
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error())
            .context("memfd_create failed for embedded uefi-ntfs.img");
    }
    // SAFETY: fd is a freshly created owned Linux memfd descriptor.
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(EMBEDDED_UEFI_NTFS)
        .context("Failed writing embedded uefi-ntfs.img into memfd")?;
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}

pub fn validate_ntfs_label(label: &str) -> Result<()> {
    if label.is_empty() || label.len() > 32 {
        bail!("NTFS volume label must be 1..=32 ASCII characters (got '{label}').");
    }
    if label.starts_with('-') {
        bail!("NTFS volume label must not start with '-' (got '{label}').");
    }
    if !label
        .bytes()
        .all(|b| b.is_ascii_graphic() || b == b' ')
        || label.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'))
    {
        bail!("NTFS volume label '{label}' contains invalid characters.");
    }
    Ok(())
}

pub fn validate_local_username(user: &str) -> Result<()> {
    if user.is_empty() || user.len() > 20 {
        bail!("Windows local username must be 1..=20 characters (got '{user}').");
    }
    if user.starts_with('-')
        || !user
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
    {
        bail!(
            "Windows local username '{user}' may only contain ASCII letters, digits, '-' and '_'."
        );
    }
    let lower = user.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "administrator" | "guest" | "system" | "defaultaccount" | "wdagutilityaccount"
    ) {
        bail!("Windows local username '{user}' is a reserved Windows account name.");
    }
    Ok(())
}

pub fn validate_windows_options(opts: &WindowsFlashOptions) -> Result<()> {
    if let Some(ref lbl) = opts.label {
        validate_ntfs_label(lbl)?;
    }
    if let Some(ref user) = opts.unattend.local_user {
        validate_local_username(user)?;
    }
    if let Some(ref hex) = opts.expected_sha256 {
        image::normalize_sha256(hex)?;
    }
    Ok(())
}

/// Flashes a Windows ISO onto `target_dev` using the exact Rufus GPT layout:
/// Partition 1 (NTFS, full Windows ISO + optional autounattend.xml) + Partition 2 (UEFI:NTFS FAT).
pub fn ensure_mkfs_ntfs_available() -> Result<PathBuf> {
    find_executable(
        &["/usr/bin/mkfs.ntfs", "/sbin/mkfs.ntfs", "/usr/sbin/mkfs.ntfs"],
        "mkfs.ntfs not found. Install ntfsprogs (Fedora/Arch) or ntfs-3g (Debian/Ubuntu) to use --windows.",
    )
}

pub fn flash_windows_file(
    mut iso: File,
    mut uefi_ntfs_img: File,
    target_dev: &Path,
    opts: &WindowsFlashOptions,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<WindowsFlashSummary> {
    cancel.check()?;
    validate_windows_options(opts)?;
    let mkfs_ntfs_bin = ensure_mkfs_ntfs_available()?;

    let iso_meta = iso.metadata().context("Failed to stat Windows ISO")?;
    if !iso_meta.file_type().is_file() {
        bail!("Windows ISO descriptor must refer to a regular file.");
    }
    let uefi_meta = uefi_ntfs_img
        .metadata()
        .context("Failed to stat UEFI:NTFS image")?;
    if !uefi_meta.file_type().is_file() {
        bail!("UEFI:NTFS image descriptor must refer to a regular file.");
    }

    let uefi_size = uefi_meta.len();
    if !(MIN_UEFI_NTFS_BYTES..=MAX_UEFI_NTFS_BYTES).contains(&uefi_size) {
        bail!(
            "UEFI:NTFS image size ({uefi_size} bytes) out of supported range ({} KiB..={} MiB).",
            MIN_UEFI_NTFS_BYTES / 1024,
            MAX_UEFI_NTFS_BYTES / MIB
        );
    }

    // Validate FAT boot sector signature on uefi-ntfs.img before touching target USB
    uefi_ntfs_img.seek(SeekFrom::Start(0))?;
    let mut fat_head = [0u8; 512];
    uefi_ntfs_img
        .read_exact(&mut fat_head)
        .context("Failed reading UEFI:NTFS boot sector")?;
    if fat_head[510] != 0x55 || fat_head[511] != 0xAA {
        bail!("UEFI:NTFS image lacks a valid FAT boot signature (0x55AA).");
    }
    uefi_ntfs_img.seek(SeekFrom::Start(0))?;

    // Reject compressed archives for --windows (must be raw .iso for UDF/ISO9660 mount)
    let compression = image::detect_compression(&mut iso)?;
    if compression.is_compressed() {
        bail!(
            "Windows --windows mode requires an uncompressed .iso file (detected {} stream).",
            compression.as_str()
        );
    }

    // Pre-wipe SHA-256 verification of Windows ISO if requested
    let source_sha256 = if let Some(ref expected) = opts.expected_sha256 {
        Some(image::verify_source_file_sha256(
            &mut iso, expected, reporter, cancel,
        )?)
    } else {
        None
    };

    // Derive NTFS label from explicit flag or ISO PVD volume ID
    let label = match &opts.label {
        Some(l) => l.clone(),
        None => crate::iso::inspect_file(&mut iso)
            .ok()
            .filter(|i| !i.volume_id.starts_with('<'))
            .map(|i| sanitize_ntfs_label(&i.volume_id))
            .unwrap_or_else(|| "WINDOWS_USB".to_string()),
    };
    validate_ntfs_label(&label)?;

    // Mount Windows ISO read-only via UnixFD-backed LoopGuard and scan payload before wiping USB
    reporter.stage("win_mount_iso", "Mounting Windows ISO (UDF/ISO 9660, read-only)...");
    let mut iso_loop = LoopGuard::attach_backing(iso.as_raw_fd(), 0, 0, true)?;
    let mut iso_mnt = MountGuard::mount_iso_ro(iso_loop.path())?;

    let scan = scan_windows_iso_tree(iso_mnt.path(), cancel)?;
    if !scan.has_windows_markers && !opts.force {
        bail!(
            "Mounted ISO does not appear to contain Windows setup files (missing bootmgr.efi / sources/install.wim|esd / sources/boot.wim). Pass --force to override."
        );
    }
    if scan.total_files == 0 {
        bail!("Mounted ISO contains no files to copy.");
    }

    // Phase 1: Open target USB exclusively, validate capacity, scrub, write Rufus GPT + UEFI:NTFS
    let (layout, sec_size, uefi_ntfs_sha256) = {
        let blk = BlockDevice::open_exclusive(target_dev)?;
        let sec = blk.logical_sector;
        let sec_u64 = sec as u64;
        let total_sectors = blk.aligned_drive_size() / sec_u64;

        let layout = plan_rufus_gpt_layout(total_sectors, sec, uefi_size)?;
        let ntfs_bytes = layout.part1_sectors() * sec_u64;
        // Reserve 5% + 16 MiB NTFS metadata overhead
        let required_ntfs = scan
            .total_bytes
            .saturating_add(scan.total_bytes / 20)
            .saturating_add(16 * MIB);
        if ntfs_bytes < required_ntfs {
            bail!(
                "Target USB NTFS partition ({:.2} MiB) is too small for Windows ISO payload ({:.2} MiB + NTFS metadata).",
                ntfs_bytes as f64 / MIB as f64,
                scan.total_bytes as f64 / MIB as f64
            );
        }

        let phase1 = (|| -> Result<String> {
            let mut scrub_buf = AlignedBuffer::new(CHUNK_SIZE)?;
            reporter.stage(
                "scrub",
                &format!(
                    "Scrubbing primary (4 MiB) and backup GPT (~2 MiB) regions (sector size: {sec} B)..."
                ),
            );
            blk.scrub_ends(&mut scrub_buf)?;
            cancel.check()?;

            reporter.stage(
                "win_partition",
                &format!(
                    "Writing Rufus GPT layout (Part 1: {:.2} MiB NTFS, Part 2: {:.2} MiB UEFI:NTFS)...",
                    ntfs_bytes as f64 / MIB as f64,
                    (layout.part2_sectors() * sec_u64) as f64 / MIB as f64
                ),
            );
            write_rufus_gpt_tables(&blk, &layout, &label)?;
            cancel.check()?;

            reporter.stage(
                "win_uefi_ntfs",
                "Flashing UEFI:NTFS bootloader image to Partition 2 (O_DIRECT)...",
            );
            let sha = write_and_verify_uefi_ntfs(
                &blk,
                &mut uefi_ntfs_img,
                uefi_size,
                layout.part2_start_lba * sec_u64,
                opts.verify,
                cancel,
            )?;
            blk.flush_and_invalidate()?;
            Ok(sha)
        })();

        if let Err(ref err) = phase1
            && is_cancelled_err(err)
        {
            blk.scrub_best_effort(
                reporter,
                "cancel_cleanup",
                "Cancellation requested — wiping LBA 0 and backup GPT so drive is not half-bootable...",
            );
        }
        let sha = phase1?;
        (layout, sec_u64, sha)
        // `blk` drops here, releasing O_EXCL + flock before private-loop NTFS format & copy
    };

    let ntfs_start_bytes = layout.part1_start_lba * sec_size;
    let ntfs_size_bytes = layout.part1_sectors() * sec_size;
    let uefi_start_bytes = layout.part2_start_lba * sec_size;
    let uefi_part_bytes = layout.part2_sectors() * sec_size;

    // Phase 2: Format Partition 1 (NTFS) + copy Windows ISO tree via private offset LoopGuard
    let copy_outcome = (|| -> Result<(u64, u64, bool)> {
        cancel.check()?;
        let backing_disk = OpenOptions::new()
            .read(true)
            .write(true)
            .open(target_dev)
            .with_context(|| format!("Failed reopening {} for NTFS formatting", target_dev.display()))?;
        acquire_flock_ex_cancellable(backing_disk.as_raw_fd(), cancel)?;

        let mut ntfs_loop =
            LoopGuard::attach_backing(backing_disk.as_raw_fd(), ntfs_start_bytes, ntfs_size_bytes, false)?;

        reporter.stage(
            "win_format",
            &format!(
                "Formatting Partition 1 as NTFS ({:.2} MiB, label '{label}')...",
                ntfs_size_bytes as f64 / MIB as f64
            ),
        );
        format_ntfs_partition(
            &mkfs_ntfs_bin,
            ntfs_loop.path(),
            &label,
            layout.part1_start_lba,
            sec_size,
            cancel,
        )?;
        cancel.check()?;

        reporter.stage(
            "win_copy",
            &format!(
                "Copying {} Windows ISO files ({:.2} MiB) to NTFS partition...",
                scan.total_files,
                scan.total_bytes as f64 / MIB as f64
            ),
        );
        let mut ntfs_mnt = MountGuard::mount_ntfs_rw(ntfs_loop.path())?;
        let (files_copied, bytes_copied) =
            copy_iso_tree(iso_mnt.path(), ntfs_mnt.path(), scan.total_bytes, reporter, cancel)?;

        let mut autounattend_written = false;
        if opts.unattend.is_enabled() {
            reporter.stage(
                "win_unattend",
                "Writing Rufus-style autounattend.xml to NTFS root...",
            );
            let arch = if scan.is_arm64_only { "arm64" } else { "amd64" };
            let xml = generate_autounattend_xml_for_arch(&opts.unattend, arch)?;
            // Remove any existing case-variant (e.g. AutoUnattend.xml) on case-sensitive ntfs3
            if let Ok(entries) = fs::read_dir(ntfs_mnt.path()) {
                for entry in entries.flatten() {
                    if entry.file_name().to_string_lossy().eq_ignore_ascii_case("autounattend.xml") {
                        reporter.warning("Overwriting existing autounattend.xml from ISO.");
                        let _ = fs::remove_file(entry.path());
                    }
                }
            }
            let dst = ntfs_mnt.path().join("autounattend.xml");
            let mut f = File::create(&dst)
                .with_context(|| format!("Failed creating {}", dst.display()))?;
            f.write_all(xml.as_bytes())?;
            f.sync_all()?;
            autounattend_written = true;
        }

        // Flush only the mounted NTFS filesystem (avoid stalling on unrelated host mounts)
        if let Ok(dir_f) = File::open(ntfs_mnt.path()) {
            // SAFETY: dir_f is a valid open directory fd on the mounted NTFS filesystem.
            if unsafe { libc::syncfs(dir_f.as_raw_fd()) } != 0 {
                // SAFETY: fallback if syncfs fails.
                unsafe { libc::sync() };
            }
        } else {
            // SAFETY: fallback if mountpoint dir cannot be reopened.
            unsafe { libc::sync() };
        }
        ntfs_mnt.unmount()?;
        ntfs_loop.detach();
        drop(backing_disk);
        Ok((files_copied, bytes_copied, autounattend_written))
    })();

    // Always release read-only ISO mount + loop immediately after copy phase
    let _ = iso_mnt.unmount();
    iso_loop.detach();

    let (files_copied, bytes_copied, autounattend_written) = match copy_outcome {
        Ok(v) => v,
        Err(err) => {
            if is_cancelled_err(&err) {
                BlockDevice::scrub_after_cancel_best_effort(
                    target_dev,
                    reporter,
                    "Cancellation requested during Windows setup copy — wiping LBA 0 and backup GPT...",
                );
            }
            return Err(err);
        }
    };

    // Phase 3: Hardware flush + O_DIRECT verification of NTFS & UEFI:NTFS headers on flash
    reporter.stage(
        "win_verify",
        "Flushing drive and verifying NTFS + UEFI:NTFS boot sectors straight off flash (O_DIRECT)...",
    );
    {
        let blk = BlockDevice::open_exclusive_with_retry(target_dev)?;
        blk.flush_and_invalidate()?;
        if opts.verify {
            verify_ntfs_and_uefi_boot_sectors(&blk, ntfs_start_bytes, uefi_start_bytes)?;
        }
    }

    if opts.reread_part_table {
        BlockDevice::reread_partition_table_best_effort(target_dev, reporter);
    }

    Ok(WindowsFlashSummary {
        device: target_dev.to_string_lossy().into_owned(),
        layout: "gpt_ntfs_uefi_ntfs".to_string(),
        label,
        ntfs_start_bytes,
        ntfs_size_bytes,
        uefi_ntfs_start_bytes: uefi_start_bytes,
        uefi_ntfs_size_bytes: uefi_part_bytes,
        uefi_ntfs_sha256,
        files_copied,
        bytes_copied,
        verified: opts.verify,
        source_sha256,
        autounattend_written,
    })
}

fn plan_rufus_gpt_layout(
    total_sectors: u64,
    logical_sector: usize,
    uefi_ntfs_size: u64,
) -> Result<RufusGptLayout> {
    let sec_u64 = logical_sector as u64;
    let mib_sectors = MIB / sec_u64;
    let array_sectors = align_up(128 * 128, sec_u64) / sec_u64;

    let last_lba = total_sectors
        .checked_sub(1)
        .ok_or_else(|| anyhow::anyhow!("Target drive size is zero"))?;
    let backup_entries_lba = last_lba
        .checked_sub(array_sectors)
        .ok_or_else(|| anyhow::anyhow!("Target drive is too small for GPT"))?;
    let last_usable = backup_entries_lba
        .checked_sub(1)
        .ok_or_else(|| anyhow::anyhow!("Target drive is too small for GPT"))?;

    let part1_start_lba = mib_sectors;
    let part2_sectors = align_up(uefi_ntfs_size, MIB) / sec_u64;

    if last_usable < part1_start_lba + part2_sectors {
        bail!("Target USB drive is too small for Rufus NTFS + UEFI:NTFS layout.");
    }

    let raw_part2_start = last_usable + 1 - part2_sectors;
    let part2_start_lba = (raw_part2_start / mib_sectors) * mib_sectors;
    let part2_end_lba = part2_start_lba + part2_sectors - 1;

    if part2_start_lba <= part1_start_lba {
        bail!("Target USB drive has insufficient space for Partition 1 (NTFS).");
    }
    let part1_end_lba = part2_start_lba - 1;
    let part1_bytes = (part1_end_lba - part1_start_lba + 1) * sec_u64;
    if part1_bytes < MIN_NTFS_PART_BYTES {
        bail!(
            "Partition 1 NTFS size ({:.2} MiB) is below the {} MiB minimum.",
            part1_bytes as f64 / MIB as f64,
            MIN_NTFS_PART_BYTES / MIB
        );
    }

    Ok(RufusGptLayout {
        part1_start_lba,
        part1_end_lba,
        part2_start_lba,
        part2_end_lba,
        backup_entries_lba,
        last_lba,
    })
}

fn build_rufus_gpt_buffers(
    layout: &RufusGptLayout,
    sec: usize,
    ntfs_label: &str,
    disk_guid: [u8; 16],
    part1_guid: [u8; 16],
    part2_guid: [u8; 16],
) -> (Vec<u8>, Vec<u8>, Vec<u8>, Vec<u8>) {
    let sec_u64 = sec as u64;
    let total_sectors = layout.last_lba + 1;
    let first_usable = 2 + (align_up(128 * 128, sec_u64) / sec_u64);
    let last_usable = layout.backup_entries_lba - 1;

    // 1. Protective MBR (LBA 0)
    let mut mbr = vec![0u8; sec];
    mbr[446 + 1..446 + 4].copy_from_slice(&[0x00, 0x02, 0x00]);
    mbr[446 + 4] = 0xEE;
    mbr[446 + 5..446 + 8].copy_from_slice(&[0xFF, 0xFF, 0xFF]);
    write_u32_le(&mut mbr, 446 + 8, 1);
    write_u32_le(&mut mbr, 446 + 12, (total_sectors - 1).min(u32::MAX as u64) as u32);
    mbr[510] = 0x55;
    mbr[511] = 0xAA;

    // 2. Partition Entry Array (128 * 128 = 16 KiB)
    let mut entries = vec![0u8; 128 * 128];

    // Entry 1: Main NTFS Data Partition
    entries[0..16].copy_from_slice(&MS_BASIC_DATA_GUID);
    entries[16..32].copy_from_slice(&part1_guid);
    write_u64_le(&mut entries, 32, layout.part1_start_lba);
    write_u64_le(&mut entries, 40, layout.part1_end_lba);
    write_u64_le(&mut entries, 48, 0);
    write_utf16le_name(&mut entries[56..128], ntfs_label);

    // Entry 2: UEFI:NTFS Partition (Rufus Read-Only + Hidden + No Drive Letter)
    let p2 = 128;
    entries[p2..p2 + 16].copy_from_slice(&MS_BASIC_DATA_GUID);
    entries[p2 + 16..p2 + 32].copy_from_slice(&part2_guid);
    write_u64_le(&mut entries, p2 + 32, layout.part2_start_lba);
    write_u64_le(&mut entries, p2 + 40, layout.part2_end_lba);
    write_u64_le(&mut entries, p2 + 48, UEFI_NTFS_GPT_ATTRS);
    write_utf16le_name(&mut entries[p2 + 56..p2 + 128], "UEFI_NTFS");

    let arr_crc = crc32(&entries);

    // 3. Primary GPT Header (LBA 1)
    let mut pri = vec![0u8; sec];
    pri[0..8].copy_from_slice(b"EFI PART");
    write_u32_le(&mut pri, 8, 0x0001_0000);
    write_u32_le(&mut pri, 12, 92);
    write_u64_le(&mut pri, 24, 1);
    write_u64_le(&mut pri, 32, layout.last_lba);
    write_u64_le(&mut pri, 40, first_usable);
    write_u64_le(&mut pri, 48, last_usable);
    pri[56..72].copy_from_slice(&disk_guid);
    write_u64_le(&mut pri, 72, 2);
    write_u32_le(&mut pri, 80, 128);
    write_u32_le(&mut pri, 84, 128);
    write_u32_le(&mut pri, 88, arr_crc);
    let pri_crc = gpt_header_crc32(&pri[..92]);
    write_u32_le(&mut pri, 16, pri_crc);

    // 4. Backup GPT Header (true LBA - 1)
    let mut bak = pri.clone();
    write_u64_le(&mut bak, 24, layout.last_lba);
    write_u64_le(&mut bak, 32, 1);
    write_u64_le(&mut bak, 72, layout.backup_entries_lba);
    let bak_crc = gpt_header_crc32(&bak[..92]);
    write_u32_le(&mut bak, 16, bak_crc);

    (mbr, pri, entries, bak)
}

fn write_rufus_gpt_tables(
    blk: &BlockDevice,
    layout: &RufusGptLayout,
    ntfs_label: &str,
) -> Result<()> {
    let sec = blk.logical_sector;
    let sec_u64 = sec as u64;
    let (mbr, pri, entries, bak) = build_rufus_gpt_buffers(
        layout,
        sec,
        ntfs_label,
        generate_v4_guid_mixed_endian()?,
        generate_v4_guid_mixed_endian()?,
        generate_v4_guid_mixed_endian()?,
    );

    let pri_total = sec * 2 + entries.len();
    let mut head_buf = AlignedBuffer::new(align_up(pri_total as u64, MEM_ALIGN as u64) as usize)?;
    head_buf.as_mut_slice()[..sec].copy_from_slice(&mbr);
    head_buf.as_mut_slice()[sec..sec * 2].copy_from_slice(&pri);
    head_buf.as_mut_slice()[sec * 2..pri_total].copy_from_slice(&entries);
    write_direct_exact(&blk.file, 0, &mut head_buf, pri_total, sec)
        .context("Failed writing Rufus Protective MBR + Primary GPT")?;

    let bak_total = entries.len() + sec;
    let mut bak_buf = AlignedBuffer::new(align_up(bak_total as u64, MEM_ALIGN as u64) as usize)?;
    bak_buf.as_mut_slice()[..entries.len()].copy_from_slice(&entries);
    bak_buf.as_mut_slice()[entries.len()..bak_total].copy_from_slice(&bak);
    write_direct_exact(
        &blk.file,
        layout.backup_entries_lba * sec_u64,
        &mut bak_buf,
        bak_total,
        sec,
    )
    .context("Failed writing Rufus Backup GPT at LBA - 1")?;

    Ok(())
}

fn write_and_verify_uefi_ntfs(
    blk: &BlockDevice,
    img: &mut File,
    img_size: u64,
    part2_start_bytes: u64,
    verify: bool,
    cancel: &CancelToken,
) -> Result<String> {
    img.seek(SeekFrom::Start(0))?;
    let mut buf = AlignedBuffer::new(CHUNK_SIZE)?;
    let mut hasher = Sha256::new();
    let mut offset = 0u64;
    let mut remaining = img_size;

    while remaining > 0 {
        cancel.check()?;
        let to_read = remaining.min(CHUNK_SIZE as u64) as usize;
        img.read_exact(&mut buf.as_mut_slice()[..to_read])
            .context("Failed reading uefi-ntfs.img")?;
        hasher.update(&buf.as_slice()[..to_read]);

        let write_len = align_up(to_read as u64, blk.logical_sector as u64) as usize;
        if write_len > to_read {
            buf.as_mut_slice()[to_read..write_len].fill(0);
        }
        write_direct_exact(
            &blk.file,
            part2_start_bytes + offset,
            &mut buf,
            write_len,
            blk.logical_sector,
        )
        .context("Failed writing uefi-ntfs.img to Partition 2")?;

        offset += write_len as u64;
        remaining -= to_read as u64;
    }

    let expected_hex = to_hex(&hasher.finalize());
    blk.flush_and_invalidate()?;

    if verify {
        let mut scratch = AlignedBuffer::new(MEM_ALIGN)?;
        let mut vhash = Sha256::new();
        let mut voff = 0u64;
        let mut vrem = img_size;

        while vrem > 0 {
            cancel.check()?;
            let to_hash = vrem.min(CHUNK_SIZE as u64) as usize;
            let to_read = align_up(to_hash as u64, blk.logical_sector as u64) as usize;
            read_direct_exact(
                &blk.file,
                part2_start_bytes + voff,
                &mut buf,
                &mut scratch,
                to_read,
                blk.logical_sector,
            )
            .context("Failed O_DIRECT read-back of UEFI:NTFS partition")?;
            vhash.update(&buf.as_slice()[..to_hash]);
            voff += to_read as u64;
            vrem -= to_hash as u64;
        }
        let actual_hex = to_hex(&vhash.finalize());
        if actual_hex != expected_hex {
            bail!(
                "UEFI:NTFS VERIFICATION FAILED! Expected {expected_hex}, read back {actual_hex}."
            );
        }
    }

    Ok(expected_hex)
}

fn format_ntfs_partition(
    mkfs_bin: &Path,
    loop_dev: &Path,
    label: &str,
    part_start_lba: u64,
    sector_size: u64,
    cancel: &CancelToken,
) -> Result<()> {
    let mut cmd = Command::new(mkfs_bin);
    cmd.arg("-Q")
        .arg("-F")
        .arg("-q")
        .arg("-L")
        .arg(label)
        .arg("-s")
        .arg(sector_size.to_string())
        .arg("-p")
        .arg(part_start_lba.to_string())
        .arg("-H")
        .arg("255")
        .arg("-S")
        .arg("63")
        .arg(loop_dev);

    run_command_cancellable(&mut cmd, &mkfs_bin.display().to_string(), cancel)
}

struct IsoTreeScan {
    total_files: u64,
    total_bytes: u64,
    has_windows_markers: bool,
    is_arm64_only: bool,
}

fn scan_windows_iso_tree(root: &Path, cancel: &CancelToken) -> Result<IsoTreeScan> {
    let mut stack = vec![root.to_path_buf()];
    let mut total_files = 0u64;
    let mut total_bytes = 0u64;
    let mut has_windows_markers = false;
    let mut has_x64_efi = false;
    let mut has_arm64_efi = false;

    while let Some(dir) = stack.pop() {
        cancel.check()?;
        for entry in fs::read_dir(&dir)
            .with_context(|| format!("Failed reading ISO directory {}", dir.display()))?
        {
            let entry = entry?;
            let path = entry.path();
            let ft = entry.file_type()?;
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                let meta = entry.metadata()?;
                total_files += 1;
                total_bytes = total_bytes.saturating_add(meta.len());

                if let Ok(rel) = path.strip_prefix(root) {
                    let lower = rel.to_string_lossy().to_ascii_lowercase();
                    if lower == "efi/boot/bootx64.efi" {
                        has_x64_efi = true;
                    } else if lower == "efi/boot/bootaa64.efi" {
                        has_arm64_efi = true;
                    }
                    if matches!(
                        lower.as_str(),
                        "bootmgr.efi"
                            | "efi/boot/bootx64.efi"
                            | "efi/boot/bootaa64.efi"
                            | "sources/install.wim"
                            | "sources/install.esd"
                            | "sources/boot.wim"
                    ) {
                        has_windows_markers = true;
                    }
                }
            }
        }
    }

    Ok(IsoTreeScan {
        total_files,
        total_bytes,
        has_windows_markers,
        is_arm64_only: has_arm64_efi && !has_x64_efi,
    })
}

fn copy_iso_tree(
    src_root: &Path,
    dst_root: &Path,
    total_bytes: u64,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<(u64, u64)> {
    let mut pb = reporter.progress("win_copy", "Copy  ", total_bytes);
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut stack = vec![PathBuf::new()];
    let mut files_copied = 0u64;
    let mut bytes_copied = 0u64;

    while let Some(rel_dir) = stack.pop() {
        let cur_src = src_root.join(&rel_dir);
        let cur_dst = dst_root.join(&rel_dir);
        if !rel_dir.as_os_str().is_empty() {
            fs::create_dir_all(&cur_dst)
                .with_context(|| format!("Failed creating directory {}", cur_dst.display()))?;
        }

        let mut entries: Vec<_> = fs::read_dir(&cur_src)
            .with_context(|| format!("Failed reading {}", cur_src.display()))?
            .collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            if cancel.is_cancelled() {
                pb.abandon();
                return Err(CancelledError.into());
            }
            let ft = entry.file_type()?;
            let rel_path = rel_dir.join(entry.file_name());
            if ft.is_dir() {
                stack.push(rel_path);
            } else if ft.is_file() {
                let mut src_f = File::open(entry.path())
                    .with_context(|| format!("Failed opening {}", entry.path().display()))?;
                let dst_path = dst_root.join(&rel_path);
                let mut dst_f = File::create(&dst_path)
                    .with_context(|| format!("Failed creating {}", dst_path.display()))?;

                loop {
                    if cancel.is_cancelled() {
                        pb.abandon();
                        return Err(CancelledError.into());
                    }
                    let n = match src_f.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                        Err(e) => {
                            pb.abandon();
                            return Err(e).with_context(|| {
                                format!("Failed reading {}", entry.path().display())
                            });
                        }
                    };
                    if let Err(e) = dst_f.write_all(&buf[..n]) {
                        pb.abandon();
                        return Err(e)
                            .with_context(|| format!("Failed writing {}", dst_path.display()));
                    }
                    bytes_copied += n as u64;
                    pb.inc(n as u64);
                }
                files_copied += 1;
            }
        }
    }

    pb.finish("Windows ISO copy complete");
    Ok((files_copied, bytes_copied))
}

fn verify_ntfs_and_uefi_boot_sectors(
    blk: &BlockDevice,
    ntfs_start_bytes: u64,
    uefi_start_bytes: u64,
) -> Result<()> {
    let mut buf = AlignedBuffer::new(MEM_ALIGN)?;
    let mut scratch = AlignedBuffer::new(MEM_ALIGN)?;

    read_direct_exact(
        &blk.file,
        ntfs_start_bytes,
        &mut buf,
        &mut scratch,
        MEM_ALIGN,
        blk.logical_sector,
    )
    .context("Failed O_DIRECT read-back of NTFS boot sector")?;

    if &buf.as_slice()[3..11] != b"NTFS    "
        || buf.as_slice()[510] != 0x55
        || buf.as_slice()[511] != 0xAA
    {
        bail!("NTFS Partition 1 boot sector verification failed (missing 'NTFS    ' OEM ID or 0x55AA).");
    }

    read_direct_exact(
        &blk.file,
        uefi_start_bytes,
        &mut buf,
        &mut scratch,
        MEM_ALIGN,
        blk.logical_sector,
    )
    .context("Failed O_DIRECT read-back of UEFI:NTFS boot sector")?;

    if buf.as_slice()[510] != 0x55 || buf.as_slice()[511] != 0xAA {
        bail!("UEFI:NTFS Partition 2 boot sector verification failed (missing 0x55AA).");
    }
    Ok(())
}

/// Generates a Rufus-compatible Windows 10/11 `autounattend.xml` for LabConfig requirement
/// bypasses, OOBE BypassNRO (local account), and optional local Administrator creation.
pub fn generate_autounattend_xml(opts: &WindowsUnattendOptions) -> Result<String> {
    generate_autounattend_xml_for_arch(opts, "amd64")
}

/// Generates `autounattend.xml` targeting the given Windows processor architecture (`"amd64"` or `"arm64"`).
pub fn generate_autounattend_xml_for_arch(opts: &WindowsUnattendOptions, arch: &str) -> Result<String> {
    use std::fmt::Write as _;

    if let Some(ref user) = opts.local_user {
        validate_local_username(user)?;
    }

    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <unattend xmlns=\"urn:schemas-microsoft-com:unattend\">\n",
    );

    if opts.bypass_requirements {
        let _ = write!(
            xml,
            "  <settings pass=\"windowsPE\">\n\
             \x20   <component name=\"Microsoft-Windows-Setup\" processorArchitecture=\"{arch}\" publicKeyToken=\"31bf3856ad364e35\" language=\"neutral\" versionScope=\"nonSxS\">\n\
             \x20     <RunSynchronous>\n"
        );
        for (idx, flag) in [
            "BypassTPMCheck",
            "BypassSecureBootCheck",
            "BypassRAMCheck",
            "BypassCPUCheck",
            "BypassStorageCheck",
        ]
        .iter()
        .enumerate()
        {
            let order = idx + 1;
            let _ = write!(
                xml,
                "        <RunSynchronousCommand wcm:action=\"add\" xmlns:wcm=\"http://schemas.microsoft.com/WMIConfig/2002/State\">\n\
                 \x20         <Order>{order}</Order>\n\
                 \x20         <Path>reg add HKLM\\SYSTEM\\Setup\\LabConfig /v {flag} /t REG_DWORD /d 1 /f</Path>\n\
                 \x20       </RunSynchronousCommand>\n"
            );
        }
        xml.push_str(
            "      </RunSynchronous>\n\
             \x20   </component>\n\
             \x20 </settings>\n",
        );
    }

    if opts.bypass_nro {
        let _ = write!(
            xml,
            "  <settings pass=\"specialize\">\n\
             \x20   <component name=\"Microsoft-Windows-Deployment\" processorArchitecture=\"{arch}\" publicKeyToken=\"31bf3856ad364e35\" language=\"neutral\" versionScope=\"nonSxS\">\n\
             \x20     <RunSynchronous>\n\
             \x20       <RunSynchronousCommand wcm:action=\"add\" xmlns:wcm=\"http://schemas.microsoft.com/WMIConfig/2002/State\">\n\
             \x20         <Order>1</Order>\n\
             \x20         <Path>reg add HKLM\\SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\OOBE /v BypassNRO /t REG_DWORD /d 1 /f</Path>\n\
             \x20       </RunSynchronousCommand>\n\
             \x20     </RunSynchronous>\n\
             \x20   </component>\n\
             \x20 </settings>\n"
        );
    }

    if let Some(ref user) = opts.local_user {
        let escaped = xml_escape(user);
        let _ = write!(
            xml,
            "  <settings pass=\"oobeSystem\">\n\
             \x20   <component name=\"Microsoft-Windows-Shell-Setup\" processorArchitecture=\"{arch}\" publicKeyToken=\"31bf3856ad364e35\" language=\"neutral\" versionScope=\"nonSxS\">\n\
             \x20     <UserAccounts>\n\
             \x20       <LocalAccounts>\n\
             \x20         <LocalAccount wcm:action=\"add\" xmlns:wcm=\"http://schemas.microsoft.com/WMIConfig/2002/State\">\n\
             \x20           <Name>{escaped}</Name>\n\
             \x20           <Group>Administrators</Group>\n\
             \x20           <Password><Value></Value><PlainText>true</PlainText></Password>\n\
             \x20         </LocalAccount>\n\
             \x20       </LocalAccounts>\n\
             \x20     </UserAccounts>\n\
             \x20   </component>\n\
             \x20 </settings>\n"
        );
    }

    xml.push_str("</unattend>\n");
    Ok(xml)
}

fn sanitize_ntfs_label(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| {
            (c.is_ascii_graphic() || c == ' ')
                && !matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        })
        .take(32)
        .collect::<String>()
        .trim()
        .trim_start_matches('-')
        .to_string();
    if cleaned.is_empty() {
        "WINDOWS_USB".to_string()
    } else {
        cleaned
    }
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::util::{read_u32_le, read_u64_le};

    #[test]
    fn rufus_gpt_layout_places_ntfs_and_uefi_ntfs_on_odd_lba_disk() {
        let total_sectors = 256 * MIB / 512 + 1; // 524,289 (odd sector count)
        let layout = plan_rufus_gpt_layout(total_sectors, 512, MIB).unwrap();

        assert_eq!(layout.part1_start_lba, 2048);
        assert_eq!(layout.part2_sectors(), 2048);
        assert_eq!(layout.part1_end_lba + 1, layout.part2_start_lba);
        assert_eq!(layout.part2_start_lba % 2048, 0);
        assert_eq!(layout.last_lba, total_sectors - 1);
        assert_eq!(layout.backup_entries_lba, total_sectors - 1 - 32);

        let (mbr, pri, entries, bak) = build_rufus_gpt_buffers(
            &layout,
            512,
            "WIN11_USB",
            [0x11; 16],
            [0x22; 16],
            [0x33; 16],
        );
        assert_eq!(mbr[510], 0x55);
        assert_eq!(mbr[511], 0xAA);
        assert_eq!(mbr[446 + 4], 0xEE);
        assert_eq!(read_u32_le(&mbr, 446 + 12), (total_sectors - 1) as u32);

        assert_eq!(&pri[0..8], b"EFI PART");
        assert_eq!(read_u64_le(&pri, 32), layout.last_lba);
        assert_eq!(read_u64_le(&bak, 24), layout.last_lba);
        assert_eq!(read_u64_le(&bak, 72), layout.backup_entries_lba);
        assert_eq!(gpt_header_crc32(&pri[..92]), read_u32_le(&pri, 16));
        assert_eq!(gpt_header_crc32(&bak[..92]), read_u32_le(&bak, 16));
        assert_eq!(crc32(&entries), read_u32_le(&pri, 88));

        assert_eq!(&entries[0..16], &MS_BASIC_DATA_GUID);
        assert_eq!(&entries[128..144], &MS_BASIC_DATA_GUID);
        assert_eq!(read_u64_le(&entries, 128 + 48), UEFI_NTFS_GPT_ATTRS);
    }

    #[test]
    fn generates_valid_autounattend_xml_for_bypasses_and_user() {
        let opts = WindowsUnattendOptions {
            bypass_requirements: true,
            bypass_nro: true,
            local_user: Some("admin".into()),
        };
        let xml = generate_autounattend_xml(&opts).unwrap();
        assert!(xml.contains("processorArchitecture=\"amd64\""));
        assert!(xml.contains("BypassTPMCheck"));
        assert!(xml.contains("BypassSecureBootCheck"));
        assert!(xml.contains("BypassNRO"));
        assert!(xml.contains("<Name>admin</Name>"));

        let arm_xml = generate_autounattend_xml_for_arch(&opts, "arm64").unwrap();
        assert!(arm_xml.contains("processorArchitecture=\"arm64\""));
        assert!(!arm_xml.contains("processorArchitecture=\"amd64\""));
    }

    #[test]
    fn validates_ntfs_labels_and_local_usernames() {
        assert!(validate_ntfs_label("WIN11_X64").is_ok());
        assert!(validate_ntfs_label("").is_err());
        assert!(validate_ntfs_label("-flag").is_err());
        assert!(validate_ntfs_label("bad:label").is_err());
        assert_eq!(sanitize_ntfs_label("<UDF image>"), "UDF image");

        assert!(validate_local_username("admin").is_ok());
        assert!(validate_local_username("Administrator").is_err());
        assert!(validate_local_username("bad user").is_err());
        assert_eq!(xml_escape("a&b<c>\"'"), "a&amp;b&lt;c&gt;&quot;&apos;");
    }

    #[cfg(has_embedded_uefi_ntfs)]
    #[test]
    fn embedded_uefi_ntfs_opens_as_valid_fat_memfd() {
        let mut f = open_embedded_uefi_ntfs().unwrap();
        let meta = f.metadata().unwrap();
        assert!(meta.file_type().is_file());
        assert!((MIN_UEFI_NTFS_BYTES..=MAX_UEFI_NTFS_BYTES).contains(&meta.len()));
        let mut head = [0u8; 512];
        f.read_exact(&mut head).unwrap();
        assert_eq!(&head[510..512], &[0x55, 0xAA]);
    }
}
