//! Runtime path resolution and secure `0600`/`0700` file-permission helpers
//! for the edge HTTPS WebSocket transport, TLS material, JWT fallback storage,
//! and write-behind offline spool.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use aa_protocol::config::WrapperConfig;

use crate::error::EdgeError;

/// Default localhost bind address (`IP:PORT`) for `aia edge`.
pub const DEFAULT_EDGE_BIND_ADDR: &str = "127.0.0.1:3848";

/// Default `wss://` endpoint URL for `aia edge`.
pub const DEFAULT_EDGE_ENDPOINT: &str = "wss://127.0.0.1:3848/v1/ws";

/// Environment variable overriding the `aia edge` bind address (`IP:PORT`).
pub const ENV_EDGE_ADDR: &str = "AA_EDGE_ADDR";

/// Environment variable overriding the `aia edge` `wss://` endpoint URL.
pub const ENV_EDGE_URL: &str = "AA_EDGE_URL";

/// Environment variable supplying an explicit JWT bearer token for `aia edge`.
pub const ENV_EDGE_JWT: &str = "AA_EDGE_JWT";

/// Environment variable overriding the `aia edge` trusted CA certificate PEM path.
pub const ENV_EDGE_TLS_CA: &str = "AA_EDGE_TLS_CA";

/// Environment variable overriding the `aia edge` TLS leaf certificate PEM path.
pub const ENV_EDGE_TLS_CERT: &str = "AA_EDGE_TLS_CERT";

/// Environment variable overriding the `aia edge` TLS leaf private key PEM path.
pub const ENV_EDGE_TLS_KEY: &str = "AA_EDGE_TLS_KEY";

/// Environment variable enabling non-loopback bind addresses on `aia edge`.
pub const ENV_EDGE_ALLOW_NON_LOOPBACK: &str = "AA_EDGE_ALLOW_NON_LOOPBACK";

/// Environment variable overriding the `aia edge` offline JSONL spool path.
pub const ENV_EDGE_SPOOL: &str = "AA_EDGE_SPOOL_PATH";

/// Container/sandbox system CA path baked into OpenShell agent images.
pub const SANDBOX_SYSTEM_CA_PATH: &str = "/etc/agentic-assistant/edge-ca.pem";

