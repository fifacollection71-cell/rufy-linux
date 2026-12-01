use crate::flash::FlashSummary;
use crate::image::Compression;
use crate::persistence::PersistenceSummary;
use crate::probe::ProbeReport;
use crate::windows::WindowsFlashSummary;
use indicatif::{ProgressBar, ProgressStyle};
use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum OwnedEvent {
    Stage {
        stage: String,
        message: String,
    },
    Warning {
        message: String,
    },
    Error {
        message: String,
    },
    Cancelled {
        message: String,
    },
    Progress {
        stage: String,
        bytes: u64,
        total_bytes: u64,
        bytes_per_sec: u64,
    },
    FlashComplete {
        bytes_written: u64,
        sha256: String,
        verified: bool,
        device: String,
        #[serde(default)]
        compression: Compression,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source_sha256: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        persistence: Option<PersistenceSummary>,
    },
    WindowsFlashComplete {
        summary: WindowsFlashSummary,
    },
    ProbeComplete {
        device: String,
        report: ProbeReport,
    },
}

type EventCallback = Arc<dyn Fn(OwnedEvent) + Send + Sync>;

#[derive(Clone)]
enum ReporterMode {
    Tty,
    Json,
    Callback(EventCallback),
}

#[derive(Clone)]
pub struct Reporter {
    mode: ReporterMode,
}

impl Reporter {
    pub fn new(json: bool) -> Self {
        Self {
            mode: if json {
                ReporterMode::Json
            } else {
                ReporterMode::Tty
            },
        }
    }

    pub fn from_callback<F>(cb: F) -> Self
    where
        F: Fn(OwnedEvent) + Send + Sync + 'static,
    {
        Self {
            mode: ReporterMode::Callback(Arc::new(cb)),
        }
    }

    pub fn is_json(&self) -> bool {
        matches!(self.mode, ReporterMode::Json)
    }

    fn emit_structured(&self, event: OwnedEvent) {
        match &self.mode {
            ReporterMode::Tty => {}
            ReporterMode::Json => emit_json(&event),
            ReporterMode::Callback(cb) => cb(event),
        }
    }

    fn emit_or_tty(&self, tty: impl FnOnce(), event: impl FnOnce() -> OwnedEvent) {
        if matches!(self.mode, ReporterMode::Tty) {
            tty();
        } else {
            self.emit_structured(event());
        }
    }

    pub fn stage(&self, stage: &str, message: &str) {
        self.emit_or_tty(
            || println!("{message}"),
            || OwnedEvent::Stage {
                stage: stage.to_string(),
                message: message.to_string(),
            },
        );
    }

    pub fn warning(&self, message: &str) {
        self.emit_or_tty(
            || eprintln!("Warning: {message}"),
            || OwnedEvent::Warning {
                message: message.to_string(),
            },
        );
    }

    pub fn error(&self, message: &str) {
        self.emit_or_tty(
            || eprintln!("Error: {message}"),
            || OwnedEvent::Error {
                message: message.to_string(),
            },
        );
    }

    pub fn cancelled(&self, message: &str) {
        self.emit_or_tty(
            || eprintln!("\nCANCELLED: {message}"),
            || OwnedEvent::Cancelled {
                message: message.to_string(),
            },
        );
    }

    pub fn progress(
        &self,
        stage: &'static str,
        prefix: &'static str,
        total: u64,
    ) -> ProgressTracker {
        match &self.mode {
            ReporterMode::Tty => ProgressTracker::Tty(new_progress_bar(prefix, total)),
            ReporterMode::Json | ReporterMode::Callback(_) => ProgressTracker::Structured {
                stage,
                total,
                current: 0,
                last_emitted_bytes: None,
                started: Instant::now(),
                last_emit: Instant::now() - Duration::from_secs(1),
                sink: match &self.mode {
                    ReporterMode::Callback(cb) => Some(cb.clone()),
                    _ => None,
                },
            },
        }
    }

