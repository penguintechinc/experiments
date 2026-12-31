//! Core `gshelld` daemon loop, sandbox registry, proxy lifecycle, and UDS IPC.
//!
//! Manages per-sandbox egress proxies, atomic redacted state persistence,
//! bounded audit logs, background reaping, and clean signal-driven shutdown.

use crate::reaper;
use gshell_core::agent::AgentKind;
use gshell_core::crypto::generate_capability_token;
use gshell_core::flags::FeatureFlags;
use gshell_core::git_cred::{
    start_tcp_git_cred_bridge, start_uds_git_cred_bridge, GitCredConfig, GitCredHandle,
};
use gshell_core::git_sign::{
    start_tcp_git_sign_bridge, start_uds_git_sign_bridge, GitSignBridgeConfig, GitSignHandle,
};
use gshell_core::ipc::{
    default_control_key_path, send_daemon_request, DaemonRequest, DaemonResponse, OrcaLabels,
    SandboxRecord,
};
use gshell_core::kube_proxy::{
    find_host_kube_proxy, render_sandbox_kubeconfig_seed_or_empty, resolve_host_kubeconfig_paths,
    start_tcp_kube_proxy_bridge, start_uds_kube_proxy_bridge, write_kube_seed_atomic,
    KubeProxyConfig, KubeProxyHandle,
};
use gshell_core::layering::{discover_overlay_files, LayerKind};
use gshell_core::mcp_bridge::{
    find_host_mcp_http_bridge, find_host_safe_fetch_mcp, start_tcp_mcp_bridge,
    start_tcp_mcp_gateway, start_uds_mcp_bridge, start_uds_mcp_gateway, McpBridgeConfig,
    McpBridgeHandle, McpGatewayConfig,
};
use gshell_core::orca_bot_proxy::{
    find_host_orca_cli, read_host_orca_runtime, start_tcp_orca_bot_mcp_bridge,
    start_tcp_orca_bot_rpc_bridge, start_uds_orca_bot_mcp_bridge, start_uds_orca_bot_rpc_bridge,
    OrcaBotMcpConfig, OrcaBotMcpHandle, OrcaBotRpcConfig, OrcaBotRpcHandle, OrcaBotSessionContext,
};
use gshell_core::peer_cred::{
    ensure_user_scoped_dir, verify_uds_peer_same_user, write_secret_file_0600,
};
use gshell_core::policy::PolicyManifest;
use gshell_core::proxy::{
    start_tcp_proxy, start_uds_proxy, AuditEvent, EgressProxyHandle, ProxySessionConfig,
};
use gshell_core::secure_channel::{server_handshake, ChannelPurpose, SecureWriter};
use gshell_core::telemetry::{unix_time_secs, TelemetryHandle};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

const MAX_AUDIT_EVENTS: usize = 4096;
const MAX_IPC_LINE_BYTES: usize = 1024 * 1024;
const PROXY_DRAIN_GRACE_PERIOD: Duration = Duration::from_secs(2);
const LIVE_RELOAD_POLL_INTERVAL: Duration = Duration::from_secs(2);

static SIGNAL_SHUTDOWN: AtomicBool = AtomicBool::new(false);
static SIGNAL_RELOAD: AtomicBool = AtomicBool::new(false);

/// Async-signal-safe signal handler setting `SIGNAL_SHUTDOWN` on `SIGINT`/`SIGTERM`.
///
/// Allows the accept loop and background reaper thread to drain proxies and
/// flush OTLP telemetry cleanly before process exit.
extern "C" fn handle_shutdown_signal(_sig: libc::c_int) {
    SIGNAL_SHUTDOWN.store(true, Ordering::SeqCst);
}

/// Async-signal-safe signal handler setting `SIGNAL_RELOAD` on `SIGHUP`.
extern "C" fn handle_reload_signal(_sig: libc::c_int) {
    SIGNAL_RELOAD.store(true, Ordering::SeqCst);
}

/// Installs `SIGINT`, `SIGTERM`, and `SIGHUP` handlers for `gshelld`.
///
/// Uses `libc::signal` so shutdown requests do not leave stale control sockets
/// and `SIGHUP` triggers live config + policy hot-swap without restarting proxies.
fn install_signal_handlers() {
    unsafe {
        let handler = handle_shutdown_signal as *const () as libc::sighandler_t;
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
        let reload_handler = handle_reload_signal as *const () as libc::sighandler_t;
        libc::signal(libc::SIGHUP, reload_handler);
    }
}

/// Parses optional `max_age_hours` and `reap_interval_secs` from `daemon.toml`.
pub fn parse_daemon_toml_overrides(path: &Path) -> Result<(Option<u64>, Option<u64>), String> {
    let contents = fs::read_to_string(path)
        .map_err(|e| format!("failed to read config file {}: {e}", path.display()))?;
    let mut max_age_hours = None;
    let mut reap_interval_secs = None;
    for (idx, raw_line) in contents.lines().enumerate() {
        let line = raw_line.split('#').next().unwrap_or("").trim();
        if line.is_empty() || line.starts_with('[') {
            continue;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        if key == "max_age_hours" {
            let parsed = val.parse::<u64>().map_err(|_| {
                format!(
                    "invalid max_age_hours in {}:{}: {val}",
                    path.display(),
                    idx + 1
                )
            })?;
            max_age_hours = Some(parsed);
        } else if key == "reap_interval_secs" {
            let parsed = val.parse::<u64>().map_err(|_| {
                format!(
                    "invalid reap_interval_secs in {}:{}: {val}",
                    path.display(),
                    idx + 1
                )
            })?;
            reap_interval_secs = Some(parsed);
        }
    }
    Ok((max_age_hours, reap_interval_secs))
}

/// Runtime configuration for the `gshelld` daemon process.
///
/// Controls socket/state locations, idle reap thresholds, and periodic sweep
/// intervals.
#[derive(Debug, Clone)]
pub struct DaemonConfig {
    /// Path to the Unix domain control socket (`0600`).
    pub socket_path: PathBuf,
    /// Persistent state directory (`0700`) storing `sandboxes.json` and proxy sockets.
    pub state_dir: PathBuf,
    /// Maximum idle age in seconds before stale sandbox entries are reaped.
    pub max_age_secs: u64,
    /// Interval in seconds between background reaper and OTLP flush ticks.
    pub reap_interval_secs: u64,
    /// Optional `daemon.toml` path watched for live config reloads.
    pub config_path: Option<PathBuf>,
    /// Whether `--max-age-hours` was explicitly set on the CLI.
    pub max_age_cli_override: bool,
    /// Whether `--reap-interval-secs` was explicitly set on the CLI.
    pub reap_interval_cli_override: bool,
}

type FileStamp = (PathBuf, Option<SystemTime>, u64);

fn file_stamp(path: &Path) -> FileStamp {
    match fs::metadata(path) {
        Ok(meta) => (path.to_path_buf(), meta.modified().ok(), meta.len()),
        Err(_) => (path.to_path_buf(), None, 0),
    }
}

fn effective_overlays_for_reload(
    policy_path: &str,
    recorded_overlays: &[String],
    no_overlays: bool,
) -> Vec<String> {
    if no_overlays {
        return recorded_overlays.to_vec();
    }
    let mut overlays: Vec<String> =
        match discover_overlay_files(Path::new(policy_path), LayerKind::Policy, None) {
            Ok(paths) => paths
                .into_iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect(),
            Err(err) => {
                tracing::warn!(
                    policy_path = %policy_path,
                    error = %err,
                    "failed re-discovering policy overlays; keeping recorded overlays"
                );
                return recorded_overlays.to_vec();
            }
        };
    for rec in recorded_overlays {
        if Path::new(rec).is_file() && !overlays.iter().any(|existing| existing == rec) {
            overlays.push(rec.clone());
        }
    }
    overlays
}

fn policy_stamp_for(
    policy_path: &str,
    policy_overlays: &[String],
    no_overlays: bool,
) -> Vec<FileStamp> {
    let effective = effective_overlays_for_reload(policy_path, policy_overlays, no_overlays);
    let mut stamps = Vec::with_capacity(1 + effective.len());
    stamps.push(file_stamp(Path::new(policy_path)));
    for overlay in &effective {
        stamps.push(file_stamp(Path::new(overlay)));
    }
    stamps
}

/// In-memory lifecycle state for one registered sandbox.
///
/// Pairs the serializable [`SandboxRecord`] with the live [`EgressProxyHandle`]
/// and its per-sandbox socket directory.
pub struct ManagedSandbox {
    /// Serializable metadata persisted to `sandboxes.json`.
    pub record: SandboxRecord,
    /// Active egress proxy handle, cleared once stopped or deregistered.
    pub proxy: Option<EgressProxyHandle>,
    /// Active host-side safe-fetch MCP bridge handle, if available.
    pub mcp_bridge: Option<McpBridgeHandle>,
    /// Active multiplexed host MCP gateway handle (`mcp_servers:`), if enabled.
    pub mcp_gateway: Option<McpBridgeHandle>,
    /// Active host-side git commit/tag signing proxy handle, if enabled.
    pub git_sign: Option<GitSignHandle>,
    /// Active host-side Kubernetes API proxy handle, if enabled.
    pub kube_proxy: Option<KubeProxyHandle>,
    /// Active host-side Orca bot RPC proxy handle (bot sessions only).
    pub orca_bot_rpc: Option<OrcaBotRpcHandle>,
    /// Active host-side Orca bot MCP bridge handle (bot sessions only).
    pub orca_bot_mcp: Option<OrcaBotMcpHandle>,
    /// Active host-side HTTPS git credential proxy handle.
    pub git_cred: Option<GitCredHandle>,
    /// Per-sandbox socket directory under `<state_dir>/sandboxes/<id>`.
    pub socket_dir: PathBuf,
    /// Policy overlay paths associated with this sandbox for live reload.
    pub policy_overlays: Vec<String>,
    /// Whether automatic org/user policy overlay discovery was disabled.
    pub no_overlays: bool,
    /// Verified host binary aliases applied to this sandbox policy.
    pub extra_binary_aliases: BTreeMap<String, Vec<String>>,
    /// Active agent kind for policy scoping on live reload.
    pub agent_kind: Option<AgentKind>,
    /// Last-seen mtime/size stamps for `policy_path` and `policy_overlays`.
    pub policy_stamp: Vec<FileStamp>,
}

fn default_require_hmac() -> bool {
    true
}

fn default_recovery_status() -> String {
    "running".to_string()
}

/// Sensitive recovery record persisted (`0600`) under `<state_dir>/recovery/<id>.json`.
///
/// Separate from redacted `sandboxes.json` so `gshelld` restarts can re-bind
/// UDS proxies with the original `hmac_secret` and policy for still-alive PIDs.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SandboxRecoveryRecord {
    sandbox_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    workdir: String,
    policy_path: String,
    #[serde(default)]
    policy_overlays: Vec<String>,
    #[serde(default)]
    no_overlays: bool,
    #[serde(default)]
    extra_binary_aliases: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    listen_tcp: Option<String>,
    #[serde(default = "default_require_hmac")]
    require_hmac: bool,
    #[serde(default)]
    agent: Option<AgentKind>,
    #[serde(default)]
    orca: Option<OrcaLabels>,
    #[serde(default)]
    gshell_version: Option<String>,
    #[serde(default)]
    guest_fingerprint: Option<String>,
    #[serde(default)]
    features: Vec<String>,
    #[serde(default)]
    orca_bot: Option<OrcaBotSessionContext>,
    hmac_secret: String,
    #[serde(default)]
    created_at_secs: u64,
    #[serde(default)]
    last_activity_secs: u64,
    #[serde(default = "default_recovery_status")]
    status: String,
}

