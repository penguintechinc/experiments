//! Entrypoint for the `gshell` sandbox CLI.
//!
//! Dispatches `run`, `ps`, `stop`, `clean`, `logs`, `policy lint`, `tools`,
//! `rootfs`, `daemon`, `doctor`, and `healthcheck` with OTel flushing on exit.

mod cli;
mod runner;

use cli::{
    default_oci_cache_dir, default_policy_path, default_rootfs_dir, default_tools_manifest_path,
    find_companion_binary, find_executable_on_path, parse_cli, CliCommand, DaemonAction,
    RootfsCommand, ToolsCommand,
};
use gshell_core::ipc::{
    default_control_socket_path, send_daemon_request, DaemonRequest, DaemonResponse,
};
use gshell_core::oci_pull::pull_and_extract_oci_base;
use gshell_core::policy::PolicyManifest;
use gshell_core::telemetry::TelemetryHandle;
use gshell_core::tools::{
    normalize_guest_arch, stage_host_overlays, verify_linux_elf_arch, ToolsManifest,
};
use serde_json::json;
use std::env;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};

/// Runs `gshell`, flushing buffered OpenTelemetry signals before process exit.
///
/// Maps any command error to stderr and a non-zero exit code.
fn main() {
    let telemetry = TelemetryHandle::init("gshell");
    let code = match dispatch(&telemetry) {
        Ok(c) => c,
        Err(err) => {
            eprintln!("gshell error: {err}");
            1
        }
    };
    telemetry.flush_otlp();
    process::exit(code);
}

/// Parses CLI arguments and executes the requested `gshell` subcommand.
///
/// Returns the intended process exit code on completion.
fn dispatch(telemetry: &TelemetryHandle) -> Result<i32, String> {
    let cmd = parse_cli(env::args().skip(1))?;
    match cmd {
        CliCommand::Run(opts) => runner::execute_run(opts, telemetry),
        CliCommand::Ps { json } => cmd_ps(json),
        CliCommand::Stop { sandbox_id } => cmd_stop(&sandbox_id),
        CliCommand::Clean {
            max_age_hours,
            all,
            json,
        } => cmd_clean(max_age_hours, all, json),
        CliCommand::Logs {
            sandbox,
            limit,
            json,
        } => cmd_logs(sandbox, limit, json),
        CliCommand::PolicyLint { policy_path, json } => cmd_policy_lint(&policy_path, json),
        CliCommand::Tools(sub) => cmd_tools(sub),
        CliCommand::Rootfs(sub) => cmd_rootfs(sub),
        CliCommand::Daemon(action) => cmd_daemon(action),
        CliCommand::Doctor { json } => cmd_doctor(json),
        CliCommand::Healthcheck => cmd_healthcheck(),
    }
}

/// Lists sandboxes registered with `gshelld` (`gshell ps`).
///
/// Formats either a concise status table or raw JSON records.
fn cmd_ps(json_out: bool) -> Result<i32, String> {
    let sock = default_control_socket_path();
    match send_daemon_request(&sock, &DaemonRequest::ListSandboxes)? {
        DaemonResponse::SandboxList { sandboxes } => {
            if json_out {
                let text = serde_json::to_string_pretty(&sandboxes)
                    .map_err(|e| format!("failed serializing sandbox list: {e}"))?;
                println!("{text}");
            } else if sandboxes.is_empty() {
                println!("No sandboxes registered.");
            } else {
                println!(
                    "{:<16} {:<16} {:<10} {:<8} {}",
                    "SANDBOX_ID", "NAME", "STATUS", "PID", "WORKDIR"
                );
                for sb in sandboxes {
                    let pid_str = sb
                        .pid
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| "-".to_string());
                    println!(
                        "{:<16} {:<16} {:<10} {:<8} {}",
                        sb.sandbox_id,
                        sb.name.as_deref().unwrap_or("-"),
                        sb.status,
                        pid_str,
                        sb.workdir
                    );
                }
            }
            Ok(0)
        }
        DaemonResponse::Error { message } => Err(message),
        other => Err(format!("unexpected response from gshelld: {other:?}")),
    }
}

