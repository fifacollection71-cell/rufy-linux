use crate::aligned::{AlignedBuffer, CHUNK_SIZE, MEM_ALIGN, write_direct_exact};
use crate::cancel::CancelToken;
use crate::events::Reporter;
use anyhow::{Context, Result, bail};
use nix::{ioctl_none, ioctl_read_bad, request_code_none, request_code_read};
use std::fs::{File, OpenOptions};
use std::io::ErrorKind;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::thread;
use std::time::Duration;

// Exact <linux/fs.h> ioctl definitions (safe on both 32-bit and 64-bit Linux):
// #define BLKRRPART    _IO(0x12, 95)
// #define BLKFLSBUF    _IO(0x12, 97)
// #define BLKSSZGET    _IO(0x12, 104)
// #define BLKGETSIZE64 _IOR(0x12, 114, size_t)
ioctl_none!(blkrrpart, 0x12, 95);
ioctl_none!(blkflsbuf, 0x12, 97);
ioctl_read_bad!(blksszget, request_code_none!(0x12, 104), libc::c_int);
ioctl_read_bad!(
    blkgetsize64,
    request_code_read!(0x12, 114, std::mem::size_of::<usize>()),
    u64
);

pub struct BlockDevice {
    pub file: File,
    pub drive_size: u64,
    pub logical_sector: usize,
}