/// Started host-side service handles and endpoint addresses for one sandbox.
struct StartedSandboxServices {
    proxy: EgressProxyHandle,
    egress_uds: Option<String>,
    egress_tcp: Option<String>,
    mcp_bridge: Option<McpBridgeHandle>,
    mcp_uds: Option<String>,
    mcp_tcp: Option<String>,
    mcp_gateway: Option<McpBridgeHandle>,
    mcp_gateway_uds: Option<String>,
    mcp_gateway_tcp: Option<String>,
    git_sign: Option<GitSignHandle>,
    git_sign_uds: Option<String>,
    git_sign_tcp: Option<String>,
    kube_proxy: Option<KubeProxyHandle>,
    kube_proxy_uds: Option<String>,
    kube_proxy_tcp: Option<String>,
    kube_seed_dir: Option<String>,
    orca_bot_rpc: Option<OrcaBotRpcHandle>,
    orca_bot_rpc_uds: Option<String>,
    orca_bot_rpc_tcp: Option<String>,
    orca_bot_mcp: Option<OrcaBotMcpHandle>,
    orca_bot_mcp_uds: Option<String>,
    orca_bot_mcp_tcp: Option<String>,
    orca_bot_runtime_id: Option<String>,
    git_cred: Option<GitCredHandle>,
    git_cred_uds: Option<String>,
    git_cred_tcp: Option<String>,
    applied_aliases: usize,
    socket_dir: PathBuf,
}

/// Shared daemon state synchronized across IPC connections and the reaper thread.
///
/// Holds the active sandbox map, bounded audit log buffer, feature flags, and
/// telemetry handle.
struct DaemonState {
    config: DaemonConfig,
    control_token: String,
    sandboxes: BTreeMap<String, ManagedSandbox>,
    audit_events: Arc<Mutex<Vec<AuditEvent>>>,
    telemetry: TelemetryHandle,
    flags: FeatureFlags,
    shutdown_requested: Arc<AtomicBool>,
}

impl DaemonState {
    /// Counts sandboxes currently marked as running.
    ///
    /// Used to update the `gshell_active_sandboxes` gauge and `Pong` responses.
    fn active_count(&self) -> usize {
        self.sandboxes
            .values()
            .filter(|s| s.record.status == "running")
            .count()
    }

    /// Refreshes the active sandbox gauge and writes redacted state atomically.
    ///
    /// Writes `<state_dir>/sandboxes.json.tmp.<pid>` with mode `0600` before
    /// renaming over `sandboxes.json`.
    fn sync_and_persist(&self) -> Result<(), String> {
        self.telemetry
            .set_active_sandboxes(self.active_count() as u64);
        let records: Vec<&SandboxRecord> = self.sandboxes.values().map(|s| &s.record).collect();
        let json = serde_json::to_string_pretty(&records)
            .map_err(|e| format!("failed to serialize sandboxes.json: {e}"))?;
        let target = self.config.state_dir.join("sandboxes.json");
        let tmp = self
            .config
            .state_dir
            .join(format!("sandboxes.json.tmp.{}", std::process::id()));
        fs::write(&tmp, json.as_bytes())
            .map_err(|e| format!("failed to write temp state {}: {e}", tmp.display()))?;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
            .map_err(|e| format!("failed to chmod {}: {e}", tmp.display()))?;
        fs::rename(&tmp, &target).map_err(|e| {
            format!(
                "failed to rename {} to {}: {e}",
                tmp.display(),
                target.display()
            )
        })?;
        Ok(())
    }

    /// Caps the shared audit ring buffer at `MAX_AUDIT_EVENTS` entries.
    ///
    /// Drops the oldest events from the front when the buffer grows past limit.
    fn trim_audit_buffer(&self) {
        if let Ok(mut events) = self.audit_events.lock() {
            if events.len() > MAX_AUDIT_EVENTS {
                let excess = events.len() - MAX_AUDIT_EVENTS;
                events.drain(0..excess);
            }
        }
    }

    /// Returns `true` if any managed sandbox still holds an active proxy or bridge handle.
    fn has_active_proxies(&self) -> bool {
        self.sandboxes.values().any(|entry| {
            entry.proxy.is_some()
                || entry.mcp_bridge.is_some()
                || entry.mcp_gateway.is_some()
                || entry.git_sign.is_some()
                || entry.kube_proxy.is_some()
                || entry.orca_bot_rpc.is_some()
                || entry.orca_bot_mcp.is_some()
                || entry.git_cred.is_some()
        })
    }

    /// Shuts down all running egress proxies cleanly during daemon exit.
    ///
    /// Preserves per-sandbox socket directories so still-running containers can
    /// reconnect once `gshelld` restarts and re-binds their UDS proxies.
    fn shutdown_all_proxies(&mut self) {
        for entry in self.sandboxes.values_mut() {
            if let Some(gc) = entry.git_cred.take() {
                gc.shutdown();
            }
            if let Some(mcp) = entry.orca_bot_mcp.take() {
                mcp.shutdown();
            }
            if let Some(rpc) = entry.orca_bot_rpc.take() {
                rpc.shutdown();
            }
            if let Some(kp) = entry.kube_proxy.take() {
                kp.shutdown();
            }
            if let Some(gs) = entry.git_sign.take() {
                gs.shutdown();
            }
            if let Some(gw) = entry.mcp_gateway.take() {
                gw.shutdown();
            }
            if let Some(mcp) = entry.mcp_bridge.take() {
                mcp.shutdown();
            }
            if let Some(proxy) = entry.proxy.take() {
                proxy.shutdown();
            }
        }
    }
}

/// Returns the `0700` recovery directory path under `state_dir`.
fn recovery_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("recovery")
}

/// Returns the per-sandbox `0600` recovery file path under `state_dir`.
fn recovery_file_path(state_dir: &Path, sandbox_id: &str) -> PathBuf {
    recovery_dir(state_dir).join(format!("{sandbox_id}.json"))
}

/// Atomically writes a `0600` recovery record for `sandbox_id`.
fn write_recovery_record(state_dir: &Path, rec: &SandboxRecoveryRecord) -> Result<(), String> {
    let dir = recovery_dir(state_dir);
    ensure_user_scoped_dir(&dir)?;
    let json = serde_json::to_string_pretty(rec)
        .map_err(|e| format!("failed to serialize recovery record: {e}"))?;
    let target = recovery_file_path(state_dir, &rec.sandbox_id);
    let tmp = dir.join(format!(
        "{}.json.tmp.{}",
        rec.sandbox_id,
        std::process::id()
    ));
    fs::write(&tmp, json.as_bytes())
        .map_err(|e| format!("failed to write recovery temp {}: {e}", tmp.display()))?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
        .map_err(|e| format!("failed to chmod recovery temp {}: {e}", tmp.display()))?;
    fs::rename(&tmp, &target)
        .map_err(|e| format!("failed to rename recovery file {}: {e}", target.display()))?;
    Ok(())
}

/// Updates `pid` and `last_activity_secs` in an existing recovery record if present.
fn update_recovery_pid(state_dir: &Path, sandbox_id: &str, pid: u32, now: u64) {
    let path = recovery_file_path(state_dir, sandbox_id);
    let Ok(raw) = fs::read_to_string(&path) else {
        return;
    };
    let Ok(mut rec) = serde_json::from_str::<SandboxRecoveryRecord>(&raw) else {
        return;
    };
    rec.pid = Some(pid);
    rec.last_activity_secs = now;
    if let Err(err) = write_recovery_record(state_dir, &rec) {
        tracing::warn!(sandbox_id = %sandbox_id, error = %err, "failed updating recovery pid");
    }
}

/// Removes the per-sandbox recovery file if it exists.
fn remove_recovery_record(state_dir: &Path, sandbox_id: &str) {
    let path = recovery_file_path(state_dir, sandbox_id);
    if path.exists() {
        let _ = fs::remove_file(&path);
    }
}

/// Removes recovery files for sandboxes that are no longer in `sandboxes`.
fn prune_orphan_recovery_records(state_dir: &Path, sandboxes: &BTreeMap<String, ManagedSandbox>) {
    let dir = recovery_dir(state_dir);
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(id) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !sandboxes.contains_key(id) {
            let _ = fs::remove_file(&path);
        }
    }
}

