//! Command-line argument parsing and default path resolution for `gshell`.
//!
//! Defines all subcommands (`run`, `ps`, `stop`, `clean`, `logs`, `policy`,
//! `tools`, `rootfs`, `daemon`, `doctor`, `healthcheck`) and validates flags.

use gshell_core::compiler::HostBindMount;
use std::env;
use std::path::{Path, PathBuf};

/// Top-level `gshell` CLI subcommands.
///
/// Each variant carries validated options parsed from `std::env::args`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    /// Launch an agent command inside an isolated gVisor/Sentry sandbox.
    Run(RunOptions),
    /// List registered sandboxes tracked by `gshelld`.
    Ps {
        /// Emit machine-readable JSON output.
        json: bool,
    },
    /// Stop a running sandbox by identifier.
    Stop {
        /// Target sandbox identifier (`gs-...`).
        sandbox_id: String,
    },
    /// Reap dead or expired sandboxes and stale sockets.
    Clean {
        /// Maximum idle age in hours before reaping.
        max_age_hours: u64,
        /// Clean all non-running sandboxes regardless of age.
        all: bool,
        /// Emit machine-readable JSON output.
        json: bool,
    },
    /// Display egress proxy audit events from `gshelld`.
    Logs {
        /// Filter audit events to a single sandbox ID.
        sandbox: Option<String>,
        /// Maximum number of recent audit events to return.
        limit: usize,
        /// Emit machine-readable JSON output.
        json: bool,
    },
    /// Validate an OpenShell policy manifest.
    PolicyLint {
        /// Path to `agent-policy.yaml` (defaults to standard config lookup).
        policy_path: PathBuf,
        /// Emit machine-readable JSON output.
        json: bool,
    },
    /// Inspect, verify, sync, or install tools defined in `tools.yaml`.
    Tools(ToolsCommand),
    /// Pull or build the guest root filesystem from `tools.yaml`.
    Rootfs(RootfsCommand),
    /// Start, stop, or inspect the `gshelld` background daemon.
    Daemon(DaemonAction),
    /// Check host runtime prerequisites and daemon connectivity.
    Doctor {
        /// Emit machine-readable JSON output.
        json: bool,
    },
    /// Probe `gshelld` health via control UDS `Ping`.
    Healthcheck,
}

/// Options for `gshell run`.
///
/// Configures policy, working directory, mounts, rootfs, standalone mode, and
/// dry-run plan output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOptions {
    /// Path to `agent-policy.yaml`.
    pub policy_path: PathBuf,
    /// Host workspace directory mounted at `/workspace` (Linux) or chdir (macOS).
    pub workdir: PathBuf,
    /// Optional `<host>:<guest>` agent dot-directory mount (`GSHELL_SANDBOX_DOT`).
    pub agent_dot: Option<(PathBuf, String)>,
    /// Additional `--mount <host:guest[:ro|:rw]>` bind mounts.
    pub mounts: Vec<HostBindMount>,
    /// Optional human-friendly sandbox label.
    pub name: Option<String>,
    /// Guest root filesystem directory.
    pub rootfs: PathBuf,
    /// Run the egress proxy in-process without connecting to `gshelld`.
    pub standalone: bool,
    /// Emit compiled runtime plan JSON and exit without spawning the sandbox.
    pub dry_run: bool,
    /// Guest command and arguments to run inside the sandbox.
    pub command: Vec<String>,
}

