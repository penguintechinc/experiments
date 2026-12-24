//! Entrypoint for the `gshell` sandbox CLI.
//!
//! Dispatches `run`, `ps`, `stop`, `clean`, `logs`, `policy lint`, `tools`,
//! `rootfs`, `daemon`, `doctor`, and `healthcheck` with OTel flushing on exit.

mod cli;
mod runner;
mod tty;
mod userns;

use cli::{
    default_agents_dir, default_oci_cache_dir, default_policy_path, default_rootfs_dir,
    default_tools_manifest_path, find_companion_binary, find_executable_on_path, parse_cli,
    resolve_effective_overlays, CliCommand, DaemonAction, RootfsCommand, ToolsCommand,
};
use gshell_core::agent::{AgentKind, GUEST_AGENT_MOUNT_DIR};
use gshell_core::flags::FeatureFlags;
use gshell_core::host_rootfs::{discover_host_agents, resolve_rootfs_mode, EffectiveRootfsMode};
use gshell_core::ipc::{
    default_control_socket_path, send_daemon_request, DaemonRequest, DaemonResponse, OrcaLabels,
};
use gshell_core::layering::LayerKind;
use gshell_core::oci_pull::pull_and_extract_oci_base;
use gshell_core::peer_cred::write_secret_file_0600;
use gshell_core::policy::PolicyManifest;
use gshell_core::telemetry::TelemetryHandle;
use gshell_core::tools::{
    normalize_guest_arch, stage_agent_host_overlays, stage_host_overlays, verify_linux_elf_arch,
    ToolsManifest,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::env;
use std::path::{Path, PathBuf};
use std::process;

/// Runs `gshell`, flushing buffered OpenTelemetry signals before process exit.
///
/// Maps any command error to stderr and a non-zero exit code.
fn main() {
    let raw_args: Vec<String> = env::args().skip(1).collect();
    let default_sev = if cli::args_request_debug(&raw_args) {
        gshell_core::telemetry::SEVERITY_DEBUG
    } else {
        gshell_core::telemetry::SEVERITY_ERROR
    };
    let telemetry = TelemetryHandle::init_with_stderr_severity("gshell", default_sev);
    let code = match dispatch(&telemetry, raw_args) {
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
fn dispatch(telemetry: &TelemetryHandle, raw_args: Vec<String>) -> Result<i32, String> {
    let cmd = parse_cli(raw_args)?;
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
        CliCommand::PolicyLint {
            policy_path,
            policy_overlays,
            no_overlays,
            json,
        } => cmd_policy_lint(&policy_path, &policy_overlays, no_overlays, json),
        CliCommand::Tools(sub) => cmd_tools(sub),
        CliCommand::Rootfs(sub) => cmd_rootfs(sub),
        CliCommand::Daemon(action) => cmd_daemon(action),
        CliCommand::Doctor { json } => cmd_doctor(json),
        CliCommand::Healthcheck => cmd_healthcheck(),
        CliCommand::SandboxRegister {
            policy_path,
            policy_overlays,
            no_overlays,
            workdir,
            name,
            secret_file,
            agent,
            json,
        } => cmd_sandbox_register(
            &policy_path,
            &policy_overlays,
            no_overlays,
            &workdir,
            name,
            &secret_file,
            agent,
            json,
        ),
        CliCommand::InternalExecRunsc {
            landlock_plan,
            runsc_bin,
            runsc_args,
        } => cmd_internal_exec_runsc(landlock_plan.as_deref(), &runsc_bin, &runsc_args),
    }
}

/// Enters rootless userns, applies Landlock, and `execv`s `runsc` inside a systemd scope.
#[cfg(target_os = "linux")]
fn cmd_internal_exec_runsc(
    landlock_plan_path: Option<&Path>,
    runsc_bin: &Path,
    runsc_args: &[String],
) -> Result<i32, String> {
    use gshell_core::landlock::{
        enforce_ruleset_fd_pre_exec, prepare_landlock_for_linux_runsc, LandlockPlan,
        PreparedLandlock,
    };
    use std::os::unix::process::CommandExt;
    use std::process::Command;

    let prepared_ll = if let Some(plan_path) = landlock_plan_path {
        let raw = std::fs::read_to_string(plan_path)
            .map_err(|e| format!("failed to read landlock plan {}: {e}", plan_path.display()))?;
        let plan: LandlockPlan = serde_json::from_str(&raw)
            .map_err(|e| format!("failed to parse landlock plan {}: {e}", plan_path.display()))?;
        Some(prepare_landlock_for_linux_runsc(&plan)?)
    } else {
        None
    };

    let uid = unsafe { libc::geteuid() };
    let gid = unsafe { libc::getegid() };
    if uid != 0 {
        if let Err(err) = unsafe { userns::enter_rootless_userns_pre_exec(uid, gid) } {
            let install_dir = runsc_bin
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("/usr/local/bin"));
            if userns::apparmor_restricts_userns() {
                return Err(format!(
                    "rootless user namespace setup failed ({err})\n{}",
                    userns::apparmor_remediation_hint(&install_dir)
                ));
            }
            return Err(format!("rootless user namespace setup failed ({err})"));
        }
    }

    if let Some(PreparedLandlock::Ready(ref ruleset)) = prepared_ll {
        unsafe { enforce_ruleset_fd_pre_exec(ruleset.raw_fd()) }
            .map_err(|e| format!("failed to enforce Landlock ruleset: {e}"))?;
    }

    let err = Command::new(runsc_bin).args(runsc_args).exec();
    drop(prepared_ll);
    Err(format!("failed to exec {}: {err}", runsc_bin.display()))
}

/// Rejects Linux-only `__exec-runsc` on non-Linux hosts.
#[cfg(not(target_os = "linux"))]
fn cmd_internal_exec_runsc(
    _landlock_plan_path: Option<&Path>,
    _runsc_bin: &Path,
    _runsc_args: &[String],
) -> Result<i32, String> {
    Err("__exec-runsc is only supported on Linux".to_string())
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
                    "{:<16} {:<10} {:<16} {:<10} {:<8} {}",
                    "SANDBOX_ID", "AGENT", "NAME", "STATUS", "PID", "WORKDIR"
                );
                for sb in sandboxes {
                    let pid_str = sb
                        .pid
                        .map(|p| p.to_string())
                        .unwrap_or_else(|| "-".to_string());
                    println!(
                        "{:<16} {:<10} {:<16} {:<10} {:<8} {}",
                        sb.sandbox_id,
                        sb.agent.as_deref().unwrap_or("-"),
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
fn cmd_policy_lint(
    policy_path: &Path,
    policy_overlays: &[PathBuf],
    no_overlays: bool,
    json_out: bool,
) -> Result<i32, String> {
    let effective_overlays =
        resolve_effective_overlays(policy_path, LayerKind::Policy, policy_overlays, no_overlays)?;
    let policy = PolicyManifest::load_with_overlays(policy_path, &effective_overlays)
        .map_err(|e| format!("failed to parse {}: {e}", policy_path.display()))?;
    match policy.validate() {
        Ok(warnings) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "valid": true,
                        "path": policy_path,
                        "overlays": effective_overlays,
                        "warnings": warnings,
                    }))
                    .map_err(|e| format!("failed serializing lint result: {e}"))?
                );
            } else {
                println!("Policy valid: {}", policy_path.display());
                for ov in &effective_overlays {
                    println!("  overlay: {}", ov.display());
                }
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
                        "overlays": effective_overlays,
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
        ToolsCommand::List {
            manifest,
            overlays,
            no_overlays,
        } => {
            let effective_overlays =
                resolve_effective_overlays(&manifest, LayerKind::Tools, &overlays, no_overlays)?;
            let tm = load_valid_tools_manifest(&manifest, &effective_overlays)?;
            if !effective_overlays.is_empty() {
                println!("Overlays ({}):", effective_overlays.len());
                for ov in &effective_overlays {
                    println!("  - {}", ov.display());
                }
            }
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
            println!("agents ({}):", tm.agents.len());
            for (agent_name, spec) in &tm.agents {
                println!(
                    "  - {}: npm={} binaries={} host_overlays={}",
                    agent_name,
                    spec.npm.len(),
                    spec.binaries.len(),
                    spec.host_overlays.len()
                );
            }
            Ok(0)
        }
        ToolsCommand::Verify {
            manifest,
            overlays,
            no_overlays,
            rootfs,
            arch,
            agents,
            agents_dir,
        } => {
            let effective_overlays =
                resolve_effective_overlays(&manifest, LayerKind::Tools, &overlays, no_overlays)?;
            let tm = load_valid_tools_manifest(&manifest, &effective_overlays)?;
            let norm_arch = normalize_guest_arch(&arch)?;
            let _ = tm.render_provision_script(norm_arch, None)?;
            let selected_agents = select_manifest_agents(&tm, &agents);
            for agent in &selected_agents {
                let _ = tm.render_agent_provision_script(*agent, norm_arch)?;
            }
            let Some(rootfs) = rootfs else {
                println!(
                    "Tools manifest valid: {} (arch={}, binaries={}, overlays={}, agents={})",
                    manifest.display(),
                    norm_arch,
                    tm.binaries.len(),
                    tm.host_overlays.len(),
                    tm.agents.len()
                );
                return Ok(0);
            };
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
            for agent in &selected_agents {
                let Some(spec) = tm.agents.get(agent.as_str()) else {
                    continue;
                };
                let stage_dir = agents_dir.join(agent.as_str());
                if !stage_dir.is_dir() {
                    continue;
                }
                for ov in &spec.host_overlays {
                    let target = stage_dir.join(ov.install_path.trim_start_matches('/'));
                    if !target.exists() {
                        if ov.required {
                            failures.push(format!(
                                "required agent '{}' overlay {} missing at {}",
                                agent.as_str(),
                                ov.name,
                                target.display()
                            ));
                        }
                        continue;
                    }
                    match verify_linux_elf_arch(&target, norm_arch) {
                        Ok(true) => println!(
                            "OK   agent {} overlay {} ({})",
                            agent.as_str(),
                            ov.name,
                            target.display()
                        ),
                        Ok(false) => failures.push(format!(
                            "agent {} overlay {}: {} ELF arch does not match {norm_arch}",
                            agent.as_str(),
                            ov.name,
                            target.display()
                        )),
                        Err(err) => failures.push(format!(
                            "agent {} overlay {}: {err}",
                            agent.as_str(),
                            ov.name
                        )),
                    }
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
            overlays,
            no_overlays,
            rootfs,
            arch,
            agents,
            agents_dir,
        } => {
            let effective_overlays =
                resolve_effective_overlays(&manifest, LayerKind::Tools, &overlays, no_overlays)?;
            let tm = load_valid_tools_manifest(&manifest, &effective_overlays)?;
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
            for agent in select_manifest_agents(&tm, &agents) {
                let stage_dir = agents_dir.join(agent.as_str());
                let agent_staged =
                    stage_agent_host_overlays(&tm, agent, &stage_dir, norm_arch, &search_dirs)?;
                for path in agent_staged {
                    println!("staged ({}): {path}", agent.as_str());
                }
            }
            Ok(0)
        }
        ToolsCommand::Install {
            tool,
            manifest,
            overlays,
            no_overlays,
            rootfs,
            arch,
            agents,
            agents_dir,
            dry_run,
        } => {
            let effective_overlays =
                resolve_effective_overlays(&manifest, LayerKind::Tools, &overlays, no_overlays)?;
            let tm = load_valid_tools_manifest(&manifest, &effective_overlays)?;
            let norm_arch = normalize_guest_arch(&arch)?;
            if agents.len() == 1 && tool.is_none() {
                let agent = agents[0];
                let Some(script) = tm.render_agent_provision_script(agent, norm_arch)? else {
                    println!(
                        "No npm/binary provisioning script declared for agent '{}'.",
                        agent.as_str()
                    );
                    return Ok(0);
                };
                if dry_run {
                    print!("{script}");
                    return Ok(0);
                }
                let _ = stage_agent_atomic(&tm, agent, &rootfs, &agents_dir, norm_arch, None)?;
                println!(
                    "Provisioned agent '{}' in {}",
                    agent.as_str(),
                    agents_dir.join(agent.as_str()).display()
                );
                return Ok(0);
            }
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
            overlays,
            no_overlays,
            rootfs,
            arch,
            dry_run,
        } => {
            let effective_overlays =
                resolve_effective_overlays(&manifest, LayerKind::Tools, &overlays, no_overlays)?;
            let tm = load_valid_tools_manifest(&manifest, &effective_overlays)?;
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
            overlays,
            no_overlays,
            rootfs,
            arch,
            agents,
            agents_dir,
            dry_run,
        } => {
            let effective_overlays =
                resolve_effective_overlays(&manifest, LayerKind::Tools, &overlays, no_overlays)?;
            let tm = load_valid_tools_manifest(&manifest, &effective_overlays)?;
            let norm_arch = normalize_guest_arch(&arch)?;
            let cache_dir = default_oci_cache_dir();
            let script = tm.render_provision_script(norm_arch, None)?;
            let selected_agents = select_manifest_agents(&tm, &agents);
            let mut agent_scripts = serde_json::Map::new();
            for agent in &selected_agents {
                if let Some(a_script) = tm.render_agent_provision_script(*agent, norm_arch)? {
                    agent_scripts.insert(agent.as_str().to_string(), json!(a_script));
                }
            }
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
                        "agents_dir": agents_dir,
                        "agents": selected_agents.iter().map(|a| a.as_str()).collect::<Vec<_>>(),
                        "provision_script": script,
                        "agent_provision_scripts": agent_scripts,
                    }))
                    .map_err(|e| format!("failed serializing build plan: {e}"))?
                );
                return Ok(0);
            }
            let layers = pull_and_extract_oci_base(&tm.base_image, norm_arch, &cache_dir, &rootfs)?;
            let search_dirs = host_search_dirs();
            let staged = stage_host_overlays(&tm, &rootfs, norm_arch, &search_dirs)?;
            run_provision_script(&rootfs, &script)?;
            let mut agents_staged = 0usize;
            let mut agent_overlays_staged = 0usize;
            for agent in &selected_agents {
                if !tm.agents.contains_key(agent.as_str()) {
                    continue;
                }
                agent_overlays_staged += stage_agent_atomic(
                    &tm,
                    *agent,
                    &rootfs,
                    &agents_dir,
                    norm_arch,
                    Some(&search_dirs),
                )?;
                agents_staged += 1;
            }
            println!(
                "Built rootfs at {} ({} layers, {} base overlays, {} agents staged, {} agent overlays)",
                rootfs.display(),
                layers.len(),
                staged.len(),
                agents_staged,
                agent_overlays_staged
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
                exe_path,
            }) => {
                if let Some(exe) = exe_path {
                    println!(
                        "gshelld running: pid={pid} version={version} active_sandboxes={active_sandboxes} exe={exe} socket={}",
                        sock.display()
                    );
                } else {
                    println!(
                        "gshelld running: pid={pid} version={version} active_sandboxes={active_sandboxes} socket={}",
                        sock.display()
                    );
                }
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
    let policy_overlays =
        resolve_effective_overlays(&policy_path, LayerKind::Policy, &[], false).unwrap_or_default();
    let tools_overlays =
        resolve_effective_overlays(&tools_path, LayerKind::Tools, &[], false).unwrap_or_default();
    let rootfs_dir = default_rootfs_dir();
    let agents_dir = default_agents_dir();
    let sock_path = default_control_socket_path();

    let runtime_bin_name = if cfg!(target_os = "macos") {
        "sentrydarwin"
    } else {
        "runsc"
    };
    let companion_runtime = find_companion_binary(runtime_bin_name);
    let runtime_found = if companion_runtime.is_file() {
        Some(companion_runtime)
    } else {
        find_executable_on_path(runtime_bin_name)
    };
    let gshelld_path = find_companion_binary("gshelld");
    let gshelld_exists = gshelld_path.is_file() || find_executable_on_path("gshelld").is_some();
    let guest_path = find_companion_binary("gshell-guest");
    let guest_exists = guest_path.is_file() || find_executable_on_path("gshell-guest").is_some();
    let (daemon_ping, daemon_pid, daemon_exe) =
        match send_daemon_request(&sock_path, &DaemonRequest::Ping) {
            Ok(DaemonResponse::Pong { pid, exe_path, .. }) => (true, Some(pid), exe_path),
            _ => (false, None, None),
        };
    let companion_gshelld_canon = if gshelld_path.is_file() {
        Some(std::fs::canonicalize(&gshelld_path).unwrap_or_else(|_| gshelld_path.clone()))
    } else {
        None
    };
    let daemon_exe_mismatch = match (&daemon_exe, &companion_gshelld_canon) {
        (Some(running), Some(expected)) => Path::new(running) != expected.as_path(),
        _ => false,
    };

    let unshare_found = find_executable_on_path("unshare").is_some();
    let systemd_run_found = find_executable_on_path("systemd-run").is_some();
    let sandbox_exec_found = find_executable_on_path("sandbox-exec").is_some();

    let staged_agents: Vec<&'static str> = AgentKind::ALL
        .iter()
        .copied()
        .filter(|a| a.is_staged_in(&agents_dir))
        .map(AgentKind::as_str)
        .collect();
    let bundled_agents: Vec<&'static str> = AgentKind::ALL
        .iter()
        .copied()
        .filter(|a| a.is_bundled_in(&rootfs_dir))
        .map(AgentKind::as_str)
        .collect();
    let home_dir = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let host_agents: Vec<&'static str> =
        discover_host_agents(env::var_os("PATH").as_deref(), home_dir.as_deref())
            .into_iter()
            .map(AgentKind::as_str)
            .collect();
    let loaded_policy = PolicyManifest::load_with_overlays(&policy_path, &policy_overlays).ok();
    let policy_mode = loaded_policy
        .as_ref()
        .map(|p| p.gvisor.rootfs_mode.clone())
        .unwrap_or_else(|| "auto".to_string());
    let flags = FeatureFlags::load();
    let effective_mode = resolve_rootfs_mode(&policy_mode, None, false, &flags, env::consts::OS)
        .unwrap_or(EffectiveRootfsMode::Image);
    let userns_res = userns::probe_rootless_userns();
    let userns_ok = userns_res.is_ok();
    let apparmor_restricts = userns::apparmor_restricts_userns();
    let safe_fetch_mcp = gshell_core::mcp_bridge::find_host_safe_fetch_mcp();
    let mcp_http_bridge = gshell_core::mcp_bridge::find_host_mcp_http_bridge();
    let git_sign_status = gshell_core::git_sign::probe_host_git_sign_status();
    let searxng_url = gshell_core::mcp_bridge::resolve_host_searxng_url();
    let searxng_reachable = gshell_core::mcp_bridge::probe_searxng_reachable(&searxng_url);
    let mut mcp_servers_report = serde_json::Map::new();
    let mut mcp_servers_text: Vec<String> = Vec::new();
    if let Some(ref pol) = loaded_policy {
        for (name, rule) in pol.enabled_mcp_servers() {
            if rule.transport == "http" {
                let status = mcp_http_bridge.as_deref().and_then(|bin| {
                    gshell_core::mcp_bridge::probe_host_mcp_server_status(bin, &name, &rule)
                });
                let auth_summary = if let Some(ref st) = status {
                    let authed = st
                        .get("authenticated")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let src = st.get("source").and_then(|v| v.as_str()).unwrap_or("none");
                    if authed {
                        format!("authenticated ({src})")
                    } else {
                        "not authenticated (run 'gshell-mcp-bridge --login' or 'gh auth login --web')".to_string()
                    }
                } else if mcp_http_bridge.is_none() {
                    "bridge missing".to_string()
                } else {
                    "status unavailable".to_string()
                };
                mcp_servers_text.push(format!(
                    "{name}: http {} — {auth_summary}",
                    rule.url.as_deref().unwrap_or("-")
                ));
                mcp_servers_report.insert(
                    name,
                    json!({
                        "transport": "http",
                        "url": rule.url,
                        "auth_mode": rule.auth.mode,
                        "status": status,
                    }),
                );
            } else {
                let cmd_exists = rule
                    .command
                    .as_deref()
                    .map(|c| Path::new(c).is_file())
                    .unwrap_or(false);
                mcp_servers_text.push(format!(
                    "{name}: stdio {} ({})",
                    rule.command.as_deref().unwrap_or("-"),
                    if cmd_exists { "ok" } else { "missing" }
                ));
                mcp_servers_report.insert(
                    name,
                    json!({
                        "transport": "stdio",
                        "command": rule.command,
                        "command_exists": cmd_exists,
                    }),
                );
            }
        }
    }

    let ready = if effective_mode == EffectiveRootfsMode::Host && cfg!(target_os = "linux") {
        runtime_found.is_some() && userns_ok && policy_path.is_file() && guest_exists
    } else {
        runtime_found.is_some()
            && (!cfg!(target_os = "macos") || sandbox_exec_found)
            && (!cfg!(target_os = "linux") || userns_ok)
            && policy_path.is_file()
            && rootfs_dir.is_dir()
    };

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
                "userns_ok": userns_ok,
                "apparmor_restricts_userns": apparmor_restricts,
                "gshelld_available": gshelld_exists,
                "gshell_guest_available": guest_exists,
                "daemon_reachable": daemon_ping,
                "daemon_pid": daemon_pid,
                "daemon_exe": daemon_exe,
                "policy_path": policy_path,
                "policy_exists": policy_path.is_file(),
                "policy_overlays": policy_overlays,
                "tools_manifest": tools_path,
                "tools_exists": tools_path.is_file(),
                "tools_overlays": tools_overlays,
                "rootfs_mode": effective_mode.as_str(),
                "rootfs_dir": rootfs_dir,
                "rootfs_exists": rootfs_dir.is_dir(),
                "agents_dir": agents_dir,
                "host_agents": host_agents,
                "bundled_agents": bundled_agents,
                "staged_agents": staged_agents,
                "safe_fetch_mcp": safe_fetch_mcp,
                "mcp_http_bridge": mcp_http_bridge,
                "mcp_servers": mcp_servers_report,
                "git_sign": {
                    "enabled": flags.git_sign_enabled(),
                    "format": git_sign_status.format,
                    "signing_key_configured": git_sign_status.signing_key_configured,
                    "binary_available": git_sign_status.binary_available,
                    "ready": git_sign_status.ready,
                },
                "searxng_url": searxng_url,
                "searxng_reachable": searxng_reachable,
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
            match userns_res {
                Ok(()) => println!("userns:         ok"),
                Err(ref msg) => println!("userns:         BLOCKED — {msg}"),
            }
        } else if cfg!(target_os = "macos") {
            println!("sandbox-exec:   {}", yes_no(sandbox_exec_found));
        }
        println!("gshelld:        {}", yes_no(gshelld_exists));
        println!("gshell-guest:   {}", yes_no(guest_exists));
        if daemon_ping {
            match (daemon_pid, daemon_exe.as_deref()) {
                (Some(pid), Some(exe)) => println!("daemon ping:    ok (pid={pid}, exe={exe})"),
                (Some(pid), None) => println!("daemon ping:    ok (pid={pid})"),
                _ => println!("daemon ping:    ok"),
            }
            if daemon_exe_mismatch {
                if let (Some(running), Some(expected)) = (&daemon_exe, &companion_gshelld_canon) {
                    println!(
                        "WARN: running gshelld ({running}) differs from companion binary ({}) — run 'gshell daemon stop'",
                        expected.display()
                    );
                }
            }
        } else {
            println!("daemon ping:    no");
        }
        println!(
            "policy:         {} ({})",
            policy_path.display(),
            yes_no(policy_path.is_file())
        );
        if !policy_overlays.is_empty() {
            println!(
                "policy overlays:{}",
                policy_overlays
                    .iter()
                    .map(|p| format!(" {}", p.display()))
                    .collect::<Vec<_>>()
                    .join(",")
            );
        }
        println!(
            "tools.yaml:     {} ({})",
            tools_path.display(),
            yes_no(tools_path.is_file())
        );
        if !tools_overlays.is_empty() {
            println!(
                "tools overlays: {}",
                tools_overlays
                    .iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        println!(
            "rootfs mode:    {}",
            if effective_mode == EffectiveRootfsMode::Host {
                "host (zero-overlay)"
            } else {
                "image"
            }
        );
        println!(
            "rootfs:         {} ({})",
            rootfs_dir.display(),
            yes_no(rootfs_dir.is_dir())
        );
        println!(
            "agents:         {} (host: {}; bundled: {}; staged: {})",
            agents_dir.display(),
            if host_agents.is_empty() {
                "none".to_string()
            } else {
                host_agents.join(", ")
            },
            if bundled_agents.is_empty() {
                "none".to_string()
            } else {
                bundled_agents.join(", ")
            },
            if staged_agents.is_empty() {
                "none".to_string()
            } else {
                staged_agents.join(", ")
            }
        );
        println!(
            "safe-fetch MCP: {}",
            safe_fetch_mcp
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not found (run scripts/setup-gshell.sh)".to_string())
        );
        println!(
            "mcp gateway:    {} (binary: {})",
            if flags.mcp_gateway_enabled() {
                "enabled"
            } else {
                "disabled"
            },
            mcp_http_bridge
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not found (run scripts/setup-gshell.sh)".to_string())
        );
        for line in mcp_servers_text {
            println!("mcp server:     {line}");
        }
        println!(
            "git-sign:       {} (format={}, key={}, bin={})",
            if !flags.git_sign_enabled() {
                "disabled"
            } else if git_sign_status.ready {
                "ready"
            } else {
                "incomplete"
            },
            git_sign_status.format,
            yes_no(git_sign_status.signing_key_configured),
            yes_no(git_sign_status.binary_available)
        );
        println!(
            "searxng:        {} ({})",
            searxng_url,
            if searxng_reachable {
                "reachable"
            } else {
                "unreachable"
            }
        );
    }

    Ok(if ready { 0 } else { 1 })
}

