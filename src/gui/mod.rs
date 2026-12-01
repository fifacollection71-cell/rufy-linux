pub mod backend;
pub mod theme;

use crate::dbus_api::{FlashRequest, WindowsFlashRequest};
use crate::device::{DeviceWatchAction, DeviceWatchEvent, UsbDevice};
use crate::events::OwnedEvent;
use crate::image;
use crate::iso::{ImageKind, IsoInfo};
use crate::persistence::{self, PersistenceOptions};
use crate::probe::{ProbeReport, ProbeVerdict};
use crate::windows::{self, WindowsFlashOptions, WindowsUnattendOptions};
use backend::{GuiBus, JobLaunch, JobUpdate};
use iced::alignment::Vertical;
use iced::widget::{
    Column, Row, Space, Stack, button, checkbox, column, container, horizontal_rule,
    horizontal_space, opaque, pick_list, progress_bar, radio, row, scrollable, slider, text,
    text_input, toggler,
};
use iced::{Alignment, Element, Font, Length, Size, Subscription, Task, Theme, window};
use std::fmt;
use std::path::PathBuf;
use std::time::Instant;

const FONT_BOLD: Font = Font {
    weight: iced::font::Weight::Bold,
    ..Font::DEFAULT
};

const FONT_SEMIBOLD: Font = Font {
    weight: iced::font::Weight::Semibold,
    ..Font::DEFAULT
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActiveTab {
    FlashImage,
    VerifyDrive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetMode {
    Linux,
    Windows,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeMode {
    Fast,
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusKind {
    Idle,
    Working,
    Success,
    Danger,
}

#[derive(Debug, Clone)]
struct DeviceOption(UsbDevice);

impl PartialEq for DeviceOption {
    fn eq(&self, other: &Self) -> bool {
        self.0.path == other.0.path
            && self.0.size_bytes == other.0.size_bytes
            && self.0.read_only == other.0.read_only
            && self.0.mounts == other.0.mounts
    }
}

impl Eq for DeviceOption {}

impl fmt::Display for DeviceOption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let d = &self.0;
        let name = format!("{} {}", d.vendor, d.model);
        let ro = if d.read_only { " [RO]" } else { "" };
        write!(
            f,
            "{} — {} ({}){}",
            d.path.display(),
            name.trim(),
            format_gib(d.size_bytes),
            ro
        )
    }
}

#[derive(Debug, Clone)]
struct ConfirmModal {
    device: UsbDevice,
    operation_summary: String,
    launch: JobLaunch,
    acknowledged: bool,
    typed_yes: String,
}

#[derive(Debug, Clone)]
enum Message {
    SwitchTab(ActiveTab),
    RefreshDevices,
    DevicesLoaded(bool, Vec<UsbDevice>, Option<String>),
    HotplugEvent(DeviceWatchEvent),
    MountsChanged,
    SelectDevice(DeviceOption),

    PickImage,
    ImagePicked(Result<Option<PathBuf>, String>),
    FileDragHovered,
    FileDragLeft,
    FileDropped(PathBuf),
    ImageInspected(Result<(PathBuf, IsoInfo), String>),
    Sha256Changed(String),
    PickChecksumFile,
    ChecksumFileLoaded(Result<Option<(PathBuf, String)>, String>),

    SelectTargetMode(TargetMode),

    // Linux options
    ToggleVerify(bool),
    ToggleReread(bool),
    ToggleForce(bool),
    TogglePersistence(bool),
    TogglePersistenceAll(bool),
    PersistenceSizeSlider(u32),
    PersistenceSizeInput(String),
    PersistenceLabelChanged(String),
    TogglePersistenceConf(bool),

    // Windows options
    PickUefiNtfsOverride,
    UefiNtfsPicked(Result<Option<PathBuf>, String>),
    ClearUefiNtfsOverride,
    WinLabelChanged(String),
    ToggleWinBypassReqs(bool),
    ToggleWinBypassNro(bool),
    ToggleWinCreateUser(bool),
    WinLocalUserChanged(String),
    ToggleWinVerify(bool),

    // Verify / Probe tab
    SelectProbeMode(ProbeMode),

    // Actions & Modal
    RequestPrimaryAction,
    ModalToggleAck(bool),
    ModalInputChanged(String),
    ModalCancel,
    ModalConfirm,
    CancelActiveJob,
    CancelJobResponse(String, Result<bool, String>),
    JobUpdate(JobUpdate),
    ToggleLogDrawer,
}

pub struct RufyGui {
    bus: GuiBus,
    allow_loop: bool,
    daemon_connected: bool,
    daemon_note: Option<String>,

    active_tab: ActiveTab,
    devices: Vec<DeviceOption>,
    selected_device: Option<DeviceOption>,

    image_path: Option<PathBuf>,
    image_info: Option<IsoInfo>,
    image_error: Option<String>,
    file_drag_hovered: bool,
    sha256_input: String,
    sha256_source_file: Option<String>,
    sha256_verified: bool,

    target_mode: TargetMode,

    // Linux options
    verify_flash: bool,
    reread_part_table: bool,
    force_flash: bool,
    persistence_enabled: bool,
    persistence_use_all: bool,
    persistence_size_mib: u32,
    persistence_size_text: String,
    persistence_label: String,
    persistence_write_conf: bool,

    // Windows options
    uefi_ntfs_override: Option<PathBuf>,
    win_label: String,
    win_bypass_reqs: bool,
    win_bypass_nro: bool,
    win_create_user: bool,
    win_local_user: String,
    win_verify: bool,

    // Probe tab
    probe_mode: ProbeMode,
    probe_report: Option<ProbeReport>,
    probe_elapsed_secs: Option<f64>,

    // Runtime job state
    running: bool,
    active_job_id: Option<String>,
    cancel_requested: bool,
    job_started_at: Option<Instant>,
    status_line: String,
    status_kind: StatusKind,
    progress_pct: f32,
    progress_stats: String,
    show_log: bool,
    logs: Vec<String>,

    confirm_modal: Option<ConfirmModal>,
}

pub fn run(bus: GuiBus, allow_loop: bool, initial_image: Option<PathBuf>) -> iced::Result {
    iced::application(RufyGui::title, RufyGui::update, RufyGui::view)
        .subscription(RufyGui::subscription)
        .theme(RufyGui::theme)
        .window(window::Settings {
            size: Size::new(1020.0, 760.0),
            min_size: Some(Size::new(900.0, 680.0)),
            icon: theme::build_window_icon(),
            #[cfg(target_os = "linux")]
            platform_specific: window::settings::PlatformSpecific {
                application_id: "rufy-linux-gui".to_string(),
                ..Default::default()
            },
            ..Default::default()
        })
        .run_with(move || RufyGui::new(bus, allow_loop, initial_image))
}

fn app_window_event(
    event: iced::Event,
    _status: iced::event::Status,
    _id: window::Id,
) -> Option<Message> {
    match event {
        iced::Event::Window(window::Event::FileHovered(_)) => Some(Message::FileDragHovered),
        iced::Event::Window(window::Event::FilesHoveredLeft) => Some(Message::FileDragLeft),
        iced::Event::Window(window::Event::FileDropped(path)) => Some(Message::FileDropped(path)),
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            ..
        }) => Some(Message::ModalCancel),
        _ => None,
    }
}

impl RufyGui {
    fn new(bus: GuiBus, allow_loop: bool, initial_image: Option<PathBuf>) -> (Self, Task<Message>) {
        let mut app = Self {
            bus,
            allow_loop,
            daemon_connected: false,
            daemon_note: None,

            active_tab: ActiveTab::FlashImage,
            devices: Vec::new(),
            selected_device: None,

            image_path: None,
            image_info: None,
            image_error: None,
            file_drag_hovered: false,
            sha256_input: String::new(),
            sha256_source_file: None,
            sha256_verified: false,

            target_mode: TargetMode::Linux,

            verify_flash: true,
            reread_part_table: false,
            force_flash: false,
            persistence_enabled: false,
            persistence_use_all: true,
            persistence_size_mib: 512,
            persistence_size_text: "512".to_string(),
            persistence_label: "persistence".to_string(),
            persistence_write_conf: true,

            uefi_ntfs_override: None,
            win_label: String::new(),
            win_bypass_reqs: true,
            win_bypass_nro: true,
            win_create_user: false,
            win_local_user: std::env::var("USER").unwrap_or_default(),
            win_verify: true,

            probe_mode: ProbeMode::Fast,
            probe_report: None,
            probe_elapsed_secs: None,

            running: false,
            active_job_id: None,
            cancel_requested: false,
            job_started_at: None,
            status_line: "Ready · O_DIRECT | O_EXCL | flock".to_string(),
            status_kind: StatusKind::Idle,
            progress_pct: 0.0,
            progress_stats: String::new(),
            show_log: false,
            logs: vec!["Rufy Linux GUI initialized.".to_string()],

            confirm_modal: None,
        };

        let refresh = app.refresh_task();
        let init = if let Some(path) = initial_image {
            if path.is_file() {
                Task::batch([refresh, app.load_image_path("CLI image", path)])
            } else {
                let msg = format!("Image path is not a regular file: {}", path.display());
                app.image_error = Some(msg.clone());
                app.push_log(format!("[ERROR] {msg}"));
                refresh
            }
        } else {
            refresh
        };
        (app, init)
    }

