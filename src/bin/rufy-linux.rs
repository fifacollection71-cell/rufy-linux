use anyhow::{Context, Result, bail};
use clap::Parser;
use futures_util::StreamExt;
use indicatif::ProgressBar;
use rufy_linux::cancel::{CancelToken, is_cancelled_err};
use rufy_linux::cli::{self, BusKind, Cli, Commands};
use rufy_linux::dbus_api::{DaemonClientProxy, FlashRequest, JobEventStream, WindowsFlashRequest};
use rufy_linux::device::{self, DeviceWatchAction, DeviceWatchEvent, UsbDevice};
use rufy_linux::events::{self, OwnedEvent, Reporter};
use rufy_linux::flash::{self, FlashOptions, FlashSummary};
use rufy_linux::iso::{self, IsoInfo};
use rufy_linux::probe;
use rufy_linux::windows;
use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::path::Path;
use std::process::ExitCode;
use zbus::Connection;
use zbus::wire::Fd;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let reporter = Reporter::new(cli.json);

    match &cli.command {
        Commands::Completions { shell, bin } => {
            let mut out = io::stdout().lock();
            cli::generate_completions(*shell, *bin, &mut out);
            return ExitCode::SUCCESS;
        }
        Commands::Manpages { out_dir } => {
            return match cli::generate_manpages(out_dir) {
                Ok(paths) => {
                    if reporter.is_json() {
                        events::emit_json(&paths);
                    } else {
                        for p in paths {
                            println!("Generated {}", p.display());
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    reporter.error(&format!("{err:#}"));
                    ExitCode::from(1)
                }
            };
        }
        _ => {}
    }

    let outcome = if cli.daemon {
        run_daemon_client(cli, &reporter)
    } else {
        run_direct(cli, &reporter)
    };

    match outcome {
        Ok(code) => code,
        Err(err) => {
            if is_cancelled_err(&err) {
                reporter.cancelled("Operation aborted cleanly.");
                ExitCode::from(130)
            } else {
                reporter.error(&format!("{err:#}"));
                ExitCode::from(1)
            }
        }
    }
}

fn install_cancel_handler() -> CancelToken {
    let cancel = CancelToken::new();
    let handler_cancel = cancel.clone();
    let _ = ctrlc::set_handler(move || {
        handler_cancel.cancel();
    });
    cancel
}

fn require_yes_for_json(reporter: &Reporter, yes: bool) -> Result<()> {
    if reporter.is_json() && !yes {
        bail!("--json mode requires --yes (non-interactive confirmation).");
    }
    Ok(())
}

fn check_raw_iso_for_flash(
    iso: &Path,
    info: &IsoInfo,
    force: bool,
    has_persistence: bool,
    reporter: &Reporter,
) -> Result<()> {
    if !reporter.is_json() {
        println!(
            "Image: {} ({:.2} MiB, Volume ID: '{}')",
            iso.display(),
            info.size as f64 / 1_048_576.0,
            info.volume_id
        );
    }
    if !info.is_raw_usb_bootable() {
        if !force {
            bail!(
                "Refusing to flash: {}. Use --force to override.",
                info.summary_label()
            );
        }
        reporter.warning("--force enabled; flashing non-hybrid image.");
    }
    if has_persistence && !info.supports_persistence() {
        bail!(
            "Cannot create --persistence partition: image has neither an MBR nor a GPT partition table."
        );
    }
    Ok(())
}

fn run_watch(allow_loop: bool, reporter: &Reporter) -> Result<ExitCode> {
    let cancel = install_cancel_handler();
    device::watch_usb_devices(allow_loop, &cancel, |ev: DeviceWatchEvent| {
        if reporter.is_json() {
            events::emit_json(&ev);
            return;
        }
        match (ev.action, ev.device) {
            (DeviceWatchAction::Present, Some(d)) => println!(
                "[PRESENT] {} ({:.2} GiB {} {})",
                d.path.display(),
                d.size_bytes as f64 / 1_073_741_824.0,
                d.vendor,
                d.model
            ),
            (DeviceWatchAction::Added, Some(d)) => println!(
                "[ADDED]   {} ({:.2} GiB {} {})",
                d.path.display(),
                d.size_bytes as f64 / 1_073_741_824.0,
                d.vendor,
                d.model
            ),
            (DeviceWatchAction::Changed, Some(d)) => println!(
                "[CHANGED] {} ({:.2} GiB {} {})",
                d.path.display(),
                d.size_bytes as f64 / 1_073_741_824.0,
                d.vendor,
                d.model
            ),
            (DeviceWatchAction::Removed, _) => println!("[REMOVED] {}", ev.path.display()),
            _ => {}
        }
    })?;
    Ok(ExitCode::SUCCESS)
}

fn run_direct(cli: Cli, reporter: &Reporter) -> Result<ExitCode> {
    match cli.command {
        Commands::List { allow_loop } => {
            let devices = device::list_usb_devices(allow_loop)?;
            print_devices(&devices, reporter.is_json());
        }

        Commands::Watch { allow_loop } => return run_watch(allow_loop, reporter),

        Commands::Inspect { iso } => {
            let info = iso::inspect_iso(&iso)?;
            print_iso_info(&iso, &info, reporter.is_json());
        }

        Commands::Flash(args) => {
            require_yes_for_json(reporter, args.yes)?;

            let persist_opts = args.persistence_opts()?;
            let expected_sha256 = args.expected_sha256()?;

            if args.windows {
                let uefi_file = windows::open_uefi_ntfs_file(args.uefi_ntfs.as_deref())?;
                let win_opts = args.windows_options(expected_sha256)?;

                let target = device::validate_target(&args.device, args.allow_loop)?;
                if !args.yes
                    && !confirm_destructive(&target.path, &target.current_mounts, "WINDOWS FLASH")?
                {
                    println!("Aborted.");
                    return Ok(ExitCode::SUCCESS);
                }

                let cancel = install_cancel_handler();
                device::unmount_target(&target, reporter)?;

                let iso_file = File::open(&args.iso)
                    .with_context(|| format!("Failed to open image: {}", args.iso.display()))?;

                let summary = windows::flash_windows_file(
                    iso_file, uefi_file, &target.path, &win_opts, reporter, &cancel,
                )?;
                reporter.windows_flash_complete(summary);
                return Ok(ExitCode::SUCCESS);
            }

            let info = iso::inspect_iso(&args.iso)?;
            check_raw_iso_for_flash(&args.iso, &info, args.force, persist_opts.is_some(), reporter)?;

            let target = device::validate_target(&args.device, args.allow_loop)?;
            if !args.yes && !confirm_destructive(&target.path, &target.current_mounts, "FLASH")? {
                println!("Aborted.");
                return Ok(ExitCode::SUCCESS);
            }

            // Install SIGINT/SIGTERM/SIGHUP handler AFTER stdin confirmation so Ctrl+C aborts prompt normally
            let cancel = install_cancel_handler();
            device::unmount_target(&target, reporter)?;

            let iso_file = File::open(&args.iso)
                .with_context(|| format!("Failed to open image: {}", args.iso.display()))?;
            let opts = FlashOptions {
                verify: !args.no_verify,
                reread_part_table: args.reread,
                persistence: persist_opts,
                expected_sha256,
            };

            let summary =
                flash::flash_file(iso_file, &target.path, &opts, reporter, &cancel)?;
            reporter.flash_complete(&target.path.to_string_lossy(), summary);
        }

        Commands::Probe {
            device,
            full,
            allow_loop,
            yes,
        } => {
            require_yes_for_json(reporter, yes)?;

            let target = device::validate_target(&device, allow_loop)?;
            let op = if full { "FULL PROBE" } else { "FAST PROBE" };
            if !yes && !confirm_destructive(&target.path, &target.current_mounts, op)? {
                println!("Aborted.");
                return Ok(ExitCode::SUCCESS);
            }

            let cancel = install_cancel_handler();
            device::unmount_target(&target, reporter)?;

            let report = probe::probe_device(&target.path, full, reporter, &cancel)?;
            let failed = report.verdict.is_failure();
            reporter.probe_complete(&target.path.to_string_lossy(), &report);

            if failed {
                return Ok(ExitCode::from(2));
            }
        }
        Commands::Completions { .. } | Commands::Manpages { .. } => unreachable!(),
    }

    Ok(ExitCode::SUCCESS)
}

fn run_daemon_client(cli: Cli, reporter: &Reporter) -> Result<ExitCode> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    rt.block_on(run_daemon_client_async(cli, reporter))
}

