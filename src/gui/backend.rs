use crate::cancel::CancelToken;
use crate::dbus_api::{DaemonClientProxy, FlashRequest, WindowsFlashRequest};
use crate::device::{self, DeviceWatchEvent, UsbDevice};
use crate::events::OwnedEvent;
use crate::image;
use crate::iso::{self, IsoInfo};
use crate::windows;
use futures_util::StreamExt;
use iced::Subscription;
use iced::futures::SinkExt;
use std::collections::HashMap;
use std::fs::File;
use std::os::fd::{AsFd, AsRawFd};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use zbus::Connection;
use zbus::wire::Fd;

static ACTIVE_JOB_CONNS: OnceLock<Mutex<HashMap<String, Connection>>> = OnceLock::new();

fn job_conns() -> &'static Mutex<HashMap<String, Connection>> {
    ACTIVE_JOB_CONNS.get_or_init(|| Mutex::new(HashMap::new()))
}

struct ActiveJobConnGuard(String);

impl Drop for ActiveJobConnGuard {
    fn drop(&mut self) {
        let mut map = job_conns().lock().unwrap_or_else(|e| e.into_inner());
        map.remove(&self.0);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GuiBus {
    System,
    Session,
}

impl GuiBus {
    pub async fn connect(self) -> anyhow::Result<Connection> {
        let conn = match self {
            GuiBus::System => Connection::system().await?,
            GuiBus::Session => Connection::session().await?,
        };
        Ok(conn)
    }
}

#[derive(Debug, Clone)]
pub enum JobUpdate {
    Started(String),
    Event(OwnedEvent),
    StreamEnded(Option<String>),
}

#[derive(Debug, Clone)]
pub enum JobLaunch {
    LinuxFlash {
        iso_path: PathBuf,
        request: FlashRequest,
    },
    WindowsFlash {
        iso_path: PathBuf,
        uefi_ntfs_override: Option<PathBuf>,
        request: WindowsFlashRequest,
    },
    Probe {
        device: String,
        full: bool,
        allow_loop: bool,
    },
}

struct CancelOnDrop(CancelToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Fetches connected USB drives via `rufy-linuxd`, falling back to local unprivileged udev
/// enumeration if the daemon is not yet reachable (returning `(daemon_connected, devices, note)`).
pub async fn refresh_devices(bus: GuiBus, allow_loop: bool) -> (bool, Vec<UsbDevice>, Option<String>) {
    if let Ok(conn) = bus.connect().await
        && let Ok(proxy) = DaemonClientProxy::new(&conn).await
        && let Ok(raw) = proxy.list_devices(allow_loop).await
        && let Ok(devices) = serde_json::from_str::<Vec<UsbDevice>>(&raw)
    {
        return (true, devices, None);
    }

    match tokio::task::spawn_blocking(move || device::list_usb_devices(allow_loop)).await {
        Ok(Ok(devices)) => (
            false,
            devices,
            Some("rufy-linuxd unreachable — start rufy-linuxd.service to flash or probe".into()),
        ),
        Ok(Err(e)) => (false, Vec::new(), Some(format!("udev error: {e:#}"))),
        Err(e) => (false, Vec::new(), Some(format!("worker join error: {e}"))),
    }
}

/// Inspects an ISO/IMG file locally (unprivileged).
pub async fn inspect_selected_image(path: PathBuf) -> Result<(PathBuf, IsoInfo), String> {
    let p = path.clone();
    let info = tokio::task::spawn_blocking(move || iso::inspect_iso(&p))
        .await
        .map_err(|e| format!("Inspect worker panicked: {e}"))?
        .map_err(|e| format!("{e:#}"))?;
    Ok((path, info))
}

/// Returns true when `org.freedesktop.portal.Desktop` is running or activatable on the session bus.
async fn xdg_portal_available() -> bool {
    let Ok(conn) = Connection::session().await else {
        return false;
    };
    let Ok(proxy) = zbus::Proxy::new(
        &conn,
        "org.freedesktop.DBus",
        "/org/freedesktop/DBus",
        "org.freedesktop.DBus",
    )
    .await
    else {
        return false;
    };
    if proxy
        .call::<_, _, bool>("NameHasOwner", &("org.freedesktop.portal.Desktop",))
        .await
        .unwrap_or(false)
    {
        return true;
    }
    proxy
        .call::<_, _, Vec<String>>("ListActivatableNames", &())
        .await
        .map(|names| names.iter().any(|n| n == "org.freedesktop.portal.Desktop"))
        .unwrap_or(false)
}

/// Opens a native XDG Portal file picker for Linux/Windows ISOs and compressed images.
pub async fn pick_image_file() -> Result<Option<PathBuf>, String> {
    if !xdg_portal_available().await {
        return Err(
            "File dialog unavailable (xdg-desktop-portal not running). Drag & drop an ISO here, or launch: rufy-linux-gui /path/to/image.iso"
                .into(),
        );
    }
    Ok(rfd::AsyncFileDialog::new()
        .set_title("Select Linux or Windows ISO / Disk Image")
        .add_filter(
            "OS Images (*.iso, *.img, *.xz, *.zst, *.gz)",
            &["iso", "img", "xz", "zst", "gz", "raw"],
        )
        .add_filter("All Files", &["*"])
        .pick_file()
        .await
        .map(|h| h.path().to_path_buf()))
}

/// Opens a native XDG Portal file picker for a SHA256SUMS / BSD checksum file.
pub async fn pick_checksum_file(
    image_path: Option<PathBuf>,
) -> Result<Option<(PathBuf, String)>, String> {
    if !xdg_portal_available().await {
        return Err(
            "File dialog unavailable (xdg-desktop-portal not running). Paste the 64-char SHA-256 hex digest directly."
                .into(),
        );
    }
    let Some(handle) = rfd::AsyncFileDialog::new()
        .set_title("Select SHA-256 Checksum File")
        .add_filter("Checksum Files", &["sha256", "txt", "sums", "sum", "asc"])
        .add_filter("All Files", &["*"])
        .pick_file()
        .await
    else {
        return Ok(None);
    };

    let sum_path = handle.path().to_path_buf();
    let text = std::fs::read_to_string(&sum_path)
        .map_err(|e| format!("Failed reading {}: {e}", sum_path.display()))?;
    let target_name = image_path
        .as_deref()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str());
    let digest = image::parse_sha256_file(&text, target_name).map_err(|e| format!("{e:#}"))?;
    Ok(Some((sum_path, digest)))
}

/// Opens a native XDG Portal file picker to override the embedded `uefi-ntfs.img`.
pub async fn pick_uefi_ntfs_file() -> Result<Option<PathBuf>, String> {
    if !xdg_portal_available().await {
        return Err(
            "File dialog unavailable (xdg-desktop-portal not running). Use CLI --uefi-ntfs <PATH> or install xdg-desktop-portal."
                .into(),
        );
    }
    Ok(rfd::AsyncFileDialog::new()
        .set_title("Select Rufus uefi-ntfs.img Bootloader Image")
        .add_filter("Disk Images (*.img)", &["img"])
        .add_filter("All Files", &["*"])
        .pick_file()
        .await
        .map(|h| h.path().to_path_buf()))
}

/// Requests cancellation of an in-flight job on `rufy-linuxd` using the exact D-Bus
/// connection that started the job so `rufy-linuxd` recognizes the caller as `job.owner`.
pub async fn cancel_daemon_job(bus: GuiBus, job_id: String) -> Result<bool, String> {
    let existing = {
        let map = job_conns().lock().unwrap_or_else(|e| e.into_inner());
        map.get(&job_id).cloned()
    };
    let conn = match existing {
        Some(c) => c,
        None => bus.connect().await.map_err(|e| format!("{e:#}"))?,
    };
    let proxy = DaemonClientProxy::new(&conn)
        .await
        .map_err(|e| format!("{e:#}"))?;
    proxy.cancel(&job_id).await.map_err(|e| format!("{e:#}"))
}

/// Streams a single D-Bus daemon job from launch to terminal `OwnedEvent`.
/// Subscribes to `JobEvent` signals BEFORE invoking `start_*` so zero early events are missed.
pub fn run_daemon_job_stream(
    bus: GuiBus,
    launch: JobLaunch,
) -> impl iced::futures::Stream<Item = JobUpdate> {
    iced::stream::channel(128, move |mut output| async move {
        let result: anyhow::Result<()> = async {
            let conn = bus.connect().await?;
            let proxy = DaemonClientProxy::new(&conn).await?;
            let mut stream = proxy.receive_job_event().await?;

            let job_id = match launch {
                JobLaunch::LinuxFlash { iso_path, request } => {
                    let iso_file = File::open(&iso_path)?;
                    let req_json = serde_json::to_string(&request)?;
                    proxy
                        .start_flash(Fd::from(iso_file.as_fd()), &req_json)
                        .await?
                }
                JobLaunch::WindowsFlash {
                    iso_path,
                    uefi_ntfs_override,
                    request,
                } => {
                    let iso_file = File::open(&iso_path)?;
                    let uefi_file = windows::open_uefi_ntfs_file(uefi_ntfs_override.as_deref())?;
                    let req_json = serde_json::to_string(&request)?;
                    proxy
                        .start_windows_flash(
                            Fd::from(iso_file.as_fd()),
                            Fd::from(uefi_file.as_fd()),
                            &req_json,
                        )
                        .await?
                }
                JobLaunch::Probe {
                    device,
                    full,
                    allow_loop,
                } => proxy.start_probe(&device, full, allow_loop).await?,
            };

            {
                let mut map = job_conns().lock().unwrap_or_else(|e| e.into_inner());
                map.insert(job_id.clone(), conn.clone());
            }
            let _conn_guard = ActiveJobConnGuard(job_id.clone());

            let _ = output.send(JobUpdate::Started(job_id.clone())).await;

            while let Some(sig) = stream.next().await {
                let args = sig.args()?;
                if args.job_id != job_id {
                    continue;
                }
                let ev: OwnedEvent = serde_json::from_str(&args.payload_json)?;
                let terminal = matches!(
                    ev,
                    OwnedEvent::FlashComplete { .. }
                        | OwnedEvent::WindowsFlashComplete { .. }
                        | OwnedEvent::ProbeComplete { .. }
                        | OwnedEvent::Cancelled { .. }
                        | OwnedEvent::Error { .. }
                );
                let _ = output.send(JobUpdate::Event(ev)).await;
                if terminal {
                    return Ok(());
                }
            }

            anyhow::bail!("D-Bus signal stream closed while job {job_id} was running.")
        }
        .await;

        let err_msg = result.err().map(|e| format!("{e:#}"));
        let _ = output.send(JobUpdate::StreamEnded(err_msg)).await;
    })
}

/// Persistent unprivileged `udev` hotplug watcher subscription.
pub fn udev_watch_subscription(allow_loop: bool) -> Subscription<DeviceWatchEvent> {
    Subscription::run_with_id(
        ("udev-hotplug-watch", allow_loop),
        iced::stream::channel(32, move |mut output| async move {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<DeviceWatchEvent>();
            let cancel = CancelToken::new();
            let _guard = CancelOnDrop(cancel.clone());
            let thread_cancel = cancel.clone();

            std::thread::spawn(move || {
                let _ = device::watch_usb_devices(allow_loop, &thread_cancel, |ev| {
                    if tx.send(ev).is_err() {
                        thread_cancel.cancel();
                    }
                });
            });

            while let Some(ev) = rx.recv().await {
                if output.send(ev).await.is_err() {
                    break;
                }
            }
        }),
    )
}

/// Watches `/proc/self/mountinfo` via `poll(POLLPRI | POLLERR)` so GUI mount badges
/// update automatically after desktop automounters (udisks2/KDE/GNOME) mount a new USB stick.
pub fn mountinfo_watch_subscription() -> Subscription<()> {
    Subscription::run_with_id(
        "proc-mountinfo-watch",
        iced::stream::channel(8, |mut output| async move {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();
            let cancel = CancelToken::new();
            let _guard = CancelOnDrop(cancel.clone());
            let thread_cancel = cancel.clone();

            std::thread::spawn(move || {
                while !thread_cancel.is_cancelled() {
                    let Ok(file) = File::open("/proc/self/mountinfo") else {
                        return;
                    };
                    let mut pfd = libc::pollfd {
                        fd: file.as_raw_fd(),
                        events: libc::POLLPRI | libc::POLLERR,
                        revents: 0,
                    };
                    while !thread_cancel.is_cancelled() {
                        // SAFETY: valid single pollfd struct and 250ms timeout.
                        let rc = unsafe { libc::poll(&mut pfd, 1, 250) };
                        if rc < 0 {
                            if std::io::Error::last_os_error().kind()
                                == std::io::ErrorKind::Interrupted
                            {
                                continue;
                            }
                            return;
                        }
                        if rc > 0 && (pfd.revents & (libc::POLLPRI | libc::POLLERR)) != 0 {
                            if tx.send(()).is_err() {
                                return;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(250));
                            break;
                        }
                    }
                }
            });

            while rx.recv().await.is_some() {
                if output.send(()).await.is_err() {
                    break;
                }
            }
        }),
    )
}