/// Stops a running sandbox via `DaemonRequest::StopSandbox`.
///
/// Terminates the sandbox PID and shuts down its egress proxy.
fn cmd_stop(sandbox_id: &str) -> Result<i32, String> {
    let sock = default_control_socket_path();
    match send_daemon_request(
        &sock,
        &DaemonRequest::StopSandbox {
            sandbox_id: sandbox_id.to_string(),
        },
    )? {
        DaemonResponse::Ok { message } => {
            println!("{message}");
            Ok(0)
        }
        DaemonResponse::Error { message } => Err(message),
        other => Err(format!("unexpected response from gshelld: {other:?}")),
    }
}

/// Triggers stale sandbox reaping on `gshelld` (`gshell clean`).
///
/// Reports examined, cleaned, and skipped counts in text or JSON.
fn cmd_clean(max_age_hours: u64, all: bool, json_out: bool) -> Result<i32, String> {
    let sock = default_control_socket_path();
    match send_daemon_request(
        &sock,
        &DaemonRequest::CleanSandboxes {
            max_age_secs: max_age_hours.saturating_mul(3600),
            all,
        },
    )? {
        DaemonResponse::CleanReport {
            examined,
            cleaned,
            skipped,
        } => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "examined": examined,
                        "cleaned": cleaned,
                        "skipped": skipped,
                    }))
                    .map_err(|e| format!("failed serializing clean report: {e}"))?
                );
            } else {
                println!("examined={examined} cleaned={cleaned} skipped={skipped}");
            }
            Ok(0)
        }
        DaemonResponse::Error { message } => Err(message),
        other => Err(format!("unexpected response from gshelld: {other:?}")),
    }
}

/// Fetches recent egress proxy audit events from `gshelld` (`gshell logs`).
///
/// Supports filtering by sandbox ID and limiting returned entries.
fn cmd_logs(sandbox_id: Option<String>, limit: usize, json_out: bool) -> Result<i32, String> {
    let sock = default_control_socket_path();
    match send_daemon_request(&sock, &DaemonRequest::GetAuditEvents { sandbox_id, limit })? {
        DaemonResponse::AuditList { events } => {
            if json_out {
                let text = serde_json::to_string_pretty(&events)
                    .map_err(|e| format!("failed serializing audit events: {e}"))?;
                println!("{text}");
            } else if events.is_empty() {
                println!("No audit events recorded.");
            } else {
                for ev in events {
                    let line = serde_json::to_string(&ev)
                        .map_err(|e| format!("failed serializing audit event: {e}"))?;
                    println!("{line}");
                }
            }
            Ok(0)
        }
        DaemonResponse::Error { message } => Err(message),
        other => Err(format!("unexpected response from gshelld: {other:?}")),
    }
}

/// Validates an OpenShell policy YAML manifest (`gshell policy lint`).
///
/// Exits non-zero when parsing or semantic validation fails.
fn cmd_policy_lint(policy_path: &Path, json_out: bool) -> Result<i32, String> {
    let policy = PolicyManifest::from_yaml_file(policy_path)
        .map_err(|e| format!("failed to parse {}: {e}", policy_path.display()))?;
    match policy.validate() {
        Ok(warnings) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "valid": true,
                        "path": policy_path,
                        "warnings": warnings,
                    }))
                    .map_err(|e| format!("failed serializing lint result: {e}"))?
                );
            } else {
                println!("Policy valid: {}", policy_path.display());
                for w in &warnings {
                    println!("  warning: {w}");
                }
            }
            Ok(0)
        }
        Err(errors) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "valid": false,
                        "path": policy_path,
                        "errors": errors,
                    }))
                    .map_err(|e| format!("failed serializing lint errors: {e}"))?
                );
            } else {
                eprintln!("Policy invalid: {}", policy_path.display());
                for err in &errors {
                    eprintln!("  error: {err}");
                }
            }
            Ok(1)
        }
    }
}

