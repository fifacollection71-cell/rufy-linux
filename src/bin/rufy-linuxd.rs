use clap::Parser;
use rufy_linux::cancel::{CancelToken, is_cancelled_err};
use rufy_linux::cli::{BusKind, DaemonCli};
use rufy_linux::dbus_api::{
    BUS_NAME, FlashRequest, OBJECT_PATH, POLKIT_ACTION_FLASH, POLKIT_ACTION_PROBE,
    POLKIT_ALLOW_USER_INTERACTION, PolkitAuthorityProxy, WindowsFlashRequest, format_polkit_denial,
};
use rufy_linux::device;
use rufy_linux::events::{OwnedEvent, Reporter};
use rufy_linux::flash::{self, FlashOptions};
use rufy_linux::image;
use rufy_linux::iso;
use rufy_linux::persistence;
use rufy_linux::probe;
use rufy_linux::windows::{self, WindowsFlashOptions};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{Notify, mpsc};
use zbus::message::Header;
use zbus::object_server::SignalEmitter;
use zbus::wire::{OwnedFd, Variant};
use zbus::{Connection, connection, fdo, interface};

struct ActiveJob {
    owner: String,
    device: PathBuf,
    cancel: CancelToken,
}

#[derive(Default)]
struct JobRegistry {
    jobs: HashMap<String, ActiveJob>,
    busy_devices: HashSet<PathBuf>,
}

struct DaemonState {
    allow_loop_enabled: bool,
    enforce_polkit: bool,
    next_job_seq: AtomicU64,
    registry: Mutex<JobRegistry>,
    drained: Notify,
    started_at: Instant,
    last_activity_ms: AtomicU64,
    in_flight_calls: AtomicUsize,
    activity: Notify,
}

struct ActivityGuard {
    state: Arc<DaemonState>,
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        self.state.in_flight_calls.fetch_sub(1, Ordering::AcqRel);
        self.state.touch_activity();
    }
}

fn require_sender(hdr: &Header<'_>) -> fdo::Result<String> {
    hdr.sender()
        .map(|s| s.to_string())
        .ok_or_else(|| fdo::Error::AccessDenied("Missing D-Bus sender header".into()))
}

async fn validate_target_blocking(
    device_path: &str,
    allow_loop: bool,
) -> fdo::Result<device::ValidatedTarget> {
    let dev_path_buf = PathBuf::from(device_path);
    tokio::task::spawn_blocking(move || device::validate_target(&dev_path_buf, allow_loop))
        .await
        .map_err(|e| fdo::Error::Failed(format!("Worker join error: {e}")))?
        .map_err(|e| fdo::Error::Failed(format!("{e:#}")))
}

impl DaemonState {
    fn begin_call(self: &Arc<Self>) -> ActivityGuard {
        self.in_flight_calls.fetch_add(1, Ordering::AcqRel);
        self.touch_activity();
        ActivityGuard {
            state: self.clone(),
        }
    }

    fn touch_activity(&self) {
        let elapsed_ms = self.started_at.elapsed().as_millis().min(u64::MAX as u128) as u64;
        self.last_activity_ms.store(elapsed_ms, Ordering::Release);
        self.activity.notify_waiters();
    }

    fn is_idle(&self) -> bool {
        if self.in_flight_calls.load(Ordering::Acquire) > 0 {
            return false;
        }
        let reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        reg.jobs.is_empty()
    }

    fn next_job_id(&self) -> String {
        let seq = self.next_job_seq.fetch_add(1, Ordering::Relaxed) + 1;
        format!("job-{}-{seq}", std::process::id())
    }

    fn finish_job(&self, job_id: &str) {
        let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(done) = reg.jobs.remove(job_id) {
            reg.busy_devices.remove(&done.device);
        }
        if reg.jobs.is_empty() {
            self.drained.notify_waiters();
        }
        drop(reg);
        self.touch_activity();
    }

