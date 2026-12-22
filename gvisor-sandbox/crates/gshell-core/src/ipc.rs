//! JSON-line Unix domain socket IPC protocol between `gshell` CLI and `gshelld`.
//!
//! Defines control socket and state directory resolution, sandbox lifecycle
//! records, tagged request/response messages, and a synchronous client helper.

use crate::proxy::AuditEvent;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Resolves the default `gshelld` control Unix socket path.
///
/// Checks `GSHELL_CONTROL_SOCK`, `$XDG_STATE_HOME/gshell/gshelld.sock`,
/// `$HOME/.local/state/gshell/gshelld.sock`, and finally `/tmp/gshelld.sock`.
pub fn default_control_socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("GSHELL_CONTROL_SOCK").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(xdg).join("gshell").join("gshelld.sock");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("gshell")
            .join("gshelld.sock");
    }
    PathBuf::from("/tmp/gshelld.sock")
}

/// Resolves the default persistent state directory for `gshelld` and `gshell`.
///
/// Checks `GSHELL_STATE_DIR`, `$XDG_STATE_HOME/gshell`,
/// `$HOME/.local/state/gshell`, and finally `/tmp/gshell-state`.
pub fn default_state_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("GSHELL_STATE_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(xdg).join("gshell");
    }
    if let Some(home) = std::env::var_os("HOME").filter(|s| !s.is_empty()) {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("gshell");
    }
    PathBuf::from("/tmp/gshell-state")
}

/// Serializable metadata record describing a registered sandbox in `gshelld`.
///
/// Never stores raw HMAC secrets; only a redacted prefix is retained for display.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SandboxRecord {
    /// Unique sandbox identifier.
    pub sandbox_id: String,
    /// Optional user-assigned friendly name.
    pub name: Option<String>,
    /// Host supervisor or sandbox PID, once reported.
    pub pid: Option<u32>,
    /// Host working directory path associated with the sandbox.
    pub workdir: String,
    /// Policy file path loaded for this sandbox.
    pub policy_path: String,
    /// Bound host UDS egress proxy path, if active.
    pub egress_uds: Option<String>,
    /// Bound host TCP egress proxy address, if active.
    pub egress_tcp: Option<String>,
    /// Masked HMAC secret prefix for status output without credential leakage.
    pub hmac_secret_redacted: String,
    /// Creation Unix timestamp in seconds.
    pub created_at_secs: u64,
    /// Last recorded activity Unix timestamp in seconds.
    pub last_activity_secs: u64,
    /// Current lifecycle state (for example `"running"` or `"stopped"`).
    pub status: String,
}

/// Tagged IPC request sent by `gshell` CLI or tests to `gshelld`.
///
/// Serialized as single-line JSON terminated by `\n` over the control UDS.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonRequest {
    /// Health and version check returning [`DaemonResponse::Pong`].
    Ping,
    /// Registers a sandbox, compiles/loads policy, and starts its egress proxy.
    RegisterSandbox {
        /// Optional caller-supplied sandbox ID; daemon generates one if `None`.
        sandbox_id: Option<String>,
        /// Optional human-readable sandbox name.
        name: Option<String>,
        /// Host working directory path.
        workdir: String,
        /// Path to the policy YAML file.
        policy_path: String,
        /// Optional `ip:port` TCP address for the proxy listener (macOS/TCP mode).
        listen_tcp: Option<String>,
        /// Whether proxy requests must carry valid HMAC-SHA256 headers.
        require_hmac: bool,
    },
    /// Records the live sandbox process PID after launch.
    UpdateSandboxPid {
        /// Target sandbox identifier.
        sandbox_id: String,
        /// Host process PID.
        pid: u32,
    },
    /// Stops the sandbox proxy listener and removes its active registration.
    DeregisterSandbox {
        /// Target sandbox identifier.
        sandbox_id: String,
    },
    /// Lists all tracked sandbox records.
    ListSandboxes,
    /// Terminates a running sandbox and tears down its proxy.
    StopSandbox {
        /// Target sandbox identifier.
        sandbox_id: String,
    },
    /// Prunes stale or stopped sandbox state directories and records.
    CleanSandboxes {
        /// Age threshold in seconds when `all` is `false`.
        max_age_secs: u64,
        /// When `true`, removes all stopped/stale sandboxes regardless of age.
        all: bool,
    },
    /// Queries recorded proxy [`AuditEvent`] logs.
    GetAuditEvents {
        /// Optional filter for a single sandbox ID.
        sandbox_id: Option<String>,
        /// Maximum number of recent events to return.
        limit: usize,
    },
    /// Flushes buffered OpenTelemetry logs, metrics, and spans immediately.
    FlushTelemetry,
    /// Requests graceful shutdown of `gshelld`.
    Shutdown,
}

