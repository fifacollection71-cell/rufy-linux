use crate::image;
use crate::persistence::{self, PersistenceOptions};
use crate::windows::{self, WindowsFlashOptions, WindowsUnattendOptions};
use anyhow::{Context, Result};
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Shell;
use clap_mangen::Man;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BusKind {
    System,
    Session,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CompletionShell {
    Bash,
    Zsh,
    Fish,
}

impl From<CompletionShell> for Shell {
    fn from(s: CompletionShell) -> Self {
        match s {
            CompletionShell::Bash => Shell::Bash,
            CompletionShell::Zsh => Shell::Zsh,
            CompletionShell::Fish => Shell::Fish,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CompletionTarget {
    #[value(name = "rufy-linux")]
    RufyLinux,
    #[value(name = "rufy-linuxd")]
    RufyLinuxd,
    #[value(name = "rufy-linux-gui")]
    RufyLinuxGui,
}

#[derive(Parser)]
#[command(
    name = "rufy-linux",
    version,
    about = "Rufus-grade reliable Linux ISO flasher & drive verifier (O_DIRECT, flock, Polkit/D-Bus UnixFD)"
)]
pub struct Cli {
    /// Emit machine-readable JSON / NDJSON output
    #[arg(long, global = true)]
    pub json: bool,

    /// Execute unprivileged via rufy-linuxd over D-Bus (passes ISO as UnixFD; triggers Polkit)
    #[arg(long, global = true)]
    pub daemon: bool,

    /// D-Bus bus when using --daemon (system by default; session for sandboxed VM tests)
    #[arg(long, global = true, value_enum, default_value_t = BusKind::System)]
    pub bus: BusKind,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Subcommand)]
pub enum Commands {
    /// List detected USB whole-disk devices (removable and fixed enclosures)
    List {
        /// Also list /dev/loop* virtual disks for safe testing
        #[arg(long)]
        allow_loop: bool,
    },

    /// Watch live USB hotplug arrivals and removals via udev (unprivileged)
    Watch {
        /// Also watch /dev/loop* virtual disks for testing
        #[arg(long)]
        allow_loop: bool,
    },

    /// Inspect a Linux ISO or raw disk image for bootability headers
    Inspect {
        /// Path to the .iso or .img file
        iso: PathBuf,
    },

    /// Safely flash and verify a Linux or Windows ISO to a USB drive
    Flash(Box<FlashArgs>),

    /// Destructively probe a USB drive for counterfeit capacity and bad NAND blocks
    Probe {
        /// Target whole-disk device (e.g. /dev/sda)
        device: PathBuf,

        /// Run full-capacity sequential PRNG write + O_DIRECT read-back (catches dynamic-FTL fakes & every bad block)
        #[arg(long)]
        full: bool,

        /// Allow probing /dev/loop* virtual disks for testing
        #[arg(long)]
        allow_loop: bool,

        /// Skip interactive confirmation prompt (required when using --json)
        #[arg(short, long)]
        yes: bool,
    },

    /// Generate shell completion scripts for bash, zsh, or fish
    Completions {
        /// Target shell
        #[arg(value_enum)]
        shell: CompletionShell,

        /// Binary to generate completions for
        #[arg(long, value_enum, default_value_t = CompletionTarget::RufyLinux)]
        bin: CompletionTarget,
    },

    /// Generate roff man pages for rufy-linux, rufy-linuxd, and rufy-linux-gui
    Manpages {
        /// Output directory for generated .1 and .8 man pages
        out_dir: PathBuf,
    },
}

#[derive(Args)]
pub struct FlashArgs {
    /// Path to the Linux .iso or raw .img file
    pub iso: PathBuf,

    /// Target whole-disk device (e.g. /dev/sda)
    pub device: PathBuf,

    /// Skip read-back SHA-256 verification (not recommended)
    #[arg(long)]
    pub no_verify: bool,

    /// Re-read partition table after flashing (off by default to prevent immediate automount)
    #[arg(long)]
    pub reread: bool,

    /// Allow flashing non-hybrid ISOs or unrecognized images
    #[arg(long)]
    pub force: bool,

    /// Allow flashing /dev/loop* virtual disks for testing
    #[arg(long)]
    pub allow_loop: bool,

    /// Append a trailing ext4 persistence partition after verified flashing
    #[arg(long)]
    pub persistence: bool,

    /// Cap persistence partition size in MiB (default: use all trailing free space)
    #[arg(long, value_name = "MIB", requires = "persistence")]
    pub persistence_size: Option<u64>,

    /// Volume label for the ext4 persistence partition (e.g. persistence, casper-rw, writable)
    #[arg(long, default_value = "persistence")]
    pub persistence_label: String,

    /// Skip writing /persistence.conf ("/ union") into the persistence filesystem
    #[arg(long)]
    pub no_persistence_conf: bool,

    /// Verify source image file SHA-256 against this hex digest before wiping target drive
    #[arg(long, value_name = "HEX", conflicts_with = "sha256_file")]
    pub sha256: Option<String>,

    /// Verify source image file SHA-256 using a SHA256SUMS / BSD checksum file before wiping
    #[arg(long, value_name = "PATH", conflicts_with = "sha256")]
    pub sha256_file: Option<PathBuf>,

    /// Flash a Windows 10/11 ISO using Rufus's exact GPT layout (Part 1 NTFS + Part 2 UEFI:NTFS)
    #[arg(long, conflicts_with = "persistence")]
    pub windows: bool,

    /// Path to Rufus's uefi-ntfs.img bootloader image (auto-discovered if omitted)
    #[arg(long, value_name = "PATH", requires = "windows")]
    pub uefi_ntfs: Option<PathBuf>,

    /// Custom NTFS volume label for --windows (default: derived from ISO volume ID)
    #[arg(long, value_name = "LABEL", requires = "windows")]
    pub win_label: Option<String>,

    /// Write autounattend.xml bypassing Windows 11 TPM/SecureBoot/RAM/CPU/Storage checks
    #[arg(long, requires = "windows")]
    pub win_bypass_reqs: bool,

    /// Write autounattend.xml setting BypassNRO=1 to skip Microsoft Account requirement
    #[arg(long, requires = "windows")]
    pub win_bypass_nro: bool,

    /// Pre-create a local Windows Administrator account via autounattend.xml
    #[arg(long, value_name = "USER", requires = "windows")]
    pub win_local_user: Option<String>,

    /// Skip interactive confirmation prompt (required when using --json)
    #[arg(short, long)]
    pub yes: bool,
}

impl FlashArgs {
    pub fn persistence_opts(&self) -> Result<Option<PersistenceOptions>> {
        if !self.persistence {
            return Ok(None);
        }
        let opts = PersistenceOptions {
            size_mib: self.persistence_size,
            label: self.persistence_label.clone(),
            write_persistence_conf: !self.no_persistence_conf,
        };
        persistence::validate_options(&opts)?;
        Ok(Some(opts))
    }

    pub fn expected_sha256(&self) -> Result<Option<String>> {
        image::load_expected_sha256(
            self.sha256.as_deref(),
            self.sha256_file.as_deref(),
            &self.iso,
        )
    }

    pub fn windows_options(&self, expected_sha256: Option<String>) -> Result<WindowsFlashOptions> {
        let opts = WindowsFlashOptions {
            label: self.win_label.clone(),
            verify: !self.no_verify,
            reread_part_table: self.reread,
            force: self.force,
            expected_sha256,
            unattend: WindowsUnattendOptions {
                bypass_requirements: self.win_bypass_reqs,
                bypass_nro: self.win_bypass_nro,
                local_user: self.win_local_user.clone(),
            },
        };
        windows::validate_windows_options(&opts)?;
        Ok(opts)
    }
}

#[derive(Parser)]
#[command(
    name = "rufy-linuxd",
    version,
    about = "Privileged Polkit + D-Bus UnixFD worker daemon for rufy-linux"
)]
pub struct DaemonCli {
    /// D-Bus bus to bind (system for production, session for sandboxed VM tests)
    #[arg(long, value_enum, default_value_t = BusKind::System)]
    pub bus: BusKind,