    fn check_loop_allowed(&self, allow_loop: bool) -> fdo::Result<()> {
        if allow_loop && !self.allow_loop_enabled {
            return Err(fdo::Error::AccessDenied(
                "Loopback targets are disabled on this daemon instance.".into(),
            ));
        }
        Ok(())
    }

    fn launch_device_job<F>(
        self: &Arc<Self>,
        conn: &Connection,
        owner: String,
        target: device::ValidatedTarget,
        worker_label: &'static str,
        cancel_msg: &'static str,
        work: F,
    ) -> fdo::Result<String>
    where
        F: FnOnce(&Reporter, &CancelToken) -> anyhow::Result<()> + Send + 'static,
    {
        let job_id = self.next_job_id();
        let cancel = CancelToken::new();

        {
            let mut reg = self.registry.lock().unwrap_or_else(|e| e.into_inner());
            if reg.busy_devices.contains(&target.path) {
                return Err(fdo::Error::Failed(format!(
                    "Device {} already has an active job running.",
                    target.path.display()
                )));
            }
            reg.busy_devices.insert(target.path.clone());
            reg.jobs.insert(
                job_id.clone(),
                ActiveJob {
                    owner,
                    device: target.path.clone(),
                    cancel: cancel.clone(),
                },
            );
        }

        let (tx, rx) = mpsc::unbounded_channel::<OwnedEvent>();
        let fwd_handle = spawn_signal_forwarder(conn.clone(), job_id.clone(), rx);
        let state_cleanup = self.clone();
        let job_id_bg = job_id.clone();

        tokio::spawn(async move {
            let worker_res = tokio::task::spawn_blocking(move || {
                let reporter = Reporter::from_callback(move |ev| {
                    let _ = tx.send(ev);
                });

                let outcome = (|| -> anyhow::Result<()> {
                    device::unmount_target(&target, &reporter)?;
                    work(&reporter, &cancel)
                })();

                if let Err(err) = outcome {
                    if is_cancelled_err(&err) {
                        reporter.cancelled(cancel_msg);
                    } else {
                        reporter.error(&format!("{err:#}"));
                    }
                }
            })
            .await;

            if let Err(e) = worker_res {
                eprintln!("rufy-linuxd {worker_label} worker panicked: {e}");
            }
            // Wait for FIFO event queue to finish emitting signals before retiring the job
            let _ = fwd_handle.await;
            state_cleanup.finish_job(&job_id_bg);
        });

        Ok(job_id)
    }

    async fn authorize(
        &self,
        conn: &Connection,
        hdr: &Header<'_>,
        action_id: &str,
        device_label: &str,
    ) -> fdo::Result<String> {
        let sender = require_sender(hdr)?;

        if !self.enforce_polkit {
            return Ok(sender);
        }

        let polkit = PolkitAuthorityProxy::new(conn).await.map_err(|e| {
            fdo::Error::Failed(format!("Failed to connect to Polkit authority: {e}"))
        })?;

        let mut subject_details = HashMap::new();
        subject_details.insert("name", Variant::from(sender.as_str()));

        let mut details = HashMap::new();
        details.insert("device", device_label);

        let (is_authorized, is_challenge, out) = polkit
            .check_authorization(
                ("system-bus-name", subject_details),
                action_id,
                details,
                POLKIT_ALLOW_USER_INTERACTION,
                "",
            )
            .await
            .map_err(|e| fdo::Error::AccessDenied(format!("Polkit check failed: {e}")))?;

        if !is_authorized {
            return Err(fdo::Error::AccessDenied(format_polkit_denial(
                action_id,
                is_challenge,
                &out,
            )));
        }

        Ok(sender)
    }
}

struct DaemonInterface {
    state: Arc<DaemonState>,
}