/// Sub-actions under `gshell tools`.
///
/// Supports catalog listing, ELF arch verification, host overlay staging, and
/// selective or full tool provisioning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolsCommand {
    /// List packages, pinned binaries, wrappers, and overlays in `tools.yaml`.
    List {
        /// Path to `tools.yaml`.
        manifest: PathBuf,
    },
    /// Verify installed guest binaries and host overlays match the target arch.
    Verify {
        /// Path to `tools.yaml`.
        manifest: PathBuf,
        /// Target guest rootfs directory.
        rootfs: PathBuf,
        /// Target CPU architecture (`amd64` or `arm64`).
        arch: String,
    },
    /// Stage matching host ELF overlays (such as `gshell-guest`) into `rootfs`.
    Sync {
        /// Path to `tools.yaml`.
        manifest: PathBuf,
        /// Target guest rootfs directory.
        rootfs: PathBuf,
        /// Target CPU architecture (`amd64` or `arm64`).
        arch: String,
    },
    /// Provision all tools or one named tool into `rootfs`.
    Install {
        /// Optional single tool name from `tools.yaml`.
        tool: Option<String>,
        /// Path to `tools.yaml`.
        manifest: PathBuf,
        /// Target guest rootfs directory.
        rootfs: PathBuf,
        /// Target CPU architecture (`amd64` or `arm64`).
        arch: String,
        /// Print rendered provisioning script without executing it.
        dry_run: bool,
    },
}

/// Sub-actions under `gshell rootfs`.
///
/// Supports OCI base extraction (`pull`) and end-to-end rootfs assembly (`build`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootfsCommand {
    /// Pull and extract the digest-pinned OCI base image into `rootfs`.
    Pull {
        /// Path to `tools.yaml`.
        manifest: PathBuf,
        /// Destination rootfs directory.
        rootfs: PathBuf,
        /// Target CPU architecture (`amd64` or `arm64`).
        arch: String,
        /// Print pull target metadata without downloading or extracting.
        dry_run: bool,
    },
    /// Pull the OCI base image, stage overlays, and run tool provisioning.
    Build {
        /// Path to `tools.yaml`.
        manifest: PathBuf,
        /// Destination rootfs directory.
        rootfs: PathBuf,
        /// Target CPU architecture (`amd64` or `arm64`).
        arch: String,
        /// Print build actions and provisioning script without mutating disk.
        dry_run: bool,
    },
}

/// Sub-actions under `gshell daemon`.
///
/// Manages lifecycle operations on the local `gshelld` instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DaemonAction {
    /// Start `gshelld` detached if it is not already responding.
    Start,
    /// Send `DaemonRequest::Shutdown` to `gshelld`.
    Stop,
    /// Query `DaemonRequest::Ping` and display daemon status.
    Status,
}

/// Resolves the default `agent-policy.yaml` path via env and XDG fallbacks.
///
/// Checks `$GSHELL_CONFIG_DIR/agent-policy.yaml`, then
/// `$XDG_CONFIG_HOME/gshell/agent-policy.yaml`, then `~/.config/gshell/agent-policy.yaml`.
pub fn default_policy_path() -> PathBuf {
    if let Some(dir) = env::var_os("GSHELL_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("agent-policy.yaml");
    }
    config_base_dir().join("gshell").join("agent-policy.yaml")
}

/// Resolves the default `tools.yaml` manifest path.
///
/// Checks `$GSHELL_CONFIG_DIR/tools.yaml`, `$XDG_CONFIG_HOME/gshell/tools.yaml`,
/// `~/.config/gshell/tools.yaml`, and falls back to `./tools.yaml` if present.
pub fn default_tools_manifest_path() -> PathBuf {
    if let Some(dir) = env::var_os("GSHELL_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir).join("tools.yaml");
    }
    let xdg = config_base_dir().join("gshell").join("tools.yaml");
    if xdg.exists() {
        return xdg;
    }
    let local = PathBuf::from("tools.yaml");
    if local.exists() {
        return local;
    }
    xdg
}