    /// Permit /dev/loop* targets when requested by clients (off by default for production safety)
    #[arg(long)]
    pub allow_loop: bool,

    /// Disable Polkit checks (ONLY for closed sandbox/VM testing on a private session bus)
    #[arg(long)]
    pub insecure_no_polkit: bool,

    /// Auto-exit after N seconds with zero active jobs and no D-Bus activity (0 = disabled; recommended for D-Bus activation)
    #[arg(long, value_name = "SECS", default_value_t = 0)]
    pub idle_timeout: u64,
}

#[derive(Parser)]
#[command(
    name = "rufy-linux-gui",
    version,
    about = "Native Wayland/X11 desktop GUI for rufy-linux (communicates with rufy-linuxd over D-Bus UnixFD)"
)]
pub struct GuiCli {
    /// D-Bus bus to connect to (system for production Polkit daemon, session for sandboxed testing)
    #[arg(long, value_enum, default_value_t = BusKind::System)]
    pub bus: BusKind,

    /// Also list and permit /dev/loop* virtual disks (requires daemon started with --allow-loop)
    #[arg(long)]
    pub allow_loop: bool,

    /// Force CPU software rendering via tiny-skia (recommended for older GPUs without Vulkan)
    #[arg(long)]
    pub software_render: bool,

    /// Optional ISO or disk image path to pre-load on startup (works without xdg-desktop-portal)
    #[arg(value_name = "ISO_PATH")]
    pub image: Option<PathBuf>,
}