#[interface(name = "io.github.rufylinux.Daemon1")]
impl DaemonInterface {
    async fn list_devices(&self, allow_loop: bool) -> fdo::Result<String> {
        let _activity = self.state.begin_call();
        let effective_loop = allow_loop && self.state.allow_loop_enabled;
        let devices = tokio::task::spawn_blocking(move || device::list_usb_devices(effective_loop))
            .await
            .map_err(|e| fdo::Error::Failed(format!("Worker join error: {e}")))?
            .map_err(|e| fdo::Error::Failed(format!("{e:#}")))?;

        serde_json::to_string(&devices)
            .map_err(|e| fdo::Error::Failed(format!("JSON serialization error: {e}")))
    }

    async fn inspect_image(&self, iso_fd: OwnedFd) -> fdo::Result<String> {
        let _activity = self.state.begin_call();
        let std_fd: std::os::fd::OwnedFd = iso_fd.into();
        let mut file = File::from(std_fd);

        let info = tokio::task::spawn_blocking(move || iso::inspect_file(&mut file))
            .await
            .map_err(|e| fdo::Error::Failed(format!("Worker join error: {e}")))?
            .map_err(|e| fdo::Error::InvalidArgs(format!("{e:#}")))?;

        serde_json::to_string(&info)
            .map_err(|e| fdo::Error::Failed(format!("JSON serialization error: {e}")))
    }

