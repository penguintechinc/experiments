//! JSON-line Unix domain socket IPC protocol between `gshell` CLI and `gshelld`.
//!
//! Enforces user-scoped runtime directories, kernel peer UID matching, mutual
//! `GSHELL_ENC_V1` authentication, and ChaCha20-Poly1305 stream encryption on all
//! control requests and responses.

use crate::agent::AgentKind;
use crate::peer_cred::{
    current_euid, read_secret_file_0600, verify_uds_peer_same_user,
    verify_user_scoped_socket_parent,
};
use crate::proxy::AuditEvent;
use crate::secure_channel::{client_handshake, ChannelPurpose};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_IPC_RESPONSE_BYTES: usize = 1024 * 1024;

/// Resolves the default user-scoped runtime directory for `gshelld` sockets.
///
/// Checks `$XDG_RUNTIME_DIR/gshell`, `$XDG_STATE_HOME/gshell`,
/// `$HOME/.local/state/gshell`, and finally `/tmp/gshell-<euid>`.
pub fn default_runtime_dir() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR").filter(|s| !s.is_empty()) {
        return PathBuf::from(xdg).join("gshell");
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
    PathBuf::from(format!("/tmp/gshell-{}", current_euid()))
}

/// Resolves the default `gshelld` control Unix socket path.
///
/// Checks `GSHELL_CONTROL_SOCK` and otherwise uses [`default_runtime_dir`].
pub fn default_control_socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("GSHELL_CONTROL_SOCK").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    default_runtime_dir().join("gshelld.sock")
}

/// Resolves the default persistent state directory for `gshelld` and `gshell`.
///
/// Checks `GSHELL_STATE_DIR`, `$XDG_STATE_HOME/gshell`,
/// `$HOME/.local/state/gshell`, and finally `/tmp/gshell-<euid>/state`.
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
    PathBuf::from(format!("/tmp/gshell-{}/state", current_euid()))
}

/// Resolves the `0600` control authentication key path paired with `sock_path`.
///
/// Honors `GSHELL_CONTROL_KEY_FILE` when set, otherwise appends `.key` to `sock_path`.
pub fn default_control_key_path(sock_path: &Path) -> PathBuf {
    if let Some(p) = std::env::var_os("GSHELL_CONTROL_KEY_FILE").filter(|s| !s.is_empty()) {
        return PathBuf::from(p);
    }
    let mut os = sock_path.as_os_str().to_os_string();
    os.push(".key");
    PathBuf::from(os)
}

/// Loads the `gshelld` control authentication token from env or the `0600` key file.
///
/// Checks `GSHELL_CONTROL_TOKEN` first and otherwise validates and reads
/// [`default_control_key_path`], failing loudly on missing or unsafe key files.
pub fn load_control_auth_token(sock_path: &Path) -> Result<String, String> {
    if let Some(tok) = std::env::var_os("GSHELL_CONTROL_TOKEN") {
        let s = tok.to_string_lossy().trim().to_string();
        if !s.is_empty() {
            return Ok(s);
        }
    }
    read_secret_file_0600(&default_control_key_path(sock_path))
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
    /// Active coding agent name when registered with `--agent`.
    #[serde(default)]
    pub agent: Option<String>,
}

/// Tagged IPC request sent by `gshell` CLI or tests to `gshelld`.
///
/// Serialized as single-line JSON terminated by `\n` over the encrypted control UDS.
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
        /// Optional active agent scoping policy rules and credentials.
        #[serde(default)]
        agent: Option<AgentKind>,
        /// Resolved policy overlay YAML paths merged on top of `policy_path`.
        #[serde(default)]
        policy_overlays: Vec<String>,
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

/// Tagged IPC response returned by `gshelld` over the encrypted control Unix socket.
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

/// Sends a single [`DaemonRequest`] using the control token from env or `<sock>.key`.
///
/// Verifies user-scoped socket parent permissions, kernel peer UID, mutual
/// `GSHELL_ENC_V1` authentication, and ChaCha20-Poly1305 encryption.
pub fn send_daemon_request(
    sock_path: &Path,
    req: &DaemonRequest,
) -> Result<DaemonResponse, String> {
    let token = load_control_auth_token(sock_path)?;
    send_daemon_request_with_token(sock_path, req, &token)
}

