use crate::cancel::CancelToken;
use crate::events::Reporter;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr};
use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

const CRITICAL_MOUNT_PREFIXES: &[&str] = &[
    "/boot",
    "/efi",
    "/usr",
    "/var",
    "/etc",
    "/nix",
    "/home",
    "/opt",
    "/sysroot",
    "/root",
    "/snap",
    "/bin",
    "/lib",
    "/lib64",
    "/sbin",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsbDevice {
    pub path: PathBuf,
    pub vendor: String,
    pub model: String,
    pub serial: String,
    pub size_bytes: u64,
    pub bus: String,
    pub removable: bool,
    pub read_only: bool,
    #[serde(default)]
    pub mounts: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceWatchAction {
    Present,
    Added,
    Changed,
    Removed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceWatchEvent {
    pub action: DeviceWatchAction,
    pub path: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<UsbDevice>,
}

#[derive(Debug)]
pub struct ValidatedTarget {
    pub path: PathBuf,
    pub owned_rdevs: HashSet<u64>,
    pub current_mounts: Vec<String>,
}

pub fn list_usb_devices(include_loop: bool) -> Result<Vec<UsbDevice>> {
    let mut enumerator = udev::Enumerator::new().context("Failed to initialize udev")?;
    enumerator.match_subsystem("block")?;
    let all_block: Vec<udev::Device> = enumerator.scan_devices()?.collect();
    let mounts_raw = fs::read_to_string("/proc/mounts").unwrap_or_default();

    let mut devices = Vec::new();
    for dev in &all_block {
        if let Some(usb) = build_usb_device(dev, Some(&all_block), &mounts_raw, include_loop) {
            devices.push(usb);
        }
    }

    Ok(devices)
}

/// Streams live USB (and optional loop) block device hotplug events until `cancel` is triggered.
/// Subscribes to `udev` BEFORE taking the initial device snapshot so no arrival is missed.
pub fn watch_usb_devices<F>(include_loop: bool, cancel: &CancelToken, mut on_event: F) -> Result<()>
where
    F: FnMut(DeviceWatchEvent),
{
    let socket = udev::MonitorBuilder::new()
        .context("Failed to initialize udev monitor")?
        .match_subsystem("block")
        .context("Failed to filter udev monitor to block subsystem")?
        .listen()
        .context("Failed to listen on udev monitor socket")?;

    let mut known: HashMap<PathBuf, UsbDevice> = HashMap::new();
    for dev in list_usb_devices(include_loop)? {
        let path = dev.path.clone();
        known.insert(path.clone(), dev.clone());
        on_event(DeviceWatchEvent {
            action: DeviceWatchAction::Present,
            path,
            device: Some(dev),
        });
    }

    let mut pfd = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };

    while !cancel.is_cancelled() {
        // SAFETY: valid single pollfd struct and 200ms timeout.
        let rc = unsafe { libc::poll(&mut pfd, 1, 200) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err).context("poll() failed on udev monitor socket");
        }
        if rc == 0 || (pfd.revents & libc::POLLIN) == 0 {
            continue;
        }

        for ev in socket.iter() {
            let dev = ev.device();
            let Some(devnode) = dev.devnode() else {
                continue;
            };
            let path = devnode.to_path_buf();

            match ev.event_type() {
                udev::EventType::Remove => {
                    if known.remove(&path).is_some() {
                        on_event(DeviceWatchEvent {
                            action: DeviceWatchAction::Removed,
                            path,
                            device: None,
                        });
                    }
                }
                udev::EventType::Add | udev::EventType::Change => {
                    if dev.property_value("DEVTYPE").and_then(OsStr::to_str) != Some("disk") {
                        continue;
                    }
                    let mounts_raw = fs::read_to_string("/proc/mounts").unwrap_or_default();
                    let children: Vec<udev::Device> = udev::Enumerator::new()
                        .and_then(|mut e| {
                            e.match_parent(&dev)?;
                            Ok(e.scan_devices()?.collect())
                        })
                        .unwrap_or_default();
                    let child_slice = (!children.is_empty()).then_some(children.as_slice());
                    if let Some(usb) = build_usb_device(&dev, child_slice, &mounts_raw, include_loop) {
                        match known.get(&path) {
                            None => {
                                known.insert(path.clone(), usb.clone());
                                on_event(DeviceWatchEvent {
                                    action: DeviceWatchAction::Added,
                                    path,
                                    device: Some(usb),
                                });
                            }
                            Some(prev) if prev != &usb => {
                                known.insert(path.clone(), usb.clone());
                                on_event(DeviceWatchEvent {
                                    action: DeviceWatchAction::Changed,
                                    path,
                                    device: Some(usb),
                                });
                            }
                            Some(_) => {}
                        }
                    } else if known.remove(&path).is_some() {
                        on_event(DeviceWatchEvent {
                            action: DeviceWatchAction::Removed,
                            path,
                            device: None,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    Ok(())
}

fn build_usb_device(
    dev: &udev::Device,
    all_block: Option<&[udev::Device]>,
    mounts_raw: &str,
    include_loop: bool,
) -> Option<UsbDevice> {
    let devtype = dev.property_value("DEVTYPE").and_then(OsStr::to_str)?;
    if devtype != "disk" {
        return None;
    }
    let devnode = dev.devnode()?;
    let bus = dev
        .property_value("ID_BUS")
        .and_then(OsStr::to_str)
        .unwrap_or("unknown")
        .to_string();

    let is_usb = bus == "usb";
    let is_loop = devnode.to_string_lossy().starts_with("/dev/loop");
    if !is_usb && !(include_loop && is_loop) {
        return None;
    }

    let size_bytes = read_sysfs_size(dev).unwrap_or(0);
    if size_bytes == 0 {
        return None;
    }

    let vendor = dev
        .property_value("ID_VENDOR")
        .and_then(OsStr::to_str)
        .unwrap_or("Generic")
        .trim()
        .to_string();
    let model = dev
        .property_value("ID_MODEL")
        .and_then(OsStr::to_str)
        .unwrap_or(if is_loop { "Loopback Device" } else { "USB Disk" })
        .trim()
        .to_string();
    let serial = dev
        .property_value("ID_SERIAL_SHORT")
        .or_else(|| dev.property_value("ID_SERIAL"))
        .and_then(OsStr::to_str)
        .unwrap_or("-")
        .trim()
        .to_string();
    let removable = read_sysfs_bool(dev, "removable");
    let read_only = read_sysfs_bool(dev, "ro");

    let mut owned_rdevs = HashSet::new();
    if let Ok(meta) = fs::metadata(devnode) {
        owned_rdevs.insert(meta.rdev());
    }
    if let Some(block_list) = all_block {
        let disk_syspath = dev.syspath();
        for child in block_list {
            if child
                .parent()
                .is_some_and(|p| p.syspath() == disk_syspath)
                && let Some(node) = child.devnode()
                && let Ok(meta) = fs::metadata(node)
            {
                owned_rdevs.insert(meta.rdev());
            }
        }
    }
    let mounts = collect_mounts_for_rdevs(mounts_raw, &owned_rdevs);

    Some(UsbDevice {
        path: devnode.to_path_buf(),
        vendor,
        model,
        serial,
        size_bytes,
        bus: if is_loop { "loop".into() } else { bus },
        removable,
        read_only,
        mounts,
    })
}

/// Validates that `target` is a writable whole-disk USB (or loop) device with no
/// active dm-crypt/LVM/RAID holders, swap, or critical OS mounts.
pub fn validate_target(target: &Path, allow_loop: bool) -> Result<ValidatedTarget> {
    let canonical = fs::canonicalize(target)
        .with_context(|| format!("Target device not found: {}", target.display()))?;
    let canonical_str = canonical.to_string_lossy();

    let mut enumerator = udev::Enumerator::new()?;
    enumerator.match_subsystem("block")?;
    let all_block: Vec<udev::Device> = enumerator.scan_devices()?.collect();

    let matched = all_block
        .iter()
        .find(|d| d.devnode() == Some(canonical.as_path()))
        .ok_or_else(|| anyhow::anyhow!("{canonical_str} is not a recognized block device"))?;

    let devtype = matched
        .property_value("DEVTYPE")
        .and_then(OsStr::to_str)
        .unwrap_or("");

    if devtype != "disk" {
        bail!(
            "{canonical_str} has DEVTYPE='{devtype}'. Pass the whole disk (e.g. /dev/sda), not a partition."
        );
    }

    let bus = matched
        .property_value("ID_BUS")
        .and_then(OsStr::to_str)
        .unwrap_or("unknown");

    let is_loop = canonical_str.starts_with("/dev/loop");
    if bus != "usb" && !(allow_loop && is_loop) {
        bail!(
            "Refusing to operate on {canonical_str} (bus: '{bus}'). Only USB disks are allowed (use --allow-loop for virtual /dev/loop* testing)."
        );
    }

    if read_sysfs_bool(matched, "ro") {
        bail!(
            "Target {canonical_str} is read-only (hardware write-protect switch or failing NAND)."
        );
    }

    check_holders(matched.syspath(), &canonical_str)?;

    let mut owned_rdevs = HashSet::new();
    let disk_meta = fs::metadata(&canonical)?;
    owned_rdevs.insert(disk_meta.rdev());

    let disk_syspath = matched.syspath();
    for dev in &all_block {
        let is_child = dev
            .parent()
            .map(|p| p.syspath() == disk_syspath)
            .unwrap_or(false);

        if is_child
            && let Some(node) = dev.devnode()
        {
            check_holders(dev.syspath(), &node.to_string_lossy())?;
            if let Ok(meta) = fs::metadata(node) {
                owned_rdevs.insert(meta.rdev());
            }
        }
    }

    check_active_swaps(&owned_rdevs, &canonical_str)?;
    let current_mounts = scan_mounts_for_rdevs(&owned_rdevs, &canonical_str)?;

    Ok(ValidatedTarget {
        path: canonical,
        owned_rdevs,
        current_mounts,
    })
}

/// Re-scans `/proc/mounts` right before exclusive open and unmounts all non-critical partitions.
pub fn unmount_target(target: &ValidatedTarget, reporter: &Reporter) -> Result<()> {
    let target_str = target.path.to_string_lossy();
    check_active_swaps(&target.owned_rdevs, &target_str)?;
    let mut mounts = scan_mounts_for_rdevs(&target.owned_rdevs, &target_str)?;

    mounts.sort_by_key(|m| std::cmp::Reverse(m.len()));

    for mp in mounts {
        reporter.stage("unmount", &format!("Unmounting {mp}..."));
        let c_mp = CString::new(mp.as_str())?;
        // SAFETY: c_mp is a valid NUL-terminated path string.
        let rc = unsafe { libc::umount2(c_mp.as_ptr(), 0) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            bail!("Failed to unmount {mp}: {err}. Close open terminals/file managers using it.");
        }
    }
    Ok(())
}

fn check_holders(syspath: &Path, label: &str) -> Result<()> {
    let holders_dir = syspath.join("holders");
    let Ok(entries) = fs::read_dir(&holders_dir) else {
        return Ok(());
    };

    let holders: Vec<String> = entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();

    if !holders.is_empty() {
        bail!(
            "CRITICAL SAFETY STOP: {label} has active kernel holders ({}) — likely LUKS/dm-crypt, LVM, or RAID. Close/deactivate them first.",
            holders.join(", ")
        );
    }
    Ok(())
}

fn check_active_swaps(owned_rdevs: &HashSet<u64>, target_label: &str) -> Result<()> {
    if let Ok(swaps) = fs::read_to_string("/proc/swaps") {
        for line in swaps.lines().skip(1) {
            if let Some(src) = line.split_whitespace().next()
                && src.starts_with("/dev/")
                && let Ok(meta) = fs::metadata(src)
                && meta.file_type().is_block_device()
                && owned_rdevs.contains(&meta.rdev())
            {
                bail!("CRITICAL SAFETY STOP: {target_label} backs active swap on {src}.");
            }
        }
    }
    Ok(())
}

fn collect_mounts_for_rdevs(mounts_raw: &str, owned_rdevs: &HashSet<u64>) -> Vec<String> {
    let mut matched = Vec::new();

    for line in mounts_raw.lines() {
        let mut fields = line.split_whitespace();
        let (Some(source), Some(raw_mp)) = (fields.next(), fields.next()) else {
            continue;
        };

        // Only stat `/dev/*` paths to avoid stalling on FUSE/NFS mount sources
        if source.starts_with("/dev/")
            && let Ok(meta) = fs::metadata(source)
            && meta.file_type().is_block_device()
            && owned_rdevs.contains(&meta.rdev())
        {
            matched.push(unescape_mount_path(raw_mp));
            continue;
        }

        // Fallback for initramfs `/dev/root` entries where `/dev/root` node doesn't exist
        if source == "/dev/root" {
            let mountpoint = unescape_mount_path(raw_mp);
            if let Ok(meta) = fs::metadata(&mountpoint)
                && owned_rdevs.contains(&meta.dev())
            {
                matched.push(mountpoint);
            }
        }
    }

    matched
}

fn scan_mounts_for_rdevs(owned_rdevs: &HashSet<u64>, target_label: &str) -> Result<Vec<String>> {
    let mounts_raw = fs::read_to_string("/proc/mounts").context("Failed to read /proc/mounts")?;
    let matched = collect_mounts_for_rdevs(&mounts_raw, owned_rdevs);
    for mountpoint in &matched {
        if is_critical_mount(mountpoint) {
            bail!(
                "CRITICAL SAFETY STOP: {target_label} backs system mount '{mountpoint}'."
            );
        }
    }
    Ok(matched)
}

fn is_critical_mount(mp: &str) -> bool {
    if mp == "/" {
        return true;
    }
    let path = Path::new(mp);
    CRITICAL_MOUNT_PREFIXES
        .iter()
        .any(|prefix| path.starts_with(prefix))
}

fn read_sysfs_size(dev: &udev::Device) -> Option<u64> {
    let sectors_str = dev.attribute_value("size")?.to_str()?.trim();
    let sectors: u64 = sectors_str.parse().ok()?;
    Some(sectors * 512)
}

fn read_sysfs_bool(dev: &udev::Device, attr: &str) -> bool {
    dev.attribute_value(attr)
        .and_then(OsStr::to_str)
        .map(|s| s.trim() == "1")
        .unwrap_or(false)
}

/// Single-pass octal unescaper for `/proc/mounts` (avoids double-unescaping `\134040`).
fn unescape_mount_path(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1..=i + 3]
                .iter()
                .all(|&b| (b'0'..=b'7').contains(&b))
        {
            let val = ((bytes[i + 1] - b'0') << 6)
                | ((bytes[i + 2] - b'0') << 3)
                | (bytes[i + 3] - b'0');
            out.push(val);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }

    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unescapes_octal_single_pass() {
        assert_eq!(unescape_mount_path("/run/media/MY\\040USB"), "/run/media/MY USB");
        assert_eq!(unescape_mount_path("/mnt/\\134040literal"), "/mnt/\\040literal");
        assert_eq!(unescape_mount_path("/mnt/a\\011b\\012c"), "/mnt/a\tb\nc");
    }

    #[test]
    fn critical_mount_component_matching() {
        assert!(is_critical_mount("/"));
        assert!(is_critical_mount("/home/user"));
        assert!(is_critical_mount("/boot/efi"));
        assert!(is_critical_mount("/snap/core20/123"));
        assert!(!is_critical_mount("/home_backup"));
        assert!(!is_critical_mount("/run/media/user/USB"));
        assert!(!is_critical_mount("/mnt/usb"));
    }
}