/// Registers a sandbox over the encrypted control UDS and writes its secret to `secret_file`.
///
/// Outputs only metadata (`sandbox_id`, socket/TCP endpoint, and `secret_file`)
/// so raw HMAC secrets never appear on stdout or stderr.
#[allow(clippy::too_many_arguments)]
fn cmd_sandbox_register(
    policy_path: &Path,
    policy_overlays: &[PathBuf],
    no_overlays: bool,
    workdir: &Path,
    name: Option<String>,
    secret_file: &Path,
    agent: Option<AgentKind>,
    json_out: bool,
) -> Result<i32, String> {
    let sock = default_control_socket_path();
    let effective_overlays =
        resolve_effective_overlays(policy_path, LayerKind::Policy, policy_overlays, no_overlays)?;
    let overlay_strings: Vec<String> = effective_overlays
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let listen_tcp = if cfg!(target_os = "macos") {
        Some("127.0.0.1:0".to_string())
    } else {
        None
    };
    match send_daemon_request(
        &sock,
        &DaemonRequest::RegisterSandbox {
            sandbox_id: None,
            name,
            workdir: workdir.to_string_lossy().into_owned(),
            policy_path: policy_path.to_string_lossy().into_owned(),
            listen_tcp,
            require_hmac: true,
            agent,
            policy_overlays: overlay_strings,
            extra_binary_aliases: BTreeMap::new(),
            orca: OrcaLabels::from_process_env(),
        },
    )? {
        DaemonResponse::SandboxRegistered {
            sandbox_id,
            egress_uds,
            egress_tcp,
            hmac_secret,
            binary_aliases_applied: _,
            mcp_uds,
            mcp_tcp,
            mcp_gateway_uds,
            mcp_gateway_tcp,
            git_sign_uds,
            git_sign_tcp,
        } => {
            write_secret_file_0600(secret_file, &hmac_secret)?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "sandbox_id": sandbox_id,
                        "egress_uds": egress_uds,
                        "egress_tcp": egress_tcp,
                        "mcp_uds": mcp_uds,
                        "mcp_tcp": mcp_tcp,
                        "mcp_gateway_uds": mcp_gateway_uds,
                        "mcp_gateway_tcp": mcp_gateway_tcp,
                        "git_sign_uds": git_sign_uds,
                        "git_sign_tcp": git_sign_tcp,
                        "secret_file": secret_file,
                    }))
                    .map_err(|e| format!("failed serializing registration result: {e}"))?
                );
            } else {
                println!(
                    "sandbox_id={sandbox_id} egress_uds={} egress_tcp={} mcp_uds={} mcp_tcp={} mcp_gateway_uds={} mcp_gateway_tcp={} git_sign_uds={} git_sign_tcp={} secret_file={}",
                    egress_uds.as_deref().unwrap_or("-"),
                    egress_tcp.as_deref().unwrap_or("-"),
                    mcp_uds.as_deref().unwrap_or("-"),
                    mcp_tcp.as_deref().unwrap_or("-"),
                    mcp_gateway_uds.as_deref().unwrap_or("-"),
                    mcp_gateway_tcp.as_deref().unwrap_or("-"),
                    git_sign_uds.as_deref().unwrap_or("-"),
                    git_sign_tcp.as_deref().unwrap_or("-"),
                    secret_file.display()
                );
            }
            Ok(0)
        }
        DaemonResponse::Error { message } => Err(message),
        other => Err(format!("unexpected response from gshelld: {other:?}")),
    }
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
            exe_path,
        }) => {
            if let Some(exe) = exe_path {
                println!(
                    "healthy: pid={pid} version={version} active_sandboxes={active_sandboxes} exe={exe}"
                );
            } else {
                println!(
                    "healthy: pid={pid} version={version} active_sandboxes={active_sandboxes}"
                );
            }
            Ok(0)
        }
        Ok(other) => Err(format!("unexpected healthcheck response: {other:?}")),
        Err(err) => Err(format!("healthcheck failed ({}): {err}", sock.display())),
    }
}

