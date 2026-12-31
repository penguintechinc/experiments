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

/// Grace period before an orphaned `running` record with no reported PID may be reaped.
pub const STARTING_GRACE_SECS: u64 = 60;

/// Scans `sandboxes` and cleans dead, exited, or age-expired entries.
///
/// When `all` is `true`, removes all `exited`/`stopped` entries and dead-PID
/// `running` entries immediately, while sparing freshly registering sandboxes
/// (`status == "running"` and `pid == None`) for [`STARTING_GRACE_SECS`].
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
            if entry.record.status != "running" {
                !alive
            } else if entry.record.pid.is_some() {
                !alive
            } else {
                age_secs >= STARTING_GRACE_SECS
            }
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

#[cfg(test)]
mod tests {
    use super::*;
    use gshell_core::ipc::SandboxRecord;
    use std::path::PathBuf;
    use std::process::Command;

    fn make_sandbox(id: &str, status: &str, pid: Option<u32>, age_secs: u64) -> ManagedSandbox {
        let now = unix_time_secs();
        let ts = now.saturating_sub(age_secs);
        ManagedSandbox {
            record: SandboxRecord {
                sandbox_id: id.to_string(),
                name: None,
                pid,
                workdir: "/tmp/ws".to_string(),
                policy_path: "/tmp/policy.yaml".to_string(),
                egress_uds: None,
                egress_tcp: None,
                hmac_secret_redacted: "abcd****wxyz".to_string(),
                created_at_secs: ts,
                last_activity_secs: ts,
                status: status.to_string(),
                agent: Some("claude".to_string()),
                orca: None,
                gshell_version: Some("0.1.0".to_string()),
                guest_fingerprint: None,
                features: Vec::new(),
            },
            proxy: None,
            mcp_bridge: None,
            mcp_gateway: None,
            git_sign: None,
            kube_proxy: None,
            orca_bot_rpc: None,
            orca_bot_mcp: None,
            git_cred: None,
            socket_dir: PathBuf::from(format!("/nonexistent/gshell-reaper-test-{id}")),
            policy_overlays: Vec::new(),
            no_overlays: false,
            extra_binary_aliases: BTreeMap::new(),
            agent_kind: None,
            policy_stamp: Vec::new(),
        }
    }

    fn exited_child_pid() -> u32 {
        let mut child = Command::new("true").spawn().expect("spawn true");
        let pid = child.id();
        let _ = child.wait().expect("wait true");
        pid
    }

    #[test]
    fn test_reap_all_removes_exited_stopped_and_dead_running() {
        let dead_pid = exited_child_pid();
        let live_pid = std::process::id();
        let mut map = BTreeMap::new();
        map.insert(
            "gs-exited".into(),
            make_sandbox("gs-exited", "exited", None, 0),
        );
        map.insert(
            "gs-stopped".into(),
            make_sandbox("gs-stopped", "stopped", None, 0),
        );
        map.insert(
            "gs-dead".into(),
            make_sandbox("gs-dead", "running", Some(dead_pid), 0),
        );
        map.insert(
            "gs-live".into(),
            make_sandbox("gs-live", "running", Some(live_pid), 0),
        );

        let (examined, cleaned, skipped) = reap_sandboxes(&mut map, 3600, true);
        assert_eq!((examined, cleaned, skipped), (4, 3, 1));
        assert!(map.contains_key("gs-live"));
        assert!(!map.contains_key("gs-exited"));
        assert!(!map.contains_key("gs-stopped"));
        assert!(!map.contains_key("gs-dead"));
    }

    #[test]
    fn test_reap_all_spares_freshly_starting_and_reaps_abandoned() {
        let mut map = BTreeMap::new();
        map.insert(
            "gs-starting".into(),
            make_sandbox("gs-starting", "running", None, 0),
        );
        map.insert(
            "gs-abandoned".into(),
            make_sandbox("gs-abandoned", "running", None, STARTING_GRACE_SECS + 5),
        );

        let (examined, cleaned, skipped) = reap_sandboxes(&mut map, 3600, true);
        assert_eq!((examined, cleaned, skipped), (2, 1, 1));
        assert!(map.contains_key("gs-starting"));
        assert!(!map.contains_key("gs-abandoned"));
    }

    #[test]
    fn test_reap_age_filtered_preserves_recent_inactive_and_removes_expired_and_dead() {
        let dead_pid = exited_child_pid();
        let mut map = BTreeMap::new();
        map.insert(
            "gs-recent-exited".into(),
            make_sandbox("gs-recent-exited", "exited", None, 10),
        );
        map.insert(
            "gs-recent-stopped".into(),
            make_sandbox("gs-recent-stopped", "stopped", None, 10),
        );
        map.insert(
            "gs-old-exited".into(),
            make_sandbox("gs-old-exited", "exited", None, 3700),
        );
        map.insert(
            "gs-dead-pid".into(),
            make_sandbox("gs-dead-pid", "running", Some(dead_pid), 0),
        );

        let (examined, cleaned, skipped) = reap_sandboxes(&mut map, 3600, false);
        assert_eq!((examined, cleaned, skipped), (4, 2, 2));
        assert!(map.contains_key("gs-recent-exited"));
        assert!(map.contains_key("gs-recent-stopped"));
        assert!(!map.contains_key("gs-old-exited"));
        assert!(!map.contains_key("gs-dead-pid"));
    }
}
