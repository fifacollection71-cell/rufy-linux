use crate::cancel::{CancelToken, CancelledError};
use crate::events::Reporter;
use anyhow::{Context, Result, bail};
use flate2::read::MultiGzDecoder;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::path::Path;
use xz2::read::XzDecoder;

const HASH_BUF_SIZE: usize = 1024 * 1024; // 1 MiB sequential read buffer for pre-flight SHA-256

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Compression {
    #[default]
    None,
    Gzip,
    Xz,
    Zstd,
}

impl Compression {
    pub fn as_str(&self) -> &'static str {
        match self {
            Compression::None => "none",
            Compression::Gzip => "gzip",
            Compression::Xz => "xz",
            Compression::Zstd => "zstd",
        }
    }

    pub fn is_compressed(&self) -> bool {
        !matches!(self, Compression::None)
    }
}

/// Detects image compression strictly from file magic bytes and rewinds `file` to byte 0.
pub fn detect_compression(file: &mut File) -> Result<Compression> {
    file.seek(SeekFrom::Start(0))?;
    let mut magic = [0u8; 6];
    let n = read_chunk_or_eof(file, &mut magic)?;
    file.seek(SeekFrom::Start(0))?;

    if n >= 6 && &magic[..6] == b"\xFD7zXZ\x00" {
        Ok(Compression::Xz)
    } else if n >= 4 && magic[..4] == [0x28, 0xB5, 0x2F, 0xFD] {
        Ok(Compression::Zstd)
    } else if n >= 2 && magic[..2] == [0x1F, 0x8B] {
        Ok(Compression::Gzip)
    } else {
        Ok(Compression::None)
    }
}

/// Wraps a reader positioned at byte 0 in a streaming decompressor matching `compression`.
pub fn open_decompressor<'a, R: Read + 'a>(
    reader: R,
    compression: Compression,
) -> Result<Box<dyn Read + 'a>> {
    match compression {
        Compression::None => Ok(Box::new(reader)),
        Compression::Gzip => Ok(Box::new(MultiGzDecoder::new(reader))),
        Compression::Xz => Ok(Box::new(XzDecoder::new_multi_decoder(reader))),
        Compression::Zstd => {
            let dec = zstd::stream::read::Decoder::new(reader)
                .context("Failed to initialize zstd decompressor")?;
            Ok(Box::new(dec))
        }
    }
}

/// Reads up to `buf.len()` bytes, looping across short reads and `EINTR` until full or EOF.
pub fn read_chunk_or_eof(reader: &mut dyn Read, buf: &mut [u8]) -> Result<usize> {
    let mut filled = 0usize;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e).context("Failed reading image stream"),
        }
    }
    Ok(filled)
}

/// Reads up to `max_bytes` from the start of the (optionally decompressed) image and rewinds `file`.
pub fn read_header_prefix(
    file: &mut File,
    compression: Compression,
    max_bytes: usize,
) -> Result<Vec<u8>> {
    file.seek(SeekFrom::Start(0))?;
    let mut buf = vec![0u8; max_bytes];
    let n = {
        let mut dec = open_decompressor(&mut *file, compression)?;
        read_chunk_or_eof(&mut *dec, &mut buf)?
    };
    buf.truncate(n);
    file.seek(SeekFrom::Start(0))?;
    Ok(buf)
}

/// Normalizes and validates a 64-character hexadecimal SHA-256 digest (accepts optional `sha256:` prefix).
pub fn normalize_sha256(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .unwrap_or(trimmed)
        .trim();

    if stripped.len() != 64 || !stripped.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!(
            "Invalid SHA-256 digest '{}' (expected 64 hexadecimal characters).",
            raw.trim()
        );
    }
    Ok(stripped.to_ascii_lowercase())
}