/// Sends a single [`DaemonRequest`] encrypted and authenticated with `token`.
///
/// Fails loudly on unsafe parent directories, peer UID mismatch, handshake
/// rejection, oversized responses, truncated streams, or invalid JSON.
pub fn send_daemon_request_with_token(
    sock_path: &Path,
    req: &DaemonRequest,
    token: &str,
) -> Result<DaemonResponse, String> {
    verify_user_scoped_socket_parent(sock_path)?;
    let stream = UnixStream::connect(sock_path).map_err(|e| {
        format!(
            "failed to connect to gshelld socket {}: {e}",
            sock_path.display()
        )
    })?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    verify_uds_peer_same_user(&stream)?;

    let writer_sock = stream
        .try_clone()
        .map_err(|e| format!("failed to clone control socket: {e}"))?;
    let (secure_reader, mut secure_writer) =
        client_handshake(stream, writer_sock, token, ChannelPurpose::Control)
            .map_err(|e| format!("control socket authentication failed: {e}"))?;

    let mut line = serde_json::to_string(req)
        .map_err(|e| format!("failed to serialize daemon request: {e}"))?;
    line.push('\n');
    secure_writer
        .write_all(line.as_bytes())
        .and_then(|_| secure_writer.finish())
        .map_err(|e| format!("failed to write encrypted daemon request: {e}"))?;
    let _ = secure_writer.inner_mut().shutdown(Shutdown::Write);

    let mut reader = BufReader::new(secure_reader);
    let mut resp_line = String::new();
    let n = reader
        .by_ref()
        .take((MAX_IPC_RESPONSE_BYTES + 1) as u64)
        .read_line(&mut resp_line)
        .map_err(|e| format!("failed to read encrypted daemon response: {e}"))?;
    if n == 0 {
        return Err("gshelld closed control socket without sending a response".to_string());
    }
    if resp_line.len() > MAX_IPC_RESPONSE_BYTES {
        return Err("gshelld response exceeded 1 MiB limit".to_string());
    }
    serde_json::from_str::<DaemonResponse>(resp_line.trim())
        .map_err(|e| format!("invalid JSON response from gshelld: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::AgentKind;
    use crate::crypto::generate_capability_token;
    use crate::peer_cred::{ensure_user_scoped_dir, write_secret_file_0600};
    use crate::secure_channel::server_handshake;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    #[test]
    fn test_encrypted_ipc_roundtrip_over_real_uds() {
        let tmp = std::env::temp_dir().join(format!(
            "gshell-ipc-test-{}",
            generate_capability_token().expect("rand")
        ));
        ensure_user_scoped_dir(&tmp).expect("mkdir");
        let sock = tmp.join("gshelld.sock");
        let token = generate_capability_token().expect("token");
        let srv_token = token.clone();
        let listener = UnixListener::bind(&sock).expect("bind uds");
        fs::set_permissions(&sock, fs::Permissions::from_mode(0o600)).expect("chmod sock");

        let srv = std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept");
            verify_uds_peer_same_user(&conn).expect("same user");
            let wr = conn.try_clone().expect("clone");
            let (rd, mut s_wr) =
                server_handshake(conn, wr, &srv_token, ChannelPurpose::Control).expect("srv hs");
            let mut reader = BufReader::new(rd);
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
            s_wr.write_all(out.as_bytes()).expect("write resp");
            s_wr.finish().expect("finish resp");
        });

        let resp =
            send_daemon_request_with_token(&sock, &DaemonRequest::Ping, &token).expect("send req");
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
    fn test_ipc_rejects_wrong_token_plaintext_and_open_key_file() {
        let tmp = std::env::temp_dir().join(format!(
            "gshell-ipc-neg-{}",
            generate_capability_token().expect("rand")
        ));
        ensure_user_scoped_dir(&tmp).expect("mkdir");
        let sock = tmp.join("gshelld.sock");
        let key_path = tmp.join("gshelld.sock.key");
        let good_token = generate_capability_token().expect("good token");
        write_secret_file_0600(&key_path, &good_token).expect("write key");

        // Wrong token must fail handshake.
        let listener = UnixListener::bind(&sock).expect("bind uds");
        let srv_tok = good_token.clone();
        let srv = std::thread::spawn(move || {
            let (conn, _) = listener.accept().expect("accept");
            let wr = conn.try_clone().expect("clone");
            assert!(server_handshake(conn, wr, &srv_tok, ChannelPurpose::Control).is_err());
        });
        assert!(
            send_daemon_request_with_token(&sock, &DaemonRequest::Ping, "wrong-token").is_err()
        );
        srv.join().expect("join");
        fs::remove_file(&sock).expect("rm sock");

        // Plaintext server response must be rejected by client.
        let listener2 = UnixListener::bind(&sock).expect("bind uds2");
        let srv2 = std::thread::spawn(move || {
            let (mut conn, _) = listener2.accept().expect("accept2");
            let _ = conn.write_all(
                b"{\"type\":\"pong\",\"version\":\"0\",\"pid\":1,\"active_sandboxes\":0}\n",
            );
        });
        assert!(send_daemon_request_with_token(&sock, &DaemonRequest::Ping, &good_token).is_err());
        srv2.join().expect("join2");

        // Unsafe 0644 key file must fail loudly when reading via read_secret_file_0600.
        fs::set_permissions(&key_path, fs::Permissions::from_mode(0o644)).expect("chmod 0644");
        assert!(read_secret_file_0600(&key_path).is_err());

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
            agent: Some(AgentKind::Claude),
            policy_overlays: vec!["/tmp/ov.yaml".to_string()],
        };
        let raw = serde_json::to_string(&req).expect("serialize");
        assert!(raw.contains("\"type\":\"register_sandbox\""));
        assert!(raw.contains("\"agent\":\"claude\""));
        assert!(raw.contains("\"policy_overlays\":[\"/tmp/ov.yaml\"]"));
        let back: DaemonRequest = serde_json::from_str(&raw).expect("deserialize");
        assert_eq!(req, back);

        let legacy_json = r#"{"type":"register_sandbox","sandbox_id":null,"name":null,"workdir":"/tmp/w","policy_path":"/etc/p.yaml","listen_tcp":null,"require_hmac":true}"#;
        let legacy: DaemonRequest = serde_json::from_str(legacy_json).expect("deserialize legacy");
        match legacy {
            DaemonRequest::RegisterSandbox {
                policy_overlays, ..
            } => assert!(policy_overlays.is_empty()),
            other => panic!("unexpected variant: {other:?}"),
        }

        let clean = DaemonResponse::CleanReport {
            examined: 5,
            cleaned: 2,
            skipped: 3,
        };
        let raw_clean = serde_json::to_string(&clean).expect("serialize clean");
        assert!(raw_clean.contains("\"type\":\"clean_report\""));
    }
}