async fn lookup_daemon_mounts(
    proxy: &DaemonClientProxy<'_>,
    device: &std::path::Path,
    allow_loop: bool,
) -> Vec<String> {
    let Ok(raw) = proxy.list_devices(allow_loop).await else {
        return Vec::new();
    };
    let Ok(devices) = serde_json::from_str::<Vec<UsbDevice>>(&raw) else {
        return Vec::new();
    };
    let canon = std::fs::canonicalize(device).ok();
    devices
        .into_iter()
        .find(|d| d.path == device || canon.as_deref() == Some(d.path.as_path()))
        .map(|d| d.mounts)
        .unwrap_or_default()
}

async fn run_daemon_client_async(cli: Cli, reporter: &Reporter) -> Result<ExitCode> {
    if let Commands::Watch { allow_loop } = cli.command {
        return run_watch(allow_loop, reporter);
    }
    let conn = match cli.bus {
        BusKind::System => Connection::system().await?,
        BusKind::Session => Connection::session().await?,
    };
    let proxy = DaemonClientProxy::new(&conn).await?;

    match cli.command {
        Commands::List { allow_loop } => {
            let raw = proxy.list_devices(allow_loop).await?;
            let devices: Vec<UsbDevice> = serde_json::from_str(&raw)?;
            print_devices(&devices, reporter.is_json());
            Ok(ExitCode::SUCCESS)
        }
        Commands::Watch { .. } => unreachable!(),

        Commands::Inspect { iso } => {
            let file = File::open(&iso)
                .with_context(|| format!("Failed to open image: {}", iso.display()))?;
            let raw = proxy.inspect_image(Fd::from(file.as_fd())).await?;
            let info: IsoInfo = serde_json::from_str(&raw)?;
            print_iso_info(&iso, &info, reporter.is_json());
            Ok(ExitCode::SUCCESS)
        }

        Commands::Flash(args) => {
            require_yes_for_json(reporter, args.yes)?;

            let persist_opts = args.persistence_opts()?;
            let expected_sha256 = args.expected_sha256()?;
            let file = File::open(&args.iso)
                .with_context(|| format!("Failed to open image: {}", args.iso.display()))?;

            if args.windows {
                let uefi_file = windows::open_uefi_ntfs_file(args.uefi_ntfs.as_deref())?;
                let win_opts = args.windows_options(expected_sha256)?;

                if !args.yes {
                    let mounts = lookup_daemon_mounts(&proxy, &args.device, args.allow_loop).await;
                    if !confirm_destructive(&args.device, &mounts, "WINDOWS FLASH via rufy-linuxd")? {
                        println!("Aborted.");
                        return Ok(ExitCode::SUCCESS);
                    }
                }

                let req = WindowsFlashRequest {
                    device: args.device.to_string_lossy().into_owned(),
                    verify: win_opts.verify,
                    reread: win_opts.reread_part_table,
                    force: win_opts.force,
                    allow_loop: args.allow_loop,
                    label: win_opts.label,
                    expected_sha256: win_opts.expected_sha256,
                    unattend: win_opts.unattend,
                };
                let req_json = serde_json::to_string(&req)?;
                let mut stream = proxy.receive_job_event().await?;
                let job_id = proxy
                    .start_windows_flash(Fd::from(file.as_fd()), Fd::from(uefi_file.as_fd()), &req_json)
                    .await?;
                return consume_daemon_job(&proxy, &job_id, &mut stream, reporter).await;
            }

            // Pre-inspect image via daemon before asking for destructive confirmation
            let raw_info = proxy.inspect_image(Fd::from(file.as_fd())).await?;
            let info: IsoInfo = serde_json::from_str(&raw_info)?;
            check_raw_iso_for_flash(&args.iso, &info, args.force, persist_opts.is_some(), reporter)?;

            if !args.yes {
                let mounts = lookup_daemon_mounts(&proxy, &args.device, args.allow_loop).await;
                if !confirm_destructive(&args.device, &mounts, "FLASH via rufy-linuxd")? {
                    println!("Aborted.");
                    return Ok(ExitCode::SUCCESS);
                }
            }

            let req = FlashRequest {
                device: args.device.to_string_lossy().into_owned(),
                verify: !args.no_verify,
                reread: args.reread,
                force: args.force,
                allow_loop: args.allow_loop,
                persistence: persist_opts,
                expected_sha256,
            };
            let req_json = serde_json::to_string(&req)?;

            // Subscribe BEFORE calling start_flash so zero early events can ever be missed
            let mut stream = proxy.receive_job_event().await?;
            let job_id = proxy
                .start_flash(Fd::from(file.as_fd()), &req_json)
                .await?;

            consume_daemon_job(&proxy, &job_id, &mut stream, reporter).await
        }

        Commands::Probe {
            device,
            full,
            allow_loop,
            yes,
        } => {
            require_yes_for_json(reporter, yes)?;

            let op = if full {
                "FULL PROBE via rufy-linuxd"
            } else {
                "FAST PROBE via rufy-linuxd"
            };
            if !yes {
                let mounts = lookup_daemon_mounts(&proxy, &device, allow_loop).await;
                if !confirm_destructive(&device, &mounts, op)? {
                    println!("Aborted.");
                    return Ok(ExitCode::SUCCESS);
                }
            }

            let mut stream = proxy.receive_job_event().await?;
            let job_id = proxy
                .start_probe(&device.to_string_lossy(), full, allow_loop)
                .await?;

            consume_daemon_job(&proxy, &job_id, &mut stream, reporter).await
        }
        Commands::Completions { .. } | Commands::Manpages { .. } => unreachable!(),
    }
}