    async fn start_flash(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        iso_fd: OwnedFd,
        request_json: String,
    ) -> fdo::Result<String> {
        let _activity = self.state.begin_call();
        let req: FlashRequest = serde_json::from_str(&request_json)
            .map_err(|e| fdo::Error::InvalidArgs(format!("Invalid FlashRequest JSON: {e}")))?;

        if req.device.trim().is_empty() {
            return Err(fdo::Error::InvalidArgs("Target device path cannot be empty.".into()));
        }
        self.state.check_loop_allowed(req.allow_loop)?;

        if let Some(ref opts) = req.persistence {
            persistence::validate_options(opts)
                .map_err(|e| fdo::Error::InvalidArgs(format!("{e:#}")))?;
            persistence::ensure_mkfs_ext4_available()
                .map_err(|e| fdo::Error::Failed(format!("{e:#}")))?;
        }
        if let Some(ref expected) = req.expected_sha256 {
            image::normalize_sha256(expected)
                .map_err(|e| fdo::Error::InvalidArgs(format!("{e:#}")))?;
        }

        let std_fd: std::os::fd::OwnedFd = iso_fd.into();
        let mut iso_file = File::from(std_fd);

        let dev_path_buf = PathBuf::from(&req.device);
        let force = req.force;
        let allow_loop = req.allow_loop;
        let has_persistence = req.persistence.is_some();
        let (iso_file, target) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
            let info = iso::inspect_file(&mut iso_file)?;
            if !info.is_raw_usb_bootable() && !force {
                anyhow::bail!(
                    "Refusing to flash: {}. Pass force=true to override.",
                    info.summary_label()
                );
            }
            if has_persistence && !info.supports_persistence() {
                anyhow::bail!(
                    "Cannot create --persistence partition: image has neither an MBR nor a GPT partition table."
                );
            }
            let target = device::validate_target(&dev_path_buf, allow_loop)?;
            Ok((iso_file, target))
        })
        .await
        .map_err(|e| fdo::Error::Failed(format!("Worker join error: {e}")))?
        .map_err(|e| fdo::Error::Failed(format!("{e:#}")))?;

        let target_label = target.path.to_string_lossy().into_owned();
        let owner = self
            .state
            .authorize(conn, &hdr, POLKIT_ACTION_FLASH, &target_label)
            .await?;
        let opts = FlashOptions {
            verify: req.verify,
            reread_part_table: req.reread,
            persistence: req.persistence,
            expected_sha256: req.expected_sha256,
        };
        self.state.launch_device_job(
            conn,
            owner,
            target,
            "flash",
            "Flash cancelled; boot header and backup GPT scrubbed.",
            move |reporter, cancel| {
                let summary =
                    flash::flash_file(iso_file, Path::new(&target_label), &opts, reporter, cancel)?;
                reporter.flash_complete(&target_label, summary);
                Ok(())
            },
        )
    }

    async fn start_windows_flash(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        iso_fd: OwnedFd,
        uefi_ntfs_fd: OwnedFd,
        request_json: String,
    ) -> fdo::Result<String> {
        let _activity = self.state.begin_call();
        let req: WindowsFlashRequest = serde_json::from_str(&request_json)
            .map_err(|e| fdo::Error::InvalidArgs(format!("Invalid WindowsFlashRequest JSON: {e}")))?;

        if req.device.trim().is_empty() {
            return Err(fdo::Error::InvalidArgs("Target device path cannot be empty.".into()));
        }
        self.state.check_loop_allowed(req.allow_loop)?;

        let win_opts = WindowsFlashOptions {
            label: req.label,
            verify: req.verify,
            reread_part_table: req.reread,
            force: req.force,
            expected_sha256: req.expected_sha256,
            unattend: req.unattend,
        };
        windows::validate_windows_options(&win_opts)
            .map_err(|e| fdo::Error::InvalidArgs(format!("{e:#}")))?;
        windows::ensure_mkfs_ntfs_available()
            .map_err(|e| fdo::Error::Failed(format!("{e:#}")))?;

        let target = validate_target_blocking(&req.device, req.allow_loop).await?;
        let target_label = target.path.clone();

        let owner = self
            .state
            .authorize(
                conn,
                &hdr,
                POLKIT_ACTION_FLASH,
                &target_label.to_string_lossy(),
            )
            .await?;

        let iso_std_fd: std::os::fd::OwnedFd = iso_fd.into();
        let uefi_std_fd: std::os::fd::OwnedFd = uefi_ntfs_fd.into();
        let iso_file = File::from(iso_std_fd);
        let uefi_file = File::from(uefi_std_fd);
        self.state.launch_device_job(
            conn,
            owner,
            target,
            "windows flash",
            "Windows flash cancelled; boot header and backup GPT scrubbed.",
            move |reporter, cancel| {
                let summary = windows::flash_windows_file(
                    iso_file, uefi_file, &target_label, &win_opts, reporter, cancel,
                )?;
                reporter.windows_flash_complete(summary);
                Ok(())
            },
        )
    }

    async fn start_probe(
        &self,
        #[zbus(connection)] conn: &Connection,
        #[zbus(header)] hdr: Header<'_>,
        device_path: String,
        full: bool,
        allow_loop: bool,
    ) -> fdo::Result<String> {
        let _activity = self.state.begin_call();
        self.state.check_loop_allowed(allow_loop)?;

        let target = validate_target_blocking(&device_path, allow_loop).await?;
        let target_label = target.path.clone();

        let owner = self
            .state
            .authorize(
                conn,
                &hdr,
                POLKIT_ACTION_PROBE,
                &target_label.to_string_lossy(),
            )
            .await?;
        self.state.launch_device_job(
            conn,
            owner,
            target,
            "probe",
            "Probe cancelled; MBR/GPT regions scrubbed.",
            move |reporter, cancel| {
                let report = probe::probe_device(&target_label, full, reporter, cancel)?;
                reporter.probe_complete(&target_label.to_string_lossy(), &report);
                Ok(())
            },
        )
    }

    async fn cancel(
        &self,
        #[zbus(header)] hdr: Header<'_>,
        job_id: String,
    ) -> fdo::Result<bool> {
        let _activity = self.state.begin_call();
        let sender = require_sender(&hdr)?;

        let reg = self.state.registry.lock().unwrap_or_else(|e| e.into_inner());
        let Some(job) = reg.jobs.get(&job_id) else {
            return Ok(false);
        };

        if job.owner != sender {
            return Err(fdo::Error::AccessDenied(
                "Only the caller that started a job may cancel it.".into(),
            ));
        }

        job.cancel.cancel();
        Ok(true)
    }

    #[zbus(signal)]
    async fn job_event(
        emitter: &SignalEmitter<'_>,
        job_id: &str,
        payload_json: &str,
    ) -> zbus::Result<()>;
}