    pub fn flash_complete(&self, device: &str, summary: FlashSummary) {
        if matches!(self.mode, ReporterMode::Tty) {
            print_flash_complete(device, &summary);
            return;
        }
        self.emit_structured(OwnedEvent::FlashComplete {
            bytes_written: summary.bytes_written,
            sha256: summary.sha256_hex,
            verified: summary.verified,
            device: device.to_string(),
            compression: summary.compression,
            source_sha256: summary.source_sha256,
            persistence: summary.persistence,
        });
    }

    pub fn windows_flash_complete(&self, summary: WindowsFlashSummary) {
        if matches!(self.mode, ReporterMode::Tty) {
            print_windows_flash_complete(&summary);
            return;
        }
        self.emit_structured(OwnedEvent::WindowsFlashComplete { summary });
    }

    pub fn probe_complete(&self, device: &str, report: &ProbeReport) {
        self.emit_or_tty(
            || print_probe_complete(device, report),
            || OwnedEvent::ProbeComplete {
                device: device.to_string(),
                report: report.clone(),
            },
        );
    }
}

fn emit_progress_event(
    stage: &'static str,
    bytes: u64,
    total_bytes: u64,
    started: Instant,
    sink: &Option<EventCallback>,
) {
    let elapsed = started.elapsed().as_secs_f64().max(0.001);
    let bps = (bytes as f64 / elapsed) as u64;
    let ev = OwnedEvent::Progress {
        stage: stage.to_string(),
        bytes,
        total_bytes,
        bytes_per_sec: bps,
    };
    if let Some(cb) = sink {
        cb(ev);
    } else {
        emit_json(&ev);
    }
}

pub enum ProgressTracker {
    Tty(ProgressBar),
    Structured {
        stage: &'static str,
        total: u64,
        current: u64,
        last_emitted_bytes: Option<u64>,
        started: Instant,
        last_emit: Instant,
        sink: Option<EventCallback>,
    },
}

impl ProgressTracker {
    pub fn inc(&mut self, delta: u64) {
        match self {
            ProgressTracker::Tty(pb) => pb.inc(delta),
            ProgressTracker::Structured {
                stage,
                total,
                current,
                last_emitted_bytes,
                started,
                last_emit,
                sink,
            } => {
                if *total > 0 {
                    *current = (*current + delta).min(*total);
                } else {
                    *current += delta;
                }
                let now = Instant::now();
                let due = now.duration_since(*last_emit) >= Duration::from_millis(100);
                let done = *total > 0 && *current == *total;
                if (due || done) && *last_emitted_bytes != Some(*current) {
                    emit_progress_event(stage, *current, *total, *started, sink);
                    *last_emitted_bytes = Some(*current);
                    *last_emit = now;
                }
            }
        }
    }

    pub fn finish(self, message: &'static str) {
        match self {
            ProgressTracker::Tty(pb) => pb.finish_with_message(message),
            ProgressTracker::Structured {
                stage,
                total,
                current,
                last_emitted_bytes,
                started,
                sink,
                ..
            } => {
                let final_bytes = if total > 0 { total } else { current };
                if last_emitted_bytes != Some(final_bytes) {
                    emit_progress_event(stage, final_bytes, final_bytes, started, &sink);
                }
            }
        }
    }

    pub fn abandon(self) {
        if let ProgressTracker::Tty(pb) = self {
            pb.abandon();
        }
    }
}

pub fn new_progress_bar(prefix: &str, total: u64) -> ProgressBar {
    let pb = if total > 0 {
        let pb = ProgressBar::new(total);
        let style = ProgressStyle::with_template(
            "{prefix:.bold.cyan} [{bar:38.green/dim}] {bytes}/{total_bytes} ({bytes_per_sec}, ETA {eta})",
        )
        .unwrap()
        .progress_chars("=>-");
        pb.set_style(style);
        pb
    } else {
        let pb = ProgressBar::new_spinner();
        let style = ProgressStyle::with_template(
            "{prefix:.bold.cyan} {spinner:.green} {bytes} ({bytes_per_sec})",
        )
        .unwrap();
        pb.set_style(style);
        pb.enable_steady_tick(Duration::from_millis(100));
        pb
    };
    pb.set_prefix(prefix.to_string());
    pb
}