/// Loads and validates a layered `tools.yaml` manifest, failing loudly on any schema errors.
///
/// Shared by `gshell tools` and `gshell rootfs` subcommands.
fn load_valid_tools_manifest(path: &Path, overlays: &[PathBuf]) -> Result<ToolsManifest, String> {
    let tm = ToolsManifest::load_with_overlays(path, overlays)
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
/// Includes the directory of the running `gshell` binary, all `PATH` entries,
/// and common user-local tool directories (`~/.local/bin`, `~/.opencode/bin`,
/// `~/.gemini/bin`, `~/.cargo/bin`), deduplicated while preserving order.
fn host_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let mut push_unique = |dir: PathBuf| {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    };
    if let Ok(exe) = env::current_exe() {
        if let Some(parent) = exe.parent() {
            push_unique(parent.to_path_buf());
        }
    }
    if let Some(path_env) = env::var_os("PATH") {
        for p in env::split_paths(&path_env) {
            push_unique(p);
        }
    }
    if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
        let home_dir = PathBuf::from(home);
        for rel in [".local/bin", ".opencode/bin", ".gemini/bin", ".cargo/bin"] {
            push_unique(home_dir.join(rel));
        }
    }
    dirs
}

/// Returns explicitly selected agents, or all valid agents declared in `tm.agents`.
fn select_manifest_agents(tm: &ToolsManifest, requested: &[AgentKind]) -> Vec<AgentKind> {
    if !requested.is_empty() {
        return requested.to_vec();
    }
    let mut out = Vec::new();
    for key in tm.agents.keys() {
        if let Ok(kind) = AgentKind::parse(key) {
            if !out.contains(&kind) {
                out.push(kind);
            }
        }
    }
    out
}

/// Generates a nanosecond-resolution nonce for unique staging and backup paths.
fn unique_nonce() -> u128 {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed) as u128;
    ts.wrapping_add(seq)
}

/// Renders the in-sandbox runner script that provisions and persists `/` to `/run/gshell-rootfs-out`.
///
/// Omits `--one-file-system` because gVisor `overlay2` reports distinct `st_dev`
/// values across lower and upper layers.
fn render_persist_runner_script() -> &'static str {
    "#!/bin/bash\n\
set -euo pipefail\n\
/bin/bash -euo pipefail /run/gshell-provision.sh\n\
printf '[gshell] Persisting provisioned rootfs...\\n'\n\
tar --warning=no-file-ignored \\\n\
  --exclude='./dev' \\\n\
  --exclude='./proc' \\\n\
  --exclude='./sys' \\\n\
  --exclude='./run' \\\n\
  --exclude='./tmp' \\\n\
  --exclude='./var/tmp' \\\n\
  --exclude='./etc/resolv.conf' \\\n\
  --exclude='./var/cache/apt/archives/*.deb' \\\n\
  -cf - -C / . \\\n\
  | tar --no-same-owner -xp --delay-directory-restore -f - -C /run/gshell-rootfs-out\n\
mkdir -p \\\n\
  /run/gshell-rootfs-out/dev \\\n\
  /run/gshell-rootfs-out/proc \\\n\
  /run/gshell-rootfs-out/sys \\\n\
  /run/gshell-rootfs-out/run \\\n\
  /run/gshell-rootfs-out/run/gshell \\\n\
  /run/gshell-rootfs-out/tmp \\\n\
  /run/gshell-rootfs-out/var/tmp \\\n\
  /run/gshell-rootfs-out/opt/gshell-agent \\\n\
  /run/gshell-rootfs-out/workspace \\\n\
  /run/gshell-rootfs-out/sandbox \\\n\
  /run/gshell-rootfs-out/mnt \\\n\
  /run/gshell-rootfs-out/etc\n\
chmod 1777 /run/gshell-rootfs-out/tmp /run/gshell-rootfs-out/var/tmp\n\
: > /run/gshell-rootfs-out/etc/resolv.conf\n"
}

/// Recursively adds owner `rwx` bits to directories under `dir` without following symlinks.
fn ensure_dirs_writable(dir: &Path) -> std::io::Result<()> {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if !meta.file_type().is_dir() {
        return Ok(());
    }
    let mode = meta.permissions().mode();
    if mode & 0o700 != 0o700 {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o700));
    }
    for entry_res in fs::read_dir(dir)? {
        let entry = entry_res?;
        let path = entry.path();
        let entry_meta = fs::symlink_metadata(&path)?;
        if entry_meta.file_type().is_dir() {
            ensure_dirs_writable(&path)?;
        }
    }
    Ok(())
}

