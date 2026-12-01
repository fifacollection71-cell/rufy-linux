use crate::aligned::{
    AlignedBuffer, CHUNK_SIZE, MEM_ALIGN, align_up, read_direct_exact, write_direct_exact,
};
use crate::block::BlockDevice;
use crate::cancel::{CancelToken, CancelledError, is_cancelled_err};
use crate::events::Reporter;
use crate::image::{self, Compression};
use crate::persistence::{self, PersistenceOptions, PersistenceSummary};
use crate::util::to_hex;
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::path::Path;
use std::sync::mpsc::sync_channel;

pub struct FlashOptions {
    pub verify: bool,
    pub reread_part_table: bool,
    pub persistence: Option<PersistenceOptions>,
    pub expected_sha256: Option<String>,
}

pub struct FlashSummary {
    pub bytes_written: u64,
    pub sha256_hex: String,
    pub verified: bool,
    pub compression: Compression,
    pub source_sha256: Option<String>,
    pub persistence: Option<PersistenceSummary>,
}

pub fn flash_iso(
    iso_path: &Path,
    target_dev: &Path,
    opts: &FlashOptions,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<FlashSummary> {
    let iso = File::open(iso_path)
        .with_context(|| format!("Failed to open image: {}", iso_path.display()))?;
    flash_file(iso, target_dev, opts, reporter, cancel)
}

pub fn flash_file(
    mut iso: File,
    target_dev: &Path,
    opts: &FlashOptions,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<FlashSummary> {
    cancel.check()?;
    if let Some(ref persist_opts) = opts.persistence {
        persistence::validate_options(persist_opts)?;
        persistence::ensure_mkfs_ext4_available()?;
    }
    if let Some(ref expected) = opts.expected_sha256 {
        image::normalize_sha256(expected)?;
    }
    let meta = iso.metadata().context("Failed to stat source image")?;
    if !meta.file_type().is_file() {
        bail!("Source image descriptor is not a regular file.");
    }
    let iso_size = meta.len();
    let compression = image::detect_compression(&mut iso)?;

    // Verify source file SHA-256 BEFORE locking or scrubbing the target USB drive
    let source_sha256 = if let Some(ref expected) = opts.expected_sha256 {
        Some(image::verify_source_file_sha256(
            &mut iso, expected, reporter, cancel,
        )?)
    } else {
        None
    };

    iso.seek(SeekFrom::Start(0))?;

    let mut summary = {
        let blk = BlockDevice::open_exclusive(target_dev)?;
        if !compression.is_compressed() {
            let aligned_iso_size = align_up(iso_size, blk.logical_sector as u64);
            if aligned_iso_size > blk.drive_size {
                bail!(
                    "Image ({iso_size} bytes, {aligned_iso_size} aligned to {}-byte sectors) exceeds target capacity ({} bytes).",
                    blk.logical_sector,
                    blk.drive_size
                );
            }
        }
        if let Some(ref persist_opts) = opts.persistence {
            let need = blk.logical_sector + 8;
            let hdr = image::read_header_prefix(&mut iso, compression, need)?;
            if hdr.len() < need {
                bail!(
                    "Cannot create --persistence partition: image is too small to contain an MBR or GPT header."
                );
            }
            let has_gpt = &hdr[blk.logical_sector..blk.logical_sector + 8] == b"EFI PART";
            let has_mbr = hdr[510] == 0x55 && hdr[511] == 0xAA;
            if !has_gpt && !has_mbr {
                bail!(
                    "Cannot create --persistence partition: image has neither an MBR nor a GPT partition table."
                );
            }
            if !has_gpt && (0..4).any(|i| hdr[446 + i * 16 + 4] == 0xEE) {
                bail!(
                    "Cannot create --persistence partition: Protective MBR (0xEE) detected without a GPT header at LBA 1."
                );
            }
            if !compression.is_compressed() {
                persistence::preflight_capacity(
                    blk.drive_size,
                    blk.logical_sector,
                    iso_size,
                    has_gpt,
                    persist_opts,
                )?;
            }
        }

        let result = flash_file_inner(
            &mut iso,
            iso_size,
            compression,
            source_sha256,
            &blk,
            opts,
            reporter,
            cancel,
        );

        if let Err(ref err) = result
            && is_cancelled_err(err)
        {
            blk.scrub_best_effort(
                reporter,
                "cancel_cleanup",
                "Cancellation requested — wiping LBA 0 and backup GPT so drive is not half-bootable...",
            );
        }

        result?
        // `blk` drops here, releasing O_EXCL + flock(LOCK_EX) before persistence / optional BLKRRPART
    };

    if let Some(ref persist_opts) = opts.persistence {
        match persistence::create_persistence_partition(
            target_dev,
            summary.bytes_written,
            persist_opts,
            reporter,
            cancel,
        ) {
            Ok(p) => summary.persistence = Some(p),
            Err(err) => {
                if is_cancelled_err(&err) {
                    BlockDevice::scrub_after_cancel_best_effort(
                        target_dev,
                        reporter,
                        "Cancellation requested during persistence — wiping LBA 0 and backup GPT...",
                    );
                }
                return Err(err);
            }
        }
    }

    if opts.reread_part_table {
        BlockDevice::reread_partition_table_best_effort(target_dev, reporter);
    }

    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
fn flash_file_inner(
    iso: &mut File,
    iso_size: u64,
    compression: Compression,
    source_sha256: Option<String>,
    blk: &BlockDevice,
    opts: &FlashOptions,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<FlashSummary> {
    let mut buf_a = AlignedBuffer::new(CHUNK_SIZE)?;
    let buf_b = AlignedBuffer::new(CHUNK_SIZE)?;

    cancel.check()?;

    // 1. Dual-end scrub reaching the true final LBA
    reporter.stage(
        "scrub",
        &format!(
            "Scrubbing primary (4 MiB) and backup GPT (~2 MiB) regions (sector size: {} B)...",
            blk.logical_sector
        ),
    );
    blk.scrub_ends(&mut buf_a)?;
    cancel.check()?;

    // 2. Double-buffered direct write + concurrent SHA-256 hashing
    let write_msg = if compression.is_compressed() {
        format!(
            "Decompressing ({}) and writing directly to flash (O_DIRECT, double-buffered)...",
            compression.as_str()
        )
    } else {
        "Writing image directly to flash (O_DIRECT, double-buffered)...".to_string()
    };
    reporter.stage("write", &write_msg);
    let total_hint = if compression.is_compressed() {
        0
    } else {
        iso_size
    };
    let (bytes_written, payload_hex) = stream_write_double_buffered(
        iso,
        total_hint,
        compression,
        blk,
        buf_a,
        buf_b,
        reporter,
        cancel,
    )?;
    if bytes_written == 0 {
        bail!("Decompressed image is empty (0 bytes).");
    }
    cancel.check()?;

    // 3. Hardware flush + kernel buffer cache invalidation
    reporter.stage("flush", "Flushing drive write queue (fsync + BLKFLSBUF)...");
    blk.flush_and_invalidate()?;
    cancel.check()?;

    // 4. Cache-bypassing O_DIRECT read-back verification
    if opts.verify {
        reporter.stage(
            "verify",
            "Verifying written data straight off flash (O_DIRECT read-back)...",
        );
        let mut verify_buf = AlignedBuffer::new(CHUNK_SIZE)?;
        let mut scratch = AlignedBuffer::new(MEM_ALIGN)?;
        let mut verify_pb = reporter.progress("verify", "Verify", bytes_written);
        let mut verify_hasher = Sha256::new();
        let mut offset = 0u64;
        let mut remaining = bytes_written;

        while remaining > 0 {
            if cancel.is_cancelled() {
                verify_pb.abandon();
                return Err(CancelledError.into());
            }

            let to_hash = remaining.min(CHUNK_SIZE as u64) as usize;
            let to_read = align_up(to_hash as u64, blk.logical_sector as u64) as usize;

            if let Err(e) = read_direct_exact(
                &blk.file,
                offset,
                &mut verify_buf,
                &mut scratch,
                to_read,
                blk.logical_sector,
            ) {
                verify_pb.abandon();
                return Err(e)
                    .context("Read-back failed — possible bad NAND sectors or counterfeit drive");
            }

            verify_hasher.update(&verify_buf.as_slice()[..to_hash]);

            offset += to_read as u64;
            remaining -= to_hash as u64;
            verify_pb.inc(to_hash as u64);
        }
        verify_pb.finish("Verification complete");

        let verify_hex = to_hex(&verify_hasher.finalize());
        if payload_hex != verify_hex {
            bail!(
                "VERIFICATION FAILED! Drive data does not match image.\n  Expected: {payload_hex}\n  Readback: {verify_hex}\nThis USB stick likely has bad flash blocks or fake capacity."
            );
        }
    }

    Ok(FlashSummary {
        bytes_written,
        sha256_hex: payload_hex,
        verified: opts.verify,
        compression,
        source_sha256,
        persistence: None,
    })
}

#[allow(clippy::too_many_arguments)]
fn stream_write_double_buffered(
    iso: &mut File,
    total_hint: u64,
    compression: Compression,
    blk: &BlockDevice,
    buf_a: AlignedBuffer,
    buf_b: AlignedBuffer,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<(u64, String)> {
    let (full_tx, full_rx) = sync_channel::<(AlignedBuffer, usize, usize)>(2);
    let (empty_tx, empty_rx) = sync_channel::<AlignedBuffer>(2);
    let logical_sector = blk.logical_sector;
    let max_drive_bytes = blk.aligned_drive_size();
    let reader_cancel = cancel.clone();

    empty_tx.send(buf_a).unwrap();
    empty_tx.send(buf_b).unwrap();

    std::thread::scope(|scope| {
        let reader_handle = scope.spawn(move || -> Result<(u64, String)> {
            iso.seek(SeekFrom::Start(0))?;
            let mut decoder = image::open_decompressor(&mut *iso, compression)?;
            let mut hasher = Sha256::new();
            let mut total_read = 0u64;

            loop {
                reader_cancel.check()?;
                let Ok(mut buf) = empty_rx.recv() else {
                    break;
                };
                reader_cancel.check()?;

                let n = image::read_chunk_or_eof(&mut *decoder, buf.as_mut_slice())
                    .context("Failed reading/decompressing source image")?;
                if n == 0 {
                    break;
                }

                hasher.update(&buf.as_slice()[..n]);
                total_read += n as u64;

                let write_len = align_up(n as u64, logical_sector as u64) as usize;
                if write_len > n {
                    buf.as_mut_slice()[n..write_len].fill(0);
                }

                if full_tx.send((buf, n, write_len)).is_err() {
                    break;
                }
            }

            drop(full_tx);
            Ok((total_read, to_hex(&hasher.finalize())))
        });

        let mut write_pb = reporter.progress("write", "Flash ", total_hint);
        let mut offset = 0u64;
        let mut write_err: Option<anyhow::Error> = None;
        let mut overflowed = false;

        while let Ok((mut buf, raw_len, write_len)) = full_rx.recv() {
            if cancel.is_cancelled() {
                write_err = Some(CancelledError.into());
                break;
            }
            if offset.saturating_add(write_len as u64) > max_drive_bytes {
                overflowed = true;
                write_err = Some(anyhow::anyhow!(
                    "Decompressed image exceeds target capacity ({max_drive_bytes} bytes)."
                ));
                break;
            }
            if let Err(e) =
                write_direct_exact(&blk.file, offset, &mut buf, write_len, logical_sector)
            {
                write_err = Some(e);
                break;
            }
            offset += write_len as u64;
            write_pb.inc(raw_len as u64);
            let _ = empty_tx.send(buf);
        }

        drop(full_rx);
        drop(empty_tx);

        let reader_res = reader_handle
            .join()
            .map_err(|_| anyhow::anyhow!("ISO reader thread panicked"))?;

        if let Some(err) = write_err {
            write_pb.abandon();
            if overflowed {
                blk.scrub_best_effort(
                    reporter,
                    "overflow_cleanup",
                    "Image exceeded USB capacity — wiping LBA 0 and backup GPT...",
                );
            }
            return Err(err);
        }

        let (bytes_written, payload_hex) = match reader_res {
            Ok(pair) => pair,
            Err(err) => {
                write_pb.abandon();
                if !is_cancelled_err(&err) {
                    blk.scrub_best_effort(
                        reporter,
                        "stream_cleanup",
                        "Source stream failed mid-write — wiping LBA 0 and backup GPT...",
                    );
                }
                return Err(err);
            }
        };

        write_pb.finish("Write complete");
        Ok((bytes_written, payload_hex))
    })
}