async fn consume_daemon_job(
    proxy: &DaemonClientProxy<'_>,
    job_id: &str,
    stream: &mut JobEventStream,
    reporter: &Reporter,
) -> Result<ExitCode> {
    let mut active_pb: Option<(String, ProgressBar)> = None;
    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let mut cancel_sent = false;

    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c(), if !cancel_sent => {
                cancel_sent = true;
                let _ = proxy.cancel(job_id).await;
            }
            _ = sigterm.recv(), if !cancel_sent => {
                cancel_sent = true;
                let _ = proxy.cancel(job_id).await;
            }
            maybe_sig = stream.next() => {
                let Some(sig) = maybe_sig else {
                    bail!("D-Bus signal stream closed unexpectedly while job {job_id} was running.");
                };
                let args = sig.args()?;
                if args.job_id != job_id {
                    continue;
                }
                let ev: OwnedEvent = serde_json::from_str(&args.payload_json)?;

                if reporter.is_json() {
                    events::emit_json(&ev);
                    match ev {
                        OwnedEvent::FlashComplete { .. } => return Ok(ExitCode::SUCCESS),
                        OwnedEvent::WindowsFlashComplete { .. } => return Ok(ExitCode::SUCCESS),
                        OwnedEvent::ProbeComplete { report, .. } => {
                            return Ok(if report.verdict.is_failure() {
                                ExitCode::from(2)
                            } else {
                                ExitCode::SUCCESS
                            });
                        }
                        OwnedEvent::Cancelled { .. } => return Ok(ExitCode::from(130)),
                        OwnedEvent::Error { .. } => return Ok(ExitCode::from(1)),
                        _ => continue,
                    }
                }

                // TTY rendering for daemon events
                match ev {
                    OwnedEvent::Stage { message, .. } => {
                        if let Some((_, pb)) = active_pb.take() {
                            pb.finish_and_clear();
                        }
                        println!("{message}");
                    }
                    OwnedEvent::Warning { message } => eprintln!("Warning: {message}"),
                    OwnedEvent::Progress { stage, bytes, total_bytes, .. } => {
                        if active_pb.as_ref().is_some_and(|(s, _)| s != &stage)
                            && let Some((_, old)) = active_pb.take()
                        {
                            old.finish_and_clear();
                        }
                        if active_pb.is_none() {
                            let pb = events::new_progress_bar(&stage, total_bytes);
                            active_pb = Some((stage, pb));
                        }
                        if let Some((_, pb)) = &active_pb {
                            pb.set_position(bytes);
                        }
                    }
                    OwnedEvent::FlashComplete {
                        bytes_written,
                        sha256,
                        verified,
                        device,
                        compression,
                        source_sha256,
                        persistence,
                    } => {
                        if let Some((_, pb)) = active_pb.take() {
                            pb.finish_with_message("Done");
                        }
                        let summary = FlashSummary {
                            bytes_written,
                            sha256_hex: sha256,
                            verified,
                            compression,
                            source_sha256,
                            persistence,
                        };
                        events::print_flash_complete(&device, &summary);
                        return Ok(ExitCode::SUCCESS);
                    }
                    OwnedEvent::WindowsFlashComplete { summary } => {
                        if let Some((_, pb)) = active_pb.take() {
                            pb.finish_with_message("Done");
                        }
                        events::print_windows_flash_complete(&summary);
                        return Ok(ExitCode::SUCCESS);
                    }
                    OwnedEvent::ProbeComplete { device, report } => {
                        if let Some((_, pb)) = active_pb.take() {
                            pb.finish_with_message("Done");
                        }
                        let failed = report.verdict.is_failure();
                        events::print_probe_complete(&device, &report);
                        return Ok(if failed { ExitCode::from(2) } else { ExitCode::SUCCESS });
                    }
                    OwnedEvent::Cancelled { message } => {
                        if let Some((_, pb)) = active_pb.take() {
                            pb.abandon();
                        }
                        eprintln!("\nCANCELLED: {message}");
                        return Ok(ExitCode::from(130));
                    }
                    OwnedEvent::Error { message } => {
                        if let Some((_, pb)) = active_pb.take() {
                            pb.abandon();
                        }
                        eprintln!("Error: {message}");
                        return Ok(ExitCode::from(1));
                    }
                }
            }
        }
    }
}

