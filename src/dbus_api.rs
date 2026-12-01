use crate::persistence::PersistenceOptions;
use crate::windows::WindowsUnattendOptions;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use zbus::proxy;
use zbus::wire::{Fd, Variant};

/// Frozen D-Bus API major version for `io.github.rufylinux.Daemon1`.
pub const API_VERSION: u32 = 1;

pub const BUS_NAME: &str = "io.github.rufylinux.Daemon1";
pub const OBJECT_PATH: &str = "/io/github/rufylinux/Daemon1";
pub const INTERFACE_NAME: &str = "io.github.rufylinux.Daemon1";

pub const POLKIT_ACTION_FLASH: &str = "io.github.rufylinux.flash";
pub const POLKIT_ACTION_PROBE: &str = "io.github.rufylinux.probe";
pub const POLKIT_ALLOW_USER_INTERACTION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FlashRequest {
    pub device: String,
    pub verify: bool,
    pub reread: bool,
    pub force: bool,
    pub allow_loop: bool,
    #[serde(default)]
    pub persistence: Option<PersistenceOptions>,
    #[serde(default)]
    pub expected_sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsFlashRequest {
    pub device: String,
    pub verify: bool,
    pub reread: bool,
    pub force: bool,
    pub allow_loop: bool,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub expected_sha256: Option<String>,
    #[serde(default)]
    pub unattend: WindowsUnattendOptions,
}

#[proxy(
    interface = "io.github.rufylinux.Daemon1",
    default_service = "io.github.rufylinux.Daemon1",
    default_path = "/io/github/rufylinux/Daemon1"
)]
pub trait DaemonClient {
    async fn list_devices(&self, allow_loop: bool) -> zbus::Result<String>;

    async fn inspect_image(&self, iso_fd: Fd<'_>) -> zbus::Result<String>;

    async fn start_flash(&self, iso_fd: Fd<'_>, request_json: &str) -> zbus::Result<String>;

    async fn start_windows_flash(
        &self,
        iso_fd: Fd<'_>,
        uefi_ntfs_fd: Fd<'_>,
        request_json: &str,
    ) -> zbus::Result<String>;

    async fn start_probe(
        &self,
        device: &str,
        full: bool,
        allow_loop: bool,
    ) -> zbus::Result<String>;

    async fn cancel(&self, job_id: &str) -> zbus::Result<bool>;

    #[zbus(signal)]
    fn job_event(&self, job_id: String, payload_json: String) -> zbus::Result<()>;
}

#[proxy(
    interface = "org.freedesktop.PolicyKit1.Authority",
    default_service = "org.freedesktop.PolicyKit1",
    default_path = "/org/freedesktop/PolicyKit1/Authority"
)]
pub trait PolkitAuthority {
    async fn check_authorization(
        &self,
        subject: (&str, HashMap<&str, Variant<'_>>),
        action_id: &str,
        details: HashMap<&str, &str>,
        flags: u32,
        cancellation_id: &str,
    ) -> zbus::Result<(bool, bool, HashMap<String, String>)>;
}

/// Formats an actionable error message when `polkitd` rejects interactive authorization.
pub fn format_polkit_denial(
    action_id: &str,
    is_challenge: bool,
    out_details: &HashMap<String, String>,
) -> String {
    if out_details.get("polkit.dismissed").is_some_and(|v| v == "true") {
        return format!("Polkit authentication cancelled for {action_id}.");
    }
    if is_challenge {
        return format!(
            "Polkit authorization required for {action_id}, but no authentication agent responded \
             (on Niri/Sway/Hyprland, start /usr/lib/polkit-kde-authentication-agent-1, or use 'sudo rufy-linux ...')."
        );
    }
    format!("Polkit authorization denied for {action_id} (blocked by policy or inactive session).")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dbus_v1_constants_and_minimal_request_compat() {
        assert_eq!(API_VERSION, 1);
        assert_eq!(BUS_NAME, "io.github.rufylinux.Daemon1");
        assert_eq!(OBJECT_PATH, "/io/github/rufylinux/Daemon1");
        assert_eq!(INTERFACE_NAME, "io.github.rufylinux.Daemon1");

        let minimal_flash = r#"{"device":"/dev/sda","verify":true,"reread":false,"force":false,"allow_loop":false}"#;
        let req: FlashRequest = serde_json::from_str(minimal_flash).unwrap();
        assert_eq!(req.device, "/dev/sda");
        assert!(req.persistence.is_none());
        assert!(req.expected_sha256.is_none());

        let minimal_win = r#"{"device":"/dev/sda","verify":true,"reread":false,"force":false,"allow_loop":false}"#;
        let wreq: WindowsFlashRequest = serde_json::from_str(minimal_win).unwrap();
        assert!(wreq.label.is_none());
        assert!(!wreq.unattend.is_enabled());
    }

    #[test]
    fn polkit_denial_distinguishes_dismissed_missing_agent_and_policy() {
        let mut dismissed = HashMap::new();
        dismissed.insert("polkit.dismissed".to_string(), "true".to_string());
        assert!(format_polkit_denial("io.github.rufylinux.flash", true, &dismissed).contains("cancelled"));

        let empty = HashMap::new();
        assert!(format_polkit_denial("io.github.rufylinux.probe", true, &empty).contains("authentication agent"));
        assert!(format_polkit_denial("io.github.rufylinux.probe", false, &empty).contains("blocked by policy"));
    }
}