/// Executes `gshell tools <list|verify|sync|install>`.
///
/// Validates `tools.yaml` before listing, verifying ELF archs, staging host
/// overlays, or rendering/running provisioning scripts.
fn cmd_tools(sub: ToolsCommand) -> Result<i32, String> {
    match sub {
        ToolsCommand::List { manifest } => {
            let tm = load_valid_tools_manifest(&manifest)?;
            println!(
                "Base image: {}/{}:{}@{}",
                tm.base_image.registry,
                tm.base_image.repository,
                tm.base_image.tag,
                tm.base_image.digest
            );
            println!("apt ({}): {}", tm.apt.len(), tm.apt.join(", "));
            println!("pip ({}): {}", tm.pip.len(), tm.pip.join(", "));
            println!("npm ({}): {}", tm.npm.len(), tm.npm.join(", "));
            println!("binaries ({}):", tm.binaries.len());
            for bin in &tm.binaries {
                println!(
                    "  - {} {} -> {} ({})",
                    bin.name, bin.version, bin.install_path, bin.archive
                );
            }
            println!("wrapper_scripts ({}):", tm.wrapper_scripts.len());
            for ws in &tm.wrapper_scripts {
                println!("  - {} -> {} (mode {})", ws.name, ws.install_path, ws.mode);
            }
            println!("host_overlays ({}):", tm.host_overlays.len());
            for ov in &tm.host_overlays {
                println!(
                    "  - {} -> {} (required={})",
                    ov.name, ov.install_path, ov.required
                );
            }
            Ok(0)
        }
        ToolsCommand::Verify {
            manifest,
            rootfs,
            arch,
        } => {
            let tm = load_valid_tools_manifest(&manifest)?;
            let norm_arch = normalize_guest_arch(&arch)?;
            if !rootfs.is_dir() {
                return Err(format!("rootfs directory not found: {}", rootfs.display()));
            }
            let mut failures: Vec<String> = Vec::new();
            for bin in &tm.binaries {
                let rel = bin.install_path.trim_start_matches('/');
                let target = rootfs.join(rel);
                match verify_linux_elf_arch(&target, norm_arch) {
                    Ok(true) => println!("OK   {} ({})", bin.name, target.display()),
                    Ok(false) => failures.push(format!(
                        "{}: {} ELF arch does not match {norm_arch}",
                        bin.name,
                        target.display()
                    )),
                    Err(err) => failures.push(format!("{}: {err}", bin.name)),
                }
            }
            for ov in &tm.host_overlays {
                let rel = ov.install_path.trim_start_matches('/');
                let target = rootfs.join(rel);
                if !target.exists() {
                    if ov.required {
                        failures.push(format!(
                            "required overlay {} missing at {}",
                            ov.name,
                            target.display()
                        ));
                    }
                    continue;
                }
                match verify_linux_elf_arch(&target, norm_arch) {
                    Ok(true) => println!("OK   overlay {} ({})", ov.name, target.display()),
                    Ok(false) => failures.push(format!(
                        "overlay {}: {} ELF arch does not match {norm_arch}",
                        ov.name,
                        target.display()
                    )),
                    Err(err) => failures.push(format!("overlay {}: {err}", ov.name)),
                }
            }
            if failures.is_empty() {
                Ok(0)
            } else {
                for f in &failures {
                    eprintln!("FAIL {f}");
                }
                Ok(1)
            }
        }
        ToolsCommand::Sync {
            manifest,
            rootfs,
            arch,
        } => {
            let tm = load_valid_tools_manifest(&manifest)?;
            let norm_arch = normalize_guest_arch(&arch)?;
            let search_dirs = host_search_dirs();
            let staged = stage_host_overlays(&tm, &rootfs, norm_arch, &search_dirs)?;
            if staged.is_empty() {
                println!("No matching host overlays staged into {}", rootfs.display());
            } else {
                for path in staged {
                    println!("staged: {path}");
                }
            }
            Ok(0)
        }
        ToolsCommand::Install {
            tool,
            manifest,
            rootfs,
            arch,
            dry_run,
        } => {
            let tm = load_valid_tools_manifest(&manifest)?;
            let norm_arch = normalize_guest_arch(&arch)?;
            let script = tm.render_provision_script(norm_arch, tool.as_deref())?;
            if dry_run {
                print!("{script}");
                return Ok(0);
            }
            run_provision_script(&rootfs, &script)?;
            println!("Provisioning complete in {}", rootfs.display());
            Ok(0)
        }
    }
}

