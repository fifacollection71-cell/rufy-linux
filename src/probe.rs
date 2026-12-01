use crate::aligned::{AlignedBuffer, CHUNK_SIZE, MEM_ALIGN, read_direct_exact, write_direct_exact};
use crate::block::BlockDevice;
use crate::cancel::{CancelToken, CancelledError};
use crate::events::Reporter;
use crate::util::fill_random;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::mpsc::sync_channel;

const PROBE_MAGIC: u64 = 0x5255_4655_5350_5242; // "RUFUSPRB"
const SPARSE_ZONE_COUNT: u64 = 256;
const BINARY_SEARCH_PRECISION: u64 = 64 * 1024; // 64 KiB

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeVerdict {
    LikelyGenuineSparse,
    GenuineFull,
    FakeWrapAround,
    FakeOrBadBlocks,
}

impl ProbeVerdict {
    pub fn label(&self) -> &'static str {
        match self {
            ProbeVerdict::LikelyGenuineSparse => "LIKELY GENUINE (sparse probe passed)",
            ProbeVerdict::GenuineFull => "GENUINE (100% full-media read-back verified)",
            ProbeVerdict::FakeWrapAround => {
                "FAKE DRIVE DETECTED (address wrap-around / capacity aliasing)"
            }
            ProbeVerdict::FakeOrBadBlocks => {
                "FAILED (blackhole / unmapped sectors or bad NAND blocks detected)"
            }
        }
    }

    pub fn is_failure(&self) -> bool {
        matches!(
            self,
            ProbeVerdict::FakeWrapAround | ProbeVerdict::FakeOrBadBlocks
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeReport {
    pub mode: String,
    pub verdict: ProbeVerdict,
    pub reported_bytes: u64,
    pub usable_bytes: u64,
    pub checked_blocks: u64,
    pub bad_blocks: u64,
    pub first_bad_offset: Option<u64>,
    pub wrap_evidence: Option<(u64, u64)>,
    pub note: Option<String>,
}

enum BlockCheck {
    Ok,
    Wrapped { found_offset: u64 },
    Mismatch,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairOutcome {
    Ok,
    Wrapped { modulus_hint: u64 },
    BlackholeOrBad,
}

#[derive(Default)]
struct ProbeStats {
    last_good_offset: Option<u64>,
    first_bad_offset: Option<u64>,
    wrap_evidence: Option<(u64, u64)>,
    checked_blocks: u64,
    bad_blocks: u64,
}

impl ProbeStats {
    fn record(&mut self, offset: u64, check: BlockCheck) {
        self.checked_blocks += 1;
        match check {
            BlockCheck::Ok => {
                if self.first_bad_offset.is_none() {
                    self.last_good_offset = Some(offset);
                }
            }
            BlockCheck::Wrapped { found_offset } => {
                self.bad_blocks += 1;
                if self.wrap_evidence.is_none() {
                    self.wrap_evidence = Some((offset, found_offset));
                }
                if self.first_bad_offset.is_none() {
                    self.first_bad_offset = Some(offset);
                }
            }
            BlockCheck::Mismatch => {
                self.bad_blocks += 1;
                if self.first_bad_offset.is_none() {
                    self.first_bad_offset = Some(offset);
                }
            }
        }
    }
}

pub fn probe_device(
    target_dev: &Path,
    full: bool,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<ProbeReport> {
    cancel.check()?;
    let blk = BlockDevice::open_exclusive(target_dev)?;
    if blk.aligned_drive_size() < (2 * MEM_ALIGN) as u64 {
        bail!(
            "Target drive ({} bytes) is too small to probe.",
            blk.drive_size
        );
    }

    let run_id = generate_run_id()?;

    let probe_res = if full {
        probe_full(&blk, run_id, reporter, cancel)
    } else {
        probe_fast(&blk, run_id, reporter, cancel)
    };

    // Always scrub MBR/GPT regions (including on cancel/error) so PRNG noise is never left behind
    blk.scrub_best_effort(reporter, "cleanup", "Scrubbing MBR/GPT regions after probe...");

    probe_res
}

fn probe_fast(
    blk: &BlockDevice,
    run_id: u64,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<ProbeReport> {
    let usable_span = blk.aligned_drive_size() & !(MEM_ALIGN as u64 - 1);
    let last_block = usable_span - MEM_ALIGN as u64;

    let mut offsets = Vec::with_capacity(320);
    offsets.push(0);

    let mut pow = 1024 * 1024u64;
    while pow < usable_span {
        offsets.push(pow);
        match pow.checked_mul(2) {
            Some(next) => pow = next,
            None => break,
        }
    }

    let zone_step = (usable_span / SPARSE_ZONE_COUNT).max(MEM_ALIGN as u64);
    let mut z = zone_step;
    while z < usable_span {
        offsets.push(z & !(MEM_ALIGN as u64 - 1));
        z = z.saturating_add(zone_step);
    }
    offsets.push(last_block);

    offsets.sort_unstable();
    offsets.dedup();

    let total_probe_bytes = offsets.len() as u64 * MEM_ALIGN as u64;
    let mut block_buf = AlignedBuffer::new(MEM_ALIGN)?;
    let mut scratch = AlignedBuffer::new(MEM_ALIGN)?;

    // Pass 1: Write unique LBA-tagged PRNG blocks across all checkpoints
    reporter.stage(
        "probe_write",
        &format!(
            "Writing {} sparse LBA-tagged 4 KiB probe blocks across drive...",
            offsets.len()
        ),
    );
    let mut write_pb = reporter.progress("probe_write", "ProbeW", total_probe_bytes);
    for &off in &offsets {
        if cancel.is_cancelled() {
            write_pb.abandon();
            return Err(CancelledError.into());
        }
        fill_probe_block(block_buf.as_mut_slice(), run_id, off);
        if let Err(e) =
            write_direct_exact(&blk.file, off, &mut block_buf, MEM_ALIGN, blk.logical_sector)
        {
            write_pb.abandon();
            return Err(e);
        }
        write_pb.inc(MEM_ALIGN as u64);
    }
    write_pb.finish("Sparse probe writes complete");

    cancel.check()?;
    reporter.stage("flush", "Flushing write queue and invalidating kernel buffers...");
    blk.flush_and_invalidate()?;

    // Pass 2: Read back low-to-high via O_DIRECT
    reporter.stage("probe_verify", "Reading back probe blocks straight off flash...");
    let mut verify_pb = reporter.progress("probe_verify", "ProbeR", total_probe_bytes);
    let mut stats = ProbeStats::default();

    for &off in &offsets {
        if cancel.is_cancelled() {
            verify_pb.abandon();
            return Err(CancelledError.into());
        }
        if let Err(e) = read_direct_exact(
            &blk.file,
            off,
            &mut block_buf,
            &mut scratch,
            MEM_ALIGN,
            blk.logical_sector,
        ) {
            verify_pb.abandon();
            return Err(e);
        }

        stats.record(off, verify_probe_block(block_buf.as_slice(), run_id, off));
        verify_pb.inc(MEM_ALIGN as u64);
    }
    verify_pb.finish("Sparse read-back complete");

    if stats.bad_blocks == 0 {
        return Ok(ProbeReport {
            mode: "fast".into(),
            verdict: ProbeVerdict::LikelyGenuineSparse,
            reported_bytes: blk.drive_size,
            usable_bytes: blk.drive_size,
            checked_blocks: stats.checked_blocks,
            bad_blocks: 0,
            first_bad_offset: None,
            wrap_evidence: None,
            note: Some(
                "Sparse probe passed. Note: dynamic-FTL remapping fakes can still pass sparse checks; run 'probe --full' for 100% full-media verification."
                    .into(),
            ),
        });
    }

    // Pass 3: Pinpoint usable capacity
    if let Some((low, high)) = stats.wrap_evidence {
        reporter.stage(
            "probe_pinpoint",
            "Wrap-around detected; pinpointing wrap modulus and usable capacity...",
        );
        let usable = pinpoint_wrap_usable(
            blk,
            usable_span,
            low,
            high,
            &mut block_buf,
            &mut scratch,
            cancel,
        )?;

        return Ok(ProbeReport {
            mode: "fast".into(),
            verdict: ProbeVerdict::FakeWrapAround,
            reported_bytes: blk.drive_size,
            usable_bytes: usable,
            checked_blocks: stats.checked_blocks,
            bad_blocks: stats.bad_blocks,
            first_bad_offset: stats.first_bad_offset,
            wrap_evidence: stats.wrap_evidence,
            note: Some(
                "High-LBA writes overwrote low sectors. Do not trust this drive for data or OS installs."
                    .into(),
            ),
        });
    }

    let bad_off = stats.first_bad_offset.unwrap_or(0);
    let usable = if bad_off == 0 {
        0
    } else {
        reporter.stage(
            "probe_pinpoint",
            "Pinpointing usable capacity boundary via binary search...",
        );
        let mut lo = stats.last_good_offset.unwrap_or(0);
        let mut hi = bad_off;

        while hi.saturating_sub(lo) > BINARY_SEARCH_PRECISION {
            cancel.check()?;
            let mid = (lo + (hi - lo) / 2) & !(MEM_ALIGN as u64 - 1);
            if mid <= lo || mid >= hi {
                break;
            }
            let step_id = generate_run_id()?;
            fill_probe_block(block_buf.as_mut_slice(), step_id, mid);
            write_direct_exact(&blk.file, mid, &mut block_buf, MEM_ALIGN, blk.logical_sector)?;
            blk.flush_and_invalidate()?;

            read_direct_exact(
                &blk.file,
                mid,
                &mut block_buf,
                &mut scratch,
                MEM_ALIGN,
                blk.logical_sector,
            )?;

            if matches!(
                verify_probe_block(block_buf.as_slice(), step_id, mid),
                BlockCheck::Ok
            ) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        lo.saturating_add(MEM_ALIGN as u64)
    };

    Ok(ProbeReport {
        mode: "fast".into(),
        verdict: ProbeVerdict::FakeOrBadBlocks,
        reported_bytes: blk.drive_size,
        usable_bytes: usable,
        checked_blocks: stats.checked_blocks,
        bad_blocks: stats.bad_blocks,
        first_bad_offset: stats.first_bad_offset,
        wrap_evidence: None,
        note: Some(
            "Drive failed read-back verification at or past the reported usable boundary.".into(),
        ),
    })
}

/// Pinpoints wrap-around capacity safely even on hybrid wrap + blackhole drives:
/// - `Wrapped` outcomes fold into `gcd()` to recover exact modulus `M`.
/// - `BlackholeOrBad` outcomes only clamp the upper bound without corrupting `gcd()`.
fn pinpoint_wrap_usable(
    blk: &BlockDevice,
    usable_span: u64,
    low: u64,
    high: u64,
    block_buf: &mut AlignedBuffer,
    scratch: &mut AlignedBuffer,
    cancel: &CancelToken,
) -> Result<u64> {
    let mut candidate = high.abs_diff(low);
    if candidate == 0 {
        return Ok(0);
    }

    let mut upper_clamp = usable_span;
    let mut step = 1024 * 1024u64;

    while step < usable_span {
        cancel.check()?;
        let (anchor, probe_off) = pick_pair_in_span(low, step, usable_span);

        match check_pair(blk, anchor, probe_off, block_buf, scratch)? {
            PairOutcome::Ok => {}
            PairOutcome::Wrapped { modulus_hint } => {
                candidate = refine_wrap_candidate(candidate, modulus_hint);
                break;
            }
            PairOutcome::BlackholeOrBad => {
                upper_clamp = upper_clamp.min(probe_off);
                break;
            }
        }

        match step.checked_mul(2) {
            Some(next) => step = next,
            None => break,
        }
    }

    // Factor-reduce `candidate` by small primes only on confirmed `Wrapped` collisions
    for &prime in &[2u64, 3, 5, 7, 11, 13] {
        while candidate > MEM_ALIGN as u64 && candidate.is_multiple_of(prime) {
            cancel.check()?;
            let reduced = candidate / prime;
            if !reduced.is_multiple_of(MEM_ALIGN as u64) {
                break;
            }
            let (anchor, far) = pick_pair_in_span(low, reduced, usable_span);
            if far >= usable_span {
                break;
            }
            match check_pair(blk, anchor, far, block_buf, scratch)? {
                PairOutcome::Wrapped { .. } => candidate = reduced,
                PairOutcome::Ok | PairOutcome::BlackholeOrBad => break,
            }
        }
    }

    Ok(candidate.min(upper_clamp))
}

/// Keeps pair offsets inside `[0, usable_span)` while staying near `low` on controllers
/// that protect low LBAs before wrapping higher ones.
fn pick_pair_in_span(low: u64, delta: u64, usable_span: u64) -> (u64, u64) {
    if low.saturating_add(delta) < usable_span {
        (low, low + delta)
    } else if low >= delta {
        (low - delta, low)
    } else {
        (0, delta)
    }
}

fn refine_wrap_candidate(current: u64, modulus_hint: u64) -> u64 {
    if modulus_hint == 0 {
        return current;
    }
    let g = gcd(current, modulus_hint);
    if g >= MEM_ALIGN as u64 {
        g
    } else {
        current.min(modulus_hint)
    }
}

fn check_pair(
    blk: &BlockDevice,
    anchor: u64,
    far: u64,
    block_buf: &mut AlignedBuffer,
    scratch: &mut AlignedBuffer,
) -> Result<PairOutcome> {
    let step_id = generate_run_id()?;
    fill_probe_block(block_buf.as_mut_slice(), step_id, anchor);
    write_direct_exact(&blk.file, anchor, block_buf, MEM_ALIGN, blk.logical_sector)?;
    fill_probe_block(block_buf.as_mut_slice(), step_id, far);
    write_direct_exact(&blk.file, far, block_buf, MEM_ALIGN, blk.logical_sector)?;
    blk.flush_and_invalidate()?;

    read_direct_exact(
        &blk.file,
        anchor,
        block_buf,
        scratch,
        MEM_ALIGN,
        blk.logical_sector,
    )?;
    match verify_probe_block(block_buf.as_slice(), step_id, anchor) {
        BlockCheck::Wrapped { found_offset } => {
            return Ok(PairOutcome::Wrapped {
                modulus_hint: found_offset.abs_diff(anchor),
            });
        }
        BlockCheck::Mismatch => return Ok(PairOutcome::BlackholeOrBad),
        BlockCheck::Ok => {}
    }

    read_direct_exact(
        &blk.file,
        far,
        block_buf,
        scratch,
        MEM_ALIGN,
        blk.logical_sector,
    )?;
    match verify_probe_block(block_buf.as_slice(), step_id, far) {
        BlockCheck::Ok => Ok(PairOutcome::Ok),
        BlockCheck::Wrapped { found_offset } => Ok(PairOutcome::Wrapped {
            modulus_hint: far.abs_diff(found_offset),
        }),
        BlockCheck::Mismatch => Ok(PairOutcome::BlackholeOrBad),
    }
}

fn gcd(mut a: u64, mut b: u64) -> u64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

fn probe_full(
    blk: &BlockDevice,
    run_id: u64,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<ProbeReport> {
    let total_bytes = blk.aligned_drive_size();
    let logical_sector = blk.logical_sector;

    // Pass 1: Double-buffered full-media PRNG write
    reporter.stage(
        "probe_write",
        "Writing full-capacity LBA-tagged PRNG stream directly to flash (O_DIRECT)...",
    );

    let buf_a = AlignedBuffer::new(CHUNK_SIZE)?;
    let buf_b = AlignedBuffer::new(CHUNK_SIZE)?;
    let (full_tx, full_rx) = sync_channel::<(AlignedBuffer, u64, usize)>(2);
    let (empty_tx, empty_rx) = sync_channel::<AlignedBuffer>(2);
    let prod_cancel = cancel.clone();

    empty_tx.send(buf_a).unwrap();
    empty_tx.send(buf_b).unwrap();

    std::thread::scope(|scope| -> Result<()> {
        let producer = scope.spawn(move || -> Result<()> {
            let mut offset = 0u64;
            while offset < total_bytes {
                prod_cancel.check()?;
                let Ok(mut buf) = empty_rx.recv() else {
                    break;
                };
                prod_cancel.check()?;
                let chunk_len = (total_bytes - offset).min(CHUNK_SIZE as u64) as usize;
                fill_probe_chunk(&mut buf.as_mut_slice()[..chunk_len], run_id, offset);
                if full_tx.send((buf, offset, chunk_len)).is_err() {
                    break;
                }
                offset += chunk_len as u64;
            }
            drop(full_tx);
            Ok(())
        });

        let mut write_pb = reporter.progress("probe_write", "FullW ", total_bytes);
        let mut write_err: Option<anyhow::Error> = None;

        while let Ok((mut buf, offset, chunk_len)) = full_rx.recv() {
            if cancel.is_cancelled() {
                write_err = Some(CancelledError.into());
                break;
            }
            if let Err(e) =
                write_direct_exact(&blk.file, offset, &mut buf, chunk_len, logical_sector)
            {
                write_err = Some(e);
                break;
            }
            write_pb.inc(chunk_len as u64);
            let _ = empty_tx.send(buf);
        }

        drop(full_rx);
        drop(empty_tx);

        let prod_res = producer
            .join()
            .map_err(|_| anyhow::anyhow!("Probe generator thread panicked"))?;

        if let Some(err) = write_err {
            write_pb.abandon();
            return Err(err);
        }
        if let Err(err) = prod_res {
            write_pb.abandon();
            return Err(err);
        }

        write_pb.finish("Full write pass complete");
        Ok(())
    })?;

    cancel.check()?;
    reporter.stage("flush", "Flushing write queue and invalidating kernel buffers...");
    blk.flush_and_invalidate()?;

    // Pass 2: Full-media O_DIRECT read-back verification
    reporter.stage(
        "probe_verify",
        "Verifying every block straight off flash (O_DIRECT read-back)...",
    );

    let mut read_buf = AlignedBuffer::new(CHUNK_SIZE)?;
    let mut scratch = AlignedBuffer::new(MEM_ALIGN)?;
    let mut verify_pb = reporter.progress("probe_verify", "FullR ", total_bytes);

    let mut offset = 0u64;
    let mut stats = ProbeStats::default();

    while offset < total_bytes {
        if cancel.is_cancelled() {
            verify_pb.abandon();
            return Err(CancelledError.into());
        }

        let chunk_len = (total_bytes - offset).min(CHUNK_SIZE as u64) as usize;
        if let Err(e) = read_direct_exact(
            &blk.file,
            offset,
            &mut read_buf,
            &mut scratch,
            chunk_len,
            logical_sector,
        ) {
            verify_pb.abandon();
            return Err(e);
        }

        let slice = &read_buf.as_slice()[..chunk_len];
        let mut pos = 0usize;
        while pos < chunk_len {
            let block_len = (chunk_len - pos).min(MEM_ALIGN);
            let block_off = offset + pos as u64;
            stats.record(
                block_off,
                verify_probe_block(&slice[pos..pos + block_len], run_id, block_off),
            );
            pos += block_len;
        }

        offset += chunk_len as u64;
        verify_pb.inc(chunk_len as u64);
    }
    verify_pb.finish("Full verification complete");

    let (verdict, usable_bytes, note) = if stats.bad_blocks == 0 {
        (
            ProbeVerdict::GenuineFull,
            blk.drive_size,
            Some("Every sector passed full-capacity write and O_DIRECT read-back.".into()),
        )
    } else if stats.wrap_evidence.is_some() {
        (
            ProbeVerdict::FakeWrapAround,
            stats.first_bad_offset.unwrap_or(0),
            Some("Counterfeit wrap-around/remapping detected during full-capacity pass.".into()),
        )
    } else {
        (
            ProbeVerdict::FakeOrBadBlocks,
            stats.first_bad_offset.unwrap_or(0),
            Some("Unmapped capacity or bad NAND blocks detected during full-capacity pass.".into()),
        )
    };

    Ok(ProbeReport {
        mode: "full".into(),
        verdict,
        reported_bytes: blk.drive_size,
        usable_bytes,
        checked_blocks: stats.checked_blocks,
        bad_blocks: stats.bad_blocks,
        first_bad_offset: stats.first_bad_offset,
        wrap_evidence: stats.wrap_evidence,
        note,
    })
}

fn fill_probe_chunk(chunk: &mut [u8], run_id: u64, base_offset: u64) {
    let mut pos = 0usize;
    while pos < chunk.len() {
        let block_len = (chunk.len() - pos).min(MEM_ALIGN);
        fill_probe_block(
            &mut chunk[pos..pos + block_len],
            run_id,
            base_offset + pos as u64,
        );
        pos += block_len;
    }
}

fn fill_probe_block(block: &mut [u8], run_id: u64, byte_offset: u64) {
    debug_assert!(block.len() >= 32 && block.len().is_multiple_of(8));
    block[0..8].copy_from_slice(&PROBE_MAGIC.to_le_bytes());
    block[8..16].copy_from_slice(&run_id.to_le_bytes());
    block[16..24].copy_from_slice(&byte_offset.to_le_bytes());
    block[24..32].copy_from_slice(&header_tag(run_id, byte_offset).to_le_bytes());

    let mut state = initial_prng_state(run_id, byte_offset);
    for word in block[32..].as_chunks_mut::<8>().0 {
        *word = splitmix64(&mut state).to_le_bytes();
    }
}

fn verify_probe_block(block: &[u8], run_id: u64, expected_offset: u64) -> BlockCheck {
    if block.len() < 32 || !block.len().is_multiple_of(8) {
        return BlockCheck::Mismatch;
    }

    let magic = u64::from_le_bytes(block[0..8].try_into().unwrap());
    let found_run_id = u64::from_le_bytes(block[8..16].try_into().unwrap());
    let found_offset = u64::from_le_bytes(block[16..24].try_into().unwrap());
    let found_check = u64::from_le_bytes(block[24..32].try_into().unwrap());

    if magic != PROBE_MAGIC
        || found_run_id != run_id
        || found_check != header_tag(run_id, found_offset)
    {
        return BlockCheck::Mismatch;
    }

    if found_offset != expected_offset {
        return BlockCheck::Wrapped { found_offset };
    }

    let mut state = initial_prng_state(run_id, expected_offset);
    for &word in block[32..].as_chunks::<8>().0 {
        if u64::from_le_bytes(word) != splitmix64(&mut state) {
            return BlockCheck::Mismatch;
        }
    }

    BlockCheck::Ok
}

#[inline]
fn header_tag(run_id: u64, byte_offset: u64) -> u64 {
    let mut s =
        PROBE_MAGIC ^ run_id.rotate_left(17) ^ byte_offset.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    splitmix64(&mut s)
}

#[inline]
fn initial_prng_state(run_id: u64, byte_offset: u64) -> u64 {
    run_id ^ byte_offset.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xBF58_476D_1CE4_E5B9
}

#[inline]
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn generate_run_id() -> Result<u64> {
    let mut bytes = [0u8; 8];
    fill_random(&mut bytes)?;
    Ok(u64::from_ne_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_block_verifies_ok_wrap_and_corruption() {
        let mut blk = vec![0u8; MEM_ALIGN];
        let run_id = 0xCAFE_BABE_1234_5678;
        fill_probe_block(&mut blk, run_id, 4096 * 10);

        assert!(matches!(
            verify_probe_block(&blk, run_id, 4096 * 10),
            BlockCheck::Ok
        ));
        assert!(matches!(
            verify_probe_block(&blk, run_id, 0),
            BlockCheck::Wrapped { found_offset: 40960 }
        ));

        blk[100] ^= 0x01;
        assert!(matches!(
            verify_probe_block(&blk, run_id, 4096 * 10),
            BlockCheck::Mismatch
        ));
    }

    #[test]
    fn refine_wrap_candidate_preserves_non_power_of_two_moduli() {
        let m20 = 20 * 1024 * 1024;
        assert_eq!(refine_wrap_candidate(240 * 1024 * 1024, m20), m20);
        assert_eq!(
            refine_wrap_candidate(224 * 1024 * 1024, 32 * 1024 * 1024),
            32 * 1024 * 1024
        );
    }

    #[test]
    fn pick_pair_keeps_offsets_in_span() {
        assert_eq!(pick_pair_in_span(128, 64, 256), (128, 192));
        assert_eq!(pick_pair_in_span(200, 64, 256), (136, 200));
        assert_eq!(pick_pair_in_span(32, 64, 256), (32, 96));
    }
}