/// Resolves the default guest rootfs directory.
///
/// Checks `$GSHELL_ROOTFS_DIR`, then `$XDG_DATA_HOME/gshell/rootfs`, then
/// `~/.local/share/gshell/rootfs`.
pub fn default_rootfs_dir() -> PathBuf {
    if let Some(dir) = env::var_os("GSHELL_ROOTFS_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    let data_base = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    data_base.join("gshell").join("rootfs")
}

/// Returns the default OCI blob cache directory under XDG cache.
///
/// Used by `gshell rootfs pull` and `gshell rootfs build`.
pub fn default_oci_cache_dir() -> PathBuf {
    let cache_base = env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    cache_base.join("gshell").join("oci")
}

/// Returns the base XDG configuration directory (`$XDG_CONFIG_HOME` or `~/.config`).
///
/// Falls back to `/tmp` only when neither `XDG_CONFIG_HOME` nor `HOME` is set.
fn config_base_dir() -> PathBuf {
    env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// Detects and normalizes the host CPU architecture into `"amd64"` or `"arm64"`.
///
/// Maps `std::env::consts::ARCH` (`x86_64` / `aarch64`) to OCI architecture names.
pub fn default_host_arch() -> String {
    match env::consts::ARCH {
        "x86_64" => "amd64".to_string(),
        "aarch64" => "arm64".to_string(),
        other => other.to_string(),
    }
}

/// Parses `--mount <host:guest[:ro|:rw]>` into a [`HostBindMount`].
///
/// Validates non-empty host/guest paths and rejects unknown access modes.
pub fn parse_mount_spec(spec: &str) -> Result<HostBindMount, String> {
    let parts: Vec<&str> = spec.split(':').collect();
    let (host, guest, mode) = match parts.as_slice() {
        [h, g] => (*h, *g, "rw"),
        [h, g, m] => (*h, *g, *m),
        _ => {
            return Err(format!(
                "invalid --mount '{spec}' (expected <host:guest[:ro|:rw]>)"
            ))
        }
    };
    if host.trim().is_empty() || guest.trim().is_empty() {
        return Err(format!("empty host or guest path in --mount '{spec}'"));
    }
    let read_only = match mode {
        "ro" => true,
        "rw" => false,
        other => {
            return Err(format!(
                "invalid mount mode '{other}' in '{spec}' (expected ro or rw)"
            ))
        }
    };
    Ok(HostBindMount {
        host_path: PathBuf::from(host),
        guest_path: guest.to_string(),
        read_only,
    })
}

/// Parses `--agent-dot <host:guest>` into `(host_path, guest_path)`.
///
/// Rejects malformed or empty path components.
pub fn parse_agent_dot_spec(spec: &str) -> Result<(PathBuf, String), String> {
    let (host, guest) = spec
        .split_once(':')
        .ok_or_else(|| format!("invalid --agent-dot '{spec}' (expected <host:guest>)"))?;
    if host.trim().is_empty() || guest.trim().is_empty() {
        return Err(format!("empty host or guest path in --agent-dot '{spec}'"));
    }
    Ok((PathBuf::from(host), guest.to_string()))
}

/// Parses CLI arguments (excluding argv[0]) into a validated [`CliCommand`].
///
/// Fails loudly with contextual usage text on missing arguments or unknown flags.
pub fn parse_cli<I>(args: I) -> Result<CliCommand, String>
where
    I: IntoIterator<Item = String>,
{
    let raw: Vec<String> = args.into_iter().collect();
    if raw.is_empty() || raw[0] == "-h" || raw[0] == "--help" {
        return Err(usage_text());
    }

    let sub = raw[0].as_str();
    let rest = &raw[1..];
    match sub {
        "run" => parse_run(rest),
        "ps" => parse_ps(rest),
        "stop" => parse_stop(rest),
        "clean" => parse_clean(rest),
        "logs" => parse_logs(rest),
        "policy" => parse_policy(rest),
        "tools" => parse_tools(rest),
        "rootfs" => parse_rootfs(rest),
        "daemon" => parse_daemon(rest),
        "doctor" => parse_doctor(rest),
        "healthcheck" => {
            if !rest.is_empty() {
                return Err("gshell healthcheck takes no arguments".to_string());
            }
            Ok(CliCommand::Healthcheck)
        }
        other => Err(format!("unknown subcommand '{other}'\n\n{}", usage_text())),
    }
}

/// Parses `gshell run` flags and trailing command arguments.
///
/// Supports `--` before the guest command as well as positional command start.
fn parse_run(args: &[String]) -> Result<CliCommand, String> {
    let mut policy_path = default_policy_path();
    let mut workdir =
        env::current_dir().map_err(|e| format!("failed to determine current directory: {e}"))?;
    let mut agent_dot: Option<(PathBuf, String)> = None;
    let mut mounts: Vec<HostBindMount> = Vec::new();
    let mut name: Option<String> = None;
    let mut rootfs = default_rootfs_dir();
    let mut standalone = false;
    let mut dry_run = false;
    let mut command: Vec<String> = Vec::new();

    let mut i = 0;
    let mut after_sep = false;
    while i < args.len() {
        if after_sep {
            command.push(args[i].clone());
            i += 1;
            continue;
        }
        match args[i].as_str() {
            "--" => {
                after_sep = true;
            }
            "--policy" => {
                i += 1;
                policy_path = PathBuf::from(require_arg(args, i, "--policy")?);
            }
            "--workdir" => {
                i += 1;
                workdir = PathBuf::from(require_arg(args, i, "--workdir")?);
            }
            "--agent-dot" => {
                i += 1;
                agent_dot = Some(parse_agent_dot_spec(require_arg(args, i, "--agent-dot")?)?);
            }
            "--mount" => {
                i += 1;
                mounts.push(parse_mount_spec(require_arg(args, i, "--mount")?)?);
            }
            "--name" => {
                i += 1;
                name = Some(require_arg(args, i, "--name")?.to_string());
            }
            "--rootfs" => {
                i += 1;
                rootfs = PathBuf::from(require_arg(args, i, "--rootfs")?);
            }
            "--standalone" => {
                standalone = true;
            }
            "--dry-run" => {
                dry_run = true;
            }
            "-h" | "--help" => return Err(usage_text()),
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag for `gshell run`: {flag}"));
            }
            _ => {
                command.extend(args[i..].iter().cloned());
                break;
            }
        }
        i += 1;
    }

    if command.is_empty() {
        return Err("`gshell run` requires a command to execute inside the sandbox".to_string());
    }

    Ok(CliCommand::Run(RunOptions {
        policy_path,
        workdir,
        agent_dot,
        mounts,
        name,
        rootfs,
        standalone,
        dry_run,
        command,
    }))
}

/// Parses `gshell ps [--json]`.
///
/// Rejects unknown flags with a clear diagnostic error.
fn parse_ps(args: &[String]) -> Result<CliCommand, String> {
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other => return Err(format!("unknown argument for `gshell ps`: {other}")),
        }
    }
    Ok(CliCommand::Ps { json })
}

