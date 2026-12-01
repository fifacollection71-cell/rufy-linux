use anyhow::{Context, Result, bail};
use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::fs::File;
use std::io::ErrorKind;
use std::os::unix::fs::FileExt;
use std::ptr::NonNull;

pub const MEM_ALIGN: usize = 4096;
pub const CHUNK_SIZE: usize = 4 * 1024 * 1024; // 4 MiB (multiple of 4096)

pub struct AlignedBuffer {
    ptr: NonNull<u8>,
    len: usize,
    layout: Layout,
}

// SAFETY: AlignedBuffer uniquely owns its heap allocation with no interior mutability.
unsafe impl Send for AlignedBuffer {}

impl AlignedBuffer {
    pub fn new(len: usize) -> Result<Self> {
        if len == 0 || !len.is_multiple_of(MEM_ALIGN) {
            bail!("AlignedBuffer size must be a non-zero multiple of {MEM_ALIGN}");
        }
        let layout = Layout::from_size_align(len, MEM_ALIGN)?;
        // SAFETY: layout has non-zero size and power-of-two alignment.
        let raw = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(raw).ok_or_else(|| anyhow::anyhow!("Aligned allocation failed"))?;
        Ok(Self { ptr, len, layout })
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: ptr is valid, aligned, and initialized for `len` bytes.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: exclusive &mut self guarantees no aliasing.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    pub fn clear(&mut self) {
        self.as_mut_slice().fill(0);
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        // SAFETY: ptr was allocated with self.layout via alloc_zeroed.
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) };
    }
}

#[inline]
pub fn align_up(value: u64, align: u64) -> u64 {
    debug_assert!(align.is_power_of_two());
    (value + align - 1) & !(align - 1)
}

fn check_aligned_request(
    op: &str,
    offset: u64,
    buf_len: usize,
    total_len: usize,
    logical_sector: usize,
) -> Result<()> {
    let sec = logical_sector as u64;
    if !offset.is_multiple_of(sec) || !total_len.is_multiple_of(logical_sector) || total_len > buf_len
    {
        bail!(
            "Unaligned direct {op} request (offset={offset}, len={total_len}, sector={logical_sector})"
        );
    }
    Ok(())
}

/// Writes `total_len` bytes from `buf[..total_len]` at `offset` via `pwrite64`.
/// Shifts remaining bytes back to index 0 after any partial sector-aligned transfer
/// so the DMA pointer stays 4096-byte aligned.
pub fn write_direct_exact(
    dev: &File,
    mut offset: u64,
    buf: &mut AlignedBuffer,
    total_len: usize,
    logical_sector: usize,
) -> Result<()> {
    check_aligned_request("write", offset, buf.len(), total_len, logical_sector)?;

    let mut remaining = total_len;
    while remaining > 0 {
        match dev.write_at(&buf.as_slice()[..remaining], offset) {
            Ok(0) => bail!("Unexpected 0-byte direct write — USB device may have disconnected"),
            Ok(n) if n == remaining => return Ok(()),
            Ok(n) => {
                if !n.is_multiple_of(logical_sector) {
                    bail!(
                        "Unaligned partial direct write ({n} bytes, logical sector {logical_sector})"
                    );
                }
                buf.as_mut_slice().copy_within(n..remaining, 0);
                offset += n as u64;
                remaining -= n;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(e).with_context(|| {
                    format!("Direct write failed at offset {offset} ({remaining} bytes remaining)")
                });
            }
        }
    }
    Ok(())
}

fn read_sector_chunk(
    dev: &File,
    dst: &mut [u8],
    cur_offset: u64,
    logical_sector: usize,
) -> Result<usize> {
    loop {
        match dev.read_at(dst, cur_offset) {
            Ok(0) => bail!("Unexpected EOF during direct read-back at offset {cur_offset}"),
            Ok(n) => {
                if !n.is_multiple_of(logical_sector) {
                    bail!(
                        "Unaligned partial direct read ({n} bytes, logical sector {logical_sector})"
                    );
                }
                return Ok(n);
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("Direct read-back failed at offset {cur_offset}"));
            }
        }
    }
}

/// Reads `total_len` bytes into `buf[..total_len]` from `offset` via `pread64`.
/// Preserves 4096-byte memory alignment across partial sector-aligned reads via `scratch`.
pub fn read_direct_exact(
    dev: &File,
    offset: u64,
    buf: &mut AlignedBuffer,
    scratch: &mut AlignedBuffer,
    total_len: usize,
    logical_sector: usize,
) -> Result<()> {
    check_aligned_request("read", offset, buf.len(), total_len, logical_sector)?;

    let mut done = 0usize;
    while done < total_len {
        let cur_offset = offset + done as u64;
        if done.is_multiple_of(MEM_ALIGN) {
            done += read_sector_chunk(
                dev,
                &mut buf.as_mut_slice()[done..total_len],
                cur_offset,
                logical_sector,
            )?;
        } else {
            let step = (MEM_ALIGN - (done % MEM_ALIGN))
                .min(total_len - done)
                .min(scratch.len());
            let n = read_sector_chunk(
                dev,
                &mut scratch.as_mut_slice()[..step],
                cur_offset,
                logical_sector,
            )?;
            buf.as_mut_slice()[done..done + n].copy_from_slice(&scratch.as_slice()[..n]);
            done += n;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_alignment_and_validation() {
        assert!(AlignedBuffer::new(0).is_err());
        assert!(AlignedBuffer::new(512).is_err());
        let buf = AlignedBuffer::new(MEM_ALIGN * 2).unwrap();
        assert_eq!(buf.len(), 8192);
        assert_eq!(buf.as_slice().as_ptr() as usize % MEM_ALIGN, 0);
    }

    #[test]
    fn align_up_sectors() {
        assert_eq!(align_up(0, 512), 0);
        assert_eq!(align_up(1, 512), 512);
        assert_eq!(align_up(2048, 512), 2048);
        assert_eq!(align_up(2048, 4096), 4096);
    }
}