/// Parses GNU `sha256sum`, BSD `SHA256 (file) = hex`, or bare single-digest files.
pub fn parse_sha256_file(contents: &str, target_filename: Option<&str>) -> Result<String> {
    let target_base = target_filename.and_then(|n| Path::new(n).file_name()?.to_str());
    let mut entries: Vec<(String, Option<String>)> = Vec::new();

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        // BSD format: SHA256 (filename) = <64-hex>
        if let Some(rest) = line.strip_prefix("SHA256")
            && let Some(paren_start) = rest.find('(')
            && let Some(paren_end) = rest[paren_start + 1..].rfind(')')
        {
            let name = rest[paren_start + 1..paren_start + 1 + paren_end].trim();
            let after = rest[paren_start + 1 + paren_end + 1..].trim();
            if let Some(hex_raw) = after.strip_prefix('=') {
                let digest = normalize_sha256(hex_raw)?;
                entries.push((digest, Some(name.to_string())));
                continue;
            }
        }

        // Bare 64-hex digest on its own line
        if line.len() == 64 && line.bytes().all(|b| b.is_ascii_hexdigit()) {
            entries.push((line.to_ascii_lowercase(), None));
            continue;
        }

        // GNU sha256sum format: <64-hex>  filename  or  <64-hex> *filename
        let mut split = line.splitn(2, char::is_whitespace);
        if let (Some(first), Some(rest)) = (split.next(), split.next())
            && let Ok(digest) = normalize_sha256(first)
        {
            let name = rest.trim_start().trim_start_matches('*').trim();
            let fname = if name.is_empty() {
                None
            } else {
                Some(name.to_string())
            };
            entries.push((digest, fname));
        }
    }

    if entries.is_empty() {
        bail!("No valid SHA-256 entries found in checksum file.");
    }

    // Prefer exact or basename match when target filename is known
    if let Some(target_name) = target_filename {
        for (digest, name_opt) in &entries {
            if let Some(name) = name_opt {
                let entry_base = Path::new(name).file_name().and_then(|s| s.to_str());
                if name == target_name || (target_base.is_some() && entry_base == target_base) {
                    return Ok(digest.clone());
                }
            }
        }
    }

    if entries.len() == 1 && (entries[0].1.is_none() || target_filename.is_none()) {
        return Ok(entries[0].0.clone());
    }

    bail!(
        "Checksum file contains {} entries, none matching '{}'.",
        entries.len(),
        target_filename.unwrap_or("<image>")
    )
}

pub fn load_expected_sha256(
    sha256_arg: Option<&str>,
    sha256_file: Option<&Path>,
    image_path: &Path,
) -> Result<Option<String>> {
    if sha256_arg.is_some() && sha256_file.is_some() {
        bail!("Pass either --sha256 or --sha256-file, not both.");
    }
    if let Some(raw) = sha256_arg {
        return Ok(Some(normalize_sha256(raw)?));
    }
    if let Some(path) = sha256_file {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("Failed reading checksum file: {}", path.display()))?;
        let fname = image_path.file_name().and_then(|s| s.to_str());
        return Ok(Some(parse_sha256_file(&text, fname)?));
    }
    Ok(None)
}