/// Removes orphan per-sandbox directories whose IDs are absent from `sandboxes`.
fn prune_orphan_sandbox_dirs(state_dir: &Path, sandboxes: &BTreeMap<String, ManagedSandbox>) {
    for subdir in ["sandboxes", "kube-seed", "kube-internal"] {
        let root = state_dir.join(subdir);
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !sandboxes.contains_key(&name)
                && entry.file_type().map(|ft| ft.is_dir()).unwrap_or(false)
            {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
}

/// Redacts an HMAC secret to its first 4 and last 4 characters for persistence.
///
/// Never writes raw signing secrets to `sandboxes.json` or logs.
fn redact_secret(secret: &str) -> String {
    if secret.len() < 8 {
        return "****".to_string();
    }
    let prefix = &secret[..4];
    let suffix = &secret[secret.len() - 4..];
    format!("{prefix}****{suffix}")
}

/// Checks for a live daemon on `socket_path` and removes stale socket/key files.
///
/// Refuses to unlink a socket that accepts connections; cleans up only
/// `ConnectionRefused` stale sockets left by a terminated daemon.
fn prepare_control_socket(socket_path: &Path, key_path: &Path) -> Result<(), String> {
    if let Some(parent) = socket_path.parent() {
        ensure_user_scoped_dir(parent)?;
    }
    if socket_path.exists() {
        match UnixStream::connect(socket_path) {
            Ok(_) => match send_daemon_request(socket_path, &DaemonRequest::Ping) {
                Ok(DaemonResponse::Pong { pid, .. }) => {
                    return Err(format!(
                        "gshelld is already running on {} (pid {pid})",
                        socket_path.display()
                    ));
                }
                _ => {
                    return Err(format!(
                        "another process is listening on {} and failed authentication",
                        socket_path.display()
                    ));
                }
            },
            Err(err) if err.kind() == ErrorKind::ConnectionRefused => {
                tracing::warn!(
                    socket = %socket_path.display(),
                    "removing stale control socket left by dead gshelld"
                );
                fs::remove_file(socket_path).map_err(|e| {
                    format!(
                        "failed to remove stale socket {}: {e}",
                        socket_path.display()
                    )
                })?;
                if key_path.exists() {
                    let _ = fs::remove_file(key_path);
                }
            }
            Err(err) => {
                return Err(format!(
                    "failed inspecting existing control socket {}: {err}",
                    socket_path.display()
                ));
            }
        }
    }
    Ok(())
}

/// Runs the `gshelld` daemon until `Shutdown`, `SIGINT`, or `SIGTERM`.
///
/// Initializes user-scoped `0700` state directories, writes the `0600` control
/// auth key before binding the `0600` control UDS, enforces kernel peer UID +
/// `GSHELL_ENC_V1` mutual auth/encryption, and cleans up socket and key on exit.
pub fn run_daemon(config: DaemonConfig, telemetry: TelemetryHandle) -> Result<(), String> {
    install_signal_handlers();
    ensure_user_scoped_dir(&config.state_dir)?;
    ensure_user_scoped_dir(&config.state_dir.join("sandboxes"))?;
    ensure_user_scoped_dir(&recovery_dir(&config.state_dir))?;

    let control_key_path = default_control_key_path(&config.socket_path);
    prepare_control_socket(&config.socket_path, &control_key_path)?;

    let control_token = match std::env::var("GSHELL_CONTROL_TOKEN") {
        Ok(val) if !val.trim().is_empty() => val.trim().to_string(),
        _ => generate_capability_token()
            .map_err(|e| format!("failed to generate control auth token: {e}"))?,
    };
    write_secret_file_0600(&control_key_path, &control_token)?;

    let listener = UnixListener::bind(&config.socket_path).map_err(|e| {
        let _ = fs::remove_file(&control_key_path);
        format!(
            "failed to bind control socket {}: {e}",
            config.socket_path.display()
        )
    })?;
    fs::set_permissions(&config.socket_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
        let _ = fs::remove_file(&config.socket_path);
        let _ = fs::remove_file(&control_key_path);
        format!(
            "failed to chmod control socket {}: {e}",
            config.socket_path.display()
        )
    })?;
    listener
        .set_nonblocking(true)
        .map_err(|e| format!("failed to set control socket nonblocking: {e}"))?;

    let shutdown_requested = Arc::new(AtomicBool::new(false));
    let state = Arc::new(Mutex::new(DaemonState {
        config: config.clone(),
        control_token,
        sandboxes: BTreeMap::new(),
        audit_events: Arc::new(Mutex::new(Vec::new())),
        telemetry: telemetry.clone(),
        flags: FeatureFlags::load(),
        shutdown_requested: Arc::clone(&shutdown_requested),
    }));

    if let Ok(mut guard) = state.lock() {
        restore_live_sandboxes(&mut guard);
    }

    tracing::info!(
        socket = %config.socket_path.display(),
        state_dir = %config.state_dir.display(),
        max_age_secs = config.max_age_secs,
        reap_interval_secs = config.reap_interval_secs,
        "gshelld listening"
    );

    let bg_state = Arc::clone(&state);
    let bg_shutdown = Arc::clone(&shutdown_requested);
    let initial_config_stamp = config.config_path.as_deref().map(file_stamp);
    let bg_thread = thread::spawn(move || {
        let mut last_tick = Instant::now();
        let mut last_reload_check = Instant::now();
        let mut config_stamp = initial_config_stamp;
        while !bg_shutdown.load(Ordering::SeqCst) && !SIGNAL_SHUTDOWN.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_secs(1));
            if bg_shutdown.load(Ordering::SeqCst) || SIGNAL_SHUTDOWN.load(Ordering::SeqCst) {
                break;
            }
            let sighup_reload = SIGNAL_RELOAD.swap(false, Ordering::SeqCst);
            if sighup_reload || last_reload_check.elapsed() >= LIVE_RELOAD_POLL_INTERVAL {
                last_reload_check = Instant::now();
                if let Ok(mut guard) = bg_state.lock() {
                    let config_changed = guard
                        .config
                        .config_path
                        .as_deref()
                        .map(|p| Some(file_stamp(p)) != config_stamp)
                        .unwrap_or(false);
                    if sighup_reload || config_changed {
                        if let Some(ref cfg_path) = guard.config.config_path {
                            config_stamp = Some(file_stamp(cfg_path));
                        }
                        if let Err(err) = reload_daemon_config(&mut guard) {
                            tracing::warn!(error = %err, "live daemon.toml reload failed; keeping previous settings");
                        }
                    }
                    let any_policy_changed = sighup_reload
                        || guard.sandboxes.values().any(|sb| {
                            sb.proxy.is_some()
                                && policy_stamp_for(
                                    &sb.record.policy_path,
                                    &sb.policy_overlays,
                                    sb.no_overlays,
                                ) != sb.policy_stamp
                        });
                    if any_policy_changed {
                        let (reloaded, failed) =
                            reload_sandbox_policies(&mut guard, !sighup_reload);
                        if reloaded > 0 || failed > 0 {
                            tracing::info!(reloaded, failed, "live sandbox policy reload complete");
                        }
                    }
                }
            }
            let bg_interval = bg_state
                .lock()
                .map(|g| Duration::from_secs(g.config.reap_interval_secs.max(1)))
                .unwrap_or_else(|_| Duration::from_secs(1));
            if last_tick.elapsed() >= bg_interval {
                last_tick = Instant::now();
                if let Ok(mut guard) = bg_state.lock() {
                    let max_age = guard.config.max_age_secs;
                    let (_examined, cleaned, _skipped) =
                        reaper::reap_sandboxes(&mut guard.sandboxes, max_age, false);
                    guard.trim_audit_buffer();
                    if cleaned > 0 {
                        prune_orphan_recovery_records(&guard.config.state_dir, &guard.sandboxes);
                        prune_orphan_sandbox_dirs(&guard.config.state_dir, &guard.sandboxes);
                        if let Err(err) = guard.sync_and_persist() {
                            tracing::error!(error = %err, "failed persisting state after reap");
                        }
                    }
                    guard.telemetry.flush_otlp();
                }
            }
        }
    });

    while !shutdown_requested.load(Ordering::SeqCst) && !SIGNAL_SHUTDOWN.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _addr)) => {
                let conn_state = Arc::clone(&state);
                thread::spawn(move || {
                    if let Err(err) = handle_ipc_connection(stream, &conn_state) {
                        tracing::warn!(error = %err, "control IPC connection failed");
                    }
                });
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                tracing::error!(error = %err, "control socket accept error");
                thread::sleep(Duration::from_millis(100));
            }
        }
    }

    shutdown_requested.store(true, Ordering::SeqCst);
    // Stop accepting new IPC connections before draining active proxies.
    drop(listener);
    let _ = bg_thread.join();

    let has_proxies = state
        .lock()
        .map(|guard| guard.has_active_proxies())
        .unwrap_or(false);
    if has_proxies {
        tracing::info!(
            grace_ms = PROXY_DRAIN_GRACE_PERIOD.as_millis() as u64,
            "draining active sandbox proxies before shutdown"
        );
        thread::sleep(PROXY_DRAIN_GRACE_PERIOD);
    }

    if let Ok(mut guard) = state.lock() {
        guard.shutdown_all_proxies();
        let _ = guard.sync_and_persist();
        guard.telemetry.flush_otlp();
    }
    if config.socket_path.exists() {
        let _ = fs::remove_file(&config.socket_path);
    }
    if control_key_path.exists() {
        let _ = fs::remove_file(&control_key_path);
    }
    telemetry.flush_otlp();
    tracing::info!("gshelld shutdown complete");
    Ok(())
}

/// Verifies peer UID, completes the `GSHELL_ENC_V1` handshake, and serves one IPC request.
///
/// Rejects foreign UIDs, unencrypted plaintext callers, and wrong tokens before
/// parsing any request JSON, and writes encrypted responses with authenticated EOF.
fn handle_ipc_connection(
    stream: UnixStream,
    state: &Arc<Mutex<DaemonState>>,
) -> Result<(), String> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let peer = verify_uds_peer_same_user(&stream).map_err(|err| {
        tracing::warn!(error = %err, "rejected control IPC peer UID mismatch");
        err
    })?;

    let control_token = match state.lock() {
        Ok(g) => g.control_token.clone(),
        Err(_) => return Err("daemon state lock poisoned".to_string()),
    };

    let writer_sock = stream
        .try_clone()
        .map_err(|e| format!("failed cloning control stream: {e}"))?;
    let (secure_reader, mut secure_writer) =
        server_handshake(stream, writer_sock, &control_token, ChannelPurpose::Control).map_err(
            |err| {
                tracing::warn!(
                    peer_uid = peer.uid,
                    peer_pid = ?peer.pid,
                    error = %err,
                    "rejected unauthenticated control IPC handshake"
                );
                format!("control IPC handshake failed: {err}")
            },
        )?;

    let mut reader = BufReader::new(secure_reader);
    let mut line = String::new();
    let n = reader
        .by_ref()
        .take((MAX_IPC_LINE_BYTES + 1) as u64)
        .read_line(&mut line)
        .map_err(|e| format!("failed reading encrypted IPC request: {e}"))?;
    if n == 0 {
        return Err("empty IPC request".to_string());
    }
    if line.len() > MAX_IPC_LINE_BYTES {
        let err_resp = DaemonResponse::Error {
            message: "IPC request exceeded 1 MiB limit".to_string(),
        };
        let _ = write_ipc_response(&mut secure_writer, &err_resp);
        return Err("IPC request too large".to_string());
    }

    let req: DaemonRequest = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(err) => {
            let err_resp = DaemonResponse::Error {
                message: format!("invalid IPC request JSON: {err}"),
            };
            let _ = write_ipc_response(&mut secure_writer, &err_resp);
            return Err(format!("invalid IPC request JSON: {err}"));
        }
    };

    let resp = dispatch_request(req, state);
    write_ipc_response(&mut secure_writer, &resp)?;
    let _ = secure_writer.inner_mut().shutdown(Shutdown::Write);
    Ok(())
}

/// Serializes `resp` as a newline-terminated encrypted JSON frame with authenticated EOF.
///
/// Ensures clients verify the complete response before acting on daemon state.
fn write_ipc_response(
    writer: &mut SecureWriter<UnixStream>,
    resp: &DaemonResponse,
) -> Result<(), String> {
    let encoded =
        serde_json::to_string(resp).map_err(|e| format!("failed serializing IPC response: {e}"))?;
    writer
        .write_all(encoded.as_bytes())
        .and_then(|_| writer.write_all(b"\n"))
        .and_then(|_| writer.finish())
        .map_err(|e| format!("failed writing encrypted IPC response: {e}"))
}

