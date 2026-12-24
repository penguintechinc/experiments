//! Core `gshelld` daemon loop, sandbox registry, proxy lifecycle, and UDS IPC.
//!
//! Manages per-sandbox egress proxies, atomic redacted state persistence,
//! bounded audit logs, background reaping, and clean signal-driven shutdown.

use crate::reaper;
use gshell_core::agent::AgentKind;
use gshell_core::crypto::generate_capability_token;
use gshell_core::flags::FeatureFlags;
use gshell_core::git_sign::{
    start_tcp_git_sign_bridge, start_uds_git_sign_bridge, GitSignBridgeConfig, GitSignHandle,
};
use gshell_core::ipc::{
    default_control_key_path, send_daemon_request, DaemonRequest, DaemonResponse, OrcaLabels,
    SandboxRecord,
};
use gshell_core::mcp_bridge::{
    find_host_mcp_http_bridge, find_host_safe_fetch_mcp, start_tcp_mcp_bridge,
    start_tcp_mcp_gateway, start_uds_mcp_bridge, start_uds_mcp_gateway, McpBridgeConfig,
    McpBridgeHandle, McpGatewayConfig,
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
use std::time::{Duration, Instant};

const MAX_AUDIT_EVENTS: usize = 4096;
const MAX_IPC_LINE_BYTES: usize = 1024 * 1024;

static SIGNAL_SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Async-signal-safe signal handler setting `SIGNAL_SHUTDOWN` on `SIGINT`/`SIGTERM`.
///
/// Allows the accept loop and background reaper thread to drain proxies and
/// flush OTLP telemetry cleanly before process exit.
extern "C" fn handle_shutdown_signal(_sig: libc::c_int) {
    SIGNAL_SHUTDOWN.store(true, Ordering::SeqCst);
}

/// Installs `SIGINT` and `SIGTERM` handlers for graceful `gshelld` termination.
///
/// Uses `libc::signal` so shutdown requests do not leave stale control sockets
/// or un-flushed OpenTelemetry spans.
fn install_signal_handlers() {
    unsafe {
        let handler = handle_shutdown_signal as *const () as libc::sighandler_t;
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
    }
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
    /// Per-sandbox socket directory under `<state_dir>/sandboxes/<id>`.
    pub socket_dir: PathBuf,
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

    /// Shuts down all running egress proxies cleanly during daemon exit.
    ///
    /// Prevents orphaned listener threads or leftover socket files on shutdown.
    fn shutdown_all_proxies(&mut self) {
        for entry in self.sandboxes.values_mut() {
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

    tracing::info!(
        socket = %config.socket_path.display(),
        state_dir = %config.state_dir.display(),
        max_age_secs = config.max_age_secs,
        reap_interval_secs = config.reap_interval_secs,
        "gshelld listening"
    );

    let bg_state = Arc::clone(&state);
    let bg_shutdown = Arc::clone(&shutdown_requested);
    let bg_interval = Duration::from_secs(config.reap_interval_secs.max(1));
    let bg_thread = thread::spawn(move || {
        let mut last_tick = Instant::now();
        while !bg_shutdown.load(Ordering::SeqCst) && !SIGNAL_SHUTDOWN.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_secs(1));
            if bg_shutdown.load(Ordering::SeqCst) || SIGNAL_SHUTDOWN.load(Ordering::SeqCst) {
                break;
            }
            if last_tick.elapsed() >= bg_interval {
                last_tick = Instant::now();
                if let Ok(mut guard) = bg_state.lock() {
                    let max_age = guard.config.max_age_secs;
                    let (_examined, cleaned, _skipped) =
                        reaper::reap_sandboxes(&mut guard.sandboxes, max_age, false);
                    guard.trim_audit_buffer();
                    if cleaned > 0 {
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
    let _ = bg_thread.join();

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
            extra_binary_aliases,
            orca,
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
            extra_binary_aliases,
            orca,
        ),
        DaemonRequest::UpdateSandboxPid { sandbox_id, pid } => {
            let Some(entry) = guard.sandboxes.get_mut(&sandbox_id) else {
                return DaemonResponse::Error {
                    message: format!("unknown sandbox_id: {sandbox_id}"),
                };
            };
            entry.record.pid = Some(pid);
            entry.record.last_activity_secs = unix_time_secs();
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
        DaemonRequest::Shutdown => {
            tracing::info!("received IPC shutdown request");
            guard.shutdown_requested.store(true, Ordering::SeqCst);
            guard.shutdown_all_proxies();
            guard.telemetry.flush_otlp();
            DaemonResponse::Ok {
                message: "shutting down".to_string(),
            }
        }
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
    extra_binary_aliases: BTreeMap<String, Vec<String>>,
    orca: Option<OrcaLabels>,
) -> DaemonResponse {
    let policy_file = Path::new(&policy_path);
    let overlay_paths: Vec<PathBuf> = policy_overlays.iter().map(PathBuf::from).collect();
    let policy = match PolicyManifest::load_with_overlays(policy_file, &overlay_paths) {
        Ok(p) => p,
        Err(err) => {
            return DaemonResponse::Error {
                message: format!("failed to load policy {policy_path}: {err}"),
            }
        }
    };
    if let Err(errs) = policy.validate() {
        return DaemonResponse::Error {
            message: format!("invalid policy {policy_path}: {}", errs.join("; ")),
        };
    }
    let mut effective_policy = match agent {
        Some(a) => policy.scoped_for_agent(a),
        None => policy,
    };
    let applied_aliases = effective_policy.apply_binary_aliases(&extra_binary_aliases, agent);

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

    let socket_dir = guard.config.state_dir.join("sandboxes").join(&sandbox_id);
    if let Err(err) = ensure_user_scoped_dir(&socket_dir) {
        return DaemonResponse::Error { message: err };
    }

    let enabled_mcp_servers = effective_policy.enabled_mcp_servers();
    let proxy_cfg = ProxySessionConfig {
        sandbox_id: sandbox_id.clone(),
        policy: Arc::new(effective_policy),
        hmac_secret: hmac_secret.clone(),
        require_hmac,
        flags: guard.flags.clone(),
        host_gateway_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
    };

    let is_tcp = listen_tcp.is_some();
    let (proxy, egress_uds, egress_tcp) = match listen_tcp {
        Some(tcp_str) => {
            let tcp_addr: SocketAddr = match tcp_str.parse() {
                Ok(a) => a,
                Err(err) => {
                    let _ = fs::remove_dir_all(&socket_dir);
                    return DaemonResponse::Error {
                        message: format!("invalid listen_tcp '{tcp_str}': {err}"),
                    };
                }
            };
            match start_tcp_proxy(tcp_addr, proxy_cfg, Some(Arc::clone(&guard.audit_events))) {
                Ok(handle) => {
                    let bound = handle.local_tcp_addr().map(|a| a.to_string());
                    (handle, None, bound)
                }
                Err(err) => {
                    let _ = fs::remove_dir_all(&socket_dir);
                    return DaemonResponse::Error {
                        message: format!("failed to start TCP egress proxy: {err}"),
                    };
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
                    return DaemonResponse::Error {
                        message: format!("failed to start UDS egress proxy: {err}"),
                    };
                }
            }
        }
    };

    let (mcp_bridge, mcp_uds, mcp_tcp) = if let Some(mcp_binary) = find_host_safe_fetch_mcp() {
        let mcp_cfg = McpBridgeConfig {
            sandbox_id: sandbox_id.clone(),
            hmac_secret: hmac_secret.clone(),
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
                    return DaemonResponse::Error {
                        message: format!("failed to start TCP MCP bridge: {err}"),
                    };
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
                    return DaemonResponse::Error {
                        message: format!("failed to start UDS MCP bridge: {err}"),
                    };
                }
            }
        }
    } else {
        (None, None, None)
    };

    let (mcp_gateway, mcp_gateway_uds, mcp_gateway_tcp) =
        if guard.flags.mcp_gateway_enabled() && !enabled_mcp_servers.is_empty() {
            let gw_cfg = McpGatewayConfig {
                sandbox_id: sandbox_id.clone(),
                hmac_secret: hmac_secret.clone(),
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
                        return DaemonResponse::Error {
                            message: format!("failed to start TCP MCP gateway: {err}"),
                        };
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
                        return DaemonResponse::Error {
                            message: format!("failed to start UDS MCP gateway: {err}"),
                        };
                    }
                }
            }
        } else {
            (None, None, None)
        };

    let (git_sign, git_sign_uds, git_sign_tcp) = if guard.flags.git_sign_enabled() {
        let gs_cfg = GitSignBridgeConfig {
            sandbox_id: sandbox_id.clone(),
            hmac_secret: hmac_secret.clone(),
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
                    return DaemonResponse::Error {
                        message: format!("failed to start TCP git-sign bridge: {err}"),
                    };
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
                    return DaemonResponse::Error {
                        message: format!("failed to start UDS git-sign bridge: {err}"),
                    };
                }
            }
        }
    } else {
        (None, None, None)
    };

    let now = unix_time_secs();
    let record = SandboxRecord {
        sandbox_id: sandbox_id.clone(),
        name,
        pid: None,
        workdir,
        policy_path,
        egress_uds: egress_uds.clone(),
        egress_tcp: egress_tcp.clone(),
        hmac_secret_redacted: redact_secret(&hmac_secret),
        created_at_secs: now,
        last_activity_secs: now,
        status: "running".to_string(),
        agent: agent.map(|a| a.as_str().to_string()),
        // Display and correlation hints only; re-validated here, never used for policy.
        orca: orca.map(|labels| labels.sanitized()),
    };

    guard.sandboxes.insert(
        sandbox_id.clone(),
        ManagedSandbox {
            record,
            proxy: Some(proxy),
            mcp_bridge,
            mcp_gateway,
            git_sign,
            socket_dir,
        },
    );

    if let Err(err) = guard.sync_and_persist() {
        return DaemonResponse::Error { message: err };
    }

    tracing::debug!(
        sandbox_id = %sandbox_id,
        alias_keys = extra_binary_aliases.len(),
        binary_aliases_applied = applied_aliases,
        mcp_enabled = mcp_uds.is_some() || mcp_tcp.is_some(),
        git_sign_enabled = git_sign_uds.is_some() || git_sign_tcp.is_some(),
        "applied host binary aliases to sandbox policy"
    );
    tracing::info!(sandbox_id = %sandbox_id, "registered sandbox and started egress proxy");
    DaemonResponse::SandboxRegistered {
        sandbox_id,
        egress_uds,
        egress_tcp,
        hmac_secret,
        binary_aliases_applied: Some(applied_aliases),
        mcp_uds,
        mcp_tcp,
        mcp_gateway_uds,
        mcp_gateway_tcp,
        git_sign_uds,
        git_sign_tcp,
    }
}