pub fn print_flash_complete(device: &str, summary: &FlashSummary) {
    println!("\nSUCCESS!");
    println!("  Written : {} bytes", summary.bytes_written);
    if summary.compression.is_compressed() {
        println!(
            "  Stream  : {} (decompressed on the fly)",
            summary.compression.as_str()
        );
    }
    println!("  SHA-256 : {}", summary.sha256_hex);
    if let Some(ref src) = summary.source_sha256 {
        println!("  SrcHash : {src} (verified pre-flash)");
    }
    println!(
        "  Verify  : {}",
        if summary.verified {
            "PASSED (bit-for-bit match from flash)"
        } else {
            "SKIPPED"
        }
    );
    if let Some(ref p) = summary.persistence {
        println!(
            "  Persist : part #{} ({:?}, {:.2} MiB {}, label '{}'{})",
            p.partition_number,
            p.scheme,
            p.size_bytes as f64 / 1_048_576.0,
            p.filesystem,
            p.label,
            if p.persistence_conf_written {
                ", /persistence.conf"
            } else {
                ""
            }
        );
    }
    println!("Safe to unplug {device}.");
}

pub fn print_windows_flash_complete(s: &WindowsFlashSummary) {
    println!("\nSUCCESS (Windows Rufus GPT Layout)!");
    println!("  Layout  : {} (Part 1 NTFS + Part 2 UEFI:NTFS)", s.layout);
    println!(
        "  NTFS    : {:.2} MiB (label '{}', {} files / {:.2} MiB copied)",
        s.ntfs_size_bytes as f64 / 1_048_576.0,
        s.label,
        s.files_copied,
        s.bytes_copied as f64 / 1_048_576.0
    );
    println!(
        "  UEFI    : {:.2} MiB (SHA-256: {})",
        s.uefi_ntfs_size_bytes as f64 / 1_048_576.0,
        s.uefi_ntfs_sha256
    );
    if let Some(ref src) = s.source_sha256 {
        println!("  SrcHash : {src} (verified pre-flash)");
    }
    if s.autounattend_written {
        println!("  Unattend: /autounattend.xml written");
    }
    println!(
        "  Verify  : {}",
        if s.verified {
            "PASSED (NTFS + UEFI:NTFS verified off flash)"
        } else {
            "SKIPPED"
        }
    );
    println!("Safe to unplug {}.", s.device);
}

pub fn print_probe_complete(device: &str, report: &ProbeReport) {
    let rep_gib = report.reported_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    let use_gib = report.usable_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    println!("\nPROBE RESULT ({device}):");
    println!("  Mode           : {}", report.mode);
    println!("  Verdict        : {}", report.verdict.label());
    println!(
        "  Reported Size  : {:.2} GiB ({} bytes)",
        rep_gib, report.reported_bytes
    );
    println!(
        "  Usable Size    : {:.2} GiB ({} bytes)",
        use_gib, report.usable_bytes
    );
    println!(
        "  Blocks Checked : {} (bad: {})",
        report.checked_blocks, report.bad_blocks
    );
    if let Some(off) = report.first_bad_offset {
        println!(
            "  First Bad LBA  : offset {} ({:.2} MiB)",
            off,
            off as f64 / 1_048_576.0
        );
    }
    if let Some((low, high)) = report.wrap_evidence {
        println!(
            "  Wrap Evidence  : offset {low} was overwritten by block written at offset {high}"
        );
    }
    if let Some(note) = &report.note {
        println!("  Note           : {note}");
    }
}

pub fn emit_json<T: Serialize + ?Sized>(value: &T) {
    if let Ok(line) = serde_json::to_string(value) {
        let mut out = io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }
}