/// Parses `gshell stop <sandbox_id>`.
///
/// Requires exactly one non-empty sandbox identifier.
fn parse_stop(args: &[String]) -> Result<CliCommand, String> {
    if args.len() != 1 || args[0].starts_with('-') {
        return Err("Usage: gshell stop <sandbox_id>".to_string());
    }
    Ok(CliCommand::Stop {
        sandbox_id: args[0].clone(),
    })
}

/// Parses `gshell clean [--max-age-hours <n>] [--all] [--json]`.
///
/// Defaults `--max-age-hours` to 24 when omitted.
fn parse_clean(args: &[String]) -> Result<CliCommand, String> {
    let mut max_age_hours = 24u64;
    let mut all = false;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--max-age-hours" => {
                i += 1;
                let raw = require_arg(args, i, "--max-age-hours")?;
                max_age_hours = raw
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --max-age-hours value: {raw}"))?;
            }
            "--all" => all = true,
            "--json" => json = true,
            other => return Err(format!("unknown argument for `gshell clean`: {other}")),
        }
        i += 1;
    }
    Ok(CliCommand::Clean {
        max_age_hours,
        all,
        json,
    })
}

/// Parses `gshell logs [--sandbox <id>] [--limit <n>] [--json]`.
///
/// Defaults `--limit` to 100 events when omitted.
fn parse_logs(args: &[String]) -> Result<CliCommand, String> {
    let mut sandbox: Option<String> = None;
    let mut limit = 100usize;
    let mut json = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--sandbox" => {
                i += 1;
                sandbox = Some(require_arg(args, i, "--sandbox")?.to_string());
            }
            "--limit" => {
                i += 1;
                let raw = require_arg(args, i, "--limit")?;
                limit = raw
                    .parse::<usize>()
                    .map_err(|_| format!("invalid --limit value: {raw}"))?;
            }
            "--json" => json = true,
            other => return Err(format!("unknown argument for `gshell logs`: {other}")),
        }
        i += 1;
    }
    Ok(CliCommand::Logs {
        sandbox,
        limit,
        json,
    })
}

