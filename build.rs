use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=assets/uefi-ntfs.img");
    println!("cargo:rerun-if-env-changed=RUFY_LINUX_NO_EMBED_UEFI_NTFS");
    println!("cargo:rustc-check-cfg=cfg(has_embedded_uefi_ntfs)");

    let feature_enabled = std::env::var_os("CARGO_FEATURE_EMBED_UEFI_NTFS").is_some();
    let env_disabled = matches!(
        std::env::var("RUFY_LINUX_NO_EMBED_UEFI_NTFS").as_deref(),
        Ok("1" | "true" | "TRUE" | "yes" | "YES")
    );

    if feature_enabled && !env_disabled && Path::new("assets/uefi-ntfs.img").is_file() {
        println!("cargo:rustc-cfg=has_embedded_uefi_ntfs");
    }
}