/// Executes `gshell rootfs <pull|build>`.
///
/// Supports `--dry-run` inspection as well as live OCI extraction and tool
/// provisioning.
fn cmd_rootfs(sub: RootfsCommand) -> Result<i32, String> {
    match sub {
        RootfsCommand::Pull {
            manifest,
            rootfs,
            arch,
            dry_run,
        } => {
            let tm = load_valid_tools_manifest(&manifest)?;
            let norm_arch = normalize_guest_arch(&arch)?;
            let cache_dir = default_oci_cache_dir();
            if dry_run {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "action": "rootfs pull",
                        "registry": tm.base_image.registry,
                        "repository": tm.base_image.repository,
                        "tag": tm.base_image.tag,
                        "digest": tm.base_image.digest,
                        "arch": norm_arch,
                        "cache_dir": cache_dir,
                        "dest_rootfs": rootfs,
                    }))
                    .map_err(|e| format!("failed serializing pull plan: {e}"))?
                );
                return Ok(0);
            }
            let layers = pull_and_extract_oci_base(&tm.base_image, norm_arch, &cache_dir, &rootfs)?;
            println!(
                "Extracted {} layer(s) into {}",
                layers.len(),
                rootfs.display()
            );
            Ok(0)
        }
        RootfsCommand::Build {
            manifest,
            rootfs,
            arch,
            dry_run,
        } => {
            let tm = load_valid_tools_manifest(&manifest)?;
            let norm_arch = normalize_guest_arch(&arch)?;
            let cache_dir = default_oci_cache_dir();
            let script = tm.render_provision_script(norm_arch, None)?;
            if dry_run {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "action": "rootfs build",
                        "base_image": format!(
                            "{}/{}:{}@{}",
                            tm.base_image.registry,
                            tm.base_image.repository,
                            tm.base_image.tag,
                            tm.base_image.digest
                        ),
                        "arch": norm_arch,
                        "cache_dir": cache_dir,
                        "dest_rootfs": rootfs,
                        "provision_script": script,
                    }))
                    .map_err(|e| format!("failed serializing build plan: {e}"))?
                );
                return Ok(0);
            }
            let layers = pull_and_extract_oci_base(&tm.base_image, norm_arch, &cache_dir, &rootfs)?;
            let search_dirs = host_search_dirs();
            let staged = stage_host_overlays(&tm, &rootfs, norm_arch, &search_dirs)?;
            run_provision_script(&rootfs, &script)?;
            println!(
                "Built rootfs at {} ({} layers, {} overlays staged)",
                rootfs.display(),
                layers.len(),
                staged.len()
            );
            Ok(0)
        }
    }
}

/// Manages `gshelld` start, stop, and status commands.
///
/// Communicates over `default_control_socket_path()`.
fn cmd_daemon(action: DaemonAction) -> Result<i32, String> {
    let sock = default_control_socket_path();
    match action {
        DaemonAction::Start => {
            runner::ensure_daemon_running(&sock)?;
            println!("gshelld running on {}", sock.display());
            Ok(0)
        }
        DaemonAction::Stop => match send_daemon_request(&sock, &DaemonRequest::Shutdown)? {
            DaemonResponse::Ok { message } => {
                println!("{message}");
                Ok(0)
            }
            DaemonResponse::Error { message } => Err(message),
            other => Err(format!("unexpected response from gshelld: {other:?}")),
        },
        DaemonAction::Status => match send_daemon_request(&sock, &DaemonRequest::Ping) {
            Ok(DaemonResponse::Pong {
                version,
                pid,
                active_sandboxes,
            }) => {
                println!(
                    "gshelld running: pid={pid} version={version} active_sandboxes={active_sandboxes} socket={}",
                    sock.display()
                );
                Ok(0)
            }
            Ok(other) => Err(format!("unexpected response from gshelld: {other:?}")),
            Err(err) => {
                eprintln!("gshelld not running ({}): {err}", sock.display());
                Ok(1)
            }
        },
    }
}

