//! Idle and dead-PID sandbox reaper for `gshelld`.
//!
//! Probes registered sandbox PIDs with `kill(pid, 0)`, sweeps expired or exited
//! sandbox records, shuts down orphaned proxies, and cleans socket directories.

use crate::daemon::ManagedSandbox;
use gshell_core::telemetry::unix_time_secs;
use std::collections::BTreeMap;
use std::fs;

/// Checks whether a host process with `pid` is still alive via `kill(pid, 0)`.
///
/// Treats `EPERM` as alive and `ESRCH` as exited, logging unexpected errno values.
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, 0) };
    if rc == 0 {
        return true;
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EPERM) => true,
        Some(libc::ESRCH) => false,
        other => {
            tracing::warn!(pid, errno = ?other, "unexpected kill(pid, 0) error during liveness check");
            false
        }
    }
}

/// Sends `SIGTERM` to a running sandbox process via `libc::kill`.
///
/// Ignores `ESRCH` when the process has already exited and fails loudly on
/// permission or OS errors.
pub fn terminate_process(pid: u32) -> Result<(), String> {
    if pid == 0 {
        return Ok(());
    }
    let rc = unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) };
    if rc == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    if err.raw_os_error() == Some(libc::ESRCH) {
        tracing::info!(pid, "sandbox process already exited before SIGTERM");
        return Ok(());
    }
    Err(format!("failed to send SIGTERM to pid {pid}: {err}"))
}

/// Scans `sandboxes` and cleans dead, exited, or age-expired entries.
///
/// Removes stale proxy handles and per-sandbox socket directories, logs counts
/// via `tracing::info!`, and returns `(examined, cleaned, skipped)`.
pub fn reap_sandboxes(
    sandboxes: &mut BTreeMap<String, ManagedSandbox>,
    max_age_secs: u64,
    all: bool,
) -> (usize, usize, usize) {
    let now = unix_time_secs();
    let examined = sandboxes.len();
    let mut to_clean: Vec<String> = Vec::new();

    for (id, entry) in sandboxes.iter() {
        let alive = entry.record.pid.map(is_process_alive).unwrap_or(false);
        let age_secs = now.saturating_sub(entry.record.last_activity_secs);
        let stale_by_age = age_secs >= max_age_secs;

        let should_clean = if all {
            !alive || entry.record.status != "running"
        } else if entry.record.pid.is_some() {
            !alive
        } else {
            stale_by_age
        };

        if should_clean {
            to_clean.push(id.clone());
        }
    }

    let mut cleaned = 0usize;
    for id in to_clean {
        if let Some(mut entry) = sandboxes.remove(&id) {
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
                if let Err(err) = fs::remove_dir_all(&entry.socket_dir) {
                    tracing::warn!(
                        sandbox_id = %id,
                        path = %entry.socket_dir.display(),
                        error = %err,
                        "failed to remove stale sandbox socket directory"
                    );
                }
            }
            tracing::info!(sandbox_id = %id, "reaped stale sandbox entry");
            cleaned += 1;
        }
    }

    let skipped = examined.saturating_sub(cleaned);
    tracing::info!(examined, cleaned, skipped, "sandbox reaper sweep complete");
    (examined, cleaned, skipped)
}