/// Executes one [`DaemonRequest`] against the synchronized [`DaemonState`].
///
/// Never panics on invalid sandbox IDs or invalid policy files; returns
/// structured [`DaemonResponse::Error`] payloads instead.
fn dispatch_request(req: DaemonRequest, state: &Arc<Mutex<DaemonState>>) -> DaemonResponse {
    let mut guard = match state.lock() {
        Ok(g) => g,
        Err(_) => {
            return DaemonResponse::Error {
                message: "daemon state lock poisoned".to_string(),
            }
        }
    };
    guard.trim_audit_buffer();

    match req {
        DaemonRequest::Ping => DaemonResponse::Pong {
            version: env!("CARGO_PKG_VERSION").to_string(),
            pid: std::process::id(),
            active_sandboxes: guard.active_count(),
            exe_path: std::env::current_exe().ok().map(|p| {
                fs::canonicalize(&p)
                    .unwrap_or(p)
                    .to_string_lossy()
                    .into_owned()
            }),
        },
        DaemonRequest::RegisterSandbox {
            sandbox_id,
            name,
            workdir,
            policy_path,
            listen_tcp,
            require_hmac,
            agent,
            policy_overlays,
            no_overlays,
            extra_binary_aliases,
            orca,
            gshell_version,
            guest_fingerprint,
            features,
            orca_bot,
        } => register_sandbox(
            &mut guard,
            sandbox_id,
            name,
            workdir,
            policy_path,
            listen_tcp,
            require_hmac,
            agent,
            policy_overlays,
            no_overlays,
            extra_binary_aliases,
            orca,
            gshell_version,
            guest_fingerprint,
            features,
            orca_bot,
        ),
        DaemonRequest::UpdateSandboxPid { sandbox_id, pid } => {
            let Some(entry) = guard.sandboxes.get_mut(&sandbox_id) else {
                return DaemonResponse::Error {
                    message: format!("unknown sandbox_id: {sandbox_id}"),
                };
            };
            let now = unix_time_secs();
            entry.record.pid = Some(pid);
            entry.record.last_activity_secs = now;
            update_recovery_pid(&guard.config.state_dir, &sandbox_id, pid, now);
            if let Err(err) = guard.sync_and_persist() {
                tracing::error!(sandbox_id = %sandbox_id, error = %err, "persist failed");
                return DaemonResponse::Error { message: err };
            }
            tracing::info!(sandbox_id = %sandbox_id, pid, "updated sandbox pid");
            DaemonResponse::Ok {
                message: format!("updated pid {pid} for {sandbox_id}"),
            }
        }
        DaemonRequest::DeregisterSandbox { sandbox_id } => {
            let Some(entry) = guard.sandboxes.get_mut(&sandbox_id) else {
                return DaemonResponse::Error {
                    message: format!("unknown sandbox_id: {sandbox_id}"),
                };
            };
            if let Some(gc) = entry.git_cred.take() {
                gc.shutdown();
            }
            if let Some(mcp) = entry.orca_bot_mcp.take() {
                mcp.shutdown();
            }
            if let Some(rpc) = entry.orca_bot_rpc.take() {
                rpc.shutdown();
            }
            if let Some(kp) = entry.kube_proxy.take() {
                kp.shutdown();
            }
            if let Some(gs) = entry.git_sign.take() {
                gs.shutdown();
            }
            if let Some(gw) = entry.mcp_gateway.take() {
                gw.shutdown();
            }
            if let Some(mcp) = entry.mcp_bridge.take() {
                mcp.shutdown();
            }
            if let Some(proxy) = entry.proxy.take() {
                proxy.shutdown();
            }
            if entry.socket_dir.exists() {
                let _ = fs::remove_dir_all(&entry.socket_dir);
            }
            entry.record.status = "exited".to_string();
            entry.record.pid = None;
            entry.record.last_activity_secs = unix_time_secs();
            remove_recovery_record(&guard.config.state_dir, &sandbox_id);
            if let Err(err) = guard.sync_and_persist() {
                tracing::error!(sandbox_id = %sandbox_id, error = %err, "persist failed");
                return DaemonResponse::Error { message: err };
            }
            tracing::info!(sandbox_id = %sandbox_id, "deregistered sandbox");
            DaemonResponse::Ok {
                message: format!("deregistered {sandbox_id}"),
            }
        }
        DaemonRequest::ListSandboxes => {
            let sandboxes = guard.sandboxes.values().map(|s| s.record.clone()).collect();
            DaemonResponse::SandboxList { sandboxes }
        }
        DaemonRequest::StopSandbox { sandbox_id } => {
            let Some(entry) = guard.sandboxes.get_mut(&sandbox_id) else {
                return DaemonResponse::Error {
                    message: format!("unknown sandbox_id: {sandbox_id}"),
                };
            };
            if let Some(pid) = entry.record.pid {
                if let Err(err) = reaper::terminate_process(pid) {
                    return DaemonResponse::Error { message: err };
                }
            }
            if let Some(gc) = entry.git_cred.take() {
                gc.shutdown();
            }
            if let Some(mcp) = entry.orca_bot_mcp.take() {
                mcp.shutdown();
            }
            if let Some(rpc) = entry.orca_bot_rpc.take() {
                rpc.shutdown();
            }
            if let Some(kp) = entry.kube_proxy.take() {
                kp.shutdown();
            }
            if let Some(gs) = entry.git_sign.take() {
                gs.shutdown();
            }
            if let Some(gw) = entry.mcp_gateway.take() {
                gw.shutdown();
            }
            if let Some(mcp) = entry.mcp_bridge.take() {
                mcp.shutdown();
            }
            if let Some(proxy) = entry.proxy.take() {
                proxy.shutdown();
            }
            if entry.socket_dir.exists() {
                let _ = fs::remove_dir_all(&entry.socket_dir);
            }
            entry.record.status = "stopped".to_string();
            entry.record.pid = None;
            entry.record.last_activity_secs = unix_time_secs();
            remove_recovery_record(&guard.config.state_dir, &sandbox_id);
            if let Err(err) = guard.sync_and_persist() {
                return DaemonResponse::Error { message: err };
            }
            tracing::info!(sandbox_id = %sandbox_id, "stopped sandbox");
            DaemonResponse::Ok {
                message: format!("stopped {sandbox_id}"),
            }
        }
        DaemonRequest::CleanSandboxes { max_age_secs, all } => {
            let (examined, cleaned, skipped) =
                reaper::reap_sandboxes(&mut guard.sandboxes, max_age_secs, all);
            if cleaned > 0 || all {
                prune_orphan_recovery_records(&guard.config.state_dir, &guard.sandboxes);
                prune_orphan_sandbox_dirs(&guard.config.state_dir, &guard.sandboxes);
            }
            if cleaned > 0 {
                if let Err(err) = guard.sync_and_persist() {
                    return DaemonResponse::Error { message: err };
                }
            }
            DaemonResponse::CleanReport {
                examined,
                cleaned,
                skipped,
            }
        }
        DaemonRequest::GetAuditEvents { sandbox_id, limit } => {
            let events = match guard.audit_events.lock() {
                Ok(buf) => {
                    let filtered: Vec<AuditEvent> = buf
                        .iter()
                        .filter(|ev| match &sandbox_id {
                            Some(id) => ev.sandbox_id == *id,
                            None => true,
                        })
                        .cloned()
                        .collect();
                    if limit > 0 && filtered.len() > limit {
                        filtered[filtered.len() - limit..].to_vec()
                    } else {
                        filtered
                    }
                }
                Err(_) => {
                    return DaemonResponse::Error {
                        message: "audit event buffer lock poisoned".to_string(),
                    }
                }
            };
            DaemonResponse::AuditList { events }
        }
        DaemonRequest::FlushTelemetry => {
            guard.telemetry.flush_otlp();
            DaemonResponse::Ok {
                message: "telemetry flushed".to_string(),
            }
        }
        DaemonRequest::Reload => {
            let cfg_res = reload_daemon_config(&mut guard);
            let (reloaded, failed) = reload_sandbox_policies(&mut guard, false);
            match cfg_res {
                Ok(cfg_changed) => DaemonResponse::Ok {
                    message: format!(
                        "reloaded config_changed={cfg_changed} policies_reloaded={reloaded} policies_failed={failed}"
                    ),
                },
                Err(err) => DaemonResponse::Error {
                    message: format!(
                        "config reload failed ({err}); policies_reloaded={reloaded} policies_failed={failed}"
                    ),
                },
            }
        }
        DaemonRequest::Shutdown => {
            tracing::info!("received IPC shutdown request");
            guard.shutdown_requested.store(true, Ordering::SeqCst);
            DaemonResponse::Ok {
                message: "shutting down".to_string(),
            }
        }
    }
}

/// Compiles and validates a sandbox policy with overlays, agent scoping, and binary aliases.
fn compile_sandbox_policy(
    policy_path: &str,
    policy_overlays: &[String],
    extra_binary_aliases: &BTreeMap<String, Vec<String>>,
    agent: Option<AgentKind>,
) -> Result<(PolicyManifest, usize), String> {
    let policy_file = Path::new(policy_path);
    let overlay_paths: Vec<PathBuf> = policy_overlays.iter().map(PathBuf::from).collect();
    let policy = PolicyManifest::load_with_overlays(policy_file, &overlay_paths)
        .map_err(|err| format!("failed to load policy {policy_path}: {err}"))?;
    if let Err(errs) = policy.validate() {
        return Err(format!("invalid policy {policy_path}: {}", errs.join("; ")));
    }
    let mut effective_policy = match agent.clone() {
        Some(a) => policy.scoped_for_agent(a),
        None => policy,
    };
    let applied_aliases = effective_policy.apply_binary_aliases(extra_binary_aliases, agent);
    Ok((effective_policy, applied_aliases))
}

/// Reloads `max_age_secs` and `reap_interval_secs` from `config_path` if configured.
fn reload_daemon_config(guard: &mut DaemonState) -> Result<bool, String> {
    let Some(ref path) = guard.config.config_path else {
        return Ok(false);
    };
    let (max_age_hours, reap_interval_secs) = parse_daemon_toml_overrides(path)?;
    let mut changed = false;
    if let Some(hours) = max_age_hours {
        if !guard.config.max_age_cli_override {
            let secs = hours.saturating_mul(3600);
            if guard.config.max_age_secs != secs {
                guard.config.max_age_secs = secs;
                changed = true;
            }
        }
    }
    if let Some(secs) = reap_interval_secs {
        if !guard.config.reap_interval_cli_override && guard.config.reap_interval_secs != secs {
            guard.config.reap_interval_secs = secs;
            changed = true;
        }
    }
    if changed {
        tracing::info!(
            max_age_secs = guard.config.max_age_secs,
            reap_interval_secs = guard.config.reap_interval_secs,
            "reloaded daemon.toml settings live"
        );
    }
    Ok(changed)
}

/// Hot-swaps compiled policies on running sandbox egress proxies without dropping connections.
fn reload_sandbox_policies(guard: &mut DaemonState, only_changed: bool) -> (usize, usize) {
    let mut reloaded = 0usize;
    let mut failed = 0usize;
    for (sandbox_id, sb) in guard.sandboxes.iter_mut() {
        let Some(ref proxy) = sb.proxy else {
            continue;
        };
        let next_overlays = effective_overlays_for_reload(
            &sb.record.policy_path,
            &sb.policy_overlays,
            sb.no_overlays,
        );
        let next_stamp = {
            let mut stamps = Vec::with_capacity(1 + next_overlays.len());
            stamps.push(file_stamp(Path::new(&sb.record.policy_path)));
            for overlay in &next_overlays {
                stamps.push(file_stamp(Path::new(overlay)));
            }
            stamps
        };
        if only_changed && next_stamp == sb.policy_stamp {
            continue;
        }
        match compile_sandbox_policy(
            &sb.record.policy_path,
            &next_overlays,
            &sb.extra_binary_aliases,
            sb.agent_kind.clone(),
        ) {
            Ok((effective_policy, applied_aliases)) => {
                let next_mcp_servers = effective_policy.enabled_mcp_servers();
                let next_mcp_count = next_mcp_servers.len();
                let next_kube_policy = effective_policy.kubernetes.clone();
                let next_orca_bot_policy = effective_policy.orca_bot.clone();
                let next_git_cred_policy = effective_policy.git_credentials.clone();
                proxy.update_policy(Arc::new(effective_policy));
                if let Some(ref gw) = sb.mcp_gateway {
                    gw.update_mcp_servers(next_mcp_servers);
                }
                if let Some(ref kp) = sb.kube_proxy {
                    if let Err(err) = kp.update_policy(next_kube_policy) {
                        tracing::warn!(
                            sandbox_id = %sandbox_id,
                            error = %err,
                            "failed hot-swapping kube-proxy policy.json"
                        );
                    }
                }
                if let Some(ref rpc) = sb.orca_bot_rpc {
                    rpc.update_policy(next_orca_bot_policy.clone());
                }
                if let Some(ref mcp) = sb.orca_bot_mcp {
                    mcp.update_policy(next_orca_bot_policy);
                }
                if let Some(ref gc) = sb.git_cred {
                    gc.update_policy(next_git_cred_policy);
                }
                sb.policy_overlays = next_overlays;
                sb.policy_stamp = next_stamp;
                reloaded += 1;
                tracing::info!(
                    sandbox_id = %sandbox_id,
                    policy_path = %sb.record.policy_path,
                    applied_aliases,
                    mcp_servers = next_mcp_count,
                    "hot-swapped live sandbox policy and MCP gateway"
                );
            }
            Err(err) => {
                sb.policy_stamp = next_stamp;
                failed += 1;
                tracing::warn!(
                    sandbox_id = %sandbox_id,
                    policy_path = %sb.record.policy_path,
                    error = %err,
                    "failed reloading sandbox policy; keeping active policy"
                );
            }
        }
    }
    (reloaded, failed)
}

