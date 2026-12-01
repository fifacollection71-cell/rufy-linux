use crate::cancel::{CancelToken, CancelledError};
use anyhow::{Context, Result, bail};
use std::ffi::CString;
use std::fmt::Write as _;
use std::io::{ErrorKind, Read};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if (c & 1) != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

/// Formats a byte slice as lowercase hexadecimal with a single allocation.
#[inline]
pub(crate) fn to_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

/// Fills `buf` from the kernel `getrandom(2)` CSPRNG, retrying across `EINTR`.
pub(crate) fn fill_random(buf: &mut [u8]) -> Result<()> {
    let mut filled = 0usize;
    while filled < buf.len() {
        // SAFETY: passing valid mutable slice pointer and remaining byte length to Linux getrandom(2).
        let rc = unsafe {
            libc::getrandom(
                buf[filled..].as_mut_ptr().cast::<libc::c_void>(),
                buf.len() - filled,
                0,
            )
        };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            return Err(err).context("getrandom(2) failed");
        }
        filled += rc as usize;
    }
    Ok(())
}

/// Creates a uniquely named temporary directory inside `std::env::temp_dir()`.
pub(crate) fn create_temp_dir(prefix: &str) -> Result<PathBuf> {
    let mut rnd = [0u8; 8];
    fill_random(&mut rnd)?;
    let suffix = u64::from_ne_bytes(rnd);
    let dir = std::env::temp_dir().join(format!("rufy_linux_{prefix}_{suffix:016x}"));
    std::fs::create_dir(&dir)
        .with_context(|| format!("Failed creating temp directory {}", dir.display()))?;
    Ok(dir)
}

/// Generates a random RFC 4122 UUIDv4 encoded in GPT mixed-endian byte order.
pub(crate) fn generate_v4_guid_mixed_endian() -> Result<[u8; 16]> {
    let mut g = [0u8; 16];
    fill_random(&mut g)?;
    g[7] = (g[7] & 0x0F) | 0x40;
    g[8] = (g[8] & 0x3F) | 0x80;
    Ok(g)
}

/// Incrementally updates an IEEE 802.3 CRC-32 checksum over `data`.
#[inline]
pub(crate) fn crc32_update(crc: u32, data: &[u8]) -> u32 {
    let mut state = !crc;
    for &b in data {
        state = CRC32_TABLE[((state ^ b as u32) & 0xFF) as usize] ^ (state >> 8);
    }
    !state
}

/// Computes IEEE 802.3 CRC-32 as specified by UEFI/GPT.
#[inline]
pub(crate) fn crc32(data: &[u8]) -> u32 {
    crc32_update(0, data)
}

/// Computes GPT Header CRC-32 with the checksum field (`[16..20]`) zeroed, without heap allocation.
pub(crate) fn gpt_header_crc32(hdr: &[u8]) -> u32 {
    let crc = crc32_update(0, &hdr[..16]);
    let crc = crc32_update(crc, &[0u8; 4]);
    crc32_update(crc, &hdr[20..])
}

pub(crate) fn write_utf16le_name(dst: &mut [u8], name: &str) {
    dst.fill(0);
    for (i, unit) in name.encode_utf16().take(dst.len() / 2).enumerate() {
        dst[i * 2..i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
    }
}

#[inline]
pub(crate) fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(buf[off..off + 4].try_into().unwrap())
}

#[inline]
pub(crate) fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes(buf[off..off + 8].try_into().unwrap())
}

#[inline]
pub(crate) fn write_u32_le(buf: &mut [u8], off: usize, val: u32) {
    buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
}

#[inline]
pub(crate) fn write_u64_le(buf: &mut [u8], off: usize, val: u64) {
    buf[off..off + 8].copy_from_slice(&val.to_le_bytes());
}

fn is_executable(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: c_path is a valid NUL-terminated path string.
    unsafe { libc::access(c_path.as_ptr(), libc::X_OK) == 0 }
}

/// Resolves an executable binary from explicit system paths first, then `PATH`.
pub(crate) fn find_executable(candidates: &[&str], missing_msg: &str) -> Result<PathBuf> {
    for c in candidates {
        let p = Path::new(c);
        if is_executable(p) {
            return Ok(p.to_path_buf());
        }
    }
    if let Ok(path_env) = std::env::var("PATH") {
        for c in candidates {
            if let Some(bin_name) = Path::new(c).file_name() {
                for dir in std::env::split_paths(&path_env) {
                    let p = dir.join(bin_name);
                    if is_executable(&p) {
                        return Ok(p);
                    }
                }
            }
        }
    }
    bail!("{missing_msg}")
}

/// Spawns `cmd` with stderr captured and polls `cancel` until exit.
pub(crate) fn run_command_cancellable(
    cmd: &mut Command,
    tool_label: &str,
    cancel: &CancelToken,
) -> Result<()> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .with_context(|| format!("Failed to spawn {tool_label}"))?;

    loop {
        if cancel.is_cancelled() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(CancelledError.into());
        }
        if let Some(status) = child
            .try_wait()
            .with_context(|| format!("Failed polling {tool_label}"))?
        {
            if !status.success() {
                let mut err_msg = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = stderr.read_to_string(&mut err_msg);
                }
                bail!(
                    "{tool_label} failed (exit {:?}): {}",
                    status.code(),
                    err_msg.trim()
                );
            }
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_ieee_and_to_hex() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(to_hex(&[0x0a, 0xff, 0x00]), "0aff00");
    }
}
