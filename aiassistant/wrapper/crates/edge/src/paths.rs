//! Runtime path resolution and secure `0600`/`0700` file-permission helpers
//! for the edge Unix Domain Socket and write-behind offline spool.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use crate::error::EdgeError;

/// Environment variable overriding the `aa edge` Unix Domain Socket path.
pub const ENV_EDGE_SOCKET: &str = "AA_EDGE_SOCKET";

/// Environment variable overriding the `aa edge` offline JSONL spool path.
pub const ENV_EDGE_SPOOL: &str = "AA_EDGE_SPOOL_PATH";

/// Default edge UDS socket filename placed inside `$XDG_RUNTIME_DIR`.
pub const EDGE_SOCKET_FILENAME: &str = "agentic-assistant-edge.sock";

/// Resolves the `aa edge` HTTP-over-UDS socket path, honoring `AA_EDGE_SOCKET`,
/// then `$XDG_RUNTIME_DIR/agentic-assistant-edge.sock`, then a UID-scoped `/tmp` fallback.
pub fn resolve_edge_socket_path() -> PathBuf {
    if let Ok(explicit) = std::env::var(ENV_EDGE_SOCKET) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") {
        let trimmed = runtime_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join(EDGE_SOCKET_FILENAME);
        }
    }
    if let Some(runtime_dir) = dirs::runtime_dir() {
        return runtime_dir.join(EDGE_SOCKET_FILENAME);
    }
    let uid = nix::unistd::geteuid().as_raw();
    std::env::temp_dir().join(format!("agentic-assistant-{uid}-edge.sock"))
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
    if let Ok(state_home) = std::env::var("XDG_STATE_HOME") {
        let trimmed = state_home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("agentic-assistant");
        }
    }
    if let Some(dir) = dirs::state_dir() {
        return dir.join("agentic-assistant");
    }
    if let Some(home) = dirs::home_dir() {
        return home.join(".local/state/agentic-assistant");
    }
    let uid = nix::unistd::geteuid().as_raw();
    std::env::temp_dir().join(format!("agentic-assistant-state-{uid}"))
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

/// Atomically writes `bytes` to `path` via a sibling temp file with `0600` permissions.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<(), EdgeError> {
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
        opts.mode(0o600);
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
    enforce_private_file(&tmp)?;
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(())
}
