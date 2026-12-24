//! Entrypoint for the `gshelld` sandbox lifecycle and egress proxy daemon.
//!
//! Parses daemon flags, initializes structured `tracing` and OTLP telemetry,
//! and supports `--healthcheck` probes against the control UDS.

mod daemon;
mod reaper;

use daemon::DaemonConfig;
use gshell_core::ipc::{
    default_control_socket_path, default_state_dir, send_daemon_request, DaemonRequest,
    DaemonResponse,
};
use gshell_core::telemetry::TelemetryHandle;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

/// Parsed command-line options for `gshelld`.
///
/// Selects either daemon run mode or one-shot `--healthcheck` probing.
#[derive(Debug, Clone)]
struct CliOptions {
    socket_path: PathBuf,
    state_dir: PathBuf,
    max_age_hours: u64,
    reap_interval_secs: u64,
    healthcheck: bool,
}

/// Applies optional `max_age_hours` and `reap_interval_secs` settings from a daemon config file.
///
/// Validates that the file exists and is readable, failing loudly otherwise, and
/// leaves values overridden explicitly on the CLI untouched.
fn apply_config_file(
    path: &Path,
    opts: &mut CliOptions,
    max_age_set: bool,
    reap_interval_set: bool,
) -> Result<(), String> {
    let contents = fs::read_to_string(path)
        .map_err(|e| format!("failed to read config file {}: {e}", path.display()))?;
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
        if key == "max_age_hours" && !max_age_set {
            opts.max_age_hours = val.parse::<u64>().map_err(|_| {
                format!(
                    "invalid max_age_hours in {}:{}: {val}",
                    path.display(),
                    idx + 1
                )
            })?;
        } else if key == "reap_interval_secs" && !reap_interval_set {
            opts.reap_interval_secs = val.parse::<u64>().map_err(|_| {
                format!(
                    "invalid reap_interval_secs in {}:{}: {val}",
                    path.display(),
                    idx + 1
                )
            })?;
        }
    }
    Ok(())
}

/// Parses `gshelld` command-line flags with explicit error reporting.
///
/// Uses `gshell_core::ipc` defaults when `--socket` or `--state-dir` are omitted.
fn parse_cli<I>(args: I) -> Result<CliOptions, String>
where
    I: IntoIterator<Item = String>,
{
    let raw: Vec<String> = args.into_iter().collect();
    let mut opts = CliOptions {
        socket_path: default_control_socket_path(),
        state_dir: default_state_dir(),
        max_age_hours: 24,
        reap_interval_secs: 900,
        healthcheck: false,
    };
    let mut config_path: Option<PathBuf> = None;
    let mut max_age_set = false;
    let mut reap_interval_set = false;

    let mut i = 0;
    while i < raw.len() {
        match raw[i].as_str() {
            "--config" => {
                i += 1;
                let val = raw
                    .get(i)
                    .ok_or_else(|| "--config requires a path".to_string())?;
                config_path = Some(PathBuf::from(val));
            }
            "--socket" => {
                i += 1;
                let val = raw
                    .get(i)
                    .ok_or_else(|| "--socket requires a path".to_string())?;
                opts.socket_path = PathBuf::from(val);
            }
            "--state-dir" => {
                i += 1;
                let val = raw
                    .get(i)
                    .ok_or_else(|| "--state-dir requires a directory".to_string())?;
                opts.state_dir = PathBuf::from(val);
            }
            "--max-age-hours" => {
                i += 1;
                let val = raw
                    .get(i)
                    .ok_or_else(|| "--max-age-hours requires an integer".to_string())?;
                opts.max_age_hours = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --max-age-hours value: {val}"))?;
                max_age_set = true;
            }
            "--reap-interval-secs" => {
                i += 1;
                let val = raw
                    .get(i)
                    .ok_or_else(|| "--reap-interval-secs requires an integer".to_string())?;
                opts.reap_interval_secs = val
                    .parse::<u64>()
                    .map_err(|_| format!("invalid --reap-interval-secs value: {val}"))?;
                reap_interval_set = true;
            }
            "--healthcheck" => {
                opts.healthcheck = true;
            }
            "-h" | "--help" => {
                return Err(
                    "Usage: gshelld [--config <path>] [--socket <path>] [--state-dir <dir>] [--max-age-hours <n>] [--reap-interval-secs <n>] [--healthcheck]"
                        .to_string(),
                );
            }
            other => {
                return Err(format!("unknown gshelld argument: {other}"));
            }
        }
        i += 1;
    }

    if let Some(cfg) = config_path {
        apply_config_file(&cfg, &mut opts, max_age_set, reap_interval_set)?;
    }

    Ok(opts)
}

