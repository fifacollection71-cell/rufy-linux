use crate::aligned::{
    AlignedBuffer, MEM_ALIGN, align_up, read_direct_exact, write_direct_exact,
};
use crate::block::BlockDevice;
use crate::cancel::CancelToken;
use crate::events::Reporter;
use crate::util::{
    crc32, create_temp_dir, find_executable, generate_v4_guid_mixed_endian, gpt_header_crc32,
    read_u32_le, read_u64_le, run_command_cancellable, write_u32_le, write_u64_le,
    write_utf16le_name,
};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

const MIB: u64 = 1024 * 1024;
const MIN_PERSISTENCE_MIB: u64 = 16;
const MIN_PERSISTENCE_BYTES: u64 = MIN_PERSISTENCE_MIB * MIB;
const MAX_GPT_ARRAY_BYTES: usize = 1024 * 1024;
const EXT4_BLOCK_SIZE: u64 = 4096;
const EXT4_SUPERBLOCK_OFFSET: usize = 1024;
const EXT4_MAGIC: u16 = 0xEF53;

// Linux Filesystem Data GUID: 0FC63DAF-8483-4772-8E79-3D69D8477DE4 (mixed-endian GPT format)
const LINUX_FS_TYPE_GUID: [u8; 16] = [
    0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D, 0xE4,
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistenceOptions {
    /// Maximum persistence partition size in MiB (`None` uses all trailing free space).
    pub size_mib: Option<u64>,
    /// ext4 volume label (max 16 ASCII bytes; e.g. `"persistence"`, `"casper-rw"`, `"writable"`).
    pub label: String,
    /// Populate `/persistence.conf` with `"/ union\n"` via `mkfs.ext4 -d` (no mount required).
    pub write_persistence_conf: bool,
}

impl Default for PersistenceOptions {
    fn default() -> Self {
        Self {
            size_mib: None,
            label: "persistence".to_string(),
            write_persistence_conf: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PartitionScheme {
    Gpt,
    Mbr,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistenceSummary {
    pub scheme: PartitionScheme,
    pub partition_number: u32,
    pub start_bytes: u64,
    pub size_bytes: u64,
    pub label: String,
    pub filesystem: String,
    pub persistence_conf_written: bool,
}

struct PlannedPartition {
    scheme: PartitionScheme,
    partition_number: u32,
    start_lba: u64,
    sector_count: u64,
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub fn validate_label(label: &str) -> Result<()> {
    if label.is_empty() || label.len() > 16 {
        bail!("Persistence label must be 1..=16 ASCII characters (got '{}').", label);
    }
    if label.starts_with('-') {
        bail!("Persistence label must not start with '-' (got '{}').", label);
    }
    if !label
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        bail!(
            "Persistence label '{}' contains unsupported characters (allowed: A-Z, a-z, 0-9, '-', '_', '.').",
            label
        );
    }
    Ok(())
}

/// Validates persistence label and size options without overflowing 64-bit byte counts.
pub fn validate_options(opts: &PersistenceOptions) -> Result<()> {
    validate_label(&opts.label)?;
    if let Some(mib) = opts.size_mib {
        if mib < MIN_PERSISTENCE_MIB {
            bail!("Persistence size ({mib} MiB) is too small; minimum is {MIN_PERSISTENCE_MIB} MiB.");
        }
        if mib.checked_mul(MIB).is_none() {
            bail!("Requested persistence size ({mib} MiB) exceeds 64-bit byte range.");
        }
    }
    Ok(())
}

/// Verifies before wiping the target disk that enough trailing space exists after `iso_size`
/// to create the requested persistence partition (accounting for backup GPT sectors on GPT disks).
pub fn preflight_capacity(
    drive_size: u64,
    logical_sector: usize,
    iso_size: u64,
    is_gpt: bool,
    opts: &PersistenceOptions,
) -> Result<()> {
    validate_options(opts)?;
    let sec_u64 = logical_sector as u64;
    let total_sectors = (drive_size & !(sec_u64 - 1)) / sec_u64;
    let iso_sectors = align_up(iso_size, sec_u64) / sec_u64;
    let last_lba = total_sectors
        .checked_sub(1)
        .ok_or_else(|| anyhow::anyhow!("Target drive size is zero"))?;
    let last_usable = if is_gpt {
        // Reserve standard 128-entry (16 KiB) backup partition array + backup GPT header
        let backup_sectors = (16_384 / sec_u64) + 1;
        last_lba
            .checked_sub(backup_sectors)
            .ok_or_else(|| anyhow::anyhow!("Target drive is too small for relocated backup GPT."))?
    } else {
        last_lba
    };
    compute_partition_span(iso_sectors.max(1), last_usable, sec_u64, opts.size_mib)?;
    Ok(())
}

/// Appends a trailing Linux persistence partition after a verified flash and formats it as ext4.
/// Must be called AFTER `BlockDevice` from flashing has been dropped (before optional `BLKRRPART`).
pub fn create_persistence_partition(
    target_dev: &Path,
    iso_size: u64,
    opts: &PersistenceOptions,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<PersistenceSummary> {
    validate_options(opts)?;
    ensure_mkfs_ext4_available()?;

    cancel.check()?;
    reporter.stage(
        "persistence_part",
        &format!(
            "Appending trailing persistence partition (label '{}')...",
            opts.label
        ),
    );

    // Phase 1: Patch GPT (with backup relocation to LBA - 1) or MBR under O_DIRECT | O_EXCL
    let (planned, sec_size) = {
        let blk = BlockDevice::open_exclusive_with_retry(target_dev)?;
        let sec = blk.logical_sector;
        let total_sectors = blk.aligned_drive_size() / sec as u64;
        let iso_sectors = align_up(iso_size, sec as u64) / sec as u64;

        let mut head = AlignedBuffer::new(align_up((sec * 2) as u64, MEM_ALIGN as u64) as usize)?;
        let mut scratch = AlignedBuffer::new(MEM_ALIGN)?;
        read_direct_exact(&blk.file, 0, &mut head, &mut scratch, sec * 2, sec)?;

        let has_gpt = &head.as_slice()[sec..sec + 8] == b"EFI PART";
        let planned = if has_gpt {
            apply_gpt_persistence(&blk, &mut head, &mut scratch, total_sectors, iso_sectors, opts)?
        } else {
            apply_mbr_persistence(&blk, &mut head, total_sectors, iso_sectors, opts)?
        };

        blk.flush_and_invalidate()?;
        (planned, sec as u64)
        // `blk` drops here so mkfs.ext4 can open the whole disk with -E offset=<start_bytes>
    };

    cancel.check()?;
    let start_bytes = planned.start_lba * sec_size;
    let size_bytes = planned.sector_count * sec_size;

    // Phase 2: Format ext4 directly at byte offset without triggering BLKRRPART / automount races
    reporter.stage(
        "persistence_format",
        &format!(
            "Formatting persistence partition #{} ({:.2} MiB ext4, label '{}')...",
            planned.partition_number,
            size_bytes as f64 / MIB as f64,
            opts.label
        ),
    );
    format_ext4_at_offset(target_dev, start_bytes, size_bytes, opts, cancel)?;

    cancel.check()?;
    // Phase 3: Re-acquire exclusive handle, flush to NAND, and O_DIRECT-verify ext4 superblock magic
    reporter.stage(
        "persistence_verify",
        "Flushing and verifying ext4 persistence superblock (O_DIRECT)...",
    );
    {
        let blk = BlockDevice::open_exclusive_with_retry(target_dev)?;
        blk.flush_and_invalidate()?;
        verify_ext4_superblock(&blk, start_bytes)?;
    }

    Ok(PersistenceSummary {
        scheme: planned.scheme,
        partition_number: planned.partition_number,
        start_bytes,
        size_bytes,
        label: opts.label.clone(),
        filesystem: "ext4".to_string(),
        persistence_conf_written: opts.write_persistence_conf,
    })
}

fn apply_gpt_persistence(
    blk: &BlockDevice,
    head_buf: &mut AlignedBuffer,
    scratch: &mut AlignedBuffer,
    total_sectors: u64,
    iso_sectors: u64,
    opts: &PersistenceOptions,
) -> Result<PlannedPartition> {
    let sec = blk.logical_sector;
    let sec_u64 = sec as u64;

    let mut mbr = head_buf.as_slice()[..sec].to_vec();
    let mut pri_hdr = head_buf.as_slice()[sec..sec * 2].to_vec();

    let (part_entry_lba, num_entries, entry_size) = validate_primary_gpt_header(&pri_hdr, sec)?;
    let array_bytes = (num_entries as usize)
        .checked_mul(entry_size as usize)
        .filter(|&n| n > 0 && n <= MAX_GPT_ARRAY_BYTES)
        .ok_or_else(|| anyhow::anyhow!("GPT partition array size out of supported bounds"))?;
    let array_read_len = align_up(array_bytes as u64, sec_u64) as usize;

    let mut arr_buf = AlignedBuffer::new(align_up(array_read_len as u64, MEM_ALIGN as u64) as usize)?;
    read_direct_exact(
        &blk.file,
        part_entry_lba * sec_u64,
        &mut arr_buf,
        scratch,
        array_read_len,
        sec,
    )?;

    let mut entries = arr_buf.as_slice()[..array_bytes].to_vec();
    let part_guid = generate_v4_guid_mixed_endian()?;

    let (planned, backup_entries_lba, bak_hdr) = patch_gpt_in_memory(
        &mut mbr,
        &mut pri_hdr,
        &mut entries,
        sec,
        total_sectors,
        iso_sectors,
        opts,
        part_guid,
    )?;

    // Write updated Protective MBR (LBA 0) + Primary GPT Header (LBA 1)
    head_buf.clear();
    head_buf.as_mut_slice()[..sec].copy_from_slice(&mbr);
    head_buf.as_mut_slice()[sec..sec * 2].copy_from_slice(&pri_hdr);
    write_direct_exact(&blk.file, 0, head_buf, sec * 2, sec)
        .context("Failed writing Protective MBR + Primary GPT header")?;

    // Write Primary Partition Entry Array
    let pri_arr_sectors = align_up(entries.len() as u64, sec_u64) / sec_u64;
    let pri_arr_bytes = (pri_arr_sectors * sec_u64) as usize;
    let mut pri_arr_buf =
        AlignedBuffer::new(align_up(pri_arr_bytes as u64, MEM_ALIGN as u64) as usize)?;
    pri_arr_buf.as_mut_slice()[..entries.len()].copy_from_slice(&entries);
    write_direct_exact(
        &blk.file,
        part_entry_lba * sec_u64,
        &mut pri_arr_buf,
        pri_arr_bytes,
        sec,
    )
    .context("Failed writing Primary GPT partition entry array")?;

    // Write Backup Partition Entry Array + Backup GPT Header at true LBA - 1
    let bak_total_bytes = pri_arr_bytes + sec;
    let mut bak_buf =
        AlignedBuffer::new(align_up(bak_total_bytes as u64, MEM_ALIGN as u64) as usize)?;
    bak_buf.as_mut_slice()[..entries.len()].copy_from_slice(&entries);
    bak_buf.as_mut_slice()[pri_arr_bytes..pri_arr_bytes + sec].copy_from_slice(&bak_hdr);
    write_direct_exact(
        &blk.file,
        backup_entries_lba * sec_u64,
        &mut bak_buf,
        bak_total_bytes,
        sec,
    )
    .context("Failed writing Backup GPT table at end of disk")?;

    Ok(planned)
}

fn validate_primary_gpt_header(hdr: &[u8], sec: usize) -> Result<(u64, u32, u32)> {
    if hdr.len() < sec || &hdr[0..8] != b"EFI PART" {
        bail!("Missing GPT signature at LBA 1");
    }
    let header_size = read_u32_le(hdr, 12) as usize;
    if header_size < 92 || header_size > sec {
        bail!("Invalid GPT header size: {header_size}");
    }
    let stored_crc = read_u32_le(hdr, 16);
    if gpt_header_crc32(&hdr[..header_size]) != stored_crc {
        bail!("Primary GPT header CRC32 mismatch");
    }
    let my_lba = read_u64_le(hdr, 24);
    if my_lba != 1 {
        bail!("Unexpected Primary GPT MyLBA={my_lba} (expected 1)");
    }
    let part_entry_lba = read_u64_le(hdr, 72);
    let num_entries = read_u32_le(hdr, 80);
    let entry_size = read_u32_le(hdr, 84);
    if entry_size < 128 || !entry_size.is_multiple_of(8) || num_entries == 0 {
        bail!("Unsupported GPT entry layout (count={num_entries}, size={entry_size})");
    }
    Ok((part_entry_lba, num_entries, entry_size))
}

#[allow(clippy::too_many_arguments)]
fn patch_gpt_in_memory(
    mbr: &mut [u8],
    pri_hdr: &mut [u8],
    entries: &mut Vec<u8>,
    sec: usize,
    total_sectors: u64,
    iso_sectors: u64,
    opts: &PersistenceOptions,
    part_guid: [u8; 16],
) -> Result<(PlannedPartition, u64, Vec<u8>)> {
    let sec_u64 = sec as u64;
    let header_size = read_u32_le(pri_hdr, 12) as usize;
    let first_usable = read_u64_le(pri_hdr, 40);
    let part_entry_lba = read_u64_le(pri_hdr, 72);
    let mut num_entries = read_u32_le(pri_hdr, 80) as usize;
    let entry_size = read_u32_le(pri_hdr, 84) as usize;
    let stored_arr_crc = read_u32_le(pri_hdr, 88);

    if crc32(entries) != stored_arr_crc {
        bail!("Primary GPT partition entry array CRC32 mismatch");
    }

    // Find first free entry slot and highest existing ending LBA
    let mut free_slot: Option<usize> = None;
    let mut max_end_lba = 0u64;
    for idx in 0..num_entries {
        let base = idx * entry_size;
        let type_guid = &entries[base..base + 16];
        if type_guid.iter().all(|&b| b == 0) {
            if free_slot.is_none() {
                free_slot = Some(idx);
            }
        } else {
            let end_lba = read_u64_le(entries, base + 40);
            max_end_lba = max_end_lba.max(end_lba);
        }
    }

    // Some xorriso hybrid ISOs set num_entries tightly (e.g. 2 or 3). Expand into reserved
    // pre-FirstUsableLBA space if all current slots are occupied.
    if free_slot.is_none() && part_entry_lba == 2 && first_usable > 2 {
        let avail_bytes = first_usable
            .saturating_sub(2)
            .saturating_mul(sec_u64)
            .min(MAX_GPT_ARRAY_BYTES as u64) as usize;
        let max_slots = (avail_bytes / entry_size).min(128);
        if max_slots > num_entries {
            free_slot = Some(num_entries);
            num_entries = max_slots;
            entries.resize(num_entries * entry_size, 0);
            write_u32_le(pri_hdr, 80, num_entries as u32);
        }
    }

    let slot_idx = free_slot
        .ok_or_else(|| anyhow::anyhow!("GPT partition table has no free partition entry slots"))?;

    let array_sectors = align_up(entries.len() as u64, sec_u64) / sec_u64;
    let last_lba = total_sectors
        .checked_sub(1)
        .ok_or_else(|| anyhow::anyhow!("Target drive size is zero"))?;
    if last_lba <= first_usable + array_sectors + 1 {
        bail!("Target drive is too small to relocate backup GPT and add persistence.");
    }

    let backup_entries_lba = last_lba - array_sectors;
    let last_usable = backup_entries_lba - 1;

    let min_start = iso_sectors
        .max(max_end_lba.saturating_add(1))
        .max(first_usable);
    let (start_lba, sector_count) =
        compute_partition_span(min_start, last_usable, sec_u64, opts.size_mib)?;
    let end_lba = start_lba + sector_count - 1;

    // Populate new GPT partition entry
    let base = slot_idx * entry_size;
    entries[base..base + entry_size].fill(0);
    entries[base..base + 16].copy_from_slice(&LINUX_FS_TYPE_GUID);
    entries[base + 16..base + 32].copy_from_slice(&part_guid);
    write_u64_le(entries, base + 32, start_lba);
    write_u64_le(entries, base + 40, end_lba);
    write_u64_le(entries, base + 48, 0); // attributes
    write_utf16le_name(&mut entries[base + 56..base + 128], &opts.label);

    let new_arr_crc = crc32(entries);

    // Update Primary GPT Header
    write_u64_le(pri_hdr, 24, 1); // MyLBA
    write_u64_le(pri_hdr, 32, last_lba); // AlternateLBA
    write_u64_le(pri_hdr, 48, last_usable); // LastUsableLBA
    write_u32_le(pri_hdr, 88, new_arr_crc);
    let pri_crc = gpt_header_crc32(&pri_hdr[..header_size]);
    write_u32_le(pri_hdr, 16, pri_crc);

    // Build Backup GPT Header at true LBA - 1
    let mut bak_hdr = pri_hdr.to_vec();
    write_u64_le(&mut bak_hdr, 24, last_lba); // MyLBA
    write_u64_le(&mut bak_hdr, 32, 1); // AlternateLBA
    write_u64_le(&mut bak_hdr, 72, backup_entries_lba); // PartitionEntryLBA
    let bak_crc = gpt_header_crc32(&bak_hdr[..header_size]);
    write_u32_le(&mut bak_hdr, 16, bak_crc);

    // Expand standard Protective MBR (0xEE starting at LBA 1) to cover the whole USB drive
    if mbr.len() >= 512 && mbr[510] == 0x55 && mbr[511] == 0xAA {
        for i in 0..4 {
            let off = 446 + i * 16;
            if mbr[off + 4] == 0xEE && read_u32_le(mbr, off + 8) == 1 {
                let pmbr_len = (total_sectors - 1).min(u32::MAX as u64) as u32;
                write_u32_le(mbr, off + 12, pmbr_len);
                break;
            }
        }
    }

    Ok((
        PlannedPartition {
            scheme: PartitionScheme::Gpt,
            partition_number: (slot_idx + 1) as u32,
            start_lba,
            sector_count,
        },
        backup_entries_lba,
        bak_hdr,
    ))
}

fn apply_mbr_persistence(
    blk: &BlockDevice,
    mbr_buf: &mut AlignedBuffer,
    total_sectors: u64,
    iso_sectors: u64,
    opts: &PersistenceOptions,
) -> Result<PlannedPartition> {
    let sec = blk.logical_sector;

    let planned = patch_mbr_in_memory(
        &mut mbr_buf.as_mut_slice()[..sec],
        sec as u64,
        total_sectors,
        iso_sectors,
        opts,
    )?;

    write_direct_exact(&blk.file, 0, mbr_buf, sec, sec)
        .context("Failed writing updated MBR partition table")?;
    Ok(planned)
}

fn patch_mbr_in_memory(
    mbr: &mut [u8],
    sec_u64: u64,
    total_sectors: u64,
    iso_sectors: u64,
    opts: &PersistenceOptions,
) -> Result<PlannedPartition> {
    if mbr.len() < 512 || mbr[510] != 0x55 || mbr[511] != 0xAA {
        bail!("Target image has neither a valid GPT header nor an MBR boot signature (0x55AA).");
    }

    let mut free_slot: Option<usize> = None;
    let mut max_end_lba = 0u64;

    for i in 0..4 {
        let off = 446 + i * 16;
        let ptype = mbr[off + 4];
        let start = read_u32_le(mbr, off + 8) as u64;
        let len = read_u32_le(mbr, off + 12) as u64;

        if ptype == 0xEE {
            bail!("Protective MBR (0xEE) detected without a valid GPT header at LBA 1.");
        }
        if ptype == 0 && len == 0 {
            if free_slot.is_none() {
                free_slot = Some(i);
            }
        } else {
            max_end_lba = max_end_lba.max(start.saturating_add(len));
        }
    }

    let slot_idx = free_slot.ok_or_else(|| {
        anyhow::anyhow!("All 4 MBR primary partition slots are already occupied by the ISO.")
    })?;

    let last_usable = total_sectors.saturating_sub(1).min(u32::MAX as u64);
    let min_start = iso_sectors.max(max_end_lba).max(1);
    let (start_lba, sector_count) =
        compute_partition_span(min_start, last_usable, sec_u64, opts.size_mib)?;
    if start_lba > u32::MAX as u64 || sector_count > u32::MAX as u64 {
        bail!("MBR persistence partition exceeds 32-bit LBA limit (2 TiB).");
    }

    let end_lba = start_lba + sector_count - 1;
    let off = 446 + slot_idx * 16;
    mbr[off] = 0x00; // non-bootable data partition
    mbr[off + 1..off + 4].copy_from_slice(&lba_to_chs(start_lba));
    mbr[off + 4] = 0x83; // Linux native filesystem
    mbr[off + 5..off + 8].copy_from_slice(&lba_to_chs(end_lba));
    write_u32_le(mbr, off + 8, start_lba as u32);
    write_u32_le(mbr, off + 12, sector_count as u32);

    Ok(PlannedPartition {
        scheme: PartitionScheme::Mbr,
        partition_number: (slot_idx + 1) as u32,
        start_lba,
        sector_count,
    })
}

fn compute_partition_span(
    min_start_lba: u64,
    last_usable_lba: u64,
    sec_u64: u64,
    size_mib: Option<u64>,
) -> Result<(u64, u64)> {
    let mib_sectors = MIB / sec_u64;
    let sectors_per_4k = (EXT4_BLOCK_SIZE / sec_u64).max(1);
    let start_lba = align_up(min_start_lba, mib_sectors);

    if start_lba > last_usable_lba {
        bail!("No free trailing space available on USB drive after the ISO image.");
    }

    let max_avail_sectors = last_usable_lba - start_lba + 1;
    let raw_sectors = match size_mib {
        Some(mib) => {
            let requested_bytes = mib
                .checked_mul(MIB)
                .ok_or_else(|| anyhow::anyhow!("Requested persistence size ({mib} MiB) exceeds 64-bit byte range."))?;
            let requested = requested_bytes / sec_u64;
            if requested > max_avail_sectors {
                bail!(
                    "Requested persistence size ({mib} MiB) exceeds trailing free space ({:.2} MiB).",
                    (max_avail_sectors * sec_u64) as f64 / MIB as f64
                );
            }
            requested
        }
        None => max_avail_sectors,
    };

    let aligned_sectors = (raw_sectors / sectors_per_4k) * sectors_per_4k;
    let part_bytes = aligned_sectors * sec_u64;
    if part_bytes < MIN_PERSISTENCE_BYTES {
        bail!(
            "Trailing free space ({:.2} MiB) is below the {} MiB minimum for ext4 persistence.",
            part_bytes as f64 / MIB as f64,
            MIN_PERSISTENCE_BYTES / MIB
        );
    }

    Ok((start_lba, aligned_sectors))
}

pub fn ensure_mkfs_ext4_available() -> Result<PathBuf> {
    find_executable(
        &["/usr/bin/mkfs.ext4", "/sbin/mkfs.ext4", "/usr/sbin/mkfs.ext4"],
        "mkfs.ext4 not found. Install e2fsprogs to use --persistence.",
    )
}

fn format_ext4_at_offset(
    target_dev: &Path,
    start_bytes: u64,
    size_bytes: u64,
    opts: &PersistenceOptions,
    cancel: &CancelToken,
) -> Result<()> {
    let mkfs_bin = ensure_mkfs_ext4_available()?;
    let blocks_4k = size_bytes / EXT4_BLOCK_SIZE;

    let _staging_guard = if opts.write_persistence_conf {
        Some(create_persistence_staging_dir()?)
    } else {
        None
    };

    let mut cmd = Command::new(&mkfs_bin);
    cmd.arg("-F")
        .arg("-q")
        .arg("-b")
        .arg(EXT4_BLOCK_SIZE.to_string())
        .arg("-L")
        .arg(&opts.label)
        .arg("-E")
        .arg(format!(
            "offset={start_bytes},lazy_itable_init=0,lazy_journal_init=0"
        ));

    if let Some(ref guard) = _staging_guard {
        cmd.arg("-d").arg(&guard.0);
    }

    cmd.arg(target_dev).arg(blocks_4k.to_string());
    run_command_cancellable(&mut cmd, &mkfs_bin.display().to_string(), cancel)
}

fn verify_ext4_superblock(blk: &BlockDevice, start_bytes: u64) -> Result<()> {
    let mut buf = AlignedBuffer::new(MEM_ALIGN)?;
    let mut scratch = AlignedBuffer::new(MEM_ALIGN)?;
    read_direct_exact(
        &blk.file,
        start_bytes,
        &mut buf,
        &mut scratch,
        MEM_ALIGN,
        blk.logical_sector,
    )
    .context("Failed O_DIRECT read-back of persistence ext4 superblock")?;

    let magic = u16::from_le_bytes(
        buf.as_slice()[EXT4_SUPERBLOCK_OFFSET + 56..EXT4_SUPERBLOCK_OFFSET + 58]
            .try_into()
            .unwrap(),
    );
    if magic != EXT4_MAGIC {
        bail!(
            "Persistence ext4 superblock verification failed (found magic 0x{magic:04x}, expected 0x{EXT4_MAGIC:04x})."
        );
    }
    Ok(())
}

fn create_persistence_staging_dir() -> Result<TempDirGuard> {
    let dir = create_temp_dir("persist")?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o755))
        .with_context(|| format!("Failed setting permissions on {}", dir.display()))?;
    let conf_path = dir.join("persistence.conf");
    fs::write(&conf_path, b"/ union\n")
        .context("Failed writing persistence.conf into staging dir")?;
    fs::set_permissions(&conf_path, fs::Permissions::from_mode(0o644))
        .context("Failed setting permissions on persistence.conf")?;
    Ok(TempDirGuard(dir))
}

fn lba_to_chs(lba: u64) -> [u8; 3] {
    const MAX_CHS_LBA: u64 = 1024 * 255 * 63 - 1;
    if lba > MAX_CHS_LBA {
        return [0xFE, 0xFF, 0xFF];
    }
    let cyl = lba / (255 * 63);
    let rem = lba % (255 * 63);
    let head = rem / 63;
    let sect = (rem % 63) + 1;
    [
        head as u8,
        ((sect as u8) & 0x3F) | (((cyl >> 8) as u8 & 0x03) << 6),
        (cyl & 0xFF) as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_synthetic_gpt(num_entries: u32, iso_sectors: u64) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let sec = 512usize;
        let mut mbr = vec![0u8; sec];
        mbr[446 + 4] = 0xEE;
        write_u32_le(&mut mbr, 446 + 8, 1);
        write_u32_le(&mut mbr, 446 + 12, (iso_sectors - 1) as u32);
        mbr[510] = 0x55;
        mbr[511] = 0xAA;

        let mut entries = vec![0u8; num_entries as usize * 128];
        // Partition 1: ESP from LBA 2048..iso_sectors-34
        entries[0..16].copy_from_slice(&[
            0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E,
            0xC9, 0x3B,
        ]);
        entries[16..32].fill(0x11);
        write_u64_le(&mut entries, 32, 2048);
        write_u64_le(&mut entries, 40, iso_sectors - 34);

        let mut pri = vec![0u8; sec];
        pri[0..8].copy_from_slice(b"EFI PART");
        write_u32_le(&mut pri, 8, 0x0001_0000);
        write_u32_le(&mut pri, 12, 92);
        write_u64_le(&mut pri, 24, 1);
        write_u64_le(&mut pri, 32, iso_sectors - 1);
        write_u64_le(&mut pri, 40, 34);
        write_u64_le(&mut pri, 48, iso_sectors - 34);
        pri[56..72].fill(0x22);
        write_u64_le(&mut pri, 72, 2);
        write_u32_le(&mut pri, 80, num_entries);
        write_u32_le(&mut pri, 84, 128);
        write_u32_le(&mut pri, 88, crc32(&entries));
        let hc = gpt_header_crc32(&pri[..92]);
        write_u32_le(&mut pri, 16, hc);

        (mbr, pri, entries)
    }

    #[test]
    fn crc32_ieee_standard_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn gpt_relocates_backup_and_appends_partition_on_odd_lba_disk() {
        let iso_sectors = 40 * MIB / 512; // 81,920
        let total_sectors = 256 * MIB / 512 + 1; // 524,289 (odd sector count)
        let (mut mbr, mut pri, mut entries) = make_synthetic_gpt(128, iso_sectors);
        let opts = PersistenceOptions::default();

        let (planned, bak_arr_lba, bak_hdr) = patch_gpt_in_memory(
            &mut mbr,
            &mut pri,
            &mut entries,
            512,
            total_sectors,
            iso_sectors,
            &opts,
            [0xAB; 16],
        )
        .unwrap();

        assert_eq!(planned.scheme, PartitionScheme::Gpt);
        assert_eq!(planned.partition_number, 2);
        assert_eq!(planned.start_lba, iso_sectors);
        assert_eq!(planned.sector_count % 8, 0);
        assert_eq!(bak_arr_lba, total_sectors - 1 - 32);
        assert_eq!(read_u64_le(&pri, 32), total_sectors - 1);
        assert_eq!(read_u64_le(&bak_hdr, 24), total_sectors - 1);
        assert_eq!(read_u64_le(&bak_hdr, 32), 1);
        assert_eq!(read_u64_le(&bak_hdr, 72), bak_arr_lba);
        assert_eq!(read_u32_le(&mbr, 446 + 12), (total_sectors - 1) as u32);
        assert_eq!(gpt_header_crc32(&pri[..92]), read_u32_le(&pri, 16));
        assert_eq!(gpt_header_crc32(&bak_hdr[..92]), read_u32_le(&bak_hdr, 16));
        assert_eq!(crc32(&entries), read_u32_le(&pri, 88));
        assert_eq!(&entries[128..144], &LINUX_FS_TYPE_GUID);
    }

    #[test]
    fn gpt_expands_compact_xorriso_entry_table() {
        let iso_sectors = 40 * MIB / 512;
        let total_sectors = 128 * MIB / 512;
        let (mut mbr, mut pri, mut entries) = make_synthetic_gpt(1, iso_sectors);
        let opts = PersistenceOptions::default();

        let (planned, _, _) = patch_gpt_in_memory(
            &mut mbr,
            &mut pri,
            &mut entries,
            512,
            total_sectors,
            iso_sectors,
            &opts,
            [0xCD; 16],
        )
        .unwrap();

        assert_eq!(planned.partition_number, 2);
        assert_eq!(read_u32_le(&pri, 80), 128);
        assert_eq!(entries.len(), 128 * 128);
    }

    #[test]
    fn mbr_appends_linux_partition_and_respects_size_cap() {
        let iso_sectors = 40 * MIB / 512;
        let total_sectors = 256 * MIB / 512;
        let mut mbr = vec![0u8; 512];
        mbr[510] = 0x55;
        mbr[511] = 0xAA;
        // Occupy slot 0 (ISO9660) and slot 1 (ESP)
        mbr[446 + 4] = 0x17;
        write_u32_le(&mut mbr, 446 + 8, 0);
        write_u32_le(&mut mbr, 446 + 12, iso_sectors as u32);
        mbr[462 + 4] = 0xEF;
        write_u32_le(&mut mbr, 462 + 8, 2048);
        write_u32_le(&mut mbr, 462 + 12, 4096);

        let opts = PersistenceOptions {
            size_mib: Some(64),
            label: "casper-rw".into(),
            write_persistence_conf: false,
        };
        let planned =
            patch_mbr_in_memory(&mut mbr, 512, total_sectors, iso_sectors, &opts).unwrap();

        assert_eq!(planned.scheme, PartitionScheme::Mbr);
        assert_eq!(planned.partition_number, 3);
        assert_eq!(planned.start_lba, iso_sectors);
        assert_eq!(planned.sector_count, 64 * MIB / 512);
        assert_eq!(mbr[478 + 4], 0x83);
        assert_eq!(read_u32_le(&mbr, 478 + 8), iso_sectors as u32);
        assert_eq!(read_u32_le(&mbr, 478 + 12), (64 * MIB / 512) as u32);
    }

    #[test]
    fn validate_label_rejects_unsafe_labels() {
        assert!(validate_label("persistence").is_ok());
        assert!(validate_label("casper-rw").is_ok());
        assert!(validate_label("").is_err());
        assert!(validate_label("-badflag").is_err());
        assert!(validate_label("too_long_ext4_label").is_err());
        assert!(validate_label("bad/slash").is_err());
    }

    #[test]
    fn validate_options_rejects_underflow_and_overflow_sizes() {
        let mut opts = PersistenceOptions {
            size_mib: Some(8),
            ..Default::default()
        };
        assert!(validate_options(&opts).is_err());

        opts.size_mib = Some(u64::MAX);
        assert!(validate_options(&opts).is_err());

        opts.size_mib = Some(64);
        assert!(validate_options(&opts).is_ok());
    }

    #[test]
    fn preflight_capacity_catches_oversized_requests_early() {
        let drive = 64 * MIB;
        let iso = 40 * MIB;
        let ok_opts = PersistenceOptions {
            size_mib: Some(20),
            ..Default::default()
        };
        assert!(preflight_capacity(drive, 512, iso, true, &ok_opts).is_ok());

        // 40 + 24 == 64 MiB fits MBR, but must fail pre-flight on GPT (33 backup GPT sectors)
        let tight_24 = PersistenceOptions {
            size_mib: Some(24),
            ..Default::default()
        };
        assert!(preflight_capacity(drive, 512, iso, false, &tight_24).is_ok());
        assert!(preflight_capacity(drive, 512, iso, true, &tight_24).is_err());

        let too_big = PersistenceOptions {
            size_mib: Some(32),
            ..Default::default()
        };
        assert!(preflight_capacity(drive, 512, iso, true, &too_big).is_err());
    }
}