/// Checks host runtime dependencies, manifests, rootfs, and daemon reachability.
///
/// Exits non-zero when required platform isolation binaries are unavailable.
fn cmd_doctor(json_out: bool) -> Result<i32, String> {
    let policy_path = default_policy_path();
    let tools_path = default_tools_manifest_path();
    let rootfs_dir = default_rootfs_dir();
    let sock_path = default_control_socket_path();

    let runtime_bin_name = if cfg!(target_os = "macos") {
        "sentrydarwin"
    } else {
        "runsc"
    };
    let runtime_found = find_executable_on_path(runtime_bin_name);
    let gshelld_path = find_companion_binary("gshelld");
    let gshelld_exists = gshelld_path.is_file() || find_executable_on_path("gshelld").is_some();
    let guest_path = find_companion_binary("gshell-guest");
    let guest_exists = guest_path.is_file() || find_executable_on_path("gshell-guest").is_some();
    let daemon_ping = matches!(
        send_daemon_request(&sock_path, &DaemonRequest::Ping),
        Ok(DaemonResponse::Pong { .. })
    );

    let unshare_found = find_executable_on_path("unshare").is_some();
    let systemd_run_found = find_executable_on_path("systemd-run").is_some();
    let sandbox_exec_found = find_executable_on_path("sandbox-exec").is_some();

    let ready = runtime_found.is_some()
        && (!cfg!(target_os = "macos") || sandbox_exec_found)
        && policy_path.is_file()
        && rootfs_dir.is_dir();

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "os": env::consts::OS,
                "arch": env::consts::ARCH,
                "runtime_binary": runtime_bin_name,
                "runtime_found": runtime_found,
                "unshare_found": unshare_found,
                "systemd_run_found": systemd_run_found,
                "sandbox_exec_found": sandbox_exec_found,
                "gshelld_available": gshelld_exists,
                "gshell_guest_available": guest_exists,
                "daemon_reachable": daemon_ping,
                "policy_path": policy_path,
                "policy_exists": policy_path.is_file(),
                "tools_manifest": tools_path,
                "tools_exists": tools_path.is_file(),
                "rootfs_dir": rootfs_dir,
                "rootfs_exists": rootfs_dir.is_dir(),
                "ready": ready,
            }))
            .map_err(|e| format!("failed serializing doctor output: {e}"))?
        );
    } else {
        println!("OS/Arch:        {}/{}", env::consts::OS, env::consts::ARCH);
        println!(
            "Runtime ({}): {}",
            runtime_bin_name,
            runtime_found
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "MISSING (run scripts/setup-gshell.sh)".to_string())
        );
        if cfg!(target_os = "linux") {
            println!("unshare:        {}", yes_no(unshare_found));
            println!("systemd-run:    {}", yes_no(systemd_run_found));
        } else if cfg!(target_os = "macos") {
            println!("sandbox-exec:   {}", yes_no(sandbox_exec_found));
        }
        println!("gshelld:        {}", yes_no(gshelld_exists));
        println!("gshell-guest:   {}", yes_no(guest_exists));
        println!("daemon ping:    {}", yes_no(daemon_ping));
        println!(
            "policy:         {} ({})",
            policy_path.display(),
            yes_no(policy_path.is_file())
        );
        println!(
            "tools.yaml:     {} ({})",
            tools_path.display(),
            yes_no(tools_path.is_file())
        );
        println!(
            "rootfs:         {} ({})",
            rootfs_dir.display(),
            yes_no(rootfs_dir.is_dir())
        );
    }

    Ok(if ready { 0 } else { 1 })
}

/// Probes `gshelld` over the control UDS and exits 0 only on `Pong`.
///
/// Intended for service supervision and pre-commit smoke checks.
fn cmd_healthcheck() -> Result<i32, String> {
    let sock = default_control_socket_path();
    match send_daemon_request(&sock, &DaemonRequest::Ping) {
        Ok(DaemonResponse::Pong {
            version,
            pid,
            active_sandboxes,
        }) => {
            println!("healthy: pid={pid} version={version} active_sandboxes={active_sandboxes}");
            Ok(0)
        }
        Ok(other) => Err(format!("unexpected healthcheck response: {other:?}")),
        Err(err) => Err(format!("healthcheck failed ({}): {err}", sock.display())),
    }
}

/// Loads and validates a `tools.yaml` manifest, failing loudly on any schema errors.
///
/// Shared by `gshell tools` and `gshell rootfs` subcommands.
fn load_valid_tools_manifest(path: &Path) -> Result<ToolsManifest, String> {
    let tm = ToolsManifest::from_yaml_file(path)
        .map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
    if let Err(errs) = tm.validate() {
        return Err(format!(
            "invalid tools manifest {}: {}",
            path.display(),
            errs.join("; ")
        ));
    }
    Ok(tm)
}