/// Computes SHA-256 over the raw source file on disk before touching the target USB drive,
/// verifying it against `expected_hex`, and rewinds `file` to byte 0.
pub fn verify_source_file_sha256(
    file: &mut File,
    expected_hex: &str,
    reporter: &Reporter,
    cancel: &CancelToken,
) -> Result<String> {
    let expected = normalize_sha256(expected_hex)?;
    let total_size = file
        .metadata()
        .context("Failed to stat source image for checksum")?
        .len();
    file.seek(SeekFrom::Start(0))?;

    reporter.stage(
        "checksum",
        "Verifying source image SHA-256 before writing to flash...",
    );
    let mut pb = reporter.progress("checksum", "Hash  ", total_size);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUF_SIZE];

    loop {
        if cancel.is_cancelled() {
            pb.abandon();
            return Err(CancelledError.into());
        }
        let n = match read_chunk_or_eof(file, &mut buf) {
            Ok(n) => n,
            Err(e) => {
                pb.abandon();
                return Err(e);
            }
        };
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        pb.inc(n as u64);
    }
    pb.finish("Source SHA-256 verified");
    file.seek(SeekFrom::Start(0))?;

    let actual = crate::util::to_hex(&hasher.finalize());
    if actual != expected {
        bail!(
            "SOURCE CHECKSUM MISMATCH — refusing to wipe USB drive!\n  Expected: {expected}\n  Actual  : {actual}"
        );
    }
    Ok(actual)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression as GzLevel;
    use flate2::write::GzEncoder;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};
    use xz2::write::XzEncoder;

    fn temp_path(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("rufy_linux_img_{name}_{nanos}"))
    }

    #[test]
    fn detects_and_decompresses_gzip_xz_zstd() {
        let payload: Vec<u8> = (0..(48 * 1024)).map(|i| (i % 251) as u8).collect();

        // Gzip
        let gz_path = temp_path("test.img.gz");
        {
            let f = File::create(&gz_path).unwrap();
            let mut enc = GzEncoder::new(f, GzLevel::fast());
            enc.write_all(&payload).unwrap();
            enc.finish().unwrap();
        }
        let mut f = File::open(&gz_path).unwrap();
        assert_eq!(detect_compression(&mut f).unwrap(), Compression::Gzip);
        assert_eq!(
            read_header_prefix(&mut f, Compression::Gzip, payload.len()).unwrap(),
            payload
        );
        let _ = std::fs::remove_file(&gz_path);

        // Xz
        let xz_path = temp_path("test.img.xz");
        {
            let f = File::create(&xz_path).unwrap();
            let mut enc = XzEncoder::new(f, 1);
            enc.write_all(&payload).unwrap();
            enc.finish().unwrap();
        }
        let mut f = File::open(&xz_path).unwrap();
        assert_eq!(detect_compression(&mut f).unwrap(), Compression::Xz);
        assert_eq!(
            read_header_prefix(&mut f, Compression::Xz, payload.len()).unwrap(),
            payload
        );
        let _ = std::fs::remove_file(&xz_path);

        // Zstd
        let zst_path = temp_path("test.img.zst");
        {
            let f = File::create(&zst_path).unwrap();
            let mut enc = zstd::stream::write::Encoder::new(f, 1).unwrap();
            enc.write_all(&payload).unwrap();
            enc.finish().unwrap();
        }
        let mut f = File::open(&zst_path).unwrap();
        assert_eq!(detect_compression(&mut f).unwrap(), Compression::Zstd);
        assert_eq!(
            read_header_prefix(&mut f, Compression::Zstd, payload.len()).unwrap(),
            payload
        );
        let _ = std::fs::remove_file(&zst_path);
    }

    #[test]
    fn rejects_truncated_compressed_stream() {
        let payload: Vec<u8> = (0..(48 * 1024)).map(|i| (i % 199) as u8).collect();
        let gz_path = temp_path("corrupt.img.gz");
        let compressed = {
            let mut enc = GzEncoder::new(Vec::new(), GzLevel::fast());
            enc.write_all(&payload).unwrap();
            enc.finish().unwrap()
        };
        // Truncate stream before gzip CRC32 trailer
        let trunc_len = compressed.len() / 2;
        std::fs::write(&gz_path, &compressed[..trunc_len]).unwrap();

        let mut f = File::open(&gz_path).unwrap();
        assert_eq!(detect_compression(&mut f).unwrap(), Compression::Gzip);
        let mut dec = open_decompressor(&mut f, Compression::Gzip).unwrap();
        let mut out = vec![0u8; 64 * 1024];
        assert!(read_chunk_or_eof(&mut *dec, &mut out).is_err());
        let _ = std::fs::remove_file(&gz_path);
    }

    #[test]
    fn parses_gnu_bsd_and_bare_sha256_files() {
        let hex_a = "a".repeat(64);
        let hex_b = "b".repeat(64);

        let gnu = format!("{hex_a}  other.iso\n{hex_b} *ubuntu-26.04.iso.xz\n");
        assert_eq!(
            parse_sha256_file(&gnu, Some("ubuntu-26.04.iso.xz")).unwrap(),
            hex_b
        );
        assert!(parse_sha256_file(&gnu, Some("missing.iso")).is_err());

        let bsd = format!("SHA256 (cachyos.iso) = {}\n", hex_a.to_uppercase());
        assert_eq!(parse_sha256_file(&bsd, Some("cachyos.iso")).unwrap(), hex_a);

        assert_eq!(parse_sha256_file(&hex_a, Some("any.iso")).unwrap(), hex_a);
        assert_eq!(
            normalize_sha256(&format!("sha256:{}", hex_b.to_uppercase())).unwrap(),
            hex_b
        );
        assert!(normalize_sha256("not-a-hash").is_err());
    }
}