fn print_devices(devices: &[UsbDevice], json: bool) {
    if json {
        events::emit_json(devices);
        return;
    }
    if devices.is_empty() {
        println!("No USB disks detected.");
        return;
    }
    println!(
        "{:<14} {:<5} {:>10}  {:<14} {:<16} MODEL",
        "DEVICE", "BUS", "SIZE", "FLAGS", "SERIAL"
    );
    for d in devices {
        let gib = d.size_bytes as f64 / (1024.0 * 1024.0 * 1024.0);
        let mut flags = if d.removable { "removable" } else { "fixed" }.to_string();
        if d.read_only {
            flags.push_str(",RO");
        }
        let mount_suffix = if d.mounts.is_empty() {
            String::new()
        } else {
            format!(" [mounted: {}]", d.mounts.join(", "))
        };
        println!(
            "{:<14} {:<5} {:>7.2} GiB  {:<14} {:<16} {} {}{}",
            d.path.display(),
            d.bus,
            gib,
            flags,
            d.serial,
            d.vendor,
            d.model,
            mount_suffix
        );
    }
}

fn print_iso_info(iso: &std::path::Path, info: &IsoInfo, json: bool) {
    if json {
        events::emit_json(info);
        return;
    }
    println!("File       : {}", iso.display());
    println!(
        "Size       : {:.2} MiB ({} bytes)",
        info.size as f64 / 1_048_576.0,
        info.size
    );
    if info.compression.is_compressed() {
        println!("Compression: {}", info.compression.as_str());
    }
    println!("Volume ID  : {}", info.volume_id);
    println!("ISO 9660   : {}", info.has_iso9660);
    println!("UDF        : {}", info.has_udf);
    println!("MBR Sig    : {}", info.has_mbr_boot_sig);
    println!("GPT Header : {}", info.has_gpt_header);
    println!("El Torito  : {}", info.has_el_torito);
    println!("USB Ready  : {}", info.summary_label());
}

fn confirm_destructive(path: &std::path::Path, mounts: &[String], op: &str) -> Result<bool> {
    if !mounts.is_empty() {
        println!("Mounted partitions to be unmounted:");
        for mp in mounts {
            println!("  - {mp}");
        }
    }
    print!(
        "\n[{op}] ALL DATA ON {} WILL BE PERMANENTLY ERASED. Type 'YES' to continue: ",
        path.display()
    );
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    Ok(answer.trim() == "YES")
}