/// Collects host directories searched when staging ELF overlays into the rootfs.
///
/// Includes the directory of the running `gshell` binary plus all `PATH` entries.
fn host_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            dirs.push(parent.to_path_buf());
        }
    }
    if let Some(path_env) = env::var_os("PATH") {
        dirs.extend(env::split_paths(&path_env));
    }
    dirs
}

/// Executes a rendered provisioning shell script against `rootfs` via `/bin/sh -eu`.
///
/// Fails loudly if `rootfs` does not exist or the provisioning script exits non-zero.
fn run_provision_script(rootfs: &Path, script: &str) -> Result<(), String> {
    if !rootfs.is_dir() {
        return Err(format!(
            "rootfs directory does not exist: {}",
            rootfs.display()
        ));
    }
    let mut child = Command::new("/bin/sh")
        .arg("-eu")
        .env("ROOTFS", rootfs)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|e| format!("failed to spawn /bin/sh for provisioning: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(script.as_bytes())
            .map_err(|e| format!("failed writing provisioning script to /bin/sh: {e}"))?;
    }
    let status = child
        .wait()
        .map_err(|e| format!("failed waiting on provisioning script: {e}"))?;
    if !status.success() {
        return Err(format!("provisioning script exited with status {status}"));
    }
    Ok(())
}

/// Formats a boolean availability check as `"ok"` or `"missing"`.
///
/// Used by `gshell doctor` human-readable diagnostics.
fn yes_no(val: bool) -> &'static str {
    if val {
        "ok"
    } else {
        "missing"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{parse_agent_dot_spec, parse_mount_spec};

    #[test]
    fn test_cli_parse_run_and_mounts() {
        let cmd = parse_cli(
            [
                "run",
                "--policy",
                "/tmp/p.yaml",
                "--workdir",
                "/tmp/repo",
                "--agent-dot",
                "/tmp/dot:/workspace/.dot",
                "--mount",
                "/tmp/ro:/data:ro",
                "--standalone",
                "--dry-run",
                "--",
                "claude",
                "--help",
            ]
            .into_iter()
            .map(String::from),
        )
        .expect("parse run");

        match cmd {
            CliCommand::Run(opts) => {
                assert_eq!(opts.policy_path, PathBuf::from("/tmp/p.yaml"));
                assert_eq!(opts.workdir, PathBuf::from("/tmp/repo"));
                assert_eq!(
                    opts.agent_dot,
                    Some((PathBuf::from("/tmp/dot"), "/workspace/.dot".to_string()))
                );
                assert_eq!(opts.mounts.len(), 1);
                assert!(opts.mounts[0].read_only);
                assert!(opts.standalone);
                assert!(opts.dry_run);
                assert_eq!(opts.command, vec!["claude", "--help"]);
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn test_parse_mount_and_agent_dot_validation() {
        let m = parse_mount_spec("/host/a:/guest/a").expect("default rw");
        assert!(!m.read_only);
        assert!(parse_mount_spec("/host/a:/guest/a:bad").is_err());
        assert!(parse_agent_dot_spec("no_colon").is_err());
    }

    #[test]
    fn test_parse_other_subcommands() {
        assert_eq!(
            parse_cli(["ps", "--json"].into_iter().map(String::from)).expect("ps"),
            CliCommand::Ps { json: true }
        );
        assert_eq!(
            parse_cli(["stop", "gs-123"].into_iter().map(String::from)).expect("stop"),
            CliCommand::Stop {
                sandbox_id: "gs-123".to_string()
            }
        );
        assert_eq!(
            parse_cli(
                ["clean", "--max-age-hours", "12", "--all"]
                    .into_iter()
                    .map(String::from)
            )
            .expect("clean"),
            CliCommand::Clean {
                max_age_hours: 12,
                all: true,
                json: false,
            }
        );
        assert_eq!(
            parse_cli(["healthcheck"].into_iter().map(String::from)).expect("healthcheck"),
            CliCommand::Healthcheck
        );
    }
}
