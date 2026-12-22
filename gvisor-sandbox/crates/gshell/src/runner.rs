//! Sandbox orchestration, git worktree mounting, and runtime execution for `gshell run`.
//!
//! Handles `gshelld` auto-spawning, standalone in-process proxy mode, git worktree
//! detection, plan compilation, `--dry-run` output, and guaranteed cleanup.

use crate::cli::{find_companion_binary, find_executable_on_path, RunOptions};
use gshell_core::compiler::{
    compile_linux_runsc, compile_macos_sentrydarwin, HostBindMount, SandboxCompileInput,
};
use gshell_core::crypto::generate_capability_token;
use gshell_core::flags::FeatureFlags;
use gshell_core::ipc::{
    default_control_socket_path, send_daemon_request, DaemonRequest, DaemonResponse,
};
use gshell_core::policy::PolicyManifest;
use gshell_core::proxy::{start_tcp_proxy, start_uds_proxy, EgressProxyHandle, ProxySessionConfig};
use gshell_core::telemetry::TelemetryHandle;
use serde_json::json;
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

/// Holds the active egress proxy registration for either daemon or standalone mode.
///
/// Ensures sandbox deregistration or in-process proxy shutdown runs even on early
/// exit or dry-run paths.
struct ActiveSession {
    sandbox_id: String,
    egress_uds: Option<PathBuf>,
    egress_tcp: Option<SocketAddr>,
    hmac_secret: String,
    socket_path: PathBuf,
    standalone_proxy: Option<EgressProxyHandle>,
    standalone_dir: Option<PathBuf>,
    deregistered: bool,
}