/// Compiles policy and starts host-side egress, MCP, and git-sign listeners for a sandbox.
#[allow(clippy::too_many_arguments)]
fn start_sandbox_services(
    guard: &DaemonState,
    sandbox_id: &str,
    policy_path: &str,
    policy_overlays: &[String],
    extra_binary_aliases: &BTreeMap<String, Vec<String>>,
    listen_tcp: Option<&str>,
    require_hmac: bool,
    agent: Option<AgentKind>,
    hmac_secret: &str,
    orca_bot: Option<&OrcaBotSessionContext>,
) -> Result<StartedSandboxServices, String> {
    let (effective_policy, applied_aliases) = compile_sandbox_policy(
        policy_path,
        policy_overlays,
        extra_binary_aliases,
        agent.clone(),
    )?;

    let socket_dir = guard.config.state_dir.join("sandboxes").join(sandbox_id);
    ensure_user_scoped_dir(&socket_dir)?;

    let enabled_mcp_servers = effective_policy.enabled_mcp_servers();
    let kube_policy = effective_policy.kubernetes.clone();
    let orca_bot_policy = effective_policy.orca_bot.clone();
    let git_cred_policy = effective_policy.git_credentials.clone();
    let proxy_cfg = ProxySessionConfig {
        sandbox_id: sandbox_id.to_string(),
        policy: Arc::new(effective_policy),
        hmac_secret: hmac_secret.to_string(),
        require_hmac,
        flags: guard.flags.clone(),
        host_gateway_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
    };

    let is_tcp = listen_tcp.is_some();
    let (proxy, egress_uds, egress_tcp) = match listen_tcp {
        Some(tcp_str) => {
            let tcp_addr: SocketAddr = tcp_str.parse().map_err(|err| {
                let _ = fs::remove_dir_all(&socket_dir);
                format!("invalid listen_tcp '{tcp_str}': {err}")
            })?;
            match start_tcp_proxy(tcp_addr, proxy_cfg, Some(Arc::clone(&guard.audit_events))) {
                Ok(handle) => {
                    let bound = handle.local_tcp_addr().map(|a| a.to_string());
                    (handle, None, bound)
                }
                Err(err) => {
                    let _ = fs::remove_dir_all(&socket_dir);
                    return Err(format!("failed to start TCP egress proxy: {err}"));
                }
            }
        }
        None => {
            let uds_path = socket_dir.join("egress.sock");
            match start_uds_proxy(&uds_path, proxy_cfg, Some(Arc::clone(&guard.audit_events))) {
                Ok(handle) => {
                    let actual_uds = handle
                        .uds_path()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| uds_path.to_string_lossy().into_owned());
                    (handle, Some(actual_uds), None)
                }
                Err(err) => {
                    let _ = fs::remove_dir_all(&socket_dir);
                    return Err(format!("failed to start UDS egress proxy: {err}"));
                }
            }
        }
    };

    let (mcp_bridge, mcp_uds, mcp_tcp) = if let Some(mcp_binary) = find_host_safe_fetch_mcp() {
        let mcp_cfg = McpBridgeConfig {
            sandbox_id: sandbox_id.to_string(),
            hmac_secret: hmac_secret.to_string(),
            mcp_binary,
            max_concurrent: 8,
        };
        if is_tcp {
            let addr: SocketAddr = "127.0.0.1:0".parse().expect("valid loopback addr");
            match start_tcp_mcp_bridge(addr, mcp_cfg) {
                Ok(handle) => {
                    let bound = handle.local_tcp_addr().map(|a| a.to_string());
                    (Some(handle), None, bound)
                }
                Err(err) => {
                    proxy.shutdown();
                    let _ = fs::remove_dir_all(&socket_dir);
                    return Err(format!("failed to start TCP MCP bridge: {err}"));
                }
            }
        } else {
            let mcp_sock = socket_dir.join("mcp.sock");
            match start_uds_mcp_bridge(&mcp_sock, mcp_cfg) {
                Ok(handle) => {
                    let actual_mcp_uds = handle
                        .uds_path()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| mcp_sock.to_string_lossy().into_owned());
                    (Some(handle), Some(actual_mcp_uds), None)
                }
                Err(err) => {
                    proxy.shutdown();
                    let _ = fs::remove_dir_all(&socket_dir);
                    return Err(format!("failed to start UDS MCP bridge: {err}"));
                }
            }
        }
    } else {
        (None, None, None)
    };

    let (mcp_gateway, mcp_gateway_uds, mcp_gateway_tcp) = if guard.flags.mcp_gateway_enabled() {
        let gw_cfg = McpGatewayConfig {
            sandbox_id: sandbox_id.to_string(),
            hmac_secret: hmac_secret.to_string(),
            servers: enabled_mcp_servers,
            http_bridge_binary: find_host_mcp_http_bridge(),
            max_concurrent: 16,
        };
        if is_tcp {
            let addr: SocketAddr = "127.0.0.1:0".parse().expect("valid loopback addr");
            match start_tcp_mcp_gateway(addr, gw_cfg) {
                Ok(handle) => {
                    let bound = handle.local_tcp_addr().map(|a| a.to_string());
                    (Some(handle), None, bound)
                }
                Err(err) => {
                    if let Some(m) = mcp_bridge {
                        m.shutdown();
                    }
                    proxy.shutdown();
                    let _ = fs::remove_dir_all(&socket_dir);
                    return Err(format!("failed to start TCP MCP gateway: {err}"));
                }
            }
        } else {
            let gw_sock = socket_dir.join("mcp-gateway.sock");
            match start_uds_mcp_gateway(&gw_sock, gw_cfg) {
                Ok(handle) => {
                    let actual_gw_uds = handle
                        .uds_path()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| gw_sock.to_string_lossy().into_owned());
                    (Some(handle), Some(actual_gw_uds), None)
                }
                Err(err) => {
                    if let Some(m) = mcp_bridge {
                        m.shutdown();
                    }
                    proxy.shutdown();
                    let _ = fs::remove_dir_all(&socket_dir);
                    return Err(format!("failed to start UDS MCP gateway: {err}"));
                }
            }
        }
    } else {
        (None, None, None)
    };

    let (git_sign, git_sign_uds, git_sign_tcp) = if guard.flags.git_sign_enabled() {
        let gs_cfg = GitSignBridgeConfig {
            sandbox_id: sandbox_id.to_string(),
            hmac_secret: hmac_secret.to_string(),
            max_concurrent: 2,
        };
        if is_tcp {
            let addr: SocketAddr = "127.0.0.1:0".parse().expect("valid loopback addr");
            match start_tcp_git_sign_bridge(addr, gs_cfg, Some(Arc::clone(&guard.audit_events))) {
                Ok(handle) => {
                    let bound = handle.local_tcp_addr().map(|a| a.to_string());
                    (Some(handle), None, bound)
                }
                Err(err) => {
                    if let Some(g) = mcp_gateway {
                        g.shutdown();
                    }
                    if let Some(m) = mcp_bridge {
                        m.shutdown();
                    }
                    proxy.shutdown();
                    let _ = fs::remove_dir_all(&socket_dir);
                    return Err(format!("failed to start TCP git-sign bridge: {err}"));
                }
            }
        } else {
            let gs_sock = socket_dir.join("git-sign.sock");
            match start_uds_git_sign_bridge(&gs_sock, gs_cfg, Some(Arc::clone(&guard.audit_events)))
            {
                Ok(handle) => {
                    let actual_gs_uds = handle
                        .uds_path()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| gs_sock.to_string_lossy().into_owned());
                    (Some(handle), Some(actual_gs_uds), None)
                }
                Err(err) => {
                    if let Some(g) = mcp_gateway {
                        g.shutdown();
                    }
                    if let Some(m) = mcp_bridge {
                        m.shutdown();
                    }
                    proxy.shutdown();
                    let _ = fs::remove_dir_all(&socket_dir);
                    return Err(format!("failed to start UDS git-sign bridge: {err}"));
                }
            }
        }
    } else {
        (None, None, None)
    };

    let (kube_proxy, kube_proxy_uds, kube_proxy_tcp, kube_seed_dir) = if guard
        .flags
        .kube_proxy_enabled()
        && kube_policy.enabled
    {
        if let Some(kube_proxy_binary) = find_host_kube_proxy() {
            let kubeconfig_paths = resolve_host_kubeconfig_paths();
            let seed_dir = guard.config.state_dir.join("kube-seed").join(sandbox_id);
            let seed_ok = match render_sandbox_kubeconfig_seed_or_empty(
                &kubeconfig_paths,
                &kube_policy,
            ) {
                Ok((seed_yaml, _count)) => match write_kube_seed_atomic(&seed_dir, &seed_yaml) {
                    Ok(_) => true,
                    Err(err) => {
                        tracing::warn!(sandbox_id = %sandbox_id, error = %err, "failed writing initial kubeconfig.seed");
                        false
                    }
                },
                Err(err) => {
                    tracing::warn!(sandbox_id = %sandbox_id, error = %err, "failed inspecting host kubeconfig; writing empty live kubeconfig.seed");
                    write_kube_seed_atomic(
                        &seed_dir,
                        "apiVersion: v1\nkind: Config\nclusters: []\ncontexts: []\nusers: []\n",
                    )
                    .is_ok()
                }
            };
            let internal_dir = guard
                .config
                .state_dir
                .join("kube-internal")
                .join(sandbox_id);
            let seed_dir_opt = seed_ok.then_some(seed_dir.clone());
            let kp_cfg = KubeProxyConfig {
                sandbox_id: sandbox_id.to_string(),
                hmac_secret: hmac_secret.to_string(),
                policy: kube_policy,
                internal_dir,
                seed_dir: seed_dir_opt.clone(),
                kube_proxy_binary,
                kubeconfig_paths,
                max_concurrent: 32,
            };
            let seed_dir_str = seed_dir_opt.map(|p| p.to_string_lossy().into_owned());
            if is_tcp {
                let addr: SocketAddr = "127.0.0.1:0".parse().expect("valid loopback addr");
                match start_tcp_kube_proxy_bridge(
                    addr,
                    kp_cfg,
                    Some(Arc::clone(&guard.audit_events)),
                ) {
                    Ok(handle) => {
                        let bound = handle.local_tcp_addr().map(|a| a.to_string());
                        (Some(handle), None, bound, seed_dir_str)
                    }
                    Err(err) => {
                        let _ = fs::remove_dir_all(&seed_dir);
                        tracing::warn!(sandbox_id = %sandbox_id, error = %err, "failed starting TCP kube-proxy bridge");
                        (None, None, None, None)
                    }
                }
            } else {
                let kp_sock = socket_dir.join("kube.sock");
                match start_uds_kube_proxy_bridge(
                    &kp_sock,
                    kp_cfg,
                    Some(Arc::clone(&guard.audit_events)),
                ) {
                    Ok(handle) => {
                        let actual = handle
                            .uds_path()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_else(|| kp_sock.to_string_lossy().into_owned());
                        (Some(handle), Some(actual), None, seed_dir_str)
                    }
                    Err(err) => {
                        let _ = fs::remove_dir_all(&seed_dir);
                        tracing::warn!(sandbox_id = %sandbox_id, error = %err, "failed starting UDS kube-proxy bridge");
                        (None, None, None, None)
                    }
                }
            }
        } else {
            (None, None, None, None)
        }
    } else {
        (None, None, None, None)
    };

    let (
        orca_bot_rpc,
        orca_bot_rpc_uds,
        orca_bot_rpc_tcp,
        orca_bot_mcp,
        orca_bot_mcp_uds,
        orca_bot_mcp_tcp,
        orca_bot_runtime_id,
    ) = if let Some(bot_ctx) = orca_bot {
        if guard.flags.orca_bot_bridge_enabled() && orca_bot_policy.enabled {
            let udp = PathBuf::from(&bot_ctx.user_data_path);
            let initial_runtime_id = read_host_orca_runtime(&udp)
                .map(|rt| rt.runtime_id)
                .ok()
                .or_else(|| bot_ctx.runtime_source_incarnation.clone())
                .unwrap_or_else(|| "gshell-orca-bot".to_string());
            let rpc_cfg = OrcaBotRpcConfig {
                sandbox_id: sandbox_id.to_string(),
                hmac_secret: hmac_secret.to_string(),
                policy: orca_bot_policy.clone(),
                user_data_path: udp.clone(),
                initial_runtime_id: initial_runtime_id.clone(),
            };
            let (rpc_handle, rpc_uds, rpc_tcp) = if is_tcp {
                let addr: SocketAddr = "127.0.0.1:0".parse().expect("valid loopback addr");
                match start_tcp_orca_bot_rpc_bridge(
                    addr,
                    rpc_cfg,
                    Some(Arc::clone(&guard.audit_events)),
                ) {
                    Ok(h) => {
                        let bound = h.local_tcp_addr().map(|a| a.to_string());
                        (Some(h), None, bound)
                    }
                    Err(err) => {
                        tracing::warn!(sandbox_id = %sandbox_id, error = %err, "failed starting TCP orca-bot RPC bridge");
                        (None, None, None)
                    }
                }
            } else {
                let rpc_sock = socket_dir.join("orca-bot-rpc.sock");
                match start_uds_orca_bot_rpc_bridge(
                    &rpc_sock,
                    rpc_cfg,
                    Some(Arc::clone(&guard.audit_events)),
                ) {
                    Ok(h) => {
                        let actual = h
                            .uds_path()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_else(|| rpc_sock.to_string_lossy().into_owned());
                        (Some(h), Some(actual), None)
                    }
                    Err(err) => {
                        tracing::warn!(sandbox_id = %sandbox_id, error = %err, "failed starting UDS orca-bot RPC bridge");
                        (None, None, None)
                    }
                }
            };

            let (mcp_handle, mcp_uds, mcp_tcp) = if orca_bot_policy.allow_bot_mcps {
                let real_cli_path =
                    find_host_orca_cli(bot_ctx.real_cli_path.as_deref(), Some(&udp));
                let mcp_cfg = OrcaBotMcpConfig {
                    sandbox_id: sandbox_id.to_string(),
                    hmac_secret: hmac_secret.to_string(),
                    policy: orca_bot_policy,
                    context: bot_ctx.clone(),
                    real_cli_path,
                };
                if is_tcp {
                    let addr: SocketAddr = "127.0.0.1:0".parse().expect("valid loopback addr");
                    match start_tcp_orca_bot_mcp_bridge(
                        addr,
                        mcp_cfg,
                        Some(Arc::clone(&guard.audit_events)),
                    ) {
                        Ok(h) => {
                            let bound = h.local_tcp_addr().map(|a| a.to_string());
                            (Some(h), None, bound)
                        }
                        Err(err) => {
                            tracing::warn!(sandbox_id = %sandbox_id, error = %err, "failed starting TCP orca-bot MCP bridge");
                            (None, None, None)
                        }
                    }
                } else {
                    let mcp_sock = socket_dir.join("orca-bot-mcp.sock");
                    match start_uds_orca_bot_mcp_bridge(
                        &mcp_sock,
                        mcp_cfg,
                        Some(Arc::clone(&guard.audit_events)),
                    ) {
                        Ok(h) => {
                            let actual = h
                                .uds_path()
                                .map(|p| p.to_string_lossy().into_owned())
                                .unwrap_or_else(|| mcp_sock.to_string_lossy().into_owned());
                            (Some(h), Some(actual), None)
                        }
                        Err(err) => {
                            tracing::warn!(sandbox_id = %sandbox_id, error = %err, "failed starting UDS orca-bot MCP bridge");
                            (None, None, None)
                        }
                    }
                }
            } else {
                (None, None, None)
            };

            let rt_opt = rpc_handle.as_ref().map(|_| initial_runtime_id);
            (
                rpc_handle, rpc_uds, rpc_tcp, mcp_handle, mcp_uds, mcp_tcp, rt_opt,
            )
        } else {
            (None, None, None, None, None, None, None)
        }
    } else {
        (None, None, None, None, None, None, None)
    };

    let (git_cred, git_cred_uds, git_cred_tcp) = if guard.flags.git_cred_enabled()
        && git_cred_policy.enabled
    {
        let gc_cfg = GitCredConfig::new(
            sandbox_id.to_string(),
            hmac_secret.to_string(),
            git_cred_policy,
        );
        if is_tcp {
            let addr: SocketAddr = "127.0.0.1:0".parse().expect("valid loopback addr");
            match start_tcp_git_cred_bridge(addr, gc_cfg, Some(Arc::clone(&guard.audit_events))) {
                Ok(h) => {
                    let bound = h.local_tcp_addr().map(|a| a.to_string());
                    (Some(h), None, bound)
                }
                Err(err) => {
                    tracing::warn!(sandbox_id = %sandbox_id, error = %err, "failed starting TCP git-cred bridge");
                    (None, None, None)
                }
            }
        } else {
            let gc_sock = socket_dir.join("git-cred.sock");
            match start_uds_git_cred_bridge(&gc_sock, gc_cfg, Some(Arc::clone(&guard.audit_events)))
            {
                Ok(h) => {
                    let actual = h
                        .uds_path()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| gc_sock.to_string_lossy().into_owned());
                    (Some(h), Some(actual), None)
                }
                Err(err) => {
                    tracing::warn!(sandbox_id = %sandbox_id, error = %err, "failed starting UDS git-cred bridge");
                    (None, None, None)
                }
            }
        }
    } else {
        (None, None, None)
    };

    Ok(StartedSandboxServices {
        proxy,
        egress_uds,
        egress_tcp,
        mcp_bridge,
        mcp_uds,
        mcp_tcp,
        mcp_gateway,
        mcp_gateway_uds,
        mcp_gateway_tcp,
        git_sign,
        git_sign_uds,
        git_sign_tcp,
        kube_proxy,
        kube_proxy_uds,
        kube_proxy_tcp,
        kube_seed_dir,
        orca_bot_rpc,
        orca_bot_rpc_uds,
        orca_bot_rpc_tcp,
        orca_bot_mcp,
        orca_bot_mcp_uds,
        orca_bot_mcp_tcp,
        orca_bot_runtime_id,
        git_cred,
        git_cred_uds,
        git_cred_tcp,
        applied_aliases,
        socket_dir,
    })
}