/// Writes shell completions for any `rufy-linux` binary to `out`.
pub fn generate_completions(
    shell: CompletionShell,
    target: CompletionTarget,
    out: &mut dyn Write,
) {
    let (mut cmd, bin_name) = match target {
        CompletionTarget::RufyLinux => (Cli::command(), "rufy-linux"),
        CompletionTarget::RufyLinuxd => (DaemonCli::command(), "rufy-linuxd"),
        CompletionTarget::RufyLinuxGui => (GuiCli::command(), "rufy-linux-gui"),
    };
    clap_complete::generate(Shell::from(shell), &mut cmd, bin_name, out);
}

/// Generates roff man pages for all binaries and `rufy-linux` subcommands into `out_dir`.
pub fn generate_manpages(out_dir: &Path) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(out_dir)
        .with_context(|| format!("Failed creating man page directory {}", out_dir.display()))?;

    let mut written = Vec::new();
    let cli_cmd = Cli::command();
    let subcommands: Vec<_> = cli_cmd
        .get_subcommands()
        .filter(|s| !s.is_hide_set() && s.get_name() != "help")
        .cloned()
        .collect();
    written.push(write_man_file(out_dir, "rufy-linux.1", "1", cli_cmd)?);

    for sub in subcommands {
        let sub_name = format!("rufy-linux-{}", sub.get_name());
        let file_name = format!("{sub_name}.1");
        let renamed = sub.name(sub_name);
        written.push(write_man_file(out_dir, &file_name, "1", renamed)?);
    }

    written.push(write_man_file(
        out_dir,
        "rufy-linuxd.8",
        "8",
        DaemonCli::command(),
    )?);
    written.push(write_man_file(
        out_dir,
        "rufy-linux-gui.1",
        "1",
        GuiCli::command(),
    )?);

    Ok(written)
}

fn write_man_file(
    out_dir: &Path,
    filename: &str,
    section: &str,
    cmd: clap::Command,
) -> Result<PathBuf> {
    let mut buf = Vec::new();
    Man::new(cmd)
        .section(section)
        .render(&mut buf)
        .with_context(|| format!("Failed rendering man page {filename}"))?;
    let path = out_dir.join(filename);
    fs::write(&path, buf).with_context(|| format!("Failed writing {}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn generates_bash_zsh_fish_completions() {
        for shell in [
            CompletionShell::Bash,
            CompletionShell::Zsh,
            CompletionShell::Fish,
        ] {
            let mut buf = Vec::new();
            generate_completions(shell, CompletionTarget::RufyLinux, &mut buf);
            let script = String::from_utf8(buf).unwrap();
            assert!(script.contains("rufy-linux"));
            assert!(script.contains("flash"));
        }

        let mut daemon_buf = Vec::new();
        generate_completions(
            CompletionShell::Bash,
            CompletionTarget::RufyLinuxd,
            &mut daemon_buf,
        );
        let daemon_script = String::from_utf8(daemon_buf).unwrap();
        assert!(daemon_script.contains("idle-timeout"));

        let mut gui_buf = Vec::new();
        generate_completions(
            CompletionShell::Fish,
            CompletionTarget::RufyLinuxGui,
            &mut gui_buf,
        );
        let gui_script = String::from_utf8(gui_buf).unwrap();
        assert!(gui_script.contains("allow-loop"));
        assert!(gui_script.contains("software-render"));
    }

    #[test]
    fn gui_cli_parses_software_render_and_optional_image() {
        let cli =
            GuiCli::try_parse_from(["rufy-linux-gui", "--software-render", "/tmp/test.iso"])
                .unwrap();
        assert!(cli.software_render);
        assert_eq!(cli.image.as_deref(), Some(Path::new("/tmp/test.iso")));
    }

    #[test]
    fn generates_manpages_for_all_binaries() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("rufy_linux_man_{nanos}"));
        let paths = generate_manpages(&dir).unwrap();
        assert!(paths.iter().any(|p| p.ends_with("rufy-linux.1")));
        assert!(paths.iter().any(|p| p.ends_with("rufy-linux-flash.1")));
        assert!(paths.iter().any(|p| p.ends_with("rufy-linux-probe.1")));
        assert!(paths.iter().any(|p| p.ends_with("rufy-linux-gui.1")));
        assert!(paths.iter().any(|p| p.ends_with("rufy-linuxd.8")));

        let main_man = fs::read_to_string(dir.join("rufy-linux.1")).unwrap();
        assert!(main_man.contains(".TH rufy-linux 1"));
        let daemon_man = fs::read_to_string(dir.join("rufy-linuxd.8")).unwrap();
        assert!(daemon_man.contains(".TH rufy-linuxd 8"));
        assert!(daemon_man.contains("idle\\-timeout"));

        let _ = fs::remove_dir_all(&dir);
    }
}