/// Removes a directory tree after making read-only subdirectories owner-writable.
fn remove_dir_all_writable(dir: &Path) -> std::io::Result<()> {
    ensure_dirs_writable(dir)?;
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Atomically replaces `target` with `replacement` using a sibling backup rename.
///
/// Rolls `backup -> target` back if moving `replacement` into place fails, and
/// cleans up the previous tree best-effort (including read-only `0555` subdirs).
fn swap_directory_atomic(target: &Path, replacement: &Path) -> Result<(), String> {
    use std::fs;

    if target.symlink_metadata().is_err() {
        return fs::rename(replacement, target).map_err(|e| {
            format!(
                "failed to move {} -> {}: {e}",
                replacement.display(),
                target.display()
            )
        });
    }
    let parent = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let backup = parent.join(format!(
        ".gshell-swap-old-{}-{}",
        process::id(),
        unique_nonce()
    ));
    fs::rename(target, &backup).map_err(|e| {
        format!(
            "failed to move previous directory {} -> {}: {e}",
            target.display(),
            backup.display()
        )
    })?;
    if let Err(err) = fs::rename(replacement, target) {
        let _ = fs::rename(&backup, target);
        return Err(format!(
            "failed to move replacement {} -> {} (rolled back previous directory): {err}",
            replacement.display(),
            target.display()
        ));
    }
    let _ = remove_dir_all_writable(&backup);
    Ok(())
}

/// Stages one agent into a temporary directory and atomically swaps it into `agents_dir/<agent>`.
///
/// Removes the temporary directory on any error so failed builds never leave empty agent folders.
fn stage_agent_atomic(
    tm: &ToolsManifest,
    agent: AgentKind,
    rootfs: &Path,
    agents_dir: &Path,
    norm_arch: &str,
    search_dirs: Option<&[PathBuf]>,
) -> Result<usize, String> {
    use std::fs;

    fs::create_dir_all(agents_dir)
        .map_err(|e| format!("failed to create agents dir {}: {e}", agents_dir.display()))?;
    let tmp_stage = agents_dir.join(format!(
        ".staging-{}-{}-{}",
        agent.as_str(),
        process::id(),
        unique_nonce()
    ));
    fs::create_dir_all(&tmp_stage).map_err(|e| {
        format!(
            "failed to create temporary agent stage dir {}: {e}",
            tmp_stage.display()
        )
    })?;

    let stage_res = (|| -> Result<usize, String> {
        let ov_count = if let Some(dirs) = search_dirs {
            stage_agent_host_overlays(tm, agent, &tmp_stage, norm_arch, dirs)?.len()
        } else {
            0
        };
        if let Some(a_script) = tm.render_agent_provision_script(agent, norm_arch)? {
            run_provision_script_with_binds(
                rootfs,
                &a_script,
                &[(tmp_stage.clone(), GUEST_AGENT_MOUNT_DIR.to_string(), false)],
                false,
            )?;
        }
        swap_directory_atomic(&agents_dir.join(agent.as_str()), &tmp_stage)?;
        Ok(ov_count)
    })();

    if stage_res.is_err() {
        let _ = remove_dir_all_writable(&tmp_stage);
    }
    stage_res
}

/// Executes a rendered provisioning shell script inside `rootfs` and persists changes atomically.
fn run_provision_script(rootfs: &Path, script: &str) -> Result<(), String> {
    run_provision_script_with_binds(rootfs, script, &[], true)
}

/// Builds `runsc` arguments for rootless rootfs provisioning (`--rootless`, `--directfs=false`).
#[cfg(any(target_os = "linux", test))]
fn provision_runsc_args(state_dir: &Path, provision_dir: &Path, container_id: &str) -> Vec<String> {
    vec![
        "--rootless".to_string(),
        "--platform=systrap".to_string(),
        "--network=host".to_string(),
        "--overlay2=root:self".to_string(),
        "--ignore-cgroups".to_string(),
        "--directfs=false".to_string(),
        "--root".to_string(),
        state_dir.to_string_lossy().into_owned(),
        "run".to_string(),
        "--bundle".to_string(),
        provision_dir.to_string_lossy().into_owned(),
        container_id.to_string(),
    ]
}

/// Executes a rendered provisioning shell script inside `rootfs` with extra bind mounts.
///
/// Builds an ephemeral OCI bundle with `--network=host` and explicit
/// `--overlay2=root:self`, binds `/run` tmpfs, `/etc/resolv.conf`,
/// `APT::Sandbox::User "root"`, and any `extra_binds`. When `persist_rootfs` is
/// `true`, streams `/` out to a sibling staging directory and atomically swaps
/// it into `rootfs` on success.
#[cfg(target_os = "linux")]
fn run_provision_script_with_binds(
    rootfs: &Path,
    script: &str,
    extra_binds: &[(PathBuf, String, bool)],
    persist_rootfs: bool,
) -> Result<(), String> {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};

    if !rootfs.is_dir() {
        return Err(format!(
            "rootfs directory does not exist: {}",
            rootfs.display()
        ));
    }
    let canonical_rootfs = fs::canonicalize(rootfs)
        .map_err(|e| format!("failed to canonicalize rootfs {}: {e}", rootfs.display()))?;

    let companion_runsc = find_companion_binary("runsc");
    let runsc_bin = if companion_runsc.is_file() {
        companion_runsc
    } else {
        find_executable_on_path("runsc").ok_or_else(|| {
            "required runtime `runsc` not found beside gshell or on PATH; run scripts/setup-gshell.sh"
                .to_string()
        })?
    };

    let nonce = unique_nonce();
    let pid = process::id();
    let provision_dir = env::temp_dir().join(format!("gshell-provision-{pid}-{nonce}"));
    let state_dir = provision_dir.join("state");
    fs::create_dir_all(&state_dir)
        .map_err(|e| format!("failed to create {}: {e}", state_dir.display()))?;
    let _ = fs::set_permissions(&provision_dir, fs::Permissions::from_mode(0o700));
    let _ = fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700));

    let rootfs_next_opt = if persist_rootfs {
        let parent = canonical_rootfs.parent().ok_or_else(|| {
            format!(
                "rootfs {} has no parent directory",
                canonical_rootfs.display()
            )
        })?;
        let next = parent.join(format!(".gshell-rootfs-next-{pid}-{nonce}"));
        fs::create_dir_all(&next)
            .map_err(|e| format!("failed to create {}: {e}", next.display()))?;
        let _ = fs::set_permissions(&next, fs::Permissions::from_mode(0o755));
        Some(next)
    } else {
        None
    };

    let res = (|| -> Result<(), String> {
        let script_path = provision_dir.join("provision.sh");
        fs::write(&script_path, script.as_bytes())
            .map_err(|e| format!("failed to write {}: {e}", script_path.display()))?;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("failed to chmod {}: {e}", script_path.display()))?;

        let apt_conf_path = provision_dir.join("apt.conf");
        fs::write(&apt_conf_path, b"APT::Sandbox::User \"root\";\n")
            .map_err(|e| format!("failed to write {}: {e}", apt_conf_path.display()))?;
        fs::set_permissions(&apt_conf_path, fs::Permissions::from_mode(0o644))
            .map_err(|e| format!("failed to chmod {}: {e}", apt_conf_path.display()))?;

        let mut mounts = vec![
            json!({ "destination": "/proc", "type": "proc", "source": "proc" }),
            json!({
                "destination": "/dev",
                "type": "tmpfs",
                "source": "tmpfs",
                "options": ["nosuid", "strictatime", "mode=755", "size=65536k"]
            }),
            json!({
                "destination": "/dev/pts",
                "type": "devpts",
                "source": "devpts",
                "options": ["nosuid", "noexec", "newinstance", "ptmxmode=0666", "mode=0620"]
            }),
            json!({
                "destination": "/tmp",
                "type": "tmpfs",
                "source": "tmpfs",
                "options": ["nosuid", "nodev", "mode=1777"]
            }),
            json!({
                "destination": "/run",
                "type": "tmpfs",
                "source": "tmpfs",
                "options": ["nosuid", "nodev", "mode=755"]
            }),
            json!({
                "destination": "/run/gshell-provision.sh",
                "type": "bind",
                "source": script_path.to_string_lossy(),
                "options": ["rbind", "ro"]
            }),
            json!({
                "destination": "/run/gshell-apt.conf",
                "type": "bind",
                "source": apt_conf_path.to_string_lossy(),
                "options": ["rbind", "ro"]
            }),
        ];

        let resolv_copy = provision_dir.join("resolv.conf");
        if let Ok(resolv_bytes) = fs::read("/etc/resolv.conf") {
            fs::write(&resolv_copy, resolv_bytes)
                .map_err(|e| format!("failed to write {}: {e}", resolv_copy.display()))?;
            let _ = fs::set_permissions(&resolv_copy, fs::Permissions::from_mode(0o644));
            mounts.push(json!({
                "destination": "/etc/resolv.conf",
                "type": "bind",
                "source": resolv_copy.to_string_lossy(),
                "options": ["rbind", "ro"]
            }));
        }

        let entry_script = if let Some(ref rootfs_next) = rootfs_next_opt {
            let runner_path = provision_dir.join("provision-runner.sh");
            fs::write(&runner_path, render_persist_runner_script().as_bytes())
                .map_err(|e| format!("failed to write {}: {e}", runner_path.display()))?;
            fs::set_permissions(&runner_path, fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("failed to chmod {}: {e}", runner_path.display()))?;
            mounts.push(json!({
                "destination": "/run/gshell-provision-runner.sh",
                "type": "bind",
                "source": runner_path.to_string_lossy(),
                "options": ["rbind", "ro"]
            }));
            mounts.push(json!({
                "destination": "/run/gshell-rootfs-out",
                "type": "bind",
                "source": rootfs_next.to_string_lossy(),
                "options": ["rbind", "rw"]
            }));
            "/run/gshell-provision-runner.sh"
        } else {
            "/run/gshell-provision.sh"
        };

        for (host_path, guest_path, read_only) in extra_binds {
            let mode = if *read_only { "ro" } else { "rw" };
            mounts.push(json!({
                "destination": guest_path,
                "type": "bind",
                "source": host_path.to_string_lossy(),
                "options": ["rbind", mode]
            }));
        }

        let mut env_vars = vec![
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string(),
            "HOME=/root".to_string(),
            "DEBIAN_FRONTEND=noninteractive".to_string(),
            "APT_CONFIG=/run/gshell-apt.conf".to_string(),
        ];
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "NO_PROXY",
            "http_proxy",
            "https_proxy",
            "no_proxy",
        ] {
            if let Ok(val) = env::var(key) {
                env_vars.push(format!("{key}={val}"));
            }
        }

        let caps = vec![
            "CAP_CHOWN",
            "CAP_DAC_OVERRIDE",
            "CAP_FOWNER",
            "CAP_FSETID",
            "CAP_KILL",
            "CAP_SETGID",
            "CAP_SETUID",
            "CAP_NET_BIND_SERVICE",
        ];
        let empty_caps: Vec<&str> = Vec::new();
        let oci_cfg = json!({
            "ociVersion": "1.0.2",
            "root": {
                "path": canonical_rootfs.to_string_lossy(),
                "readonly": false
            },
            "hostname": "gshell-provision",
            "mounts": mounts,
            "process": {
                "terminal": false,
                "user": { "uid": 0, "gid": 0 },
                "args": ["/bin/bash", "-euo", "pipefail", entry_script],
                "env": env_vars,
                "cwd": "/",
                "noNewPrivileges": false,
                "capabilities": {
                    "bounding": caps,
                    "effective": caps,
                    "inheritable": caps,
                    "permitted": caps,
                    "ambient": empty_caps
                }
            },
            "linux": {
                "namespaces": [
                    { "type": "pid" },
                    { "type": "ipc" },
                    { "type": "uts" },
                    { "type": "mount" }
                ]
            }
        });

        let config_path = provision_dir.join("config.json");
        let cfg_text = serde_json::to_string_pretty(&oci_cfg)
            .map_err(|e| format!("failed to serialize provisioning OCI config: {e}"))?;
        fs::write(&config_path, cfg_text.as_bytes())
            .map_err(|e| format!("failed to write {}: {e}", config_path.display()))?;

        let container_id = format!("gshell-provision-{pid}");
        userns::probe_rootless_userns()?;
        let mut cmd = Command::new(&runsc_bin);
        cmd.args(provision_runsc_args(
            &state_dir,
            &provision_dir,
            &container_id,
        ));
        cmd.stdin(Stdio::null());
        let uid = unsafe { libc::geteuid() };
        let gid = unsafe { libc::getegid() };
        if uid != 0 {
            use std::os::unix::process::CommandExt;
            unsafe {
                cmd.pre_exec(move || userns::enter_rootless_userns_pre_exec(uid, gid));
            }
        }

        let status = cmd
            .status()
            .map_err(|e| format!("failed to spawn runsc for rootfs provisioning: {e}"))?;
        if !status.success() {
            return Err(format!("provisioning script exited with status {status}"));
        }

        if let Some(ref rootfs_next) = rootfs_next_opt {
            if !rootfs_next.join("usr").is_dir() || !rootfs_next.join("etc").is_dir() {
                return Err(format!(
                    "persisted rootfs {} is incomplete (missing usr/ or etc/)",
                    rootfs_next.display()
                ));
            }
            swap_directory_atomic(&canonical_rootfs, rootfs_next)?;
        }
        Ok(())
    })();

    let _ = fs::remove_dir_all(&provision_dir);
    if res.is_err() {
        if let Some(ref rootfs_next) = rootfs_next_opt {
            let _ = remove_dir_all_writable(rootfs_next);
        }
    }
    res
}