/// Restores host-side UDS proxies for still-alive sandboxes after a `gshelld` restart.
///
/// Cleans up recovery files and socket directories for any sandbox whose PID
/// is missing or no longer alive.
fn restore_live_sandboxes(guard: &mut DaemonState) {
    let dir = recovery_dir(&guard.config.state_dir);
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };

    let mut restored = 0usize;
    let mut cleaned = 0usize;

    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let raw = match fs::read_to_string(&path) {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "removing unreadable recovery file");
                let _ = fs::remove_file(&path);
                continue;
            }
        };
        let rec: SandboxRecoveryRecord = match serde_json::from_str(&raw) {
            Ok(r) => r,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "removing corrupt recovery file");
                let _ = fs::remove_file(&path);
                continue;
            }
        };

        let alive =
            rec.status == "running" && rec.pid.map(reaper::is_process_alive).unwrap_or(false);
        if !alive {
            let sock_dir = guard
                .config
                .state_dir
                .join("sandboxes")
                .join(&rec.sandbox_id);
            if sock_dir.exists() {
                let _ = fs::remove_dir_all(&sock_dir);
            }
            let dead_seed_dir = guard
                .config
                .state_dir
                .join("kube-seed")
                .join(&rec.sandbox_id);
            if dead_seed_dir.exists() {
                let _ = fs::remove_dir_all(&dead_seed_dir);
            }
            let _ = fs::remove_file(&path);
            cleaned += 1;
            continue;
        }

        // Only UDS proxies can be seamlessly re-bound at the same path; TCP
        // proxies use ephemeral ports on macOS.
        if rec.listen_tcp.is_some() {
            tracing::warn!(
                sandbox_id = %rec.sandbox_id,
                "skipping TCP sandbox restore across gshelld restart"
            );
            continue;
        }

        match start_sandbox_services(
            guard,
            &rec.sandbox_id,
            &rec.policy_path,
            &rec.policy_overlays,
            &rec.extra_binary_aliases,
            None,
            rec.require_hmac,
            rec.agent.clone(),
            &rec.hmac_secret,
            rec.orca_bot.as_ref(),
        ) {
            Ok(services) => {
                let record = SandboxRecord {
                    sandbox_id: rec.sandbox_id.clone(),
                    name: rec.name,
                    pid: rec.pid,
                    workdir: rec.workdir,
                    policy_path: rec.policy_path,
                    egress_uds: services.egress_uds,
                    egress_tcp: services.egress_tcp,
                    hmac_secret_redacted: redact_secret(&rec.hmac_secret),
                    created_at_secs: rec.created_at_secs,
                    last_activity_secs: unix_time_secs(),
                    status: "running".to_string(),
                    agent: rec.agent.as_ref().map(|a| a.as_str().to_string()),
                    orca: rec.orca.map(|labels| labels.sanitized()),
                    gshell_version: rec.gshell_version,
                    guest_fingerprint: rec.guest_fingerprint,
                    features: rec.features,
                };
                let policy_stamp =
                    policy_stamp_for(&record.policy_path, &rec.policy_overlays, rec.no_overlays);
                guard.sandboxes.insert(
                    rec.sandbox_id.clone(),
                    ManagedSandbox {
                        record,
                        proxy: Some(services.proxy),
                        mcp_bridge: services.mcp_bridge,
                        mcp_gateway: services.mcp_gateway,
                        git_sign: services.git_sign,
                        kube_proxy: services.kube_proxy,
                        orca_bot_rpc: services.orca_bot_rpc,
                        orca_bot_mcp: services.orca_bot_mcp,
                        git_cred: services.git_cred,
                        socket_dir: services.socket_dir,
                        policy_overlays: rec.policy_overlays,
                        no_overlays: rec.no_overlays,
                        extra_binary_aliases: rec.extra_binary_aliases,
                        agent_kind: rec.agent,
                        policy_stamp,
                    },
                );
                tracing::info!(
                    sandbox_id = %rec.sandbox_id,
                    pid = ?rec.pid,
                    "restored live sandbox proxy after gshelld restart"
                );
                restored += 1;
            }
            Err(err) => {
                tracing::warn!(
                    sandbox_id = %rec.sandbox_id,
                    error = %err,
                    "failed restoring live sandbox proxy after gshelld restart"
                );
            }
        }
    }

    if restored > 0 || cleaned > 0 {
        if let Err(err) = guard.sync_and_persist() {
            tracing::error!(error = %err, "failed persisting state after sandbox restore");
        }
        tracing::info!(
            restored,
            cleaned,
            "gshelld startup sandbox recovery complete"
        );
    }
}