    fn title(&self) -> String {
        format!("Rufy Linux v{}", env!("CARGO_PKG_VERSION"))
    }

    fn theme(&self) -> Theme {
        theme::app_theme()
    }

    fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            backend::udev_watch_subscription(self.allow_loop).map(Message::HotplugEvent),
            backend::mountinfo_watch_subscription().map(|()| Message::MountsChanged),
            iced::event::listen_with(app_window_event),
        ])
    }

    fn load_image_path(&mut self, source_verb: &str, path: PathBuf) -> Task<Message> {
        self.image_error = None;
        self.sha256_verified = false;
        self.push_log(format!("{source_verb}: {}", path.display()));
        Task::perform(
            backend::inspect_selected_image(path),
            Message::ImageInspected,
        )
    }

    fn clamp_persistence_size(&mut self) {
        let max_mib = self.max_persistence_mib();
        if self.persistence_size_mib > max_mib {
            self.persistence_size_mib = max_mib;
            self.persistence_size_text = max_mib.to_string();
        }
    }

    fn push_log(&mut self, line: impl Into<String>) {
        self.logs.push(line.into());
        if self.logs.len() > 250 {
            let excess = self.logs.len() - 250;
            self.logs.drain(0..excess);
        }
    }

    fn refresh_task(&self) -> Task<Message> {
        Task::perform(
            backend::refresh_devices(self.bus, self.allow_loop),
            |(ok, devs, note)| Message::DevicesLoaded(ok, devs, note),
        )
    }

    fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::SwitchTab(tab) => {
                if !self.running {
                    self.active_tab = tab;
                }
            }
            Message::RefreshDevices => {
                return self.refresh_task();
            }
            Message::DevicesLoaded(connected, raw_devs, note) => {
                self.daemon_connected = connected;
                self.daemon_note = note;
                let prev_path = self.selected_device.as_ref().map(|d| d.0.path.clone());
                self.devices = raw_devs.into_iter().map(DeviceOption).collect();

                self.selected_device = prev_path
                    .and_then(|p| self.devices.iter().find(|d| d.0.path == p).cloned())
                    .or_else(|| self.devices.first().cloned());
                self.clamp_persistence_size();

                if let Some(ref modal) = self.confirm_modal
                    && !self.devices.iter().any(|d| {
                        d.0.path == modal.device.path
                            && d.0.size_bytes == modal.device.size_bytes
                            && d.0.serial == modal.device.serial
                    })
                {
                    self.push_log(format!(
                        "[WARN] Closed confirmation: {} was disconnected or changed.",
                        modal.device.path.display()
                    ));
                    self.confirm_modal = None;
                }
            }
            Message::HotplugEvent(ev) => match ev.action {
                DeviceWatchAction::Added => {
                    self.push_log(format!("[udev] Device connected: {}", ev.path.display()));
                    return self.refresh_task();
                }
                DeviceWatchAction::Changed => {
                    return self.refresh_task();
                }
                DeviceWatchAction::Removed => {
                    self.push_log(format!("[udev] Device removed: {}", ev.path.display()));
                    return self.refresh_task();
                }
                DeviceWatchAction::Present => {}
            },
            Message::MountsChanged => {
                if !self.running {
                    return self.refresh_task();
                }
            }
            Message::SelectDevice(dev) => {
                if !self.running {
                    self.selected_device = Some(dev);
                    self.clamp_persistence_size();
                }
            }

            Message::PickImage => {
                if !self.running {
                    return Task::perform(backend::pick_image_file(), Message::ImagePicked);
                }
            }
            Message::ImagePicked(Ok(Some(path))) => {
                return self.load_image_path("Inspecting image", path);
            }
            Message::ImagePicked(Ok(None)) => {}
            Message::ImagePicked(Err(err)) => {
                self.status_kind = StatusKind::Danger;
                self.status_line = err.clone();
                self.push_log(format!("[WARN] {err}"));
            }
            Message::FileDragHovered => {
                if !self.running && self.confirm_modal.is_none() {
                    self.file_drag_hovered = true;
                }
            }
            Message::FileDragLeft => {
                self.file_drag_hovered = false;
            }
            Message::FileDropped(path) => {
                self.file_drag_hovered = false;
                if self.running || self.confirm_modal.is_some() {
                    return Task::none();
                }
                self.active_tab = ActiveTab::FlashImage;
                if !path.is_file() {
                    let msg = format!("Dropped path is not a regular file: {}", path.display());
                    self.image_error = Some(msg.clone());
                    self.push_log(format!("[ERROR] {msg}"));
                    return Task::none();
                }
                return self.load_image_path("Dropped image", path);
            }
            Message::ImageInspected(Ok((path, info))) => {
                let auto_win = info.is_windows_iso_candidate();
                self.target_mode = if auto_win {
                    TargetMode::Windows
                } else {
                    TargetMode::Linux
                };
                if !info.volume_id.starts_with('<') && !info.volume_id.is_empty() {
                    self.win_label = info.volume_id.clone();
                } else {
                    self.win_label.clear();
                }
                self.push_log(format!(
                    "Loaded {} ({}, {:?}, vol='{}')",
                    path.display(),
                    format_gib(info.size),
                    info.kind,
                    info.volume_id
                ));
                self.image_path = Some(path);
                self.image_info = Some(info);
                self.image_error = None;
                self.clamp_persistence_size();
            }
            Message::ImageInspected(Err(err)) => {
                self.image_error = Some(err.clone());
                self.push_log(format!("[ERROR] Image inspect failed: {err}"));
            }

            Message::Sha256Changed(v) => {
                if !self.running {
                    self.sha256_input = v;
                    self.sha256_source_file = None;
                    self.sha256_verified = false;
                }
            }
            Message::PickChecksumFile => {
                if !self.running {
                    return Task::perform(
                        backend::pick_checksum_file(self.image_path.clone()),
                        Message::ChecksumFileLoaded,
                    );
                }
            }
            Message::ChecksumFileLoaded(Ok(Some((path, hex)))) => {
                self.sha256_input = hex;
                self.sha256_source_file = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .map(ToOwned::to_owned);
                self.sha256_verified = false;
                self.push_log(format!("Loaded SHA-256 from {}", path.display()));
            }
            Message::ChecksumFileLoaded(Ok(None)) => {}
            Message::ChecksumFileLoaded(Err(err)) => {
                self.status_kind = StatusKind::Danger;
                self.status_line = err.clone();
                self.push_log(format!("[ERROR] {err}"));
            }

            Message::SelectTargetMode(mode) => {
                if !self.running {
                    self.target_mode = mode;
                }
            }

            // Linux & Windows options (ignored while a flash/probe job is active)
            Message::ToggleVerify(v) if !self.running => self.verify_flash = v,
            Message::ToggleReread(v) if !self.running => self.reread_part_table = v,
            Message::ToggleForce(v) if !self.running => self.force_flash = v,
            Message::TogglePersistence(v) if !self.running => self.persistence_enabled = v,
            Message::TogglePersistenceAll(v) if !self.running => self.persistence_use_all = v,
            Message::PersistenceSizeSlider(mib) if !self.running => {
                self.persistence_size_mib = mib;
                self.persistence_size_text = mib.to_string();
            }
            Message::PersistenceSizeInput(s) if !self.running => {
                if s.chars().all(|c| c.is_ascii_digit()) {
                    self.persistence_size_text = s.clone();
                    if let Ok(v) = s.parse::<u32>() {
                        self.persistence_size_mib = v.clamp(16, self.max_persistence_mib());
                    }
                }
            }
            Message::PersistenceLabelChanged(s) if !self.running => self.persistence_label = s,
            Message::TogglePersistenceConf(v) if !self.running => self.persistence_write_conf = v,

            // Windows options
            Message::PickUefiNtfsOverride => {
                if !self.running {
                    return Task::perform(backend::pick_uefi_ntfs_file(), Message::UefiNtfsPicked);
                }
            }
            Message::UefiNtfsPicked(Ok(Some(path))) => {
                self.push_log(format!("UEFI:NTFS override set: {}", path.display()));
                self.uefi_ntfs_override = Some(path);
            }
            Message::UefiNtfsPicked(Ok(None)) => {}
            Message::UefiNtfsPicked(Err(err)) => {
                self.status_kind = StatusKind::Danger;
                self.status_line = err.clone();
                self.push_log(format!("[WARN] {err}"));
            }
            Message::ClearUefiNtfsOverride if !self.running => {
                self.uefi_ntfs_override = None;
            }
            Message::WinLabelChanged(s) if !self.running => self.win_label = s,
            Message::ToggleWinBypassReqs(v) if !self.running => self.win_bypass_reqs = v,
            Message::ToggleWinBypassNro(v) if !self.running => self.win_bypass_nro = v,
            Message::ToggleWinCreateUser(v) if !self.running => self.win_create_user = v,
            Message::WinLocalUserChanged(s) if !self.running => self.win_local_user = s,
            Message::ToggleWinVerify(v) if !self.running => self.win_verify = v,

            // Ignored while self.running is true
            Message::ToggleVerify(_)
            | Message::ToggleReread(_)
            | Message::ToggleForce(_)
            | Message::TogglePersistence(_)
            | Message::TogglePersistenceAll(_)
            | Message::PersistenceSizeSlider(_)
            | Message::PersistenceSizeInput(_)
            | Message::PersistenceLabelChanged(_)
            | Message::TogglePersistenceConf(_)
            | Message::ClearUefiNtfsOverride
            | Message::WinLabelChanged(_)
            | Message::ToggleWinBypassReqs(_)
            | Message::ToggleWinBypassNro(_)
            | Message::ToggleWinCreateUser(_)
            | Message::WinLocalUserChanged(_)
            | Message::ToggleWinVerify(_) => {}

            // Probe
            Message::SelectProbeMode(mode) => {
                if !self.running {
                    self.probe_mode = mode;
                }
            }

            // Primary action -> pre-flight validate -> open Confirmation Modal
            Message::RequestPrimaryAction => {
                if self.running {
                    return Task::none();
                }
                match self.prepare_confirmation_modal() {
                    Ok(modal) => self.confirm_modal = Some(modal),
                    Err(err) => {
                        self.status_kind = StatusKind::Danger;
                        self.status_line = err.clone();
                        self.push_log(format!("[ERROR] {err}"));
                    }
                }
            }

            Message::ModalToggleAck(v) => {
                if let Some(m) = &mut self.confirm_modal {
                    m.acknowledged = v;
                }
            }
            Message::ModalInputChanged(v) => {
                if let Some(m) = &mut self.confirm_modal {
                    m.typed_yes = v;
                }
            }
            Message::ModalCancel => {
                self.confirm_modal = None;
            }
            Message::ModalConfirm => {
                let Some(modal) = self.confirm_modal.take() else {
                    return Task::none();
                };
                if !modal.acknowledged || modal.typed_yes.trim() != "YES" {
                    self.confirm_modal = Some(modal);
                    return Task::none();
                }
                self.running = true;
                self.active_job_id = None;
                self.cancel_requested = false;
                self.job_started_at = Some(Instant::now());
                self.progress_pct = 0.0;
                self.progress_stats.clear();
                self.status_kind = StatusKind::Working;
                self.status_line = "Requesting Polkit authorization via rufy-linuxd...".to_string();
                if matches!(modal.launch, JobLaunch::Probe { .. }) {
                    self.probe_report = None;
                    self.probe_elapsed_secs = None;
                }
                self.push_log(format!(
                    "Starting {} on {}",
                    modal.operation_summary,
                    modal.device.path.display()
                ));

                return Task::run(
                    backend::run_daemon_job_stream(self.bus, modal.launch),
                    Message::JobUpdate,
                );
            }

            Message::CancelActiveJob => {
                if self.running && !self.cancel_requested {
                    self.cancel_requested = true;
                    self.status_line = "Cancelling job and scrubbing boot sectors...".to_string();
                    self.push_log("Cancellation requested by user.");
                    if let Some(job_id) = self.active_job_id.clone() {
                        return self.cancel_job_task(job_id);
                    }
                }
            }
            Message::CancelJobResponse(job_id, Err(err)) => {
                if self.running && self.active_job_id.as_deref() == Some(job_id.as_str()) {
                    self.cancel_requested = false;
                    self.status_line = format!("Cancel failed: {err}");
                    self.push_log(format!("[WARN] Cancel request failed: {err}"));
                }
            }
            Message::CancelJobResponse(_, Ok(_)) => {}

            Message::JobUpdate(update) => {
                return self.handle_job_update(update);
            }

            Message::ToggleLogDrawer => {
                self.show_log = !self.show_log;
            }
        }

        Task::none()
    }

    fn cancel_job_task(&self, job_id: String) -> Task<Message> {
        let bus = self.bus;
        Task::perform(
            async move {
                let res = backend::cancel_daemon_job(bus, job_id.clone()).await;
                (job_id, res)
            },
            |(job_id, res)| Message::CancelJobResponse(job_id, res),
        )
    }

    fn finish_job(&mut self, kind: StatusKind, status_line: String, completed: bool) -> Task<Message> {
        self.running = false;
        self.active_job_id = None;
        self.cancel_requested = false;
        self.status_kind = kind;
        self.status_line = status_line;
        if completed {
            self.progress_pct = 100.0;
            let elapsed = self
                .job_started_at
                .map(|t| t.elapsed().as_secs_f64())
                .unwrap_or(0.0);
            self.progress_stats = format!("100%  ·  {elapsed:.1} s");
        }
        self.refresh_task()
    }

    fn handle_job_update(&mut self, update: JobUpdate) -> Task<Message> {
        match update {
            JobUpdate::Started(job_id) => {
                self.active_job_id = Some(job_id.clone());
                self.push_log(format!("Daemon started job {job_id}"));
                if self.cancel_requested {
                    return self.cancel_job_task(job_id);
                }
            }
            JobUpdate::Event(ev) => match ev {
                OwnedEvent::Stage { stage, message } => {
                    self.status_line = message.clone();
                    self.push_log(format!("[{stage}] {message}"));
                }
                OwnedEvent::Warning { message } => {
                    self.push_log(format!("[WARN] {message}"));
                }
                OwnedEvent::Progress {
                    bytes,
                    total_bytes,
                    bytes_per_sec,
                    ..
                } => {
                    if total_bytes > 0 {
                        let pct = ((bytes as f64 / total_bytes as f64) * 100.0).clamp(0.0, 100.0);
                        self.progress_pct = pct as f32;
                        self.progress_stats = format!(
                            "{pct:.0}%  ·  {} / {}  ·  {}",
                            format_size(bytes),
                            format_size(total_bytes),
                            format_rate(bytes_per_sec)
                        );
                    } else {
                        self.progress_pct = 0.0;
                        self.progress_stats = format!(
                            "{}  ·  {} (streaming)",
                            format_size(bytes),
                            format_rate(bytes_per_sec)
                        );
                    }
                }
                OwnedEvent::FlashComplete {
                    bytes_written,
                    sha256,
                    verified,
                    device,
                    source_sha256,
                    persistence,
                    ..
                } => {
                    if source_sha256.is_some() {
                        self.sha256_verified = true;
                    }
                    self.push_log(format!(
                        "[DONE] Written {bytes_written} bytes to {device} · SHA-256: {sha256}"
                    ));
                    if let Some(p) = persistence {
                        self.push_log(format!(
                            "[DONE] Persistence part #{} ({:?}, {}, label '{}')",
                            p.partition_number,
                            p.scheme,
                            format_size(p.size_bytes),
                            p.label
                        ));
                    }
                    return self.finish_job(
                        StatusKind::Success,
                        format!(
                            "Flash complete ({}) — safe to unplug {device}",
                            if verified { "SHA-256 verified" } else { "unverified" }
                        ),
                        true,
                    );
                }
                OwnedEvent::WindowsFlashComplete { summary } => {
                    if summary.source_sha256.is_some() {
                        self.sha256_verified = true;
                    }
                    self.push_log(format!(
                        "[DONE] Copied {} files ({}) · UEFI:NTFS SHA-256: {}",
                        summary.files_copied,
                        format_size(summary.bytes_copied),
                        summary.uefi_ntfs_sha256
                    ));
                    return self.finish_job(
                        StatusKind::Success,
                        format!(
                            "Windows USB ready (NTFS + UEFI:NTFS) — safe to unplug {}",
                            summary.device
                        ),
                        true,
                    );
                }
                OwnedEvent::ProbeComplete { device, report } => {
                    let elapsed = self
                        .job_started_at
                        .map(|t| t.elapsed().as_secs_f64())
                        .unwrap_or(0.0);
                    self.probe_elapsed_secs = Some(elapsed);
                    let failed = report.verdict.is_failure();
                    self.push_log(format!(
                        "[PROBE] {device}: {} (usable {} / reported {}, bad blocks: {})",
                        report.verdict.label(),
                        format_size(report.usable_bytes),
                        format_size(report.reported_bytes),
                        report.bad_blocks
                    ));
                    let status_line = if failed {
                        "Probe complete  ·  drive is FAKE or defective".to_string()
                    } else {
                        format!("Probe complete  ·  {}", report.verdict.label())
                    };
                    self.probe_report = Some(report);
                    return self.finish_job(
                        if failed { StatusKind::Danger } else { StatusKind::Success },
                        status_line,
                        true,
                    );
                }
                OwnedEvent::Cancelled { message } => {
                    self.push_log(format!("[CANCELLED] {message}"));
                    return self.finish_job(
                        StatusKind::Danger,
                        format!("Cancelled: {message}"),
                        false,
                    );
                }
                OwnedEvent::Error { message } => {
                    self.push_log(format!("[ERROR] {message}"));
                    return self.finish_job(StatusKind::Danger, format!("Error: {message}"), false);
                }
            },
            JobUpdate::StreamEnded(err) => {
                if self.running {
                    let msg = err.unwrap_or_else(|| "Daemon job stream ended unexpectedly.".into());
                    self.push_log(format!("[ERROR] {msg}"));
                    return self.finish_job(StatusKind::Danger, msg, false);
                }
            }
        }
        Task::none()
    }

    fn prepare_confirmation_modal(&self) -> Result<ConfirmModal, String> {
        if !self.daemon_connected {
            return Err("rufy-linuxd is not connected. Start rufy-linuxd.service first.".into());
        }
        let dev = self
            .selected_device
            .as_ref()
            .map(|d| d.0.clone())
            .ok_or_else(|| "Select a target USB drive first.".to_string())?;
        if dev.read_only {
            return Err(format!(
                "{} is read-only (hardware write-protect switch or failing NAND).",
                dev.path.display()
            ));
        }

        match self.active_tab {
            ActiveTab::VerifyDrive => {
                let full = self.probe_mode == ProbeMode::Full;
                let summary = if full {
                    "Full-Media Probe (100% destructive PRNG write + O_DIRECT verify)".to_string()
                } else {
                    "Fast Sparse Probe (destructive LBA-tagged wrap & blackhole check)".to_string()
                };
                Ok(ConfirmModal {
                    operation_summary: summary,
                    launch: JobLaunch::Probe {
                        device: dev.path.to_string_lossy().into_owned(),
                        full,
                        allow_loop: self.allow_loop,
                    },
                    device: dev,
                    acknowledged: false,
                    typed_yes: String::new(),
                })
            }
            ActiveTab::FlashImage => {
                let iso_path = self
                    .image_path
                    .clone()
                    .ok_or_else(|| "Select a source ISO or disk image first.".to_string())?;
                let info = self
                    .image_info
                    .as_ref()
                    .ok_or_else(|| "Source image has not been inspected yet.".to_string())?;

                let expected_sha256 = if self.sha256_input.trim().is_empty() {
                    None
                } else {
                    Some(
                        image::normalize_sha256(&self.sha256_input)
                            .map_err(|e| format!("{e:#}"))?,
                    )
                };

                match self.target_mode {
                    TargetMode::Linux => {
                        if !info.is_raw_usb_bootable() && !self.force_flash {
                            return Err(format!(
                                "Non-hybrid image ({}). Switch to Windows mode or enable Force.",
                                info.summary_label()
                            ));
                        }
                        if !info.compression.is_compressed() && info.size > dev.size_bytes {
                            return Err(format!(
                                "Image ({}) exceeds {} capacity ({}).",
                                format_size(info.size),
                                dev.path.display(),
                                format_size(dev.size_bytes)
                            ));
                        }
                        let persistence = if self.persistence_enabled {
                            if !info.supports_persistence() {
                                return Err(
                                    "Cannot create persistence: image lacks MBR/GPT partition table."
                                        .into(),
                                );
                            }
                            let size_mib = if self.persistence_use_all {
                                None
                            } else {
                                let parsed = self
                                    .persistence_size_text
                                    .trim()
                                    .parse::<u64>()
                                    .map_err(|_| "Enter a valid persistence size in MiB.".to_string())?;
                                Some(parsed)
                            };
                            let opts = PersistenceOptions {
                                size_mib,
                                label: self.persistence_label.trim().to_string(),
                                write_persistence_conf: self.persistence_write_conf,
                            };
                            persistence::validate_options(&opts).map_err(|e| format!("{e:#}"))?;
                            if !info.compression.is_compressed() {
                                persistence::preflight_capacity(
                                    dev.size_bytes,
                                    512,
                                    info.size,
                                    info.has_gpt_header,
                                    &opts,
                                )
                                .map_err(|e| format!("{e:#}"))?;
                            }
                            Some(opts)
                        } else {
                            None
                        };

                        let fname = iso_path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("image");
                        let summary = if let Some(ref p) = persistence {
                            format!(
                                "Linux Flash ({fname}) + ext4 Persistence ('{}')",
                                p.label
                            )
                        } else {
                            format!("Linux Flash ({fname})")
                        };
                        Ok(ConfirmModal {
                            operation_summary: summary,
                            launch: JobLaunch::LinuxFlash {
                                iso_path,
                                request: FlashRequest {
                                    device: dev.path.to_string_lossy().into_owned(),
                                    verify: self.verify_flash,
                                    reread: self.reread_part_table,
                                    force: self.force_flash,
                                    allow_loop: self.allow_loop,
                                    persistence,
                                    expected_sha256,
                                },
                            },
                            device: dev,
                            acknowledged: false,
                            typed_yes: String::new(),
                        })
                    }
                    TargetMode::Windows => {
                        if info.compression.is_compressed() {
                            return Err(format!(
                                "Windows mode requires an uncompressed .iso (detected {}).",
                                info.compression.as_str()
                            ));
                        }
                        // Ensure uefi-ntfs.img is available before prompting user
                        windows::open_uefi_ntfs_file(self.uefi_ntfs_override.as_deref())
                            .map_err(|e| format!("{e:#}"))?;

                        let label = (!self.win_label.trim().is_empty())
                            .then(|| self.win_label.trim().to_string());
                        let local_user = (self.win_create_user && !self.win_local_user.trim().is_empty())
                            .then(|| self.win_local_user.trim().to_string());
                        let unattend = WindowsUnattendOptions {
                            bypass_requirements: self.win_bypass_reqs,
                            bypass_nro: self.win_bypass_nro,
                            local_user,
                        };
                        let check_opts = WindowsFlashOptions {
                            label: label.clone(),
                            verify: self.win_verify,
                            reread_part_table: self.reread_part_table,
                            force: self.force_flash,
                            expected_sha256: expected_sha256.clone(),
                            unattend: unattend.clone(),
                        };
                        windows::validate_windows_options(&check_opts)
                            .map_err(|e| format!("{e:#}"))?;

                        let fname = iso_path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("Windows.iso");
                        Ok(ConfirmModal {
                            operation_summary: format!(
                                "Windows 10/11 Rufus Layout ({fname} -> NTFS + UEFI:NTFS)"
                            ),
                            launch: JobLaunch::WindowsFlash {
                                iso_path,
                                uefi_ntfs_override: self.uefi_ntfs_override.clone(),
                                request: WindowsFlashRequest {
                                    device: dev.path.to_string_lossy().into_owned(),
                                    verify: self.win_verify,
                                    reread: self.reread_part_table,
                                    force: self.force_flash,
                                    allow_loop: self.allow_loop,
                                    label,
                                    expected_sha256,
                                    unattend,
                                },
                            },
                            device: dev,
                            acknowledged: false,
                            typed_yes: String::new(),
                        })
                    }
                }
            }
        }
    }

    fn max_persistence_mib(&self) -> u32 {
        let dev_mib = self
            .selected_device
            .as_ref()
            .map(|d| d.0.size_bytes / (1024 * 1024))
            .unwrap_or(4096);
        let iso_mib = self
            .image_info
            .as_ref()
            .map(|i| i.size / (1024 * 1024))
            .unwrap_or(0);
        dev_mib.saturating_sub(iso_mib + 16).clamp(16, 1_048_576) as u32
    }

    fn can_start_primary(&self) -> bool {
        if self.running || !self.daemon_connected {
            return false;
        }
        let Some(ref dev) = self.selected_device else {
            return false;
        };
        if dev.0.read_only {
            return false;
        }
        match self.active_tab {
            ActiveTab::FlashImage => self.image_path.is_some() && self.image_info.is_some(),
            ActiveTab::VerifyDrive => true,
        }
    }

    fn view(&self) -> Element<'_, Message> {
        let body: Element<'_, Message> = match self.active_tab {
            ActiveTab::FlashImage => self.view_flash_tab(),
            ActiveTab::VerifyDrive => self.view_verify_tab(),
        };

        let main_layout = column![
            self.view_header(),
            container(
                column![
                    container(body).height(Length::Fill).width(Length::Fill),
                    self.view_bottom_dock(),
                ]
                .spacing(14)
            )
            .padding(16)
            .width(Length::Fill)
            .height(Length::Fill),
        ]
        .width(Length::Fill)
        .height(Length::Fill);

        if let Some(ref modal) = self.confirm_modal {
            Stack::new()
                .push(main_layout)
                .push(self.view_confirm_modal(modal))
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            main_layout.into()
        }
    }

    fn view_header(&self) -> Element<'_, Message> {
        let logo = container(text("USB").size(11).font(FONT_BOLD).color(theme::TEXT_PRIMARY))
            .padding([5, 7])
            .style(theme::icon_badge_style);

        let version_badge = container(
            text(format!("v{}", env!("CARGO_PKG_VERSION")))
                .size(12)
                .font(Font::MONOSPACE)
                .color(theme::TEXT_SECONDARY),
        )
        .padding([3, 8])
        .style(theme::pill_neutral_style);

        let left = row![
            logo,
            text("Rufy Linux").size(17).font(FONT_BOLD).color(theme::TEXT_PRIMARY),
            version_badge,
        ]
        .spacing(10)
        .align_y(Alignment::Center);

        let flash_tab = button(
            text("Flash Image")
                .size(14)
                .font(FONT_SEMIBOLD)
                .align_x(iced::alignment::Horizontal::Center),
        )
        .padding([8, 22])
        .style(theme::tab_button_style(self.active_tab == ActiveTab::FlashImage))
        .on_press_maybe((!self.running).then_some(Message::SwitchTab(ActiveTab::FlashImage)));

        let verify_tab = button(
            text("Verify Drive")
                .size(14)
                .font(FONT_SEMIBOLD)
                .align_x(iced::alignment::Horizontal::Center),
        )
        .padding([8, 22])
        .style(theme::tab_button_style(self.active_tab == ActiveTab::VerifyDrive))
        .on_press_maybe((!self.running).then_some(Message::SwitchTab(ActiveTab::VerifyDrive)));

        let tabs = row![flash_tab, verify_tab].spacing(4);

        let (dot_color, status_text) = if self.daemon_connected {
            (theme::GREEN_TEXT, "rufy-linuxd · Connected")
        } else {
            (theme::AMBER_TEXT, "rufy-linuxd · Offline")
        };

        let daemon_pill = container(
            row![
                text("●").size(11).color(dot_color),
                text(status_text).size(12).color(theme::TEXT_PRIMARY),
            ]
            .spacing(7)
            .align_y(Alignment::Center),
        )
        .padding([6, 12])
        .style(theme::pill_neutral_style);

        let refresh_btn = button(text("Refresh").size(12).font(FONT_SEMIBOLD))
            .padding([6, 12])
            .style(theme::secondary_button_style)
            .on_press_maybe((!self.running).then_some(Message::RefreshDevices));

        let right = row![daemon_pill, refresh_btn]
            .spacing(8)
            .align_y(Alignment::Center);

        container(
            row![left, horizontal_space(), tabs, horizontal_space(), right]
                .align_y(Alignment::Center)
                .width(Length::Fill),
        )
        .padding([10, 18])
        .width(Length::Fill)
        .style(theme::header_bar_style)
        .into()
    }

    fn view_device_card(&self, compact: bool) -> Element<'_, Message> {
        let header = row![
            text("Target USB Drive")
                .size(15)
                .font(FONT_SEMIBOLD)
                .color(theme::TEXT_PRIMARY),
            horizontal_space(),
            container(
                text("udev hotplug active")
                    .size(11)
                    .font(FONT_SEMIBOLD)
                    .color(theme::GREEN_TEXT)
            )
            .padding([4, 10])
            .style(theme::pill_green_style),
        ]
        .align_y(Alignment::Center);

        let picker = pick_list(
            self.devices.as_slice(),
            self.selected_device.as_ref(),
            Message::SelectDevice,
        )
        .placeholder(if self.devices.is_empty() {
            "No USB drives detected — plug in a USB stick"
        } else {
            "Select target USB drive"
        })
        .padding([10, 12])
        .width(Length::Fill)
        .style(theme::pick_list_style);

        let mut col = column![header, picker].spacing(10);

        if let Some(ref dev) = self.selected_device {
            if dev.0.read_only {
                col = col.push(
                    container(
                        text("▲ Read-only device — hardware write-protect switch or failing NAND")
                            .size(12)
                            .color(theme::RED_TEXT),
                    )
                    .padding([6, 10])
                    .width(Length::Fill)
                    .style(theme::pill_red_style),
                );
            }
            if !dev.0.mounts.is_empty() {
                let mounts_joined = dev.0.mounts.join(", ");
                col = col.push(
                    container(
                        text(format!("▲ Mounted: {mounts_joined} (will unmount safely)"))
                            .size(12)
                            .color(theme::AMBER_TEXT),
                    )
                    .padding([6, 10])
                    .style(theme::pill_amber_style),
                );
            }
        }

        if let Some(ref note) = self.daemon_note {
            col = col.push(
                container(text(note).size(12).color(theme::AMBER_TEXT))
                    .padding([6, 10])
                    .width(Length::Fill)
                    .style(theme::pill_amber_style),
            );
        }

        if !compact {
            col = col.push(
                text("System disks & LUKS/LVM/RAID volumes are protected.")
                    .size(12)
                    .color(theme::TEXT_MUTED),
            );
        }

        container(col)
            .padding(16)
            .width(Length::Fill)
            .style(theme::card_style)
            .into()
    }

    fn view_flash_tab(&self) -> Element<'_, Message> {
        let left_col = column![self.view_device_card(false), self.view_source_image_card()]
            .spacing(14)
            .width(Length::FillPortion(50));

        let right_col = column![self.view_target_mode_card(), self.view_options_card()]
            .spacing(14)
            .width(Length::FillPortion(50));

        row![left_col, right_col]
            .spacing(14)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn view_source_image_card(&self) -> Element<'_, Message> {
        let header = row![
            text("Source Image")
                .size(15)
                .font(FONT_SEMIBOLD)
                .color(theme::TEXT_PRIMARY),
            horizontal_space(),
            button(text("Select ISO / IMG...").size(13).font(FONT_SEMIBOLD))
                .padding([7, 14])
                .style(theme::secondary_button_style)
                .on_press_maybe((!self.running).then_some(Message::PickImage)),
        ]
        .align_y(Alignment::Center);

        let summary_box: Element<'_, Message> = if self.file_drag_hovered {
            container(
                column![
                    text("Drop ISO / IMG file to load...")
                        .size(14)
                        .font(FONT_BOLD)
                        .color(theme::BLUE_TINT_TEXT),
                    text("Release mouse button to inspect bootability and auto-select Linux or Windows mode.")
                        .size(12)
                        .color(theme::TEXT_SECONDARY),
                ]
                .spacing(4),
            )
            .padding(14)
            .width(Length::Fill)
            .style(theme::pill_blue_style)
            .into()
        } else if let Some(ref err) = self.image_error {
            container(text(format!("Inspect error: {err}")).size(12).color(theme::RED_TEXT))
                .padding(12)
                .width(Length::Fill)
                .style(theme::pill_red_style)
                .into()
        } else if let (Some(path), Some(info)) = (&self.image_path, &self.image_info) {
            let fname = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("<image>");

            let mut chips = Row::new().spacing(6).align_y(Alignment::Center);
            if info.has_udf {
                chips = chips.push(chip("UDF"));
            }
            if info.has_iso9660 {
                chips = chips.push(chip("ISO 9660"));
            }
            let kind_label = match info.kind {
                ImageKind::HybridLinuxIso => "Hybrid Linux ISO",
                ImageKind::RawBootableImage => "Raw Bootable IMG",
                ImageKind::NonHybridIso => "Non-Hybrid ISO",
                ImageKind::Unknown => "Unknown Format",
            };
            chips = chips.push(chip(kind_label));
            if info.has_gpt_header {
                chips = chips.push(chip("GPT"));
            }
            if info.has_mbr_boot_sig {
                chips = chips.push(chip("MBR"));
            }
            if info.has_el_torito {
                chips = chips.push(chip("El Torito"));
            }
            if info.compression.is_compressed() {
                chips = chips.push(
                    container(
                        text(info.compression.as_str().to_uppercase())
                            .size(11)
                            .font(FONT_BOLD)
                            .color(theme::BLUE_TINT_TEXT),
                    )
                    .padding([3, 8])
                    .style(theme::pill_blue_style),
                );
            }

            let mut details = column![
                row![
                    text(fname).size(14).font(FONT_BOLD).color(theme::TEXT_PRIMARY),
                    text(format!(" ·  {}", format_gib(info.size)))
                        .size(13)
                        .font(Font::MONOSPACE)
                        .color(theme::TEXT_SECONDARY),
                ]
                .align_y(Alignment::Center),
                chips,
                text(format!("Volume ID: {}", info.volume_id))
                    .size(12)
                    .font(Font::MONOSPACE)
                    .color(theme::TEXT_SECONDARY),
            ]
            .spacing(8);

            if info.is_windows_iso_candidate() && self.target_mode == TargetMode::Linux {
                details = details.push(
                    text("Tip: Non-hybrid Windows ISO detected — switch to Windows 10/11 mode.")
                        .size(11)
                        .color(theme::AMBER_TEXT),
                );
            }

            container(details)
                .padding(12)
                .width(Length::Fill)
                .style(theme::inner_box_style)
                .into()
        } else {
            container(
                column![
                    text("No image selected")
                        .size(13)
                        .font(FONT_SEMIBOLD)
                        .color(theme::TEXT_SECONDARY),
                    text("Drag & drop an ISO / IMG here, or click Select ISO / IMG... (.iso, .img, .xz, .zst, .gz)")
                        .size(12)
                        .color(theme::TEXT_MUTED),
                ]
                .spacing(4),
            )
            .padding(14)
            .width(Length::Fill)
            .style(theme::inner_box_style)
            .into()
        };

        let sha_status: Element<'_, Message> = if self.sha256_verified {
            text("✓ Verified")
                .size(12)
                .font(FONT_SEMIBOLD)
                .color(theme::GREEN_TEXT)
                .into()
        } else if self.sha256_input.trim().is_empty() {
            text("Optional (checked pre-wipe)")
                .size(11)
                .color(theme::TEXT_MUTED)
                .into()
        } else if image::normalize_sha256(&self.sha256_input).is_ok() {
            let lbl = match &self.sha256_source_file {
                Some(f) => format!("✓ Ready ({f})"),
                None => "✓ Valid SHA-256".to_string(),
            };
            text(lbl)
                .size(12)
                .font(FONT_SEMIBOLD)
                .color(theme::GREEN_TEXT)
                .into()
        } else {
            text("Invalid 64-hex digest")
                .size(11)
                .color(theme::RED_TEXT)
                .into()
        };

        let sha_input_row = row![
            text_input("SHA-256 hex digest...", &self.sha256_input)
                .on_input_maybe((!self.running).then_some(Message::Sha256Changed))
                .font(Font::MONOSPACE)
                .size(12)
                .padding([8, 10])
                .width(Length::Fill)
                .style(theme::input_style),
            button(text("Load SHA256SUMS...").size(12).font(FONT_SEMIBOLD))
                .padding([8, 12])
                .style(theme::secondary_button_style)
                .on_press_maybe((!self.running).then_some(Message::PickChecksumFile)),
        ]
        .spacing(8)
        .align_y(Alignment::Center);

        let checksum_section = column![
            row![
                text("Pre-Flash Checksum")
                    .size(13)
                    .font(FONT_SEMIBOLD)
                    .color(theme::TEXT_SECONDARY),
                horizontal_space(),
                sha_status,
            ]
            .align_y(Alignment::Center),
            sha_input_row,
        ]
        .spacing(8);

        container(column![header, summary_box, checksum_section].spacing(12))
            .padding(16)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(if self.file_drag_hovered {
                theme::card_drop_active_style
            } else {
                theme::card_style
            })
            .into()
    }

    fn view_target_mode_card(&self) -> Element<'_, Message> {
        let linux_btn = button(
            text("Linux ISO / Raw IMG")
                .size(13)
                .font(FONT_SEMIBOLD)
                .align_x(iced::alignment::Horizontal::Center)
                .width(Length::Fill),
        )
        .padding([10, 12])
        .width(Length::FillPortion(1))
        .style(theme::tab_button_style(self.target_mode == TargetMode::Linux))
        .on_press_maybe((!self.running).then_some(Message::SelectTargetMode(TargetMode::Linux)));

        let win_btn = button(
            text("Windows 10/11 (Rufus Layout)")
                .size(13)
                .font(FONT_SEMIBOLD)
                .align_x(iced::alignment::Horizontal::Center)
                .width(Length::Fill),
        )
        .padding([10, 12])
        .width(Length::FillPortion(1))
        .style(theme::tab_button_style(self.target_mode == TargetMode::Windows))
        .on_press_maybe((!self.running).then_some(Message::SelectTargetMode(TargetMode::Windows)));

        container(
            column![
                text("Target Mode")
                    .size(15)
                    .font(FONT_SEMIBOLD)
                    .color(theme::TEXT_PRIMARY),
                row![linux_btn, win_btn].spacing(6).width(Length::Fill),
            ]
            .spacing(10),
        )
        .padding(16)
        .width(Length::Fill)
        .style(theme::card_style)
        .into()
    }

    fn view_options_card(&self) -> Element<'_, Message> {
        let content: Element<'_, Message> = match self.target_mode {
            TargetMode::Windows => self.view_windows_options(),
            TargetMode::Linux => self.view_linux_options(),
        };

        container(
            column![
                text("Options")
                    .size(15)
                    .font(FONT_SEMIBOLD)
                    .color(theme::TEXT_PRIMARY),
                content,
            ]
            .spacing(12),
        )
        .padding(16)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(theme::card_style)
        .into()
    }

    fn view_windows_options(&self) -> Element<'_, Message> {
        let badge_text = match &self.uefi_ntfs_override {
            Some(p) => format!(
                "GPT · NTFS + Custom ({})",
                p.file_name().and_then(|s| s.to_str()).unwrap_or("img")
            ),
            None if windows::HAS_EMBEDDED_UEFI_NTFS => {
                "GPT · NTFS + Embedded UEFI:NTFS".to_string()
            }
            None => "GPT · NTFS + External UEFI:NTFS".to_string(),
        };

        let mut override_row = row![
            container(
                text(badge_text)
                    .size(12)
                    .font(FONT_SEMIBOLD)
                    .color(theme::BLUE_TINT_TEXT)
            )
            .padding([5, 10])
            .style(theme::pill_blue_style),
            horizontal_space(),
            button(text("Override uefi-ntfs.img").size(12))
                .padding([4, 6])
                .style(theme::link_button_style)
                .on_press_maybe((!self.running).then_some(Message::PickUefiNtfsOverride)),
        ]
        .spacing(6)
        .align_y(Alignment::Center);

        if self.uefi_ntfs_override.is_some() {
            override_row = override_row.push(
                button(text("Reset").size(11))
                    .padding([3, 6])
                    .style(theme::secondary_button_style)
                    .on_press_maybe((!self.running).then_some(Message::ClearUefiNtfsOverride)),
            );
        }

        let label_input = column![
            text("NTFS Volume Label")
                .size(12)
                .color(theme::TEXT_SECONDARY),
            text_input("Auto from ISO volume ID", &self.win_label)
                .on_input_maybe((!self.running).then_some(Message::WinLabelChanged))
                .font(Font::MONOSPACE)
                .size(13)
                .padding([8, 10])
                .width(Length::Fill)
                .style(theme::input_style),
        ]
        .spacing(6);

        let user_row = row![
            option_checkbox(
                "Local Administrator account:",
                self.win_create_user,
                13.0,
                !self.running,
                Message::ToggleWinCreateUser
            ),
            text_input("username", &self.win_local_user)
                .on_input_maybe(
                    (self.win_create_user && !self.running).then_some(Message::WinLocalUserChanged)
                )
                .font(Font::MONOSPACE)
                .size(12)
                .padding([6, 10])
                .width(Length::Fill)
                .style(theme::input_style),
        ]
        .spacing(10)
        .align_y(Alignment::Center);

        let unattend = column![
            text("Windows 11 Unattended Setup (autounattend.xml)")
                .size(12)
                .font(FONT_SEMIBOLD)
                .color(theme::TEXT_SECONDARY),
            option_checkbox(
                "Bypass TPM 2.0, Secure Boot, RAM & CPU checks",
                self.win_bypass_reqs,
                13.0,
                !self.running,
                Message::ToggleWinBypassReqs
            ),
            option_checkbox(
                "Skip Microsoft Account (BypassNRO)",
                self.win_bypass_nro,
                13.0,
                !self.running,
                Message::ToggleWinBypassNro
            ),
            user_row,
        ]
        .spacing(8);

        let toggles = column![
            option_toggler(
                self.win_verify,
                "Verify NTFS & UEFI:NTFS boot sectors (O_DIRECT)",
                !self.running,
                Message::ToggleWinVerify
            ),
            option_toggler(
                self.reread_part_table,
                "Reload partition table after flash (BLKRRPART)",
                !self.running,
                Message::ToggleReread
            ),
        ]
        .spacing(8);

        column![override_row, label_input, unattend, horizontal_rule(1), toggles]
            .spacing(12)
            .into()
    }

    fn view_linux_options(&self) -> Element<'_, Message> {
        let mut col = column![
            option_toggler(
                self.verify_flash,
                "O_DIRECT SHA-256 read-back verification",
                !self.running,
                Message::ToggleVerify
            ),
            option_toggler(
                self.reread_part_table,
                "Reload partition table after flash (BLKRRPART)",
                !self.running,
                Message::ToggleReread
            ),
            option_toggler(
                self.force_flash,
                "Allow non-hybrid / unknown images (--force)",
                !self.running,
                Message::ToggleForce
            ),
            horizontal_rule(1),
            option_toggler(
                self.persistence_enabled,
                "Create Persistent Storage Partition (ext4)",
                !self.running,
                Message::TogglePersistence
            ),
        ]
        .spacing(10);

        if self.persistence_enabled {
            let max_mib = self.max_persistence_mib();
            let clamped = self.persistence_size_mib.clamp(16, max_mib);

            let mut pbox = column![option_checkbox(
                "Use all trailing free space",
                self.persistence_use_all,
                12.0,
                !self.running,
                Message::TogglePersistenceAll
            )]
            .spacing(8);

            if !self.persistence_use_all {
                pbox = pbox.push(
                    row![
                        slider(16..=max_mib.max(17), clamped, Message::PersistenceSizeSlider)
                            .width(Length::Fill),
                        text_input("MiB", &self.persistence_size_text)
                            .on_input_maybe(
                                (!self.running).then_some(Message::PersistenceSizeInput)
                            )
                            .font(Font::MONOSPACE)
                            .size(12)
                            .padding([6, 8])
                            .width(Length::Fixed(80.0))
                            .style(theme::input_style),
                        text("MiB").size(12).color(theme::TEXT_SECONDARY),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                );
            }

            let preset_btn = |lbl: &'static str| {
                button(text(lbl).size(11).font(Font::MONOSPACE))
                    .padding([3, 8])
                    .style(theme::secondary_button_style)
                    .on_press_maybe(
                        (!self.running).then(|| Message::PersistenceLabelChanged(lbl.into())),
                    )
            };

            pbox = pbox
                .push(
                    row![
                        text("Label:").size(12).color(theme::TEXT_SECONDARY),
                        text_input("persistence", &self.persistence_label)
                            .on_input_maybe(
                                (!self.running).then_some(Message::PersistenceLabelChanged)
                            )
                            .font(Font::MONOSPACE)
                            .size(12)
                            .padding([6, 8])
                            .width(Length::Fill)
                            .style(theme::input_style),
                        preset_btn("persistence"),
                        preset_btn("casper-rw"),
                        preset_btn("writable"),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                )
                .push(option_checkbox(
                    "Write /persistence.conf (\"/ union\")",
                    self.persistence_write_conf,
                    12.0,
                    !self.running,
                    Message::TogglePersistenceConf,
                ));

            col = col.push(
                container(pbox)
                    .padding(12)
                    .width(Length::Fill)
                    .style(theme::inner_box_style),
            );
        }

        col.into()
    }

    fn view_verify_tab(&self) -> Element<'_, Message> {
        let fast_card = container(
            column![
                radio(
                    "Fast Sparse Probe",
                    ProbeMode::Fast,
                    Some(self.probe_mode),
                    Message::SelectProbeMode
                )
                .size(16)
                .text_size(14)
                .style(theme::radio_style),
                text("Seconds — catches wrap-around & blackhole fakes")
                    .size(12)
                    .color(theme::TEXT_SECONDARY),
            ]
            .spacing(6),
        )
        .padding(14)
        .width(Length::Fill)
        .style(theme::radio_card_style(self.probe_mode == ProbeMode::Fast));

        let full_card = container(
            column![
                radio(
                    "Full-Media Probe",
                    ProbeMode::Full,
                    Some(self.probe_mode),
                    Message::SelectProbeMode
                )
                .size(16)
                .text_size(14)
                .style(theme::radio_style),
                text("100% capacity — catches dynamic-FTL fakes & every bad NAND block")
                    .size(12)
                    .color(theme::TEXT_SECONDARY),
            ]
            .spacing(6),
        )
        .padding(14)
        .width(Length::Fill)
        .style(theme::radio_card_style(self.probe_mode == ProbeMode::Full));

        let probe_mode_card = container(
            column![
                text("Probe Mode")
                    .size(15)
                    .font(FONT_SEMIBOLD)
                    .color(theme::TEXT_PRIMARY),
                fast_card,
                full_card,
                Space::with_height(Length::Fill),
                text("Note: Probing is destructive and scrubs MBR/GPT regions afterward.")
                    .size(11)
                    .color(theme::TEXT_MUTED),
            ]
            .spacing(12),
        )
        .padding(16)
        .width(Length::FillPortion(38))
        .height(Length::Fill)
        .style(theme::card_style);

        let result_card = self.view_probe_result_card();

        column![
            self.view_device_card(true),
            row![probe_mode_card, result_card]
                .spacing(14)
                .width(Length::Fill)
                .height(Length::Fill),
        ]
        .spacing(14)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    fn view_probe_result_card(&self) -> Element<'_, Message> {
        let Some(ref report) = self.probe_report else {
            return container(
                column![
                    text("Drive Health & Authenticity Verdict")
                        .size(15)
                        .font(FONT_SEMIBOLD)
                        .color(theme::TEXT_PRIMARY),
                    Space::with_height(Length::Fixed(18.0)),
                    text("No probe run yet.")
                        .size(14)
                        .font(FONT_SEMIBOLD)
                        .color(theme::TEXT_SECONDARY),
                    text("Select a USB drive and click Start Probe to test for counterfeit capacity wrap-around, blackhole truncation, dynamic-FTL remapping, and bad NAND sectors.")
                        .size(12)
                        .color(theme::TEXT_MUTED),
                ]
                .spacing(8),
            )
            .padding(20)
            .width(Length::FillPortion(62))
            .height(Length::Fill)
            .style(theme::card_style)
            .into();
        };

        let failed = report.verdict.is_failure();
        let (title_text, title_color) = match report.verdict {
            ProbeVerdict::FakeWrapAround => {
                ("▲  COUNTERFEIT DRIVE  ·  Wrap-around", theme::RED_TEXT)
            }
            ProbeVerdict::FakeOrBadBlocks => (
                "▲  FAILED  ·  Blackhole / Bad NAND Blocks",
                theme::RED_TEXT,
            ),
            ProbeVerdict::LikelyGenuineSparse => (
                "✓  LIKELY GENUINE  ·  Sparse Probe Passed",
                theme::GREEN_TEXT,
            ),
            ProbeVerdict::GenuineFull => (
                "✓  GENUINE DRIVE  ·  100% Media Verified",
                theme::GREEN_TEXT,
            ),
        };

        // Proportional green (usable) vs red (fake/unusable) capacity bar
        let reported = report.reported_bytes.max(1);
        let usable_clamped = report.usable_bytes.min(reported);
        let usable_portion = ((usable_clamped as u128 * 1000) / reported as u128) as u16;
        let fake_portion = 1000u16.saturating_sub(usable_portion);

        let mut bar_row = Row::new().width(Length::Fill).height(Length::Fixed(22.0));
        if usable_portion > 0 {
            bar_row = bar_row.push(
                container(Space::new(Length::Fill, Length::Fill))
                    .width(Length::FillPortion(usable_portion))
                    .height(Length::Fill)
                    .style(theme::solid_fill_style(theme::GREEN_FILL)),
            );
        }
        if fake_portion > 0 {
            bar_row = bar_row.push(
                container(Space::new(Length::Fill, Length::Fill))
                    .width(Length::FillPortion(fake_portion))
                    .height(Length::Fill)
                    .style(theme::solid_fill_style(theme::RED_FILL)),
            );
        }

        let capacity_bar = container(bar_row)
            .width(Length::Fill)
            .height(Length::Fixed(22.0))
            .style(theme::bar_frame_style);

        let bar_legend = row![
            text(format!("Usable: {}", format_size(report.usable_bytes)))
                .size(13)
                .font(Font::MONOSPACE)
                .color(theme::GREEN_TEXT),
            horizontal_space(),
            if failed {
                text(format!(
                    "Unusable / Fake: {}",
                    format_size(report.reported_bytes.saturating_sub(report.usable_bytes))
                ))
                .size(13)
                .font(Font::MONOSPACE)
                .color(theme::RED_TEXT)
            } else {
                text("100% Usable")
                    .size(13)
                    .font(Font::MONOSPACE)
                    .color(theme::GREEN_TEXT)
            },
        ];

        let first_bad_str = match report.first_bad_offset {
            Some(off) => format!("0x{off:08x} ({})", format_size(off)),
            None => "None".to_string(),
        };

        let metrics = row![
            column![
                text("Bad blocks").size(12).color(theme::TEXT_MUTED),
                text(format!(
                    "{} / {}",
                    format_commas(report.bad_blocks),
                    format_commas(report.checked_blocks)
                ))
                .size(14)
                .font(Font::MONOSPACE)
                .color(theme::TEXT_PRIMARY),
            ]
            .spacing(4)
            .width(Length::FillPortion(1)),
            column![
                text("First bad offset").size(12).color(theme::TEXT_MUTED),
                text(first_bad_str)
                    .size(14)
                    .font(Font::MONOSPACE)
                    .color(theme::TEXT_PRIMARY),
            ]
            .spacing(4)
            .width(Length::FillPortion(1)),
        ]
        .spacing(16);

        let mode_label = match self.probe_elapsed_secs {
            Some(secs) => format!("Mode: {} · {secs:.1} s", report.mode),
            None => format!("Mode: {}", report.mode),
        };

        let mut col = column![
            text(title_text)
                .size(16)
                .font(FONT_BOLD)
                .color(title_color),
            row![
                text(mode_label).size(12).color(theme::TEXT_MUTED),
                horizontal_space(),
                text(format!("Reported: {}", format_size(report.reported_bytes)))
                    .size(13)
                    .font(Font::MONOSPACE)
                    .color(theme::TEXT_PRIMARY),
            ]
            .align_y(Alignment::Center),
            capacity_bar,
            bar_legend,
            metrics,
        ]
        .spacing(12);

        if let Some((low, high)) = report.wrap_evidence {
            col = col.push(
                column![
                    text("Wrap Evidence")
                        .size(12)
                        .font(FONT_SEMIBOLD)
                        .color(theme::TEXT_SECONDARY),
                    container(
                        column![
                            text(format!(
                                "write @ {} -> overwrote @ {}",
                                format_size(high),
                                format_size(low)
                            ))
                            .size(12)
                            .font(Font::MONOSPACE)
                            .color(theme::TEXT_PRIMARY),
                            text(format!(
                                "address wraps every ~{}",
                                format_size(report.usable_bytes)
                            ))
                            .size(12)
                            .font(Font::MONOSPACE)
                            .color(theme::TEXT_SECONDARY),
                        ]
                        .spacing(4)
                    )
                    .padding(10)
                    .width(Length::Fill)
                    .style(theme::inner_box_style),
                ]
                .spacing(6),
            );
        }

        if let Some(ref note) = report.note {
            col = col.push(text(note).size(12).color(theme::TEXT_MUTED));
        }

        container(col)
            .padding(20)
            .width(Length::FillPortion(62))
            .height(Length::Fill)
            .style(if failed {
                theme::card_danger_style
            } else {
                theme::card_success_style
            })
            .into()
    }

    fn view_bottom_dock(&self) -> Element<'_, Message> {
        let status_color = match self.status_kind {
            StatusKind::Idle | StatusKind::Working => theme::TEXT_PRIMARY,
            StatusKind::Success => theme::GREEN_TEXT,
            StatusKind::Danger => theme::RED_TEXT,
        };

        let danger_bar = self.status_kind == StatusKind::Danger;
        let bar = progress_bar(0.0..=100.0, self.progress_pct)
            .height(8.0)
            .style(theme::progress_bar_style(danger_bar));

        let bar_row = row![
            bar,
            text(&self.progress_stats)
                .size(12)
                .font(Font::MONOSPACE)
                .color(theme::TEXT_SECONDARY),
        ]
        .spacing(12)
        .align_y(Alignment::Center);

        let log_label = if self.show_log {
            "Hide Log ▴"
        } else {
            "Show Log ▾"
        };
        let log_toggle = button(text(log_label).size(12).color(theme::TEXT_SECONDARY))
            .padding([2, 0])
            .style(theme::link_button_style)
            .on_press(Message::ToggleLogDrawer);

        let left = column![
            text(&self.status_line)
                .size(13)
                .font(FONT_SEMIBOLD)
                .color(status_color),
            bar_row,
            log_toggle,
        ]
        .spacing(6)
        .width(Length::Fill);

        let action_btn: Element<'_, Message> = if self.running {
            let lbl = if self.cancel_requested {
                "Cancelling..."
            } else {
                "Cancel"
            };
            button(
                text(lbl)
                    .size(14)
                    .font(FONT_BOLD)
                    .align_x(iced::alignment::Horizontal::Center),
            )
            .padding([12, 30])
            .width(Length::Fixed(148.0))
            .style(theme::danger_button_style)
            .on_press_maybe((!self.cancel_requested).then_some(Message::CancelActiveJob))
            .into()
        } else {
            let lbl = match self.active_tab {
                ActiveTab::FlashImage => "Flash USB",
                ActiveTab::VerifyDrive => "Start Probe",
            };
            button(
                text(lbl)
                    .size(14)
                    .font(FONT_BOLD)
                    .align_x(iced::alignment::Horizontal::Center),
            )
            .padding([12, 26])
            .width(Length::Fixed(148.0))
            .style(theme::primary_button_style)
            .on_press_maybe(self.can_start_primary().then_some(Message::RequestPrimaryAction))
            .into()
        };

        let mut dock_col = column![
            row![left, action_btn]
                .spacing(18)
                .align_y(Alignment::Center)
                .width(Length::Fill),
        ]
        .spacing(10);

        if self.show_log {
            let log_lines: Column<'_, Message> = self.logs.iter().fold(
                Column::new().spacing(3).padding(8),
                |col, line| {
                    col.push(
                        text(line)
                            .size(11)
                            .font(Font::MONOSPACE)
                            .color(theme::TEXT_SECONDARY),
                    )
                },
            );
            dock_col = dock_col.push(
                scrollable(log_lines)
                    .height(Length::Fixed(120.0))
                    .width(Length::Fill)
                    .style(theme::scrollable_style),
            );
        }

        container(dock_col)
            .padding([12, 16])
            .width(Length::Fill)
            .style(theme::dock_style)
            .into()
    }

    fn view_confirm_modal<'a>(&'a self, modal: &'a ConfirmModal) -> Element<'a, Message> {
        let dev = &modal.device;
        let header = container(
            text(format!("▲  Erase all data on {}?", dev.path.display()))
                .size(16)
                .font(FONT_BOLD)
                .color(theme::TEXT_PRIMARY),
        )
        .padding([14, 18])
        .width(Length::Fill)
        .style(theme::modal_header_style);

        let dev_box = container(
            column![
                text(format!(
                    "{}  ·  {} {}  ·  {}",
                    dev.path.display(),
                    dev.vendor,
                    dev.model,
                    format_gib(dev.size_bytes)
                ))
                .size(13)
                .font(FONT_SEMIBOLD)
                .color(theme::TEXT_PRIMARY),
                text(format!("SN: {}", dev.serial))
                    .size(12)
                    .font(Font::MONOSPACE)
                    .color(theme::TEXT_SECONDARY),
                text(format!("Action: {}", modal.operation_summary))
                    .size(12)
                    .color(theme::BLUE_TINT_TEXT),
            ]
            .spacing(4),
        )
        .padding(12)
        .width(Length::Fill)
        .style(theme::inner_box_style);

        let mut body = column![dev_box].spacing(12);

        if !dev.mounts.is_empty() {
            let mut mcol = column![
                text("Will be unmounted:")
                    .size(12)
                    .font(FONT_SEMIBOLD)
                    .color(theme::AMBER_TEXT)
            ]
            .spacing(4);
            for mp in &dev.mounts {
                mcol = mcol.push(
                    text(format!("  •  {mp}"))
                        .size(12)
                        .font(Font::MONOSPACE)
                        .color(theme::TEXT_PRIMARY),
                );
            }
            body = body.push(
                container(mcol)
                    .padding(10)
                    .width(Length::Fill)
                    .style(theme::pill_amber_style),
            );
        }

        let can_confirm = modal.acknowledged && modal.typed_yes.trim() == "YES";

        let yes_input = text_input("YES", &modal.typed_yes)
            .on_input(Message::ModalInputChanged)
            .on_submit_maybe(can_confirm.then_some(Message::ModalConfirm))
            .font(Font::MONOSPACE)
            .size(13)
            .padding([9, 12])
            .width(Length::Fill)
            .style(theme::input_style);

        body = body
            .push(
                checkbox(
                    "I understand every partition on this drive will be destroyed",
                    modal.acknowledged,
                )
                .on_toggle(Message::ModalToggleAck)
                .size(16)
                .text_size(13)
                .style(theme::checkbox_style),
            )
            .push(
                column![
                    text("Type YES to confirm")
                        .size(12)
                        .color(theme::TEXT_SECONDARY),
                    yes_input,
                ]
                .spacing(6),
            )
            .push(
                text("System administrator authentication (Polkit) will be requested next.")
                    .size(12)
                    .color(theme::TEXT_MUTED),
            )
            .push(
                row![
                    horizontal_space(),
                    button(text("Cancel").size(13).font(FONT_SEMIBOLD))
                        .padding([9, 20])
                        .style(theme::secondary_button_style)
                        .on_press(Message::ModalCancel),
                    button(text("Erase & Continue").size(13).font(FONT_BOLD))
                        .padding([9, 20])
                        .style(theme::danger_button_style)
                        .on_press_maybe(can_confirm.then_some(Message::ModalConfirm)),
                ]
                .spacing(10)
                .align_y(Vertical::Center),
            );

        let card = container(column![header, container(body).padding(18)])
            .width(Length::Fixed(520.0))
            .style(theme::modal_card_style);

        opaque(
            container(card)
                .center(Length::Fill)
                .style(theme::modal_backdrop_style),
        )
    }
}