impl ActiveSession {
    /// Releases daemon registration or standalone proxy resources once.
    ///
    /// Safe to invoke explicitly before exit as well as via `Drop`.
    fn cleanup(&mut self) {
        if self.deregistered {
            return;
        }
        self.deregistered = true;
        if let Some(proxy) = self.standalone_proxy.take() {
            proxy.shutdown();
        } else {
            let _ = send_daemon_request(
                &self.socket_path,
                &DaemonRequest::DeregisterSandbox {
                    sandbox_id: self.sandbox_id.clone(),
                },
            );
        }
        if let Some(dir) = self.standalone_dir.take() {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

impl Drop for ActiveSession {
    /// Ensures proxy resources are cleaned up if an error path unwinds early.
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// Ensures `gshelld` is reachable on `socket_path`, auto-spawning it detached if down.
///
/// Launches `gshelld` in a new session via `setsid()` and polls `Ping` for up to 3s.
pub fn ensure_daemon_running(socket_path: &Path) -> Result<(), String> {
    if matches!(
        send_daemon_request(socket_path, &DaemonRequest::Ping),
        Ok(DaemonResponse::Pong { .. })
    ) {
        return Ok(());
    }

    let gshelld_bin = find_companion_binary("gshelld");
    let mut cmd = Command::new(&gshelld_bin);
    cmd.arg("--socket")
        .arg(socket_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let _child = cmd.spawn().map_err(|e| {
        format!(
            "failed to auto-spawn gshelld ({}): {e}",
            gshelld_bin.display()
        )
    })?;

    for _ in 0..30 {
        if matches!(
            send_daemon_request(socket_path, &DaemonRequest::Ping),
            Ok(DaemonResponse::Pong { .. })
        ) {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }

    Err(format!(
        "gshelld did not respond on {} within 3s after auto-spawn",
        socket_path.display()
    ))
}

/// Detects git worktree `.git` pointer files and returns extra bind mount and env vars.
///
/// When `workdir/.git` is a regular file containing `gitdir: ...`, resolves the
/// shared git common directory and mounts it at `/workspace/.git-common` (`rw`).
pub fn detect_git_worktree(
    workdir: &Path,
) -> Result<(Option<HostBindMount>, BTreeMap<String, String>), String> {
    let dot_git = workdir.join(".git");
    if !dot_git.is_file() {
        return Ok((None, BTreeMap::new()));
    }
    let content = fs::read_to_string(&dot_git)
        .map_err(|e| format!("failed to read {}: {e}", dot_git.display()))?;
    let Some(raw_gitdir) = content
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))
        .map(str::trim)
    else {
        return Ok((None, BTreeMap::new()));
    };

    let gitdir_path = {
        let p = PathBuf::from(raw_gitdir);
        let joined = if p.is_absolute() { p } else { workdir.join(p) };
        fs::canonicalize(&joined).unwrap_or(joined)
    };

    let commondir_file = gitdir_path.join("commondir");
    let common_dir = if commondir_file.is_file() {
        let rel = fs::read_to_string(&commondir_file)
            .map_err(|e| format!("failed to read {}: {e}", commondir_file.display()))?;
        let trimmed = rel.trim();
        let candidate = gitdir_path.join(trimmed);
        fs::canonicalize(&candidate).unwrap_or(candidate)
    } else if gitdir_path
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        == Some("worktrees")
    {
        gitdir_path
            .parent()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| gitdir_path.clone())
    } else {
        gitdir_path.clone()
    };

    let mut env_vars = BTreeMap::new();
    let guest_git_dir = if let Ok(rel) = gitdir_path.strip_prefix(&common_dir) {
        if rel.as_os_str().is_empty() {
            "/workspace/.git-common".to_string()
        } else {
            format!("/workspace/.git-common/{}", rel.display())
        }
    } else {
        "/workspace/.git-common".to_string()
    };
    env_vars.insert("GIT_DIR".to_string(), guest_git_dir);
    env_vars.insert("GIT_WORK_TREE".to_string(), "/workspace".to_string());

    let mount = HostBindMount {
        host_path: common_dir,
        guest_path: "/workspace/.git-common".to_string(),
        read_only: false,
    };
    Ok((Some(mount), env_vars))
}

/// Executes `gshell run`, supporting `--standalone`, `--dry-run`, Linux `runsc`, and macOS `sentrydarwin`.
///
/// Compiles the platform plan, updates `gshelld` PID tracking, records boot
/// latency telemetry, and always cleans up bundle directories and registrations.
pub fn execute_run(opts: RunOptions, telemetry: &TelemetryHandle) -> Result<i32, String> {
    let start_instant = Instant::now();
    let workdir = fs::canonicalize(&opts.workdir).unwrap_or_else(|_| opts.workdir.clone());
    let policy = PolicyManifest::from_yaml_file(&opts.policy_path)
        .map_err(|e| format!("failed to load policy {}: {e}", opts.policy_path.display()))?;
    if let Err(errs) = policy.validate() {
        return Err(format!(
            "policy validation failed for {}: {}",
            opts.policy_path.display(),
            errs.join("; ")
        ));
    }

    let flags = FeatureFlags::load();
    let socket_path = default_control_socket_path();
    let mut session = if opts.standalone {
        start_standalone_session(&policy, &flags, &socket_path)?
    } else {
        start_daemon_session(&opts, &workdir, &socket_path)?
    };

    let mut host_binds = Vec::with_capacity(opts.mounts.len() + 2);
    if !opts.mounts.iter().any(|m| m.guest_path == "/workspace") {
        host_binds.push(HostBindMount {
            host_path: workdir.clone(),
            guest_path: "/workspace".to_string(),
            read_only: false,
        });
    }
    host_binds.extend(opts.mounts.iter().cloned());
    let mut extra_env = BTreeMap::new();

    let (wt_mount, wt_env) = detect_git_worktree(&workdir)?;
    if let Some(m) = wt_mount {
        host_binds.push(m);
    }
    extra_env.extend(wt_env);

    if let Some((host_dot, guest_dot)) = &opts.agent_dot {
        host_binds.push(HostBindMount {
            host_path: host_dot.clone(),
            guest_path: guest_dot.clone(),
            read_only: false,
        });
        extra_env.insert("GSHELL_SANDBOX_DOT".to_string(), guest_dot.clone());
    }

    let bundle_dir = env::temp_dir().join(format!("gshell-bundle-{}", session.sandbox_id));
    fs::create_dir_all(&bundle_dir)
        .map_err(|e| format!("failed to create bundle dir {}: {e}", bundle_dir.display()))?;
    let _ = fs::set_permissions(&bundle_dir, fs::Permissions::from_mode(0o700));

    let compile_input = SandboxCompileInput {
        sandbox_id: session.sandbox_id.clone(),
        rootfs_dir: opts.rootfs.clone(),
        bundle_dir: bundle_dir.clone(),
        workdir_guest: "/workspace".to_string(),
        command: opts.command.clone(),
        extra_env,
        host_binds,
        egress_uds_host: session.egress_uds.clone(),
        macos_proxy_addr: session.egress_tcp,
        guest_proxy_port: 3128,
        hmac_secret: session.hmac_secret.clone(),
    };

    let result = run_platform_plan(
        &policy,
        &compile_input,
        &flags,
        &opts,
        &mut session,
        &bundle_dir,
        start_instant,
        telemetry,
    );

    session.cleanup();
    let _ = fs::remove_dir_all(&bundle_dir);
    result
}

/// Starts an in-process egress proxy session for `gshell run --standalone`.
///
/// Generates a fresh `gs-<12-hex>` sandbox ID and 256-bit HMAC secret locally
/// without contacting `gshelld`.
fn start_standalone_session(
    policy: &PolicyManifest,
    flags: &FeatureFlags,
    socket_path: &Path,
) -> Result<ActiveSession, String> {
    let tok =
        generate_capability_token().map_err(|e| format!("failed to generate sandbox ID: {e}"))?;
    let sandbox_id = format!("gs-{}", &tok[..12]);
    let hmac_secret =
        generate_capability_token().map_err(|e| format!("failed to generate HMAC secret: {e}"))?;

    let proxy_cfg = ProxySessionConfig {
        sandbox_id: sandbox_id.clone(),
        policy: Arc::new(policy.clone()),
        hmac_secret: hmac_secret.clone(),
        require_hmac: true,
        flags: flags.clone(),
        host_gateway_ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
    };

    if cfg!(target_os = "macos") {
        let addr: SocketAddr = "127.0.0.1:0".parse().expect("valid loopback addr");
        let handle = start_tcp_proxy(addr, proxy_cfg, None)?;
        let bound = handle.local_tcp_addr();
        Ok(ActiveSession {
            sandbox_id,
            egress_uds: None,
            egress_tcp: bound,
            hmac_secret,
            socket_path: socket_path.to_path_buf(),
            standalone_proxy: Some(handle),
            standalone_dir: None,
            deregistered: false,
        })
    } else {
        let dir = env::temp_dir().join(format!("gshell-standalone-{sandbox_id}"));
        fs::create_dir_all(&dir).map_err(|e| format!("failed to create {}: {e}", dir.display()))?;
        let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
        let uds_path = dir.join("egress.sock");
        let handle = start_uds_proxy(&uds_path, proxy_cfg, None)?;
        let actual_uds = handle.uds_path().map(Path::to_path_buf).or(Some(uds_path));
        Ok(ActiveSession {
            sandbox_id,
            egress_uds: actual_uds,
            egress_tcp: None,
            hmac_secret,
            socket_path: socket_path.to_path_buf(),
            standalone_proxy: Some(handle),
            standalone_dir: Some(dir),
            deregistered: false,
        })
    }
}

/// Registers a sandbox with `gshelld` (auto-spawning the daemon if needed).
///
/// Requests a TCP proxy listener on macOS and a UDS proxy listener on Linux.
fn start_daemon_session(
    opts: &RunOptions,
    workdir: &Path,
    socket_path: &Path,
) -> Result<ActiveSession, String> {
    ensure_daemon_running(socket_path)?;
    let listen_tcp = if cfg!(target_os = "macos") {
        Some("127.0.0.1:0".to_string())
    } else {
        None
    };

    let resp = send_daemon_request(
        socket_path,
        &DaemonRequest::RegisterSandbox {
            sandbox_id: None,
            name: opts.name.clone(),
            workdir: workdir.to_string_lossy().into_owned(),
            policy_path: opts.policy_path.to_string_lossy().into_owned(),
            listen_tcp,
            require_hmac: true,
        },
    )?;

    match resp {
        DaemonResponse::SandboxRegistered {
            sandbox_id,
            egress_uds,
            egress_tcp,
            hmac_secret,
        } => {
            let parsed_tcp =
                match egress_tcp {
                    Some(addr_str) => Some(addr_str.parse::<SocketAddr>().map_err(|e| {
                        format!("invalid egress_tcp '{addr_str}' from gshelld: {e}")
                    })?),
                    None => None,
                };
            Ok(ActiveSession {
                sandbox_id,
                egress_uds: egress_uds.map(PathBuf::from),
                egress_tcp: parsed_tcp,
                hmac_secret,
                socket_path: socket_path.to_path_buf(),
                standalone_proxy: None,
                standalone_dir: None,
                deregistered: false,
            })
        }
        DaemonResponse::Error { message } => {
            Err(format!("gshelld rejected sandbox registration: {message}"))
        }
        other => Err(format!("unexpected response from gshelld: {other:?}")),
    }
}

/// Compiles and either prints (`--dry-run`) or executes the platform sandbox plan.
///
/// Dispatches `compile_linux_runsc` on Linux and `compile_macos_sentrydarwin` on macOS.
#[allow(clippy::too_many_arguments)]
fn run_platform_plan(
    policy: &PolicyManifest,
    input: &SandboxCompileInput,
    flags: &FeatureFlags,
    opts: &RunOptions,
    session: &mut ActiveSession,
    bundle_dir: &Path,
    start_instant: Instant,
    telemetry: &TelemetryHandle,
) -> Result<i32, String> {
    #[cfg(target_os = "linux")]
    {
        let _ = flags;
        let plan = compile_linux_runsc(policy, input)?;
        if opts.dry_run {
            let out = json!({
                "platform": "linux",
                "sandbox_id": session.sandbox_id,
                "oci_config_json": plan.oci_config_json,
                "runsc_args": plan.runsc_args,
                "systemd_user_args": plan.systemd_user_args,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&out)
                    .map_err(|e| format!("failed to serialize dry-run plan: {e}"))?
            );
            return Ok(0);
        }

        if !opts.rootfs.is_dir() {
            return Err(format!(
                "guest rootfs directory not found: {} (run `gshell rootfs build` or `scripts/setup-gshell.sh`)",
                opts.rootfs.display()
            ));
        }
        let runsc_bin = find_executable_on_path("runsc").ok_or_else(|| {
            "required runtime `runsc` not found on PATH; run scripts/setup-gshell.sh to install gVisor"
                .to_string()
        })?;

        let config_path = bundle_dir.join("config.json");
        let config_json_str = serde_json::to_string_pretty(&plan.oci_config_json)
            .map_err(|e| format!("failed to serialize OCI config.json: {e}"))?;
        fs::write(&config_path, config_json_str.as_bytes())
            .map_err(|e| format!("failed to write {}: {e}", config_path.display()))?;

        let mut full_runsc_args = plan.runsc_args.clone();
        full_runsc_args.push("run".to_string());
        full_runsc_args.push("--bundle".to_string());
        full_runsc_args.push(bundle_dir.to_string_lossy().into_owned());
        full_runsc_args.push(session.sandbox_id.clone());

        let mut cmd =
            build_linux_runsc_command(&runsc_bin, &full_runsc_args, &plan.systemd_user_args);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn runsc sandbox: {e}"))?;

        let boot_ms = start_instant.elapsed().as_secs_f64() * 1000.0;
        telemetry.record_sandbox_start(boot_ms);
        if !opts.standalone {
            let _ = send_daemon_request(
                &session.socket_path,
                &DaemonRequest::UpdateSandboxPid {
                    sandbox_id: session.sandbox_id.clone(),
                    pid: child.id(),
                },
            );
        }

        let status = child
            .wait()
            .map_err(|e| format!("failed waiting for runsc sandbox: {e}"))?;
        Ok(exit_code_from_status(status))
    }

    #[cfg(target_os = "macos")]
    {
        let plan = compile_macos_sentrydarwin(policy, input, flags)?;
        if opts.dry_run {
            let out = json!({
                "platform": "macos",
                "sandbox_id": session.sandbox_id,
                "sentrydarwin_args": plan.sentrydarwin_args,
                "seatbelt_profile": plan.seatbelt_profile,
            });
            println!(
                "{}",
                serde_json::to_string_pretty(&out)
                    .map_err(|e| format!("failed to serialize dry-run plan: {e}"))?
            );
            return Ok(0);
        }

        let sentry_bin = find_executable_on_path("sentrydarwin").ok_or_else(|| {
            "required runtime `sentrydarwin` not found on PATH; run scripts/setup-gshell.sh to install gVisor macOS runtime"
                .to_string()
        })?;
        let sandbox_exec = find_executable_on_path("sandbox-exec")
            .ok_or_else(|| "macOS `sandbox-exec` not found on PATH".to_string())?;

        let mut cmd = if !plan.seatbelt_profile.is_empty() {
            let mut c = Command::new(sandbox_exec);
            c.arg("-p").arg(&plan.seatbelt_profile).arg(&sentry_bin);
            c
        } else {
            Command::new(&sentry_bin)
        };
        cmd.args(&plan.sentrydarwin_args);
        cmd.arg("--");
        cmd.args(&opts.command);

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn sentrydarwin sandbox: {e}"))?;

        let boot_ms = start_instant.elapsed().as_secs_f64() * 1000.0;
        telemetry.record_sandbox_start(boot_ms);
        if !opts.standalone {
            let _ = send_daemon_request(
                &session.socket_path,
                &DaemonRequest::UpdateSandboxPid {
                    sandbox_id: session.sandbox_id.clone(),
                    pid: child.id(),
                },
            );
        }

        let status = child
            .wait()
            .map_err(|e| format!("failed waiting for sentrydarwin sandbox: {e}"))?;
        Ok(exit_code_from_status(status))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (
            policy,
            input,
            flags,
            opts,
            session,
            bundle_dir,
            start_instant,
            telemetry,
        );
        Err("gshell run is only supported on Linux (runsc) and macOS (sentrydarwin)".to_string())
    }
}

/// Builds the Linux `runsc` command, wrapping with `systemd-run` and `unshare -Ur` when available.
///
/// Leaves `runsc` direct when already running as root or when systemd user scopes
/// are unavailable in the current session.
#[cfg(target_os = "linux")]
fn build_linux_runsc_command(
    runsc_bin: &Path,
    runsc_args: &[String],
    systemd_user_args: &[String],
) -> Command {
    let mut inner_parts: Vec<String> = Vec::new();
    let is_root = unsafe { libc::geteuid() } == 0;
    if !is_root {
        if let Some(unshare_bin) = find_executable_on_path("unshare") {
            inner_parts.push(unshare_bin.to_string_lossy().into_owned());
            inner_parts.push("-Ur".to_string());
        }
    }
    inner_parts.push(runsc_bin.to_string_lossy().into_owned());
    inner_parts.extend(runsc_args.iter().cloned());

    let has_user_bus = env::var_os("XDG_RUNTIME_DIR")
        .map(|d| PathBuf::from(d).join("bus").exists())
        .unwrap_or(false);
    if !systemd_user_args.is_empty() && has_user_bus {
        if let Some(systemd_run) = find_executable_on_path("systemd-run") {
            let mut cmd = Command::new(systemd_run);
            cmd.args(systemd_user_args);
            cmd.arg("--");
            cmd.args(&inner_parts);
            return cmd;
        }
    }

    let mut cmd = Command::new(&inner_parts[0]);
    cmd.args(&inner_parts[1..]);
    cmd
}

/// Translates a child `ExitStatus` into a standard Unix shell exit code.
///
/// Maps signal terminations to `128 + signal` when `code()` is `None`.
fn exit_code_from_status(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        code
    } else if let Some(sig) = status.signal() {
        128 + sig
    } else {
        1
    }
}