/// Validates policy, generates credentials, starts the egress proxy, and registers a sandbox.
///
/// Allocates a CSPRNG `gs-<12-hex>` ID if omitted and a 256-bit `hmac_secret`,
/// then persists the redacted `SandboxRecord`.
#[allow(clippy::too_many_arguments)]
fn register_sandbox(
    guard: &mut DaemonState,
    requested_id: Option<String>,
    name: Option<String>,
    workdir: String,
    policy_path: String,
    listen_tcp: Option<String>,
    require_hmac: bool,
    agent: Option<AgentKind>,
    policy_overlays: Vec<String>,
    no_overlays: bool,
    extra_binary_aliases: BTreeMap<String, Vec<String>>,
    orca: Option<OrcaLabels>,
    gshell_version: Option<String>,
    guest_fingerprint: Option<String>,
    features: Vec<String>,
    orca_bot: Option<OrcaBotSessionContext>,
) -> DaemonResponse {
    let sandbox_id = match requested_id.filter(|s| !s.trim().is_empty()) {
        Some(id) => {
            if guard.sandboxes.contains_key(&id) {
                return DaemonResponse::Error {
                    message: format!("sandbox_id already registered: {id}"),
                };
            }
            id
        }
        None => {
            let tok = match generate_capability_token() {
                Ok(t) => t,
                Err(err) => {
                    return DaemonResponse::Error {
                        message: format!("failed to generate sandbox_id: {err}"),
                    }
                }
            };
            format!("gs-{}", &tok[..12])
        }
    };

    let hmac_secret = match generate_capability_token() {
        Ok(s) => s,
        Err(err) => {
            return DaemonResponse::Error {
                message: format!("failed to generate hmac_secret: {err}"),
            }
        }
    };

    let services = match start_sandbox_services(
        guard,
        &sandbox_id,
        &policy_path,
        &policy_overlays,
        &extra_binary_aliases,
        listen_tcp.as_deref(),
        require_hmac,
        agent.clone(),
        &hmac_secret,
        orca_bot.as_ref(),
    ) {
        Ok(s) => s,
        Err(message) => return DaemonResponse::Error { message },
    };

    let now = unix_time_secs();
    let sanitized_orca = orca.map(|labels| labels.sanitized());
    let recovery = SandboxRecoveryRecord {
        sandbox_id: sandbox_id.clone(),
        name: name.clone(),
        pid: None,
        workdir: workdir.clone(),
        policy_path: policy_path.clone(),
        policy_overlays,
        no_overlays,
        extra_binary_aliases: extra_binary_aliases.clone(),
        listen_tcp,
        require_hmac,
        agent: agent.clone(),
        orca: sanitized_orca.clone(),
        gshell_version: gshell_version.clone(),
        guest_fingerprint: guest_fingerprint.clone(),
        features: features.clone(),
        orca_bot,
        hmac_secret: hmac_secret.clone(),
        created_at_secs: now,
        last_activity_secs: now,
        status: "running".to_string(),
    };
    if let Err(err) = write_recovery_record(&guard.config.state_dir, &recovery) {
        tracing::warn!(sandbox_id = %sandbox_id, error = %err, "failed writing sandbox recovery record");
    }

    let record = SandboxRecord {
        sandbox_id: sandbox_id.clone(),
        name,
        pid: None,
        workdir,
        policy_path,
        egress_uds: services.egress_uds.clone(),
        egress_tcp: services.egress_tcp.clone(),
        hmac_secret_redacted: redact_secret(&hmac_secret),
        created_at_secs: now,
        last_activity_secs: now,
        status: "running".to_string(),
        agent: agent.as_ref().map(|a| a.as_str().to_string()),
        // Display and correlation hints only; re-validated here, never used for policy.
        orca: sanitized_orca,
        gshell_version,
        guest_fingerprint,
        features,
    };

    let policy_stamp = policy_stamp_for(
        &record.policy_path,
        &recovery.policy_overlays,
        recovery.no_overlays,
    );
    guard.sandboxes.insert(
        sandbox_id.clone(),
        ManagedSandbox {
            record,
            proxy: Some(services.proxy),
            mcp_bridge: services.mcp_bridge,
            mcp_gateway: services.mcp_gateway,
            git_sign: services.git_sign,
            kube_proxy: services.kube_proxy,
            orca_bot_rpc: services.orca_bot_rpc,
            orca_bot_mcp: services.orca_bot_mcp,
            git_cred: services.git_cred,
            socket_dir: services.socket_dir,
            policy_overlays: recovery.policy_overlays,
            no_overlays: recovery.no_overlays,
            extra_binary_aliases: extra_binary_aliases.clone(),
            agent_kind: agent,
            policy_stamp,
        },
    );

    if let Err(err) = guard.sync_and_persist() {
        return DaemonResponse::Error { message: err };
    }

    tracing::debug!(
        sandbox_id = %sandbox_id,
        alias_keys = extra_binary_aliases.len(),
        binary_aliases_applied = services.applied_aliases,
        mcp_enabled = services.mcp_uds.is_some() || services.mcp_tcp.is_some(),
        git_sign_enabled = services.git_sign_uds.is_some() || services.git_sign_tcp.is_some(),
        "applied host binary aliases to sandbox policy"
    );
    tracing::info!(sandbox_id = %sandbox_id, "registered sandbox and started egress proxy");
    DaemonResponse::SandboxRegistered {
        sandbox_id,
        egress_uds: services.egress_uds,
        egress_tcp: services.egress_tcp,
        hmac_secret,
        binary_aliases_applied: Some(services.applied_aliases),
        mcp_uds: services.mcp_uds,
        mcp_tcp: services.mcp_tcp,
        mcp_gateway_uds: services.mcp_gateway_uds,
        mcp_gateway_tcp: services.mcp_gateway_tcp,
        git_sign_uds: services.git_sign_uds,
        git_sign_tcp: services.git_sign_tcp,
        kube_proxy_uds: services.kube_proxy_uds,
        kube_proxy_tcp: services.kube_proxy_tcp,
        kube_seed_dir: services.kube_seed_dir,
        orca_bot_rpc_uds: services.orca_bot_rpc_uds,
        orca_bot_rpc_tcp: services.orca_bot_rpc_tcp,
        orca_bot_mcp_uds: services.orca_bot_mcp_uds,
        orca_bot_mcp_tcp: services.orca_bot_mcp_tcp,
        orca_bot_runtime_id: services.orca_bot_runtime_id,
        git_cred_uds: services.git_cred_uds,
        git_cred_tcp: services.git_cred_tcp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gshell_core::policy::PolicyManifest;
    use std::time::SystemTime;

    #[test]
    fn register_sandbox_stores_orca_labels_in_record() {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root = std::env::temp_dir().join(format!(
            "gshelld-orca-labels-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&root).expect("mkdir test root");
        let policy_path = root.join("policy.yaml");
        let policy_yaml = PolicyManifest {
            version: 1,
            ..PolicyManifest::default()
        }
        .to_yaml_string()
        .expect("serialize policy");
        fs::write(&policy_path, policy_yaml).expect("write policy");

        let mut state = DaemonState {
            config: DaemonConfig {
                socket_path: root.join("gshelld.sock"),
                state_dir: root.join("state"),
                max_age_secs: 3600,
                reap_interval_secs: 60,
                config_path: None,
                max_age_cli_override: false,
                reap_interval_cli_override: false,
            },
            control_token: "test-token".to_string(),
            sandboxes: BTreeMap::new(),
            audit_events: Arc::new(Mutex::new(Vec::new())),
            telemetry: TelemetryHandle::init("gshelld-test"),
            flags: FeatureFlags::load(),
            shutdown_requested: Arc::new(AtomicBool::new(false)),
        };
        let register = |state: &mut DaemonState, id: &str, orca: Option<OrcaLabels>| {
            register_sandbox(
                state,
                Some(id.to_string()),
                None,
                root.to_string_lossy().into_owned(),
                policy_path.to_string_lossy().into_owned(),
                None,
                true,
                None,
                Vec::new(),
                false,
                BTreeMap::new(),
                orca,
                None,
                None,
                Vec::new(),
                None,
            )
        };

        let labels = OrcaLabels {
            pane_key: Some("pane-1".to_string()),
            workspace_id: Some("ws-1".to_string()),
            worktree_id: None,
            tab_id: None,
        };
        let resp = register(&mut state, "sb-orca-1", Some(labels.clone()));
        assert!(
            matches!(resp, DaemonResponse::SandboxRegistered { .. }),
            "unexpected response: {resp:?}"
        );
        assert_eq!(state.sandboxes["sb-orca-1"].record.orca, Some(labels));

        // Labels that fail the length/control-character rule are dropped daemon-side.
        let hostile = OrcaLabels {
            pane_key: Some("bad\npane".to_string()),
            workspace_id: Some("w".repeat(1025)),
            worktree_id: Some("wt-ok".to_string()),
            tab_id: None,
        };
        let resp = register(&mut state, "sb-orca-2", Some(hostile));
        assert!(
            matches!(resp, DaemonResponse::SandboxRegistered { .. }),
            "unexpected response: {resp:?}"
        );
        let stored = state.sandboxes["sb-orca-2"].record.orca.clone();
        assert_eq!(
            stored,
            Some(OrcaLabels {
                pane_key: None,
                workspace_id: None,
                worktree_id: Some("wt-ok".to_string()),
                tab_id: None,
            })
        );

        // No labels means the sandbox was not launched by Orca.
        let resp = register(&mut state, "sb-plain", None);
        assert!(
            matches!(resp, DaemonResponse::SandboxRegistered { .. }),
            "unexpected response: {resp:?}"
        );
        assert_eq!(state.sandboxes["sb-plain"].record.orca, None);

        state.sandboxes.clear();
        fs::remove_dir_all(&root).expect("cleanup test root");
    }

    #[test]
    fn restore_live_sandboxes_rebinds_alive_pid_and_cleans_dead_pid() {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("gshelld-restore-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&root).expect("mkdir test root");
        let policy_path = root.join("policy.yaml");
        let policy_yaml = PolicyManifest {
            version: 1,
            ..PolicyManifest::default()
        }
        .to_yaml_string()
        .expect("serialize policy");
        fs::write(&policy_path, policy_yaml).expect("write policy");

        let state_dir = root.join("state");
        ensure_user_scoped_dir(&state_dir).expect("mkdir state_dir");
        let now = unix_time_secs();

        let live_rec = SandboxRecoveryRecord {
            sandbox_id: "sb-live".to_string(),
            name: None,
            pid: Some(std::process::id()),
            workdir: root.to_string_lossy().into_owned(),
            policy_path: policy_path.to_string_lossy().into_owned(),
            policy_overlays: Vec::new(),
            no_overlays: false,
            extra_binary_aliases: BTreeMap::new(),
            listen_tcp: None,
            require_hmac: true,
            agent: None,
            orca: None,
            gshell_version: None,
            guest_fingerprint: None,
            features: Vec::new(),
            orca_bot: None,
            hmac_secret: "secret-live-token-123456".to_string(),
            created_at_secs: now,
            last_activity_secs: now,
            status: "running".to_string(),
        };
        write_recovery_record(&state_dir, &live_rec).expect("write live recovery");

        let dead_rec = SandboxRecoveryRecord {
            sandbox_id: "sb-dead".to_string(),
            pid: Some(u32::MAX / 2),
            ..live_rec.clone()
        };
        write_recovery_record(&state_dir, &dead_rec).expect("write dead recovery");

        let mut state = DaemonState {
            config: DaemonConfig {
                socket_path: root.join("gshelld.sock"),
                state_dir: state_dir.clone(),
                max_age_secs: 3600,
                reap_interval_secs: 60,
                config_path: None,
                max_age_cli_override: false,
                reap_interval_cli_override: false,
            },
            control_token: "test-token".to_string(),
            sandboxes: BTreeMap::new(),
            audit_events: Arc::new(Mutex::new(Vec::new())),
            telemetry: TelemetryHandle::init("gshelld-test"),
            flags: FeatureFlags::load(),
            shutdown_requested: Arc::new(AtomicBool::new(false)),
        };

        restore_live_sandboxes(&mut state);

        assert!(
            state.sandboxes.contains_key("sb-live"),
            "live PID sandbox must be restored"
        );
        assert!(
            !state.sandboxes.contains_key("sb-dead"),
            "dead PID sandbox must not be restored"
        );
        assert!(
            !recovery_file_path(&state_dir, "sb-dead").exists(),
            "dead PID recovery file must be removed"
        );
        let egress_sock = state_dir
            .join("sandboxes")
            .join("sb-live")
            .join("egress.sock");
        assert!(egress_sock.exists(), "restored UDS socket must be bound");

        state.shutdown_all_proxies();
        fs::remove_dir_all(&root).expect("cleanup test root");
    }

    #[test]
    fn recovery_record_deserializes_legacy_and_forward_compatible_fields() {
        let minimal_json = r#"{
            "sandbox_id": "sb-legacy",
            "policy_path": "/etc/gshell/policy.yaml",
            "hmac_secret": "fixture-hmac-value",
            "future_v2_field": { "enabled": true }
        }"#;
        let rec: SandboxRecoveryRecord =
            serde_json::from_str(minimal_json).expect("deserialize legacy recovery record");
        assert_eq!(rec.sandbox_id, "sb-legacy");
        assert_eq!(rec.name, None);
        assert_eq!(rec.pid, None);
        assert_eq!(rec.workdir, "");
        assert_eq!(rec.policy_path, "/etc/gshell/policy.yaml");
        assert!(rec.policy_overlays.is_empty());
        assert!(rec.extra_binary_aliases.is_empty());
        assert_eq!(rec.listen_tcp, None);
        assert!(rec.require_hmac);
        assert_eq!(rec.agent, None);
        assert_eq!(rec.orca, None);
        assert_eq!(rec.hmac_secret, "fixture-hmac-value");
        assert_eq!(rec.created_at_secs, 0);
        assert_eq!(rec.last_activity_secs, 0);
        assert_eq!(rec.status, "running");
    }

    #[test]
    fn has_active_proxies_tracks_handles_and_shutdown_preserves_socket_dir() {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("gshelld-drain-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&root).expect("mkdir test root");
        let policy_path = root.join("policy.yaml");
        let policy_yaml = PolicyManifest {
            version: 1,
            ..PolicyManifest::default()
        }
        .to_yaml_string()
        .expect("serialize policy");
        fs::write(&policy_path, policy_yaml).expect("write policy");

        let mut state = DaemonState {
            config: DaemonConfig {
                socket_path: root.join("gshelld.sock"),
                state_dir: root.join("state"),
                max_age_secs: 3600,
                reap_interval_secs: 60,
                config_path: None,
                max_age_cli_override: false,
                reap_interval_cli_override: false,
            },
            control_token: "test-token".to_string(),
            sandboxes: BTreeMap::new(),
            audit_events: Arc::new(Mutex::new(Vec::new())),
            telemetry: TelemetryHandle::init("gshelld-test"),
            flags: FeatureFlags::load(),
            shutdown_requested: Arc::new(AtomicBool::new(false)),
        };

        assert!(!state.has_active_proxies());

        let resp = register_sandbox(
            &mut state,
            Some("sb-drain".to_string()),
            None,
            root.to_string_lossy().into_owned(),
            policy_path.to_string_lossy().into_owned(),
            None,
            true,
            None,
            Vec::new(),
            false,
            BTreeMap::new(),
            None,
            None,
            None,
            Vec::new(),
            None,
        );
        assert!(matches!(resp, DaemonResponse::SandboxRegistered { .. }));
        assert!(state.has_active_proxies());

        let socket_dir = state.sandboxes["sb-drain"].socket_dir.clone();
        state.shutdown_all_proxies();
        assert!(!state.has_active_proxies());
        assert!(
            socket_dir.exists(),
            "socket_dir must be preserved across daemon proxy shutdown"
        );

        fs::remove_dir_all(&root).expect("cleanup test root");
    }

    #[test]
    fn reload_request_hot_swaps_policy_and_daemon_config_without_restart() {
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("gshelld-reload-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&root).expect("mkdir test root");
        let cfg_path = root.join("daemon.toml");
        fs::write(&cfg_path, "max_age_hours = 10\nreap_interval_secs = 30\n").expect("write cfg");
        let policy_path = root.join("policy.yaml");
        let v1_yaml = PolicyManifest {
            version: 1,
            ..PolicyManifest::default()
        }
        .to_yaml_string()
        .expect("serialize v1");
        fs::write(&policy_path, &v1_yaml).expect("write v1 policy");

        let mut state = DaemonState {
            config: DaemonConfig {
                socket_path: root.join("gshelld.sock"),
                state_dir: root.join("state"),
                max_age_secs: 10 * 3600,
                reap_interval_secs: 30,
                config_path: Some(cfg_path.clone()),
                max_age_cli_override: false,
                reap_interval_cli_override: false,
            },
            control_token: "test-token".to_string(),
            sandboxes: BTreeMap::new(),
            audit_events: Arc::new(Mutex::new(Vec::new())),
            telemetry: TelemetryHandle::init("gshelld-test"),
            flags: FeatureFlags::load(),
            shutdown_requested: Arc::new(AtomicBool::new(false)),
        };

        let reg = register_sandbox(
            &mut state,
            Some("sb-reload".to_string()),
            None,
            root.to_string_lossy().into_owned(),
            policy_path.to_string_lossy().into_owned(),
            None,
            true,
            None,
            Vec::new(),
            false,
            BTreeMap::new(),
            None,
            None,
            None,
            Vec::new(),
            None,
        );
        assert!(matches!(reg, DaemonResponse::SandboxRegistered { .. }));

        // Update daemon.toml and policy.yaml on disk, then dispatch Reload.
        fs::write(&cfg_path, "max_age_hours = 48\nreap_interval_secs = 120\n").expect("update cfg");
        let v2_yaml = r#"version: 1
network_policies:
  hf:
    endpoints:
      - host: huggingface.co
        port: 443
    binaries:
      - path: /usr/bin/curl
"#;
        fs::write(&policy_path, v2_yaml).expect("update policy");

        let state_arc = Arc::new(Mutex::new(state));
        let reload_resp = dispatch_request(DaemonRequest::Reload, &state_arc);
        match reload_resp {
            DaemonResponse::Ok { message } => {
                assert!(message.contains("config_changed=true"), "{message}");
                assert!(message.contains("policies_reloaded=1"), "{message}");
                assert!(message.contains("policies_failed=0"), "{message}");
            }
            other => panic!("unexpected reload response: {other:?}"),
        }
        {
            let guard = state_arc.lock().expect("lock state");
            assert_eq!(guard.config.max_age_secs, 48 * 3600);
            assert_eq!(guard.config.reap_interval_secs, 120);
        }

        // Invalid policy update fails safely without breaking the running sandbox.
        fs::write(&policy_path, "not: [valid: yaml").expect("write bad policy");
        let bad_resp = dispatch_request(DaemonRequest::Reload, &state_arc);
        match bad_resp {
            DaemonResponse::Ok { message } => {
                assert!(message.contains("policies_failed=1"), "{message}");
            }
            other => panic!("unexpected bad reload response: {other:?}"),
        }

        state_arc.lock().expect("lock state").shutdown_all_proxies();
        fs::remove_dir_all(&root).expect("cleanup test root");
    }

    #[test]
    fn reload_picks_up_new_policy_d_mcp_server_live() {
        use gshell_core::secure_channel::{client_handshake, ChannelPurpose};
        use std::io::{Read, Write};

        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let root =
            std::env::temp_dir().join(format!("gshelld-mcp-reload-{}-{nanos}", std::process::id()));
        let policy_d = root.join("policy.d");
        fs::create_dir_all(&policy_d).expect("mkdir policy.d");
        let policy_path = root.join("agent-policy.yaml");
        let base_yaml = PolicyManifest {
            version: 1,
            ..PolicyManifest::default()
        }
        .to_yaml_string()
        .expect("serialize base");
        fs::write(&policy_path, &base_yaml).expect("write base policy");

        let mock_mcp = root.join("mock-paf.py");
        fs::write(
            &mock_mcp,
            r#"#!/usr/bin/env python3
import json, sys
for line in sys.stdin:
    line = line.strip()
    if line:
        sys.stdout.write(json.dumps({"ok": True, "echo": json.loads(line)}) + "\n")
        sys.stdout.flush()
"#,
        )
        .expect("write mock mcp");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&mock_mcp, fs::Permissions::from_mode(0o755)).expect("chmod mock");
        }

        let mut state = DaemonState {
            config: DaemonConfig {
                socket_path: root.join("gshelld.sock"),
                state_dir: root.join("state"),
                max_age_secs: 3600,
                reap_interval_secs: 60,
                config_path: None,
                max_age_cli_override: false,
                reap_interval_cli_override: false,
            },
            control_token: "test-token".to_string(),
            sandboxes: BTreeMap::new(),
            audit_events: Arc::new(Mutex::new(Vec::new())),
            telemetry: TelemetryHandle::init("gshelld-test"),
            flags: FeatureFlags::load(),
            shutdown_requested: Arc::new(AtomicBool::new(false)),
        };

        let (gw_uds, secret) = match register_sandbox(
            &mut state,
            Some("sb-mcp".to_string()),
            None,
            root.to_string_lossy().into_owned(),
            policy_path.to_string_lossy().into_owned(),
            None,
            true,
            None,
            Vec::new(),
            false,
            BTreeMap::new(),
            None,
            None,
            None,
            Vec::new(),
            None,
        ) {
            DaemonResponse::SandboxRegistered {
                mcp_gateway_uds,
                hmac_secret,
                ..
            } => (
                mcp_gateway_uds.expect("gateway socket must start even when initially empty"),
                hmac_secret,
            ),
            other => panic!("unexpected register response: {other:?}"),
        };

        // Drop a new policy.d fragment defining phone-a-friend, then Reload.
        let dropin_path = policy_d.join("20-paf.yaml");
        fs::write(
            &dropin_path,
            format!(
                "mcp_servers:\n  phone-a-friend:\n    transport: stdio\n    command: {}\n",
                mock_mcp.display()
            ),
        )
        .expect("write drop-in");

        let state_arc = Arc::new(Mutex::new(state));
        let reload_resp = dispatch_request(DaemonRequest::Reload, &state_arc);
        match reload_resp {
            DaemonResponse::Ok { message } => {
                assert!(message.contains("policies_reloaded=1"), "{message}");
                assert!(message.contains("policies_failed=0"), "{message}");
            }
            other => panic!("unexpected reload response: {other:?}"),
        }

        // Verify the already-running gateway socket serves phone-a-friend immediately.
        let sock = UnixStream::connect(&gw_uds).expect("connect gw uds");
        let wr_sock = sock.try_clone().expect("clone gw uds");
        let (mut rd, mut wr) = client_handshake(sock, wr_sock, &secret, ChannelPurpose::McpGateway)
            .expect("gw handshake");
        wr.write_all(b"MCP-SELECT phone-a-friend\n{\"check\":1}\n")
            .expect("write select");
        wr.flush().expect("flush select");
        wr.finish().expect("finish select");
        let _ = wr.inner_mut().shutdown(Shutdown::Write);
        let mut resp = String::new();
        rd.read_to_string(&mut resp).expect("read reply");
        let mut lines = resp.lines();
        assert_eq!(lines.next(), Some("OK"));
        let parsed: serde_json::Value =
            serde_json::from_str(lines.next().expect("json line")).expect("parse json");
        assert_eq!(parsed["ok"], true);
        assert_eq!(parsed["echo"]["check"], 1);

        state_arc.lock().expect("lock state").shutdown_all_proxies();
        fs::remove_dir_all(&root).expect("cleanup test root");
    }
}