/// Tagged IPC response returned by `gshelld` over the control Unix socket.
///
/// Serialized as single-line JSON terminated by `\n`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonResponse {
    /// Reply to [`DaemonRequest::Ping`].
    Pong {
        /// Running daemon crate version.
        version: String,
        /// Daemon OS process ID.
        pid: u32,
        /// Count of currently active sandboxes.
        active_sandboxes: usize,
    },
    /// Reply to [`DaemonRequest::RegisterSandbox`] containing endpoints and secret.
    SandboxRegistered {
        /// Assigned sandbox identifier.
        sandbox_id: String,
        /// Host egress UDS path, if started.
        egress_uds: Option<String>,
        /// Host egress TCP `ip:port`, if started.
        egress_tcp: Option<String>,
        /// Newly generated per-sandbox 256-bit HMAC hex secret.
        hmac_secret: String,
    },
    /// Reply to [`DaemonRequest::ListSandboxes`].
    SandboxList {
        /// Current sandbox records managed by `gshelld`.
        sandboxes: Vec<SandboxRecord>,
    },
    /// Reply to [`DaemonRequest::CleanSandboxes`].
    CleanReport {
        /// Total sandbox entries inspected.
        examined: usize,
        /// Number of entries removed.
        cleaned: usize,
        /// Number of entries retained (active or below age threshold).
        skipped: usize,
    },
    /// Reply to [`DaemonRequest::GetAuditEvents`].
    AuditList {
        /// Matching audit events ordered chronologically.
        events: Vec<AuditEvent>,
    },
    /// Generic success confirmation.
    Ok {
        /// Human-readable status summary.
        message: String,
    },
    /// Explicit error response from `gshelld`.
    Error {
        /// Failure description.
        message: String,
    },
}

/// Sends a single [`DaemonRequest`] to `sock_path` and parses the [`DaemonResponse`].
///
/// Fails loudly on connection errors, timeouts, truncated replies, or invalid JSON.
pub fn send_daemon_request(
    sock_path: &Path,
    req: &DaemonRequest,
) -> Result<DaemonResponse, String> {
    let mut stream = UnixStream::connect(sock_path).map_err(|e| {
        format!(
            "failed to connect to gshelld socket {}: {e}",
            sock_path.display()
        )
    })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let mut line = serde_json::to_string(req)
        .map_err(|e| format!("failed to serialize daemon request: {e}"))?;
    line.push('\n');
    stream
        .write_all(line.as_bytes())
        .map_err(|e| format!("failed to write daemon request: {e}"))?;
    stream
        .flush()
        .map_err(|e| format!("failed to flush daemon request: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut resp_line = String::new();
    let n = reader
        .read_line(&mut resp_line)
        .map_err(|e| format!("failed to read daemon response: {e}"))?;
    if n == 0 {
        return Err("gshelld closed control socket without sending a response".to_string());
    }
    serde_json::from_str::<DaemonResponse>(resp_line.trim())
        .map_err(|e| format!("invalid JSON response from gshelld: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::generate_capability_token;
    use std::fs;
    use std::os::unix::net::UnixListener;

    #[test]
    fn test_ipc_roundtrip_over_real_uds() {
        let tmp = std::env::temp_dir().join(format!(
            "gshell-ipc-test-{}",
            generate_capability_token().expect("rand")
        ));
        fs::create_dir_all(&tmp).expect("mkdir");
        let sock = tmp.join("gshelld.sock");
        let listener = UnixListener::bind(&sock).expect("bind uds");

        let srv = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(conn.try_clone().expect("clone"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read req");
            let req: DaemonRequest = serde_json::from_str(line.trim()).expect("parse req");
            assert_eq!(req, DaemonRequest::Ping);
            let resp = DaemonResponse::Pong {
                version: "0.1.0".to_string(),
                pid: 4242,
                active_sandboxes: 1,
            };
            let out = format!("{}\n", serde_json::to_string(&resp).expect("ser"));
            conn.write_all(out.as_bytes()).expect("write resp");
        });

        let resp = send_daemon_request(&sock, &DaemonRequest::Ping).expect("send req");
        assert_eq!(
            resp,
            DaemonResponse::Pong {
                version: "0.1.0".to_string(),
                pid: 4242,
                active_sandboxes: 1,
            }
        );
        srv.join().expect("join");
        fs::remove_dir_all(&tmp).expect("cleanup");
    }

    #[test]
    fn test_request_response_serde_tags() {
        let req = DaemonRequest::RegisterSandbox {
            sandbox_id: Some("sb-1".to_string()),
            name: None,
            workdir: "/tmp/work".to_string(),
            policy_path: "/etc/policy.yaml".to_string(),
            listen_tcp: None,
            require_hmac: true,
        };
        let raw = serde_json::to_string(&req).expect("serialize");
        assert!(raw.contains("\"type\":\"register_sandbox\""));
        let back: DaemonRequest = serde_json::from_str(&raw).expect("deserialize");
        assert_eq!(req, back);

        let clean = DaemonResponse::CleanReport {
            examined: 5,
            cleaned: 2,
            skipped: 3,
        };
        let raw_clean = serde_json::to_string(&clean).expect("serialize clean");
        assert!(raw_clean.contains("\"type\":\"clean_report\""));
    }
}