impl BlockDevice {
    /// Opens a block device with `O_DIRECT | O_EXCL` and acquires `flock(LOCK_EX)`
    /// to coordinate with `systemd-udevd` and `blkid`.
    pub fn open_exclusive(target_dev: &Path) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_DIRECT | libc::O_EXCL)
            .open(target_dev)
            .with_context(|| {
                format!(
                    "Failed to lock {} with O_DIRECT|O_EXCL (run as root and ensure it is unmounted)",
                    target_dev.display()
                )
            })?;

        let fd = file.as_raw_fd();
        acquire_flock_ex(fd)?;

        let mut drive_size: u64 = 0;
        // SAFETY: fd is an open block device descriptor.
        unsafe { blkgetsize64(fd, &mut drive_size) }
            .context("Failed to query block device size via BLKGETSIZE64")?;

        let mut raw_sector_size: libc::c_int = 0;
        // SAFETY: fd is an open block device descriptor.
        unsafe { blksszget(fd, &mut raw_sector_size) }
            .context("Failed to query logical sector size via BLKSSZGET")?;

        let logical_sector = raw_sector_size as usize;
        if !(512..=MEM_ALIGN).contains(&logical_sector) || !logical_sector.is_power_of_two() {
            bail!("Unsupported logical sector size reported by kernel: {raw_sector_size}");
        }

        Ok(Self {
            file,
            drive_size,
            logical_sector,
        })
    }

    pub fn aligned_drive_size(&self) -> u64 {
        let sec = self.logical_sector as u64;
        self.drive_size & !(sec - 1)
    }

    /// Forces physical drive flush (`fsync`) and invalidates kernel block buffers (`BLKFLSBUF`).
    pub fn flush_and_invalidate(&self) -> Result<()> {
        self.file
            .sync_all()
            .context("fsync() failed on target block device")?;
        // SAFETY: self.file is an open block device descriptor.
        unsafe { blkflsbuf(self.file.as_raw_fd()) }.context("BLKFLSBUF ioctl failed")?;
        Ok(())
    }

    /// Zeroes the first 4 MiB (MBR/primary GPT/old superblocks) and the last ~2 MiB
    /// reaching the true final logical sector (removes stale backup GPT at LBA - 1).
    pub fn scrub_ends(&self, buf: &mut AlignedBuffer) -> Result<()> {
        buf.clear();
        let aligned_drive = self.aligned_drive_size();

        let head_len = aligned_drive.min(CHUNK_SIZE as u64) as usize;
        if head_len > 0 {
            write_direct_exact(&self.file, 0, buf, head_len, self.logical_sector)
                .context("Failed to wipe start of disk")?;
        }

        let tail_target: u64 = 2 * 1024 * 1024;
        if aligned_drive > head_len as u64 {
            let raw_tail_start = aligned_drive.saturating_sub(tail_target);
            let tail_offset = (raw_tail_start & !(MEM_ALIGN as u64 - 1)).max(head_len as u64);
            let tail_len = (aligned_drive - tail_offset) as usize;
            if tail_len > 0 {
                write_direct_exact(&self.file, tail_offset, buf, tail_len, self.logical_sector)
                    .context("Failed to wipe trailing backup GPT region")?;
            }
        }

        self.flush_and_invalidate()?;
        Ok(())
    }

    /// Opens `target_dev` exclusively, retrying briefly on transient `EBUSY`
    /// while `udev`/`blkid` release the device immediately after external formatters close.
    pub fn open_exclusive_with_retry(target_dev: &Path) -> Result<Self> {
        let mut retries = 9u8;
        loop {
            match Self::open_exclusive(target_dev) {
                Ok(blk) => return Ok(blk),
                Err(e) => {
                    let is_busy = e
                        .chain()
                        .find_map(|cause| cause.downcast_ref::<std::io::Error>())
                        .is_some_and(|io_err| io_err.raw_os_error() == Some(libc::EBUSY));
                    if !is_busy || retries == 0 {
                        return Err(e);
                    }
                    retries -= 1;
                    thread::sleep(Duration::from_millis(100));
                }
            }
        }
    }

    /// Best-effort dual-end wipe used on cancellation or cleanup paths so no half-bootable header remains.
    pub fn scrub_best_effort(&self, reporter: &Reporter, stage: &'static str, msg: &str) {
        reporter.stage(stage, msg);
        match AlignedBuffer::new(CHUNK_SIZE) {
            Ok(mut clean_buf) => {
                if let Err(e) = self.scrub_ends(&mut clean_buf) {
                    reporter.warning(&format!("Cleanup scrub failed: {e:#}"));
                }
            }
            Err(e) => reporter.warning(&format!("Cleanup buffer allocation failed: {e:#}")),
        }
    }

    /// Best-effort exclusive reopen + dual-end wipe after cancellation when the primary lock had been dropped.
    pub fn scrub_after_cancel_best_effort(target_dev: &Path, reporter: &Reporter, msg: &str) {
        if let Ok(blk) = Self::open_exclusive_with_retry(target_dev) {
            blk.scrub_best_effort(reporter, "cancel_cleanup", msg);
        }
    }

    /// Asks the kernel to re-read the partition table. Must be called AFTER dropping `BlockDevice`.
    pub fn reread_partition_table(target_dev: &Path) -> Result<()> {
        let ro_dev = File::open(target_dev)
            .with_context(|| format!("Failed to reopen {} for BLKRRPART", target_dev.display()))?;
        // SAFETY: ro_dev is an open block device descriptor without O_EXCL.
        unsafe { blkrrpart(ro_dev.as_raw_fd()) }.context("BLKRRPART ioctl failed")?;
        Ok(())
    }

    /// Best-effort `BLKRRPART` with stage + warning reporting when enabled.
    pub fn reread_partition_table_best_effort(target_dev: &Path, reporter: &Reporter) {
        reporter.stage("reread", "Reloading kernel partition table (BLKRRPART)...");
        if let Err(e) = Self::reread_partition_table(target_dev) {
            reporter.warning(&format!(
                "BLKRRPART returned error ({e:#}); drive is synced and safe to unplug."
            ));
        }
    }
}

fn acquire_flock_ex(fd: libc::c_int) -> Result<()> {
    loop {
        // SAFETY: fd is a valid open file descriptor.
        let rc = unsafe { libc::flock(fd, libc::LOCK_EX) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != ErrorKind::Interrupted {
            return Err(err).context("Failed to acquire flock(LOCK_EX) on target block device");
        }
    }
}

pub(crate) fn acquire_flock_ex_cancellable(fd: libc::c_int, cancel: &CancelToken) -> Result<()> {
    const MAX_WAIT_ATTEMPTS: usize = 600; // 30s bounded wait (50ms polling)
    for _ in 0..MAX_WAIT_ATTEMPTS {
        cancel.check()?;
        // SAFETY: fd is a valid open file descriptor.
        let rc = unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if err.kind() == ErrorKind::Interrupted {
            continue;
        }
        if err.kind() == ErrorKind::WouldBlock {
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        return Err(err).context("Failed to acquire flock(LOCK_EX) on target block device");
    }
    bail!("Timed out waiting for exclusive flock(LOCK_EX) on target block device");
}
