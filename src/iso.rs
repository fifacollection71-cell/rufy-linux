use crate::image::{self, Compression};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageKind {
    HybridLinuxIso,
    RawBootableImage,
    NonHybridIso,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IsoInfo {
    pub size: u64,
    #[serde(default)]
    pub compression: Compression,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncompressed_size: Option<u64>,
    pub volume_id: String,
    pub kind: ImageKind,
    pub has_iso9660: bool,
    #[serde(default)]
    pub has_udf: bool,
    pub has_mbr_boot_sig: bool,
    pub has_gpt_header: bool,
    pub has_el_torito: bool,
}

impl IsoInfo {
    pub fn is_raw_usb_bootable(&self) -> bool {
        matches!(self.kind, ImageKind::HybridLinuxIso | ImageKind::RawBootableImage)
    }

    pub fn supports_persistence(&self) -> bool {
        self.has_mbr_boot_sig || self.has_gpt_header
    }

    pub fn is_windows_iso_candidate(&self) -> bool {
        (self.has_iso9660 || self.has_udf) && !self.is_raw_usb_bootable()
    }

    pub fn summary_label(&self) -> &'static str {
        match self.kind {
            ImageKind::HybridLinuxIso => "YES (hybrid bootable Linux ISO)",
            ImageKind::RawBootableImage => "YES (raw bootable disk image — not ISO 9660)",
            ImageKind::NonHybridIso => {
                "NO (non-hybrid ISO — e.g. Windows or optical-only; use 'flash --windows' for Windows ISOs)"
            }
            ImageKind::Unknown => "NO (no MBR/GPT boot header or ISO 9660 signature detected)",
        }
    }
}

pub fn inspect_iso(path: &Path) -> Result<IsoInfo> {
    let mut file = File::open(path)
        .with_context(|| format!("Failed to open image file: {}", path.display()))?;
    inspect_file(&mut file)
}