fn spawn_signal_forwarder(
    conn: Connection,
    job_id: String,
    mut rx: mpsc::UnboundedReceiver<OwnedEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Ok(iface_ref) = conn
            .object_server()
            .interface::<_, DaemonInterface>(OBJECT_PATH)
            .await
        else {
            return;
        };

        while let Some(ev) = rx.recv().await {
            if let Ok(payload) = serde_json::to_string(&ev) {
                let _ =
                    DaemonInterface::job_event(iface_ref.signal_emitter(), &job_id, &payload).await;
            }
        }
    })
}

async fn wait_for_idle_timeout(state: Arc<DaemonState>, timeout: Duration) {
    loop {
        let notified = state.activity.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        if !state.is_idle() {
            notified.await;
            continue;
        }
        let last_ms = state.last_activity_ms.load(Ordering::Acquire);
        let now_ms = state.started_at.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let elapsed = Duration::from_millis(now_ms.saturating_sub(last_ms));
        if elapsed >= timeout {
            if state.is_idle() {
                return;
            }
            continue;
        }
        tokio::select! {
            _ = notified => {}
            _ = tokio::time::sleep(timeout - elapsed) => {}
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = DaemonCli::parse();

    if cli.insecure_no_polkit && matches!(cli.bus, BusKind::System) {
        anyhow::bail!("--insecure-no-polkit is forbidden on the system bus.");
    }

    let state = Arc::new(DaemonState {
        allow_loop_enabled: cli.allow_loop,
        enforce_polkit: !cli.insecure_no_polkit,
        next_job_seq: AtomicU64::new(0),
        registry: Mutex::new(JobRegistry::default()),
        drained: Notify::new(),
        started_at: Instant::now(),
        last_activity_ms: AtomicU64::new(0),
        in_flight_calls: AtomicUsize::new(0),
        activity: Notify::new(),
    });

    let iface = DaemonInterface {
        state: state.clone(),
    };

    let builder = match cli.bus {
        BusKind::System => connection::Builder::system(),
        BusKind::Session => connection::Builder::session(),
    };

    let _conn = builder
        .name(BUS_NAME)
        .serve_at(OBJECT_PATH, iface)
        .build()
        .await?;

    eprintln!(
        "rufy-linuxd listening on {:?} bus at {BUS_NAME} ({OBJECT_PATH}){}",
        cli.bus,
        if cli.idle_timeout > 0 {
            format!(" [idle timeout: {}s]", cli.idle_timeout)
        } else {
            String::new()
        }
    );

    let idle_fut = async {
        if cli.idle_timeout > 0 {
            wait_for_idle_timeout(state.clone(), Duration::from_secs(cli.idle_timeout)).await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    tokio::pin!(idle_fut);

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = sigterm.recv() => {}
        _ = &mut idle_fut => {
            eprintln!("rufy-linuxd idle for {}s with no active jobs; exiting cleanly.", cli.idle_timeout);
        }
    }

    // Cancel all in-flight jobs and wait for LBA 0 scrubs + D-Bus Cancelled signals to flush
    let had_jobs = {
        let reg = state.registry.lock().unwrap_or_else(|e| e.into_inner());
        for job in reg.jobs.values() {
            job.cancel.cancel();
        }
        !reg.jobs.is_empty()
    };

    if had_jobs {
        let _ = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let notified = state.drained.notified();
                {
                    let reg = state.registry.lock().unwrap_or_else(|e| e.into_inner());
                    if reg.jobs.is_empty() {
                        break;
                    }
                }
                notified.await;
            }
        })
        .await;
    }

    Ok(())
}