/// Parses `gshell policy lint [<policy.yaml>] [--json]`.
///
/// Uses [`default_policy_path`] when no explicit policy file argument is given.
fn parse_policy(args: &[String]) -> Result<CliCommand, String> {
    if args.is_empty() || args[0] != "lint" {
        return Err("Usage: gshell policy lint [<policy.yaml>] [--json]".to_string());
    }
    let mut policy_path = default_policy_path();
    let mut json = false;
    for arg in &args[1..] {
        match arg.as_str() {
            "--json" => json = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown argument for `gshell policy lint`: {flag}"));
            }
            path => policy_path = PathBuf::from(path),
        }
    }
    Ok(CliCommand::PolicyLint { policy_path, json })
}

/// Parses `gshell tools list|verify|sync|install ...`.
///
/// Resolves default manifest, rootfs, and architecture when flags are omitted.
fn parse_tools(args: &[String]) -> Result<CliCommand, String> {
    if args.is_empty() {
        return Err("Usage: gshell tools <list|verify|sync|install> [options]".to_string());
    }
    let action = args[0].as_str();
    let mut manifest = default_tools_manifest_path();
    let mut rootfs = default_rootfs_dir();
    let mut arch = default_host_arch();
    let mut dry_run = false;
    let mut positional: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--manifest" => {
                i += 1;
                manifest = PathBuf::from(require_arg(args, i, "--manifest")?);
            }
            "--rootfs" => {
                i += 1;
                rootfs = PathBuf::from(require_arg(args, i, "--rootfs")?);
            }
            "--arch" => {
                i += 1;
                arch = require_arg(args, i, "--arch")?.to_string();
            }
            "--dry-run" => dry_run = true,
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag for `gshell tools`: {flag}"));
            }
            val => {
                if positional.is_some() {
                    return Err(format!("unexpected positional argument: {val}"));
                }
                positional = Some(val.to_string());
            }
        }
        i += 1;
    }

    match action {
        "list" => {
            if positional.is_some() {
                return Err("`gshell tools list` takes no positional arguments".to_string());
            }
            Ok(CliCommand::Tools(ToolsCommand::List { manifest }))
        }
        "verify" => Ok(CliCommand::Tools(ToolsCommand::Verify {
            manifest,
            rootfs,
            arch,
        })),
        "sync" => Ok(CliCommand::Tools(ToolsCommand::Sync {
            manifest,
            rootfs,
            arch,
        })),
        "install" => Ok(CliCommand::Tools(ToolsCommand::Install {
            tool: positional,
            manifest,
            rootfs,
            arch,
            dry_run,
        })),
        other => Err(format!("unknown `gshell tools` subcommand: {other}")),
    }
}

/// Parses `gshell rootfs pull|build ...`.
///
/// Shares `--manifest`, `--rootfs`, `--arch`, and `--dry-run` handling across actions.
fn parse_rootfs(args: &[String]) -> Result<CliCommand, String> {
    if args.is_empty() {
        return Err("Usage: gshell rootfs <pull|build> [options]".to_string());
    }
    let action = args[0].as_str();
    let mut manifest = default_tools_manifest_path();
    let mut rootfs = default_rootfs_dir();
    let mut arch = default_host_arch();
    let mut dry_run = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--manifest" => {
                i += 1;
                manifest = PathBuf::from(require_arg(args, i, "--manifest")?);
            }
            "--rootfs" => {
                i += 1;
                rootfs = PathBuf::from(require_arg(args, i, "--rootfs")?);
            }
            "--arch" => {
                i += 1;
                arch = require_arg(args, i, "--arch")?.to_string();
            }
            "--dry-run" => dry_run = true,
            other => return Err(format!("unknown flag for `gshell rootfs`: {other}")),
        }
        i += 1;
    }

    match action {
        "pull" => Ok(CliCommand::Rootfs(RootfsCommand::Pull {
            manifest,
            rootfs,
            arch,
            dry_run,
        })),
        "build" => Ok(CliCommand::Rootfs(RootfsCommand::Build {
            manifest,
            rootfs,
            arch,
            dry_run,
        })),
        other => Err(format!("unknown `gshell rootfs` subcommand: {other}")),
    }
}