pub fn inspect_file(file: &mut File) -> Result<IsoInfo> {
    let meta = file.metadata().context("Failed to stat image file descriptor")?;
    if !meta.file_type().is_file() {
        bail!("Image descriptor must refer to a regular file.");
    }

    let size = meta.len();
    let compression = image::detect_compression(file)?;
    let uncompressed_size = if compression.is_compressed() {
        None
    } else {
        Some(size)
    };

    let prefix = image::read_header_prefix(file, compression, 32 * 2048)?;
    if prefix.len() < 36 * 1024 {
        bail!(
            "Decompressed image is too small ({} bytes) to be a valid bootable image.",
            prefix.len()
        );
    }

    let has_mbr_boot_sig = prefix[510] == 0x55 && prefix[511] == 0xAA;
    let has_gpt_header = &prefix[512..520] == b"EFI PART";

    // Scan ISO 9660 Volume Descriptors + UDF Extended Area Descriptors (sectors 16..32)
    let mut has_iso9660 = false;
    let mut has_el_torito = false;
    let mut has_udf = false;
    let mut saw_iso_term = false;
    let mut volume_id = String::new();

    for sector in 16usize..32 {
        let offset = sector * 2048;
        if offset + 2048 > prefix.len() {
            break;
        }
        let vd = &prefix[offset..offset + 2048];
        let id = &vd[1..6];

        if !saw_iso_term && id == b"CD001" {
            match vd[0] {
                0x01 => {
                    has_iso9660 = true;
                    volume_id = String::from_utf8_lossy(&vd[40..72])
                        .trim_matches(|c: char| c == ' ' || c == '\0')
                        .to_string();
                }
                0x00 => {
                    if &vd[7..30] == b"EL TORITO SPECIFICATION" {
                        has_el_torito = true;
                    }
                }
                0xFF => saw_iso_term = true,
                _ => continue,
            }
        } else if id == b"NSR02" || id == b"NSR03" {
            has_udf = true;
        } else if id != b"BEA01" && id != b"BOOT2" {
            // Stops on TEA01 or any unknown Extended Area descriptor
            break;
        }
    }

    if !has_iso9660 {
        volume_id = if has_udf {
            "<UDF image>".to_string()
        } else {
            "<raw disk image>".to_string()
        };
    }

    let bootable_header = has_mbr_boot_sig || has_gpt_header;
    let kind = match (has_iso9660 || has_udf, bootable_header) {
        (true, true) => ImageKind::HybridLinuxIso,
        (false, true) => ImageKind::RawBootableImage,
        (true, false) => ImageKind::NonHybridIso,
        (false, false) => ImageKind::Unknown,
    };

    Ok(IsoInfo {
        size,
        compression,
        uncompressed_size,
        volume_id,
        kind,
        has_iso9660,
        has_udf,
        has_mbr_boot_sig,
        has_gpt_header,
        has_el_torito,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_image_path(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("rufy_linux_{name}_{nanos}.iso"))
    }

    #[test]
    fn detects_hybrid_iso_with_joliet_before_el_torito() {
        let path = temp_image_path("hybrid");
        let mut buf = vec![0u8; 40 * 2048];
        buf[510] = 0x55;
        buf[511] = 0xAA;
        buf[512..520].copy_from_slice(b"EFI PART");

        let pvd = 16 * 2048;
        buf[pvd] = 0x01;
        buf[pvd + 1..pvd + 6].copy_from_slice(b"CD001");
        buf[pvd + 40..pvd + 50].copy_from_slice(b"TEST_LINUX");

        let svd = 17 * 2048;
        buf[svd] = 0x02;
        buf[svd + 1..svd + 6].copy_from_slice(b"CD001");

        let brvd = 18 * 2048;
        buf[brvd] = 0x00;
        buf[brvd + 1..brvd + 6].copy_from_slice(b"CD001");
        buf[brvd + 7..brvd + 30].copy_from_slice(b"EL TORITO SPECIFICATION");

        let term = 19 * 2048;
        buf[term] = 0xFF;
        buf[term + 1..term + 6].copy_from_slice(b"CD001");

        File::create(&path).unwrap().write_all(&buf).unwrap();
        let info = inspect_iso(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(info.kind, ImageKind::HybridLinuxIso);
        assert_eq!(info.volume_id, "TEST_LINUX");
        assert!(info.has_el_torito);
        assert!(info.is_raw_usb_bootable());
    }

    #[test]
    fn detects_non_hybrid_and_raw_images() {
        let non_hybrid = temp_image_path("nonhybrid");
        let mut buf = vec![0u8; 32 * 2048];
        let pvd = 16 * 2048;
        buf[pvd] = 0x01;
        buf[pvd + 1..pvd + 6].copy_from_slice(b"CD001");
        buf[pvd + 40..pvd + 47].copy_from_slice(b"WIN_ISO");
        File::create(&non_hybrid).unwrap().write_all(&buf).unwrap();
        let info = inspect_iso(&non_hybrid).unwrap();
        let _ = std::fs::remove_file(&non_hybrid);
        assert_eq!(info.kind, ImageKind::NonHybridIso);
        assert!(!info.is_raw_usb_bootable());

        let raw = temp_image_path("raw");
        let mut raw_buf = vec![0u8; 32 * 2048];
        raw_buf[510] = 0x55;
        raw_buf[511] = 0xAA;
        File::create(&raw).unwrap().write_all(&raw_buf).unwrap();
        let raw_info = inspect_iso(&raw).unwrap();
        let _ = std::fs::remove_file(&raw);
        assert_eq!(raw_info.kind, ImageKind::RawBootableImage);
        assert!(raw_info.is_raw_usb_bootable());
    }

    #[test]
    fn detects_udf_windows_bridge_iso() {
        let path = temp_image_path("win_udf");
        let mut buf = vec![0u8; 32 * 2048];
        let pvd = 16 * 2048;
        buf[pvd] = 0x01;
        buf[pvd + 1..pvd + 6].copy_from_slice(b"CD001");
        buf[pvd + 40..pvd + 47].copy_from_slice(b"WIN11_X");

        let term = 17 * 2048;
        buf[term] = 0xFF;
        buf[term + 1..term + 6].copy_from_slice(b"CD001");

        buf[18 * 2048 + 1..18 * 2048 + 6].copy_from_slice(b"BEA01");
        buf[19 * 2048 + 1..19 * 2048 + 6].copy_from_slice(b"NSR02");
        buf[20 * 2048 + 1..20 * 2048 + 6].copy_from_slice(b"TEA01");

        File::create(&path).unwrap().write_all(&buf).unwrap();
        let info = inspect_iso(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(info.kind, ImageKind::NonHybridIso);
        assert!(info.has_iso9660);
        assert!(info.has_udf);
        assert!(info.is_windows_iso_candidate());
        assert_eq!(info.volume_id, "WIN11_X");
    }
}