fn option_toggler<'a>(
    value: bool,
    label: &'a str,
    enabled: bool,
    on_toggle: fn(bool) -> Message,
) -> Element<'a, Message> {
    toggler(value)
        .label(label)
        .on_toggle_maybe(enabled.then_some(on_toggle))
        .size(20)
        .text_size(13)
        .style(theme::toggler_style)
        .into()
}

fn option_checkbox<'a>(
    label: &'a str,
    checked: bool,
    text_size: f32,
    enabled: bool,
    on_toggle: fn(bool) -> Message,
) -> Element<'a, Message> {
    checkbox(label, checked)
        .on_toggle_maybe(enabled.then_some(on_toggle))
        .size(16)
        .text_size(text_size)
        .style(theme::checkbox_style)
        .into()
}

fn chip<'a>(label: &'a str) -> Element<'a, Message> {
    container(
        text(label)
            .size(11)
            .font(FONT_SEMIBOLD)
            .color(theme::TEXT_PRIMARY),
    )
    .padding([3, 8])
    .style(theme::pill_neutral_style)
    .into()
}

fn format_gib(bytes: u64) -> String {
    format!("{:.2} GiB", bytes as f64 / 1_073_741_824.0)
}

fn format_size(bytes: u64) -> String {
    const GIB: f64 = 1_073_741_824.0;
    const MIB: f64 = 1_048_576.0;
    const KIB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

fn format_rate(bps: u64) -> String {
    let mb = bps as f64 / 1_000_000.0;
    if mb >= 1.0 {
        format!("{mb:.1} MB/s")
    } else {
        format!("{:.0} KB/s", bps as f64 / 1_000.0)
    }
}

fn format_commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