/// Rejects Linux rootfs provisioning on non-Linux hosts without running host commands.
///
/// Prevents guest `apt-get`/install scripts from executing against a macOS host.
#[cfg(not(target_os = "linux"))]
fn run_provision_script_with_binds(
    _rootfs: &Path,
    _script: &str,
    _extra_binds: &[(PathBuf, String, bool)],
    _persist_rootfs: bool,
) -> Result<(), String> {
    Err("guest Linux rootfs provisioning requires a Linux host with runsc".to_string())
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
    use crate::cli::{expand_tilde_path, parse_agent_dot_spec, parse_mount_spec, RunOptions};
    use gshell_core::compiler::HostBindMount;
    use gshell_core::policy::PolicyMount;
    use std::fs;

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
        assert!(parse_agent_dot_spec("../bad").is_err());
        assert!(parse_agent_dot_spec(".").is_err());
        assert!(parse_agent_dot_spec("..").is_err());
        let (host, guest) = parse_agent_dot_spec(".claude").expect("dot shorthand");
        assert!(host.ends_with(".claude"));
        assert_eq!(guest, "/root/.claude");

        let expanded = expand_tilde_path("~/proj").expect("expand tilde");
        assert!(expanded.ends_with("proj"));
        assert_eq!(
            expand_tilde_path("/abs/path").expect("abs"),
            PathBuf::from("/abs/path")
        );

        assert!(parse_mount_spec("/host/a:/:ro").is_err());
        assert!(parse_mount_spec("/host/a:relative/guest:ro").is_err());
        assert!(parse_mount_spec("/host/a:/guest/../escape:rw").is_err());
        let tilde_m = parse_mount_spec("~/.agents:/sandbox/.agents:ro").expect("tilde mount");
        assert!(tilde_m.host_path.ends_with(".agents"));
        assert!(tilde_m.read_only);
        assert!(parse_agent_dot_spec("~/.claude:/").is_err());
        assert!(parse_agent_dot_spec("~/.claude:rel").is_err());

        assert!(parse_cli(
            [
                "run",
                "--mount",
                "/tmp/a:/mnt/dup:ro",
                "--mount",
                "/tmp/b:/mnt/dup:rw",
                "--",
                "/bin/true",
            ]
            .into_iter()
            .map(String::from),
        )
        .expect_err("duplicate mount must fail")
        .contains("duplicate"));
    }

    #[test]
    fn test_resolve_sandbox_mounts_precedence_optional_and_git_hooks() {
        let base = env::temp_dir().join(format!("gshell-resolve-mounts-{}", process::id()));
        let _ = fs::remove_dir_all(&base);
        let workdir = base.join("repo");
        let common_git = base.join("main-repo/.git");
        let wt_gitdir = common_git.join("worktrees/feat");
        let ro_dir = base.join("docs-ro");
        let cli_override = base.join("docs-rw");
        let missing_req = base.join("missing-required");
        let missing_opt = base.join("missing-optional");
        let dot_dir = base.join("new-dot");

        fs::create_dir_all(&workdir).expect("mkdir workdir");
        fs::create_dir_all(&wt_gitdir).expect("mkdir wt gitdir");
        fs::create_dir_all(common_git.join("hooks")).expect("mkdir common hooks");
        fs::create_dir_all(&ro_dir).expect("mkdir ro");
        fs::create_dir_all(&cli_override).expect("mkdir override");
        fs::write(
            workdir.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .expect("write .git file");
        fs::write(wt_gitdir.join("commondir"), "../..\n").expect("write commondir");

        let mut policy = PolicyManifest::default();
        policy.filesystem_policy.mounts = vec![
            PolicyMount {
                host: ro_dir.to_string_lossy().into_owned(),
                guest: "/mnt/shared".to_string(),
                read_only: true,
                optional: false,
            },
            PolicyMount {
                host: missing_opt.to_string_lossy().into_owned(),
                guest: "/mnt/opt".to_string(),
                read_only: true,
                optional: true,
            },
        ];
        let opts = RunOptions {
            policy_path: PathBuf::from("/tmp/p.yaml"),
            policy_overlays: Vec::new(),
            no_overlays: false,
            workdir: workdir.clone(),
            mirror_workdir: false,
            agent: None,
            agents_dir: base.join("agents"),
            agent_dot: Some((dot_dir.clone(), "/root/.claude".to_string())),
            mounts: vec![HostBindMount {
                host_path: cli_override.clone(),
                guest_path: "/mnt/shared".to_string(),
                read_only: false,
            }],
            name: None,
            rootfs: base.join("rootfs"),
            rootfs_explicit: false,
            rootfs_mode: None,
            standalone: false,
            dry_run: false,
            debug: false,
            extra_env: std::collections::BTreeMap::new(),
            command: vec!["/bin/true".to_string()],
        };

        let resolved = runner::resolve_sandbox_mounts(&policy, &opts, &workdir).expect("resolve");
        assert_eq!(resolved.workdir_guest, "/workspace");
        assert!(resolved
            .host_binds
            .iter()
            .any(|b| b.guest_path == "/workspace/.git-common/hooks" && b.read_only));
        assert!(!resolved
            .extra_deny_paths
            .contains(&"/workspace/.git-common/hooks".to_string()));
        assert!(dot_dir.is_dir(), "missing agent-dot dir must be created");
        assert_eq!(
            resolved
                .extra_env
                .get("GSHELL_SANDBOX_DOT")
                .map(String::as_str),
            Some("/root/.claude")
        );
        let shared = resolved
            .host_binds
            .iter()
            .find(|b| b.guest_path == "/mnt/shared")
            .expect("shared mount");
        assert!(!shared.read_only, "CLI --mount must override policy mount");
        assert_eq!(
            shared.host_path,
            fs::canonicalize(&cli_override).unwrap_or(cli_override)
        );
        assert!(resolved
            .host_binds
            .iter()
            .all(|b| b.guest_path != "/mnt/opt"));

        // Standard .git directory (non-worktree) mounts /workspace/.git/hooks read-only.
        let std_repo = base.join("std-repo");
        fs::create_dir_all(std_repo.join(".git/hooks")).expect("mkdir std .git");
        let std_res = runner::resolve_sandbox_mounts(&PolicyManifest::default(), &opts, &std_repo)
            .expect("resolve std repo");
        assert!(std_res
            .host_binds
            .iter()
            .any(|b| b.guest_path == "/workspace/.git/hooks" && b.read_only));
        assert!(!std_res
            .extra_deny_paths
            .contains(&"/workspace/.git/hooks".to_string()));

        // include_workdir: false drops /workspace and falls back to /sandbox cwd.
        let mut no_wd_policy = PolicyManifest::default();
        no_wd_policy.filesystem_policy.include_workdir = false;
        let no_wd_res =
            runner::resolve_sandbox_mounts(&no_wd_policy, &opts, &std_repo).expect("resolve no wd");
        assert_eq!(no_wd_res.workdir_guest, "/sandbox");
        assert!(no_wd_res
            .host_binds
            .iter()
            .all(|b| b.guest_path != "/workspace"));

        // Required missing policy mount fails loudly on non-dry-run.
        let mut req_policy = PolicyManifest::default();
        req_policy.filesystem_policy.mounts = vec![PolicyMount {
            host: missing_req.to_string_lossy().into_owned(),
            guest: "/mnt/req".to_string(),
            read_only: true,
            optional: false,
        }];
        assert!(runner::resolve_sandbox_mounts(&req_policy, &opts, &workdir)
            .expect_err("missing required must fail")
            .contains("does not exist"));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_parse_sandbox_register() {
        let cmd = parse_cli(
            [
                "sandbox",
                "register",
                "--policy",
                "/tmp/p.yaml",
                "--workdir",
                "/tmp/w",
                "--name",
                "smoke",
                "--secret-file",
                "/tmp/s.key",
                "--json",
            ]
            .into_iter()
            .map(String::from),
        )
        .expect("parse sandbox register");
        match cmd {
            CliCommand::SandboxRegister {
                policy_path,
                policy_overlays,
                no_overlays,
                workdir,
                name,
                secret_file,
                agent,
                json,
            } => {
                assert_eq!(policy_path, PathBuf::from("/tmp/p.yaml"));
                assert!(policy_overlays.is_empty());
                assert!(!no_overlays);
                assert_eq!(workdir, PathBuf::from("/tmp/w"));
                assert_eq!(name.as_deref(), Some("smoke"));
                assert_eq!(secret_file, PathBuf::from("/tmp/s.key"));
                assert_eq!(agent, None);
                assert!(json);
            }
            other => panic!("unexpected command: {other:?}"),
        }
        assert!(parse_cli(
            ["sandbox", "register", "--policy", "/tmp/p.yaml"]
                .into_iter()
                .map(String::from)
        )
        .is_err());
    }

    #[test]
    fn test_parse_agent_flag_and_resolve_agent_mounts() {
        let cmd = parse_cli(["run", "--agent", "claude"].into_iter().map(String::from))
            .expect("parse run --agent claude");
        match cmd {
            CliCommand::Run(opts) => {
                assert_eq!(opts.agent, Some(AgentKind::Claude));
                assert_eq!(opts.command, vec!["claude"]);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let alias = parse_cli(
            ["run", "--agent", "antigravity", "--", "agy", "--help"]
                .into_iter()
                .map(String::from),
        )
        .expect("parse alias");
        match alias {
            CliCommand::Run(opts) => {
                assert_eq!(opts.agent, Some(AgentKind::Agy));
                assert_eq!(opts.command, vec!["agy", "--help"]);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let base = env::temp_dir().join(format!("gshell-agent-mounts-{}", process::id()));
        let _ = fs::remove_dir_all(&base);
        let workdir = base.join("repo");
        let agents_dir = base.join("agents");
        let claude_stage = agents_dir.join("claude");
        let rootfs = base.join("rootfs");
        fs::create_dir_all(&workdir).expect("mkdir workdir");
        fs::create_dir_all(&claude_stage).expect("mkdir stage");
        fs::create_dir_all(&rootfs).expect("mkdir rootfs");

        let opts = RunOptions {
            policy_path: PathBuf::from("/tmp/p.yaml"),
            policy_overlays: Vec::new(),
            no_overlays: false,
            workdir: workdir.clone(),
            mirror_workdir: false,
            agent: Some(AgentKind::Claude),
            agents_dir: agents_dir.clone(),
            agent_dot: None,
            mounts: Vec::new(),
            name: None,
            rootfs: rootfs.clone(),
            rootfs_explicit: false,
            rootfs_mode: Some("image".to_string()),
            standalone: false,
            dry_run: true,
            debug: false,
            extra_env: std::collections::BTreeMap::new(),
            command: vec!["claude".to_string()],
        };
        let resolved = runner::resolve_sandbox_mounts(&PolicyManifest::default(), &opts, &workdir)
            .expect("resolve agent mounts");
        let agent_mount = resolved
            .host_binds
            .iter()
            .find(|b| b.guest_path == GUEST_AGENT_MOUNT_DIR)
            .expect("staged agent mount");
        assert!(agent_mount.read_only);
        assert_eq!(
            agent_mount.host_path,
            fs::canonicalize(&claude_stage).unwrap_or(claude_stage)
        );
        assert_eq!(
            resolved
                .extra_env
                .get("GSHELL_SANDBOX_DOT")
                .map(String::as_str),
            Some("/root/.claude")
        );
        assert!(resolved
            .extra_deny_paths
            .contains(&"/usr/local/bin/codex".to_string()));
        assert!(resolved
            .extra_deny_paths
            .contains(&"/usr/local/bin/agy".to_string()));
        assert!(resolved
            .extra_deny_paths
            .contains(&"/usr/local/bin/opencode".to_string()));

        // Missing unstaged agent (and not bundled in rootfs) fails loudly.
        let mut missing_opts = opts;
        missing_opts.dry_run = false;
        missing_opts.agent = Some(AgentKind::Codex);
        let missing_err =
            runner::resolve_sandbox_mounts(&PolicyManifest::default(), &missing_opts, &workdir)
                .expect_err("missing agent must fail");
        assert!(
            missing_err.contains("not installed in rootfs") && missing_err.contains("or staged"),
            "unexpected missing-agent error: {missing_err}"
        );

        // Empty agent directory must still be treated as not staged.
        let empty_codex = agents_dir.join("codex");
        fs::create_dir_all(&empty_codex).expect("mkdir empty codex");
        let empty_err =
            runner::resolve_sandbox_mounts(&PolicyManifest::default(), &missing_opts, &workdir)
                .expect_err("empty agent stage dir must fail");
        assert!(
            empty_err.contains("not installed in rootfs") && empty_err.contains("or staged"),
            "unexpected empty-stage error: {empty_err}"
        );

        // Once bin/codex exists, resolve_sandbox_mounts succeeds.
        fs::create_dir_all(empty_codex.join("bin")).expect("mkdir codex bin");
        fs::write(empty_codex.join("bin/codex"), b"elf").expect("write codex");
        let codex_resolved =
            runner::resolve_sandbox_mounts(&PolicyManifest::default(), &missing_opts, &workdir)
                .expect("staged codex must resolve");
        assert!(codex_resolved
            .host_binds
            .iter()
            .any(|b| b.guest_path == GUEST_AGENT_MOUNT_DIR));

        // Singular bundled rootfs (e.g. symlink /usr/local/bin/claude with empty agents_dir)
        // resolves cleanly without /opt/gshell-agent while still masking unselected agents.
        let bundled_rootfs = base.join("bundled-rootfs");
        let empty_agents_dir = base.join("empty-agents");
        fs::create_dir_all(bundled_rootfs.join("usr/local/bin")).expect("mkdir bundled bin");
        fs::create_dir_all(&empty_agents_dir).expect("mkdir empty agents dir");
        std::os::unix::fs::symlink(
            "../lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe",
            bundled_rootfs.join("usr/local/bin/claude"),
        )
        .expect("write bundled claude symlink");
        let mut bundled_opts = missing_opts;
        bundled_opts.agent = Some(AgentKind::Claude);
        bundled_opts.rootfs = bundled_rootfs;
        bundled_opts.agents_dir = empty_agents_dir;
        let bundled_resolved =
            runner::resolve_sandbox_mounts(&PolicyManifest::default(), &bundled_opts, &workdir)
                .expect("bundled claude must resolve");
        assert!(!bundled_resolved
            .host_binds
            .iter()
            .any(|b| b.guest_path == GUEST_AGENT_MOUNT_DIR));
        assert!(bundled_resolved
            .extra_deny_paths
            .contains(&"/usr/local/bin/codex".to_string()));
        assert!(bundled_resolved
            .extra_deny_paths
            .contains(&"/usr/local/bin/agy".to_string()));
        assert!(bundled_resolved
            .extra_deny_paths
            .contains(&"/usr/local/bin/opencode".to_string()));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_provision_runsc_args_rootless_no_directfs() {
        let args = provision_runsc_args(
            Path::new("/tmp/state"),
            Path::new("/tmp/bundle"),
            "gshell-provision-123",
        );
        assert!(args.contains(&"--rootless".to_string()));
        assert!(args.contains(&"--directfs=false".to_string()));
        assert!(args.contains(&"--network=host".to_string()));
        assert!(args.contains(&"--overlay2=root:self".to_string()));
        assert!(args.contains(&"--ignore-cgroups".to_string()));
        assert!(!args.iter().any(|a| a == "--directfs"));
    }

    #[test]
    fn test_parse_rootfs_mode_flag() {
        let cmd = parse_cli(
            ["run", "--rootfs-mode", "host", "--", "/bin/true"]
                .into_iter()
                .map(String::from),
        )
        .expect("parse --rootfs-mode host");
        match cmd {
            CliCommand::Run(opts) => {
                assert_eq!(opts.rootfs_mode.as_deref(), Some("host"));
                assert!(!opts.rootfs_explicit);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let cmd_img = parse_cli(
            ["run", "--rootfs", "/tmp/r", "--", "/bin/true"]
                .into_iter()
                .map(String::from),
        )
        .expect("parse --rootfs");
        match cmd_img {
            CliCommand::Run(opts) => {
                assert!(opts.rootfs_explicit);
                assert_eq!(opts.rootfs_mode, None);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        assert!(parse_cli(
            ["run", "--rootfs-mode", "invalid", "--", "/bin/true"]
                .into_iter()
                .map(String::from),
        )
        .is_err());
    }

    #[test]
    fn test_render_persist_runner_script_and_atomic_swap() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let script = render_persist_runner_script();
        assert!(script.contains("/bin/bash -euo pipefail /run/gshell-provision.sh"));
        assert!(script.contains("--warning=no-file-ignored"));
        assert!(script.contains("--no-same-owner -xp --delay-directory-restore"));
        assert!(!script.contains("--one-file-system"));
        for excl in [
            "--exclude='./dev'",
            "--exclude='./proc'",
            "--exclude='./sys'",
            "--exclude='./run'",
            "--exclude='./tmp'",
            "--exclude='./var/tmp'",
            "--exclude='./etc/resolv.conf'",
            "--exclude='./var/cache/apt/archives/*.deb'",
        ] {
            assert!(script.contains(excl), "missing exclude: {excl}");
        }
        assert!(script.contains("/run/gshell-rootfs-out/opt/gshell-agent"));
        assert!(
            script.contains("chmod 1777 /run/gshell-rootfs-out/tmp /run/gshell-rootfs-out/var/tmp")
        );

        let base = env::temp_dir().join(format!(
            "gshell-swap-test-{}-{}",
            process::id(),
            unique_nonce()
        ));
        let _ = remove_dir_all_writable(&base);
        let old_dir = base.join("rootfs");
        let new_dir = base.join("rootfs-new");
        fs::create_dir_all(old_dir.join("ro-sub")).expect("mkdir old ro-sub");
        fs::write(old_dir.join("ro-sub/old.txt"), b"old").expect("write old");
        fs::set_permissions(old_dir.join("ro-sub"), fs::Permissions::from_mode(0o555))
            .expect("chmod 0555");

        fs::create_dir_all(new_dir.join("usr")).expect("mkdir new usr");
        fs::write(new_dir.join("usr/new.txt"), b"new").expect("write new");

        // Replace existing tree containing 0555 subdir.
        swap_directory_atomic(&old_dir, &new_dir).expect("swap existing");
        assert!(old_dir.join("usr/new.txt").is_file());
        assert!(!old_dir.join("ro-sub").exists());
        assert!(!new_dir.exists());

        // Replace missing target.
        let missing_target = base.join("created");
        let staged = base.join("staged");
        fs::create_dir_all(&staged).expect("mkdir staged");
        fs::write(staged.join("ok.txt"), b"ok").expect("write ok");
        swap_directory_atomic(&missing_target, &staged).expect("swap missing");
        assert!(missing_target.join("ok.txt").is_file());

        // Exercise the exact tar export/import pipeline against a synthetic root tree.
        let src = base.join("src");
        let dst = base.join("dst");
        for d in [
            "dev",
            "proc",
            "sys",
            "run",
            "tmp",
            "var/tmp",
            "var/cache/apt/archives",
            "etc",
            "usr/bin",
            "ro-dir",
        ] {
            fs::create_dir_all(src.join(d)).expect("mkdir src sub");
        }
        fs::create_dir_all(&dst).expect("mkdir dst");
        fs::write(src.join("usr/bin/hello"), b"bin").expect("write hello");
        symlink("hello", src.join("usr/bin/hello-link")).expect("symlink");
        fs::write(src.join("dev/should-skip"), b"x").expect("write dev skip");
        fs::write(src.join("run/should-skip"), b"x").expect("write run skip");
        fs::write(src.join("tmp/should-skip"), b"x").expect("write tmp skip");
        fs::write(src.join("etc/resolv.conf"), b"nameserver 1.1.1.1\n").expect("write resolv");
        fs::write(src.join("var/cache/apt/archives/a.deb"), b"deb").expect("write deb");
        fs::write(src.join("ro-dir/file.txt"), b"ro").expect("write ro");
        fs::set_permissions(src.join("ro-dir"), fs::Permissions::from_mode(0o555))
            .expect("chmod 0555 ro-dir");

        let tar_cmd = format!(
            "set -euo pipefail; \
             tar --warning=no-file-ignored \
               --exclude='./dev' --exclude='./proc' --exclude='./sys' \
               --exclude='./run' --exclude='./tmp' --exclude='./var/tmp' \
               --exclude='./etc/resolv.conf' --exclude='./var/cache/apt/archives/*.deb' \
               -cf - -C '{}' . \
               | tar --no-same-owner -xp --delay-directory-restore -f - -C '{}'; \
             mkdir -p '{}/dev' '{}/proc' '{}/sys' '{}/run/gshell' '{}/tmp' '{}/var/tmp' '{}/opt/gshell-agent' '{}/workspace' '{}/sandbox' '{}/mnt' '{}/etc'; \
             chmod 1777 '{}/tmp' '{}/var/tmp'; \
             : > '{}/etc/resolv.conf'",
            src.display(),
            dst.display(),
            dst.display(),
            dst.display(),
            dst.display(),
            dst.display(),
            dst.display(),
            dst.display(),
            dst.display(),
            dst.display(),
            dst.display(),
            dst.display(),
            dst.display(),
            dst.display(),
            dst.display(),
            dst.display(),
        );
        let status = process::Command::new("/bin/bash")
            .arg("-c")
            .arg(&tar_cmd)
            .status()
            .expect("run tar pipeline");
        assert!(status.success(), "tar pipeline failed: {status}");
        assert!(dst.join("usr/bin/hello").is_file());
        assert!(dst
            .join("usr/bin/hello-link")
            .symlink_metadata()
            .expect("link meta")
            .file_type()
            .is_symlink());
        assert!(dst.join("ro-dir/file.txt").is_file());
        assert!(!dst.join("dev/should-skip").exists());
        assert!(!dst.join("run/should-skip").exists());
        assert!(!dst.join("tmp/should-skip").exists());
        assert!(!dst.join("var/cache/apt/archives/a.deb").exists());
        assert!(dst.join("opt/gshell-agent").is_dir());
        assert!(dst.join("run/gshell").is_dir());
        assert_eq!(
            fs::read_to_string(dst.join("etc/resolv.conf")).expect("read resolv"),
            ""
        );

        remove_dir_all_writable(&base).expect("cleanup swap test");
    }

    #[test]
    fn test_parse_tools_verify_optional_rootfs() {
        let cmd = parse_cli(
            ["tools", "verify", "--manifest", "/tmp/tools.yaml"]
                .into_iter()
                .map(String::from),
        )
        .expect("parse tools verify");
        match cmd {
            CliCommand::Tools(ToolsCommand::Verify {
                manifest,
                overlays,
                no_overlays,
                rootfs,
                arch: _,
                agents: _,
                agents_dir: _,
            }) => {
                assert_eq!(manifest, PathBuf::from("/tmp/tools.yaml"));
                assert!(overlays.is_empty());
                assert!(!no_overlays);
                assert_eq!(rootfs, None);
            }
            other => panic!("unexpected command: {other:?}"),
        }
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

    #[test]
    fn test_parse_env_and_env_from_flags() {
        let host_key = "GSHELL_UNIT_TEST_ENV_FROM_VAL";
        env::set_var(host_key, "from-host-secret-123");
        let cmd = parse_cli(
            [
                "run",
                "--env",
                "CUSTOM_FOO=bar=baz",
                "--env-from",
                host_key,
                "--",
                "/bin/true",
            ]
            .into_iter()
            .map(String::from),
        )
        .expect("parse --env and --env-from");
        env::remove_var(host_key);

        match cmd {
            CliCommand::Run(opts) => {
                assert_eq!(
                    opts.extra_env.get("CUSTOM_FOO").map(String::as_str),
                    Some("bar=baz")
                );
                assert_eq!(
                    opts.extra_env.get(host_key).map(String::as_str),
                    Some("from-host-secret-123")
                );
            }
            other => panic!("unexpected command: {other:?}"),
        }

        // Missing/empty --env-from fails loudly.
        let missing = "GSHELL_UNIT_TEST_MISSING_ENV_XYZ";
        env::remove_var(missing);
        let err_missing = parse_cli(
            ["run", "--env-from", missing, "--", "/bin/true"]
                .into_iter()
                .map(String::from),
        )
        .expect_err("missing env-from must fail");
        assert!(
            err_missing.contains("not set or empty"),
            "got: {err_missing}"
        );

        // Reserved security/proxy env keys are rejected.
        for bad in [
            "GSHELL_HMAC_SECRET",
            "HTTPS_PROXY",
            "http_proxy",
            "NO_PROXY",
        ] {
            let err_env = parse_cli(
                ["run", "--env", &format!("{bad}=x"), "--", "/bin/true"]
                    .into_iter()
                    .map(String::from),
            )
            .expect_err("reserved --env must fail");
            assert!(err_env.contains("reserved"), "got: {err_env}");
            let err_from = parse_cli(
                ["run", "--env-from", bad, "--", "/bin/true"]
                    .into_iter()
                    .map(String::from),
            )
            .expect_err("reserved --env-from must fail");
            assert!(err_from.contains("reserved"), "got: {err_from}");
        }
    }

    #[test]
    fn test_preseed_agent_keyring_and_dry_run_redaction() {
        use std::os::unix::fs::PermissionsExt;

        let base = env::temp_dir().join(format!("gshell-keyring-seed-{}", process::id()));
        let _ = fs::remove_dir_all(&base);
        let dot = base.join(".claude");
        fs::create_dir_all(&dot).expect("mkdir dot");

        runner::preseed_agent_keyring(&dot).expect("preseed");
        let kr_dir = dot.join("xdg-data/keyrings");
        let default_path = kr_dir.join("default");
        let login_path = kr_dir.join("login.keyring");
        assert_eq!(fs::read_to_string(&default_path).expect("default"), "login");
        assert_eq!(
            fs::metadata(&default_path)
                .expect("stat default")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&login_path)
                .expect("stat login")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert!(fs::read_to_string(&login_path)
            .expect("login")
            .contains("lock-on-idle=false"));

        // Existing login.keyring must not be overwritten.
        fs::write(&login_path, b"existing-keyring-data").expect("overwrite");
        runner::preseed_agent_keyring(&dot).expect("re-preseed");
        assert_eq!(
            fs::read_to_string(&login_path).expect("re-read"),
            "existing-keyring-data"
        );
        let _ = fs::remove_dir_all(&base);

        // Redaction masks secrets while leaving benign env vars untouched.
        let mut oci = serde_json::json!({
            "process": {
                "env": [
                    "TERM=xterm-256color",
                    "GSHELL_AGENT=claude",
                    "DO_NOT_TRACK=1",
                    "GH_TOKEN=ghp_supersecret",
                    "ANTHROPIC_API_KEY=sk-ant-secret",
                    "GSHELL_HMAC_SECRET=deadbeef"
                ]
            }
        });
        runner::redact_oci_env_for_dry_run(&mut oci);
        let envs = oci["process"]["env"].as_array().expect("env array");
        assert!(envs.iter().any(|v| v == "TERM=xterm-256color"));
        assert!(envs.iter().any(|v| v == "GSHELL_AGENT=claude"));
        assert!(envs.iter().any(|v| v == "DO_NOT_TRACK=1"));
        assert!(envs.iter().any(|v| v == "GH_TOKEN=[REDACTED]"));
        assert!(envs.iter().any(|v| v == "ANTHROPIC_API_KEY=[REDACTED]"));
        assert!(envs.iter().any(|v| v == "GSHELL_HMAC_SECRET=[REDACTED]"));
    }

    #[test]
    fn test_debug_flag_scoping() {
        let to_vec = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();

        // Leading --debug before subcommand.
        let lead = to_vec(&["--debug", "run", "--agent", "claude", "--", "claude"]);
        assert!(cli::args_request_debug(&lead));
        match parse_cli(lead).expect("parse leading --debug") {
            CliCommand::Run(opts) => {
                assert!(opts.debug);
                assert_eq!(opts.command, vec!["claude"]);
            }
            other => panic!("expected Run, got {other:?}"),
        }

        // --debug after run, before --agent.
        let before_agent = to_vec(&["run", "--debug", "--agent", "claude", "--", "claude"]);
        assert!(cli::args_request_debug(&before_agent));
        match parse_cli(before_agent).expect("parse run --debug") {
            CliCommand::Run(opts) => assert!(opts.debug),
            other => panic!("expected Run, got {other:?}"),
        }

        // --debug after --agent, before --.
        let after_agent = to_vec(&["run", "--agent", "claude", "--debug", "--", "claude"]);
        assert!(cli::args_request_debug(&after_agent));
        match parse_cli(after_agent).expect("parse run --agent claude --debug") {
            CliCommand::Run(opts) => assert!(opts.debug),
            other => panic!("expected Run, got {other:?}"),
        }

        // --debug after -- belongs to guest command, not gshell.
        let after_sep = to_vec(&["run", "--", "claude", "--debug"]);
        assert!(!cli::args_request_debug(&after_sep));
        match parse_cli(after_sep).expect("parse run -- claude --debug") {
            CliCommand::Run(opts) => {
                assert!(!opts.debug);
                assert_eq!(opts.command, vec!["claude", "--debug"]);
            }
            other => panic!("expected Run, got {other:?}"),
        }

        // --debug after positional guest command belongs to guest command, not gshell.
        let after_pos = to_vec(&["run", "--agent", "claude", "claude", "--debug"]);
        assert!(!cli::args_request_debug(&after_pos));
        match parse_cli(after_pos).expect("parse positional claude --debug") {
            CliCommand::Run(opts) => {
                assert!(!opts.debug);
                assert_eq!(opts.command, vec!["claude", "--debug"]);
            }
            other => panic!("expected Run, got {other:?}"),
        }

        // --debug as the value of --env must not trigger debug logging.
        let as_env_val = to_vec(&[
            "run", "--env", "--debug", "--agent", "claude", "--", "claude",
        ]);
        assert!(!cli::args_request_debug(&as_env_val));
    }

    #[test]
    fn test_build_claude_seed_json_injects_safe_fetch_and_preserves_existing() {
        let base = env::temp_dir().join(format!("gshell-claude-seed-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).expect("mkdir");
        let gw_servers = vec!["github".to_string(), "linear".to_string()];

        // 1. Missing host file with safe-fetch and gateway MCPs creates minimal mcpServers seed.
        let generated = runner::build_claude_seed_json(
            None,
            Some("/run/gshell/gshell-guest"),
            Some("/run/gshell/gshell-guest"),
            &gw_servers,
        )
        .expect("build none")
        .expect("some bytes");
        let parsed: serde_json::Value = serde_json::from_slice(&generated).expect("parse gen");
        assert_eq!(
            parsed["mcpServers"]["penguintech-safe-fetch"],
            json!({
                "type": "stdio",
                "command": "/run/gshell/gshell-guest",
                "args": ["--mcp-stdio"]
            })
        );
        assert_eq!(
            parsed["mcpServers"]["github"],
            json!({
                "type": "stdio",
                "command": "/run/gshell/gshell-guest",
                "args": ["--mcp-stdio", "--server", "github"]
            })
        );
        assert_eq!(
            parsed["mcpServers"]["linear"],
            json!({
                "type": "stdio",
                "command": "/run/gshell/gshell-guest",
                "args": ["--mcp-stdio", "--server", "linear"]
            })
        );

        // 2. Existing host file preserves OAuth state and sibling MCP servers.
        let host_file = base.join(".claude.json");
        fs::write(
            &host_file,
            r#"{"oauthAccount":{"id":"u1"},"mcpServers":{"other":{"command":"other-mcp","args":[]}}}"#,
        )
        .expect("write host claude.json");
        let merged = runner::build_claude_seed_json(
            Some(&host_file),
            Some("/run/gshell/gshell-guest"),
            Some("/run/gshell/gshell-guest"),
            &gw_servers,
        )
        .expect("build merged")
        .expect("some merged");
        let merged_val: serde_json::Value = serde_json::from_slice(&merged).expect("parse merged");
        assert_eq!(merged_val["oauthAccount"]["id"], "u1");
        assert_eq!(merged_val["mcpServers"]["other"]["command"], "other-mcp");
        assert_eq!(
            merged_val["mcpServers"]["penguintech-safe-fetch"]["command"],
            "/run/gshell/gshell-guest"
        );
        assert_eq!(
            merged_val["mcpServers"]["penguintech-safe-fetch"]["args"],
            json!(["--mcp-stdio"])
        );
        assert_eq!(
            merged_val["mcpServers"]["github"]["args"],
            json!(["--mcp-stdio", "--server", "github"])
        );

        // 3. Invalid JSON falls back to unmodified original bytes.
        let bad_file = base.join("bad.json");
        fs::write(&bad_file, b"{not valid json").expect("write bad");
        let fallback = runner::build_claude_seed_json(
            Some(&bad_file),
            Some("/run/gshell/gshell-guest"),
            Some("/run/gshell/gshell-guest"),
            &gw_servers,
        )
        .expect("build bad")
        .expect("some bad");
        assert_eq!(fallback, b"{not valid json");

        // 4. Without mcp commands, raw bytes are preserved untouched.
        let raw_only = runner::build_claude_seed_json(Some(&host_file), None, None, &[])
            .expect("build raw")
            .expect("some raw");
        assert!(String::from_utf8_lossy(&raw_only).contains("oauthAccount"));
        assert!(!String::from_utf8_lossy(&raw_only).contains("penguintech-safe-fetch"));
        assert!(!String::from_utf8_lossy(&raw_only).contains("\"github\""));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_resolve_workspace_git_subdirectories_and_home_guard() {
        let base = env::temp_dir().join(format!("gshell-ws-git-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let fake_home = base.join("home");
        let repo = fake_home.join("repo");
        let repo_sub = repo.join("sub").join("pkg");
        fs::create_dir_all(repo.join(".git/hooks")).expect("mkdir repo .git");
        fs::create_dir_all(&repo_sub).expect("mkdir repo sub");

        let ws_repo = runner::resolve_workspace_git(&repo_sub, Some(&fake_home), true)
            .expect("resolve repo subdir");
        assert_eq!(
            ws_repo.workspace_host_root,
            fs::canonicalize(&repo).unwrap_or_else(|_| repo.clone())
        );
        assert_eq!(ws_repo.workdir_guest, "/workspace/sub/pkg");
        assert_eq!(ws_repo.extra_binds.len(), 1);
        assert_eq!(ws_repo.extra_binds[0].guest_path, "/workspace/.git/hooks");
        assert!(ws_repo.extra_binds[0].read_only);
        assert!(ws_repo.extra_deny_paths.is_empty());

        // Missing or symlinked .git/hooks falls back to deny masking instead of RO bind.
        let no_hooks_repo = fake_home.join("no-hooks");
        fs::create_dir_all(no_hooks_repo.join(".git")).expect("mkdir no-hooks .git");
        let ws_no_hooks = runner::resolve_workspace_git(&no_hooks_repo, Some(&fake_home), true)
            .expect("resolve no hooks");
        assert!(ws_no_hooks.extra_binds.is_empty());
        assert_eq!(
            ws_no_hooks.extra_deny_paths,
            vec!["/workspace/.git/hooks".to_string()]
        );
        let sym_target = base.join("outside-hooks");
        fs::create_dir_all(&sym_target).expect("mkdir sym target");
        std::os::unix::fs::symlink(&sym_target, no_hooks_repo.join(".git/hooks"))
            .expect("symlink hooks");
        let ws_sym_hooks = runner::resolve_workspace_git(&no_hooks_repo, Some(&fake_home), true)
            .expect("resolve symlink hooks");
        assert!(ws_sym_hooks.extra_binds.is_empty());
        assert_eq!(
            ws_sym_hooks.extra_deny_paths,
            vec!["/workspace/.git/hooks".to_string()]
        );

        // Worktree subdirectory resolves enclosing .git file and mounts shared common dir.
        let common_dir = fake_home.join("main-repo/.git");
        let wt_gitdir = common_dir.join("worktrees/wt1");
        let wt_root = fake_home.join("wt1");
        let wt_sub = wt_root.join("nested");
        fs::create_dir_all(wt_gitdir.clone()).expect("mkdir wt gitdir");
        fs::create_dir_all(common_dir.join("hooks")).expect("mkdir wt common hooks");
        fs::create_dir_all(&wt_sub).expect("mkdir wt sub");
        fs::write(wt_gitdir.join("commondir"), "../..\n").expect("write commondir");
        fs::write(
            wt_root.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .expect("write wt .git");

        let ws_wt = runner::resolve_workspace_git(&wt_sub, Some(&fake_home), true)
            .expect("resolve worktree subdir");
        assert_eq!(
            ws_wt.workspace_host_root,
            fs::canonicalize(&wt_root).unwrap_or_else(|_| wt_root.clone())
        );
        assert_eq!(ws_wt.workdir_guest, "/workspace/nested");
        assert_eq!(ws_wt.extra_binds.len(), 2);
        assert_eq!(ws_wt.extra_binds[0].guest_path, "/workspace/.git-common");
        assert!(!ws_wt.extra_binds[0].read_only);
        assert_eq!(
            ws_wt.extra_binds[1].guest_path,
            "/workspace/.git-common/hooks"
        );
        assert!(ws_wt.extra_binds[1].read_only);
        assert_eq!(
            ws_wt.extra_env.get("GIT_WORK_TREE").map(String::as_str),
            Some("/workspace")
        );
        assert!(ws_wt.extra_deny_paths.is_empty());

        // Stop before host_home even if host_home/.git exists (never expose raw $HOME).
        let loose_dir = fake_home.join("loose/child");
        fs::create_dir_all(fake_home.join(".git")).expect("mkdir home .git");
        fs::create_dir_all(&loose_dir).expect("mkdir loose");
        let ws_home = runner::resolve_workspace_git(&loose_dir, Some(&fake_home), true)
            .expect("resolve home guard");
        assert_eq!(ws_home.workspace_host_root, loose_dir);
        assert_eq!(ws_home.workdir_guest, "/workspace");
        assert!(ws_home.extra_binds.is_empty());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_resolve_agent_mounts_auto_mounts_host_dot_agents() {
        let base = env::temp_dir().join(format!("gshell-agents-automount-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let fake_home = base.join("home");
        let workdir = base.join("repo");
        let agents_dir = fake_home.join(".agents");
        let custom_dir = base.join("custom-agents");
        let dot_dir = base.join("dot-claude");
        fs::create_dir_all(&workdir).expect("mkdir workdir");
        fs::create_dir_all(&fake_home).expect("mkdir home");
        fs::create_dir_all(&custom_dir).expect("mkdir custom");
        fs::create_dir_all(&dot_dir).expect("mkdir dot");

        let base_opts = RunOptions {
            policy_path: PathBuf::from("/tmp/p.yaml"),
            policy_overlays: Vec::new(),
            no_overlays: false,
            workdir: workdir.clone(),
            mirror_workdir: false,
            agent: Some(AgentKind::Claude),
            agents_dir: base.join("agents"),
            agent_dot: Some((dot_dir.clone(), "/root/.claude".to_string())),
            mounts: Vec::new(),
            name: None,
            rootfs: base.join("rootfs"),
            rootfs_explicit: false,
            rootfs_mode: Some("host".to_string()),
            standalone: false,
            dry_run: true,
            debug: false,
            extra_env: std::collections::BTreeMap::new(),
            command: vec!["claude".to_string()],
        };

        // 1. Missing ~/.agents adds no .agents mounts and does not create it.
        let absent = runner::resolve_sandbox_mounts_with_home(
            &PolicyManifest::default(),
            &base_opts,
            &workdir,
            EffectiveRootfsMode::Host,
            Some(&fake_home),
        )
        .expect("resolve without .agents");
        assert!(!agents_dir.exists(), "must not auto-create ~/.agents");
        assert!(absent
            .host_binds
            .iter()
            .all(|b| !b.guest_path.ends_with("/.agents")));

        // 2. Existing ~/.agents mounts RO at /root/.agents, /sandbox/.agents, and host mirror.
        fs::create_dir_all(&agents_dir).expect("mkdir .agents");
        let canon_agents = fs::canonicalize(&agents_dir).unwrap_or_else(|_| agents_dir.clone());
        let mirror = agents_dir.to_string_lossy().into_owned();
        let present = runner::resolve_sandbox_mounts_with_home(
            &PolicyManifest::default(),
            &base_opts,
            &workdir,
            EffectiveRootfsMode::Host,
            Some(&fake_home),
        )
        .expect("resolve with .agents");
        for dest in ["/root/.agents", "/sandbox/.agents", mirror.as_str()] {
            let bind = present
                .host_binds
                .iter()
                .find(|b| b.guest_path == dest)
                .unwrap_or_else(|| panic!("expected bind at {dest}: {:?}", present.host_binds));
            assert!(bind.read_only, "expected RO bind at {dest}");
            assert_eq!(bind.host_path, canon_agents);
        }

        // 3. Policy deny on /root/.agents skips /root/.agents cleanly while keeping others.
        let mut deny_policy = PolicyManifest::default();
        deny_policy
            .filesystem_policy
            .deny
            .push("/root/.agents".to_string());
        let denied = runner::resolve_sandbox_mounts_with_home(
            &deny_policy,
            &base_opts,
            &workdir,
            EffectiveRootfsMode::Host,
            Some(&fake_home),
        )
        .expect("resolve with denied /root/.agents");
        assert!(denied
            .host_binds
            .iter()
            .all(|b| b.guest_path != "/root/.agents"));
        assert!(denied
            .host_binds
            .iter()
            .any(|b| b.guest_path == "/sandbox/.agents"));

        // 4. Explicit CLI --mount overrides auto-mount.
        let mut cli_opts = base_opts.clone();
        cli_opts.mounts.push(gshell_core::compiler::HostBindMount {
            host_path: custom_dir.clone(),
            guest_path: "/root/.agents".to_string(),
            read_only: false,
        });
        let overridden = runner::resolve_sandbox_mounts_with_home(
            &PolicyManifest::default(),
            &cli_opts,
            &workdir,
            EffectiveRootfsMode::Host,
            Some(&fake_home),
        )
        .expect("resolve with cli override");
        let ov_bind = overridden
            .host_binds
            .iter()
            .find(|b| b.guest_path == "/root/.agents")
            .expect("overridden /root/.agents");
        assert!(!ov_bind.read_only);
        assert_eq!(
            ov_bind.host_path,
            fs::canonicalize(&custom_dir).unwrap_or(custom_dir)
        );

        // 5. Non-agent launches do not auto-mount ~/.agents.
        let mut no_agent_opts = base_opts;
        no_agent_opts.agent = None;
        let no_agent = runner::resolve_sandbox_mounts_with_home(
            &PolicyManifest::default(),
            &no_agent_opts,
            &workdir,
            EffectiveRootfsMode::Host,
            Some(&fake_home),
        )
        .expect("resolve without agent");
        assert!(no_agent
            .host_binds
            .iter()
            .all(|b| !b.guest_path.ends_with("/.agents")));

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_mirror_workdir_mounts_repo_subdir_worktree_and_guards() {
        let base = env::temp_dir().join(format!("gshell-mirror-wd-test-{}", process::id()));
        let _ = fs::remove_dir_all(&base);
        let fake_home = base.join("home");
        let repo = fake_home.join("repo");
        let repo_sub = repo.join("sub").join("pkg");
        fs::create_dir_all(repo.join(".git/hooks")).expect("mkdir repo .git");
        fs::create_dir_all(&repo_sub).expect("mkdir repo sub");

        let mk_opts = |workdir: PathBuf, mirror_workdir: bool| RunOptions {
            policy_path: PathBuf::from("/tmp/p.yaml"),
            policy_overlays: Vec::new(),
            no_overlays: false,
            workdir,
            mirror_workdir,
            agent: None,
            agents_dir: base.join("agents"),
            agent_dot: None,
            mounts: Vec::new(),
            name: None,
            rootfs: base.join("rootfs"),
            rootfs_explicit: false,
            rootfs_mode: Some("host".to_string()),
            standalone: false,
            dry_run: true,
            debug: false,
            extra_env: std::collections::BTreeMap::new(),
            command: vec!["/bin/true".to_string()],
        };

        // 1. Regular repo subdirectory mirrors repo root, keeps /workspace, and masks both hooks paths.
        let canon_repo = fs::canonicalize(&repo).unwrap_or_else(|_| repo.clone());
        let repo_str = canon_repo.to_string_lossy().into_owned();
        let mirrored = runner::resolve_sandbox_mounts_full(
            &PolicyManifest::default(),
            &mk_opts(repo_sub.clone(), true),
            &repo_sub,
            EffectiveRootfsMode::Host,
            Some(&fake_home),
            &[],
        )
        .expect("mirror repo subdir");
        assert!(mirrored
            .host_binds
            .iter()
            .any(|b| b.guest_path == "/workspace" && !b.read_only && b.host_path == canon_repo));
        assert!(mirrored
            .host_binds
            .iter()
            .any(|b| b.guest_path == repo_str && !b.read_only && b.host_path == canon_repo));
        assert_eq!(mirrored.workdir_guest, format!("{repo_str}/sub/pkg"));
        assert!(mirrored
            .host_binds
            .iter()
            .any(|b| b.guest_path == "/workspace/.git/hooks" && b.read_only));
        assert!(mirrored
            .host_binds
            .iter()
            .any(|b| b.guest_path == format!("{repo_str}/.git/hooks") && b.read_only));
        assert!(!mirrored
            .extra_deny_paths
            .contains(&"/workspace/.git/hooks".to_string()));
        assert!(!mirrored
            .extra_deny_paths
            .contains(&format!("{repo_str}/.git/hooks")));

        // 2. Worktree subdirectory updates GIT_WORK_TREE and workdir_guest to mirrored path.
        let common_dir = fake_home.join("main-repo/.git");
        let wt_gitdir = common_dir.join("worktrees/wt1");
        let wt_root = fake_home.join("wt1");
        let wt_sub = wt_root.join("nested");
        fs::create_dir_all(&wt_gitdir).expect("mkdir wt gitdir");
        fs::create_dir_all(&wt_sub).expect("mkdir wt sub");
        fs::write(wt_gitdir.join("commondir"), "../..\n").expect("write commondir");
        fs::write(
            wt_root.join(".git"),
            format!("gitdir: {}\n", wt_gitdir.display()),
        )
        .expect("write wt .git");
        let canon_wt = fs::canonicalize(&wt_root).unwrap_or_else(|_| wt_root.clone());
        let wt_str = canon_wt.to_string_lossy().into_owned();
        let wt_res = runner::resolve_sandbox_mounts_full(
            &PolicyManifest::default(),
            &mk_opts(wt_sub.clone(), true),
            &wt_sub,
            EffectiveRootfsMode::Host,
            Some(&fake_home),
            &[],
        )
        .expect("mirror worktree subdir");
        assert_eq!(wt_res.workdir_guest, format!("{wt_str}/nested"));
        assert_eq!(
            wt_res.extra_env.get("GIT_WORK_TREE").map(String::as_str),
            Some(wt_str.as_str())
        );
        assert_eq!(
            wt_res.extra_env.get("GIT_DIR").map(String::as_str),
            Some("/workspace/.git-common/worktrees/wt1")
        );

        // 3. Refuses to mirror $HOME or a path overlapping an RO host bind.
        let home_res = runner::resolve_sandbox_mounts_full(
            &PolicyManifest::default(),
            &mk_opts(fake_home.clone(), true),
            &fake_home,
            EffectiveRootfsMode::Host,
            Some(&fake_home),
            &[],
        )
        .expect("home mirror fallback");
        assert_eq!(home_res.workdir_guest, "/workspace");
        assert!(home_res
            .host_binds
            .iter()
            .all(|b| b.guest_path != fake_home.to_string_lossy()));

        let ro_binds = vec![gshell_core::compiler::HostBindMount {
            host_path: repo_sub.clone(),
            guest_path: format!("{repo_str}/sub"),
            read_only: true,
        }];
        let overlap_res = runner::resolve_sandbox_mounts_full(
            &PolicyManifest::default(),
            &mk_opts(repo_sub.clone(), true),
            &repo_sub,
            EffectiveRootfsMode::Host,
            Some(&fake_home),
            &ro_binds,
        )
        .expect("ro overlap fallback");
        assert_eq!(overlap_res.workdir_guest, "/workspace/sub/pkg");
        assert!(overlap_res
            .host_binds
            .iter()
            .all(|b| b.guest_path != repo_str));

        let _ = fs::remove_dir_all(&base);
    }
}