/// Probes the `gshelld` control UDS with `DaemonRequest::Ping`.
///
/// Logs health status via `tracing` and returns exit code `0` on `Pong`, `1` otherwise.
fn run_healthcheck(socket_path: &PathBuf, telemetry: &TelemetryHandle) -> i32 {
    match send_daemon_request(socket_path, &DaemonRequest::Ping) {
        Ok(DaemonResponse::Pong {
            version,
            pid,
            active_sandboxes,
            exe_path,
        }) => {
            tracing::info!(
                socket = %socket_path.display(),
                %version,
                pid,
                active_sandboxes,
                exe_path = exe_path.as_deref().unwrap_or("unknown"),
                "gshelld healthcheck ok"
            );
            telemetry.flush_otlp();
            0
        }
        Ok(other) => {
            tracing::error!(
                socket = %socket_path.display(),
                response = ?other,
                "gshelld healthcheck received unexpected response"
            );
            telemetry.flush_otlp();
            1
        }
        Err(err) => {
            tracing::error!(
                socket = %socket_path.display(),
                error = %err,
                "gshelld healthcheck failed"
            );
            telemetry.flush_otlp();
            1
        }
    }
}

/// Initializes telemetry and executes either `--healthcheck` or the daemon loop.
///
/// All diagnostics and healthcheck results flow exclusively through `tracing`.
fn main() {
    let telemetry = TelemetryHandle::init("gshelld");
    let opts = match parse_cli(env::args().skip(1)) {
        Ok(o) => o,
        Err(err) => {
            tracing::error!(error = %err, "gshelld argument error");
            telemetry.flush_otlp();
            process::exit(1);
        }
    };

    if opts.healthcheck {
        let code = run_healthcheck(&opts.socket_path, &telemetry);
        process::exit(code);
    }

    let config = DaemonConfig {
        socket_path: opts.socket_path,
        state_dir: opts.state_dir,
        max_age_secs: opts.max_age_hours.saturating_mul(3600),
        reap_interval_secs: opts.reap_interval_secs,
    };

    if let Err(err) = daemon::run_daemon(config, telemetry.clone()) {
        tracing::error!(error = %err, "gshelld exited with error");
        telemetry.flush_otlp();
        process::exit(1);
    }
    telemetry.flush_otlp();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_cli_config_missing_and_valid() {
        let missing = parse_cli(
            ["--config", "/tmp/gshell-nonexistent-daemon.toml"]
                .into_iter()
                .map(String::from),
        );
        assert!(missing.is_err());

        let cfg = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../config/gshell/daemon.toml");
        let parsed = parse_cli(
            ["--config", &cfg.to_string_lossy()]
                .into_iter()
                .map(String::from),
        )
        .expect("valid daemon.toml should parse");
        assert_eq!(parsed.max_age_hours, 24);
        assert_eq!(parsed.reap_interval_secs, 900);

        let custom = env::temp_dir().join(format!("gshelld-cfg-test-{}.toml", process::id()));
        fs::write(&custom, "max_age_hours = 12\nreap_interval_secs = 120\n").expect("write cfg");
        let parsed_custom = parse_cli(
            [
                "--config",
                &custom.to_string_lossy(),
                "--reap-interval-secs",
                "60",
            ]
            .into_iter()
            .map(String::from),
        )
        .expect("custom config should parse");
        let _ = fs::remove_file(&custom);
        assert_eq!(parsed_custom.max_age_hours, 12);
        assert_eq!(parsed_custom.reap_interval_secs, 60);
    }
}