/// Resolves the `aia edge` bind address, honoring `AA_EDGE_ADDR`, then `config`,
/// then [`DEFAULT_EDGE_BIND_ADDR`].
pub fn resolve_edge_bind_addr(config: Option<&WrapperConfig>) -> String {
    if let Ok(explicit) = std::env::var(ENV_EDGE_ADDR) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(cfg) = config {
        let trimmed = cfg.edge_bind_addr.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    DEFAULT_EDGE_BIND_ADDR.to_string()
}

/// Resolves the `aia edge` `wss://` endpoint URL, honoring `AA_EDGE_URL`, then `config`,
/// then [`DEFAULT_EDGE_ENDPOINT`].
pub fn resolve_edge_endpoint(config: Option<&WrapperConfig>) -> String {
    if let Ok(explicit) = std::env::var(ENV_EDGE_URL) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    if let Some(cfg) = config {
        let trimmed = cfg.edge_endpoint.trim();
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
    }
    DEFAULT_EDGE_ENDPOINT.to_string()
}

/// Resolves the private TLS directory (`$XDG_STATE_HOME/agentic-assistant/tls`).
pub fn resolve_edge_tls_dir() -> PathBuf {
    resolve_state_dir().join("tls")
}

/// Resolves the trusted edge CA certificate PEM path, honoring `AA_EDGE_TLS_CA`,
/// `config.edge_tls_ca_path`, `$XDG_STATE_HOME/agentic-assistant/tls/edge-ca.pem`,
/// and finally `/etc/agentic-assistant/edge-ca.pem` inside OpenShell sandboxes.
pub fn resolve_edge_ca_path(config: Option<&WrapperConfig>) -> PathBuf {
    if let Ok(explicit) = std::env::var(ENV_EDGE_TLS_CA) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(path) = config.and_then(|c| c.edge_tls_ca_path.as_ref()) {
        return path.clone();
    }
    let state_ca = resolve_edge_tls_dir().join("edge-ca.pem");
    if state_ca.exists() {
        return state_ca;
    }
    let sandbox_ca = PathBuf::from(SANDBOX_SYSTEM_CA_PATH);
    if sandbox_ca.exists() {
        return sandbox_ca;
    }
    state_ca
}

/// Resolves the `aia edge` TLS leaf server certificate PEM path.
pub fn resolve_edge_cert_path(config: Option<&WrapperConfig>) -> PathBuf {
    if let Ok(explicit) = std::env::var(ENV_EDGE_TLS_CERT) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(path) = config.and_then(|c| c.edge_tls_cert_path.as_ref()) {
        return path.clone();
    }
    resolve_edge_tls_dir().join("edge-cert.pem")
}

/// Resolves the `aia edge` TLS leaf server private key PEM path.
pub fn resolve_edge_key_path(config: Option<&WrapperConfig>) -> PathBuf {
    if let Ok(explicit) = std::env::var(ENV_EDGE_TLS_KEY) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Some(path) = config.and_then(|c| c.edge_tls_key_path.as_ref()) {
        return path.clone();
    }
    resolve_edge_tls_dir().join("edge-key.pem")
}

/// Resolves the encrypted `0600` local edge session JWT fallback file path.
pub fn resolve_edge_jwt_fallback_path() -> PathBuf {
    resolve_state_dir().join("edge-jwt.enc")
}

/// Resolves the encrypted `0600` OIDC token bundle fallback file path.
pub fn resolve_oidc_token_fallback_path() -> PathBuf {
    resolve_state_dir().join("auth-tokens.enc")
}

/// Resolves the write-behind offline spool path (`$XDG_STATE_HOME/agentic-assistant/spool.jsonl`),
/// honoring `AA_EDGE_SPOOL_PATH` when set.
pub fn resolve_spool_path() -> PathBuf {
    if let Ok(explicit) = std::env::var(ENV_EDGE_SPOOL) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    resolve_state_dir().join("spool.jsonl")
}

/// Resolves the XDG state directory (`$XDG_STATE_HOME/agentic-assistant` or `~/.local/state/agentic-assistant`).
pub fn resolve_state_dir() -> PathBuf {
    aa_protocol::secrets::resolve_state_dir()
}

/// Returns the current local user identifier string (`euid` on Unix, `%USERNAME%` fallback elsewhere).
pub fn current_local_user_id() -> String {
    aa_protocol::secrets::current_local_user_id()
}

/// Ensures `dir` exists with restrictive `0700` permissions on Unix platforms.
pub fn ensure_private_dir(dir: &Path) -> Result<(), EdgeError> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Restricts `path` to owner read/write (`0600`) on Unix platforms.
pub fn enforce_private_file(path: &Path) -> Result<(), EdgeError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// Opens `path` for append (creating parent directory with `0700` and file with `0600`).
pub fn open_private_append(path: &Path) -> Result<File, EdgeError> {
    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(path)?;
    enforce_private_file(path)?;
    Ok(file)
}

/// Atomically writes `bytes` to `path` via a sibling temp file with the given Unix mode.
fn write_atomic_with_mode(
    path: &Path,
    bytes: &[u8],
    #[cfg_attr(not(unix), allow(unused_variables))] mode: u32,
) -> Result<(), EdgeError> {
    use std::io::Write;

    if let Some(parent) = path.parent() {
        ensure_private_dir(parent)?;
    }
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("state"),
        uuid::Uuid::new_v4()
    ));

    let mut opts = OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    let mut file = opts.open(&tmp)?;
    if let Err(err) = file.write_all(bytes) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    if let Err(err) = file.sync_all() {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}

/// Atomically writes `bytes` to `path` via a sibling temp file with `0600` permissions.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), EdgeError> {
    write_atomic_with_mode(path, bytes, 0o600)
}

/// Atomically writes public certificate/metadata `bytes` to `path` with `0644` permissions.
pub fn write_public_atomic(path: &Path, bytes: &[u8]) -> Result<(), EdgeError> {
    write_atomic_with_mode(path, bytes, 0o644)
}