/// Parses `gshell daemon start|stop|status`.
///
/// Rejects missing or extra arguments with usage guidance.
fn parse_daemon(args: &[String]) -> Result<CliCommand, String> {
    if args.len() != 1 {
        return Err("Usage: gshell daemon <start|stop|status>".to_string());
    }
    match args[0].as_str() {
        "start" => Ok(CliCommand::Daemon(DaemonAction::Start)),
        "stop" => Ok(CliCommand::Daemon(DaemonAction::Stop)),
        "status" => Ok(CliCommand::Daemon(DaemonAction::Status)),
        other => Err(format!("unknown `gshell daemon` action: {other}")),
    }
}

/// Parses `gshell doctor [--json]`.
///
/// Rejects unexpected flags.
fn parse_doctor(args: &[String]) -> Result<CliCommand, String> {
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json = true,
            other => return Err(format!("unknown argument for `gshell doctor`: {other}")),
        }
    }
    Ok(CliCommand::Doctor { json })
}

/// Fetches a flag value at `idx`, failing loudly when missing.
///
/// Prevents silent defaults when a CLI option is passed without a value.
fn require_arg<'a>(args: &'a [String], idx: usize, flag: &str) -> Result<&'a str, String> {
    args.get(idx)
        .map(String::as_str)
        .ok_or_else(|| format!("{flag} requires a value"))
}

/// Returns a concise multi-line help string for `gshell`.
///
/// Displayed on `--help` or top-level parsing failures.
pub fn usage_text() -> String {
    [
        "gshell - gVisor / SentryDarwin agent sandbox CLI",
        "",
        "Usage:",
        "  gshell run [--policy <path>] [--workdir <dir>] [--agent-dot <host:guest>]",
        "             [--mount <host:guest[:ro|:rw]>...] [--name <name>] [--rootfs <dir>]",
        "             [--standalone] [--dry-run] [--] <cmd> [args...]",
        "  gshell ps [--json]",
        "  gshell stop <sandbox_id>",
        "  gshell clean [--max-age-hours <n>] [--all] [--json]",
        "  gshell logs [--sandbox <id>] [--limit <n>] [--json]",
        "  gshell policy lint [<policy.yaml>] [--json]",
        "  gshell tools <list|verify|sync|install> [<tool>] [--manifest <tools.yaml>]",
        "               [--rootfs <dir>] [--arch <amd64|arm64>] [--dry-run]",
        "  gshell rootfs <pull|build> [--manifest <tools.yaml>] [--rootfs <dir>]",
        "                [--arch <amd64|arm64>] [--dry-run]",
        "  gshell daemon <start|stop|status>",
        "  gshell doctor [--json]",
        "  gshell healthcheck",
    ]
    .join("\n")
}

/// Resolves the path to a sibling binary (for example `gshelld`) or falls back to `PATH`.
///
/// Checks the directory of `std::env::current_exe()` first so workspace/target
/// builds resolve cleanly without requiring global installation.
pub fn find_companion_binary(name: &str) -> PathBuf {
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(name)
}

/// Checks whether an executable `binary` exists on `PATH` or as an explicit path.
///
/// Returns its resolved `PathBuf` when found and executable.
pub fn find_executable_on_path(binary: &str) -> Option<PathBuf> {
    let p = Path::new(binary);
    if p.components().count() > 1 {
        return if p.is_file() {
            Some(p.to_path_buf())
        } else {
            None
        };
    }
    let path_env = env::var_os("PATH")?;
    for dir in env::split_paths(&path_env) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}
