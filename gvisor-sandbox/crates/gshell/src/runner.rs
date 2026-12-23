//! Sandbox orchestration, git worktree mounting, and runtime execution for `gshell run`.
//!
//! Handles `gshelld` auto-spawning, standalone in-process proxy mode, git worktree
//! detection, plan compilation, `--dry-run` output, and guaranteed cleanup.

use crate::cli::{
    expand_tilde_path, find_companion_binary, find_executable_on_path, parse_agent_dot_spec,
    resolve_effective_overlays, RunOptions,
};
use gshell_core::agent::GUEST_AGENT_MOUNT_DIR;
#[cfg(target_os = "linux")]
use gshell_core::compiler::compile_linux_runsc;
#[cfg(target_os = "macos")]
use gshell_core::compiler::compile_macos_sentrydarwin;
use gshell_core::compiler::{HostBindMount, SandboxCompileInput};
use gshell_core::crypto::generate_capability_token;
use gshell_core::flags::FeatureFlags;
use gshell_core::ipc::{
    default_control_socket_path, default_runtime_dir, send_daemon_request, DaemonRequest,
    DaemonResponse,
};
#[cfg(target_os = "linux")]
use gshell_core::landlock::{
    enforce_ruleset_fd_pre_exec, prepare_landlock_for_linux_runsc, PreparedLandlock,
};
use gshell_core::layering::LayerKind;
use gshell_core::peer_cred::ensure_user_scoped_dir;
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

/// Resolved multi-mount bind table, environment additions, and auto-deny paths.
///
/// Built deterministically by [`resolve_sandbox_mounts`] before plan compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMounts {
    /// Merged host bind mounts sorted by guest destination path.
    pub host_binds: Vec<HostBindMount>,
    /// Extra environment variables (git worktree paths, `GSHELL_SANDBOX_DOT`).
    pub extra_env: BTreeMap<String, String>,
    /// Additional masked guest paths (such as `.git/hooks` and `.git-common/hooks`).
    pub extra_deny_paths: Vec<String>,
    /// Initial guest working directory (`/workspace` when mounted, else `/sandbox`).
    pub workdir_guest: String,
}

/// Resolves workdir, policy mounts, agent dot-dir, and CLI `--mount` overrides.
///
/// Applies precedence `workdir < policy.filesystem_policy.mounts < --agent-dot < --mount`,
/// honors `include_workdir` and `optional`, auto-creates missing `--agent-dot` dirs
/// with `0700` permissions on real runs, and masks git hooks when enabled.
pub fn resolve_sandbox_mounts(
    policy: &PolicyManifest,
    opts: &RunOptions,
    workdir: &Path,
) -> Result<ResolvedMounts, String> {
    let mut bind_map: BTreeMap<String, HostBindMount> = BTreeMap::new();
    let mut extra_env: BTreeMap<String, String> = BTreeMap::new();
    let mut extra_deny_paths: Vec<String> = Vec::new();
    let mut effective_agent_dot = opts.agent_dot.clone();

    if let Some(agent) = opts.agent {
        extra_deny_paths.extend(agent.other_agents_legacy_deny_paths());
        let agent_stage_dir = opts.agents_dir.join(agent.as_str());
        if opts.dry_run {
            let host_path = if agent_stage_dir.exists() {
                fs::canonicalize(&agent_stage_dir).unwrap_or(agent_stage_dir)
            } else {
                agent_stage_dir
            };
            bind_map.insert(
                GUEST_AGENT_MOUNT_DIR.to_string(),
                HostBindMount {
                    host_path,
                    guest_path: GUEST_AGENT_MOUNT_DIR.to_string(),
                    read_only: true,
                },
            );
        } else if agent.is_staged_in(&opts.agents_dir) {
            let host_path = fs::canonicalize(&agent_stage_dir).unwrap_or(agent_stage_dir);
            bind_map.insert(
                GUEST_AGENT_MOUNT_DIR.to_string(),
                HostBindMount {
                    host_path,
                    guest_path: GUEST_AGENT_MOUNT_DIR.to_string(),
                    read_only: true,
                },
            );
        } else if opts
            .rootfs
            .join("usr/local/bin")
            .join(agent.binary_name())
            .exists()
        {
            tracing::warn!(
                agent = agent.as_str(),
                stage_dir = %agent_stage_dir.display(),
                "using legacy agent binary inside shared rootfs; stage per-agent dir to isolate"
            );
        } else {
            return Err(format!(
                "agent '{}' is not staged at {}; run 'gshell rootfs build --agents {}' or 'scripts/setup-gshell.sh --agents {}'",
                agent.as_str(),
                agent_stage_dir.display(),
                agent.as_str(),
                agent.as_str()
            ));
        }
        if effective_agent_dot.is_none() {
            effective_agent_dot = Some(parse_agent_dot_spec(agent.default_dot_rel())?);
        }
    }

    if policy.filesystem_policy.include_workdir {
        bind_map.insert(
            "/workspace".to_string(),
            HostBindMount {
                host_path: workdir.to_path_buf(),
                guest_path: "/workspace".to_string(),
                read_only: false,
            },
        );
        let (wt_mount, wt_env) = detect_git_worktree(workdir)?;
        if let Some(m) = wt_mount {
            bind_map.insert(m.guest_path.clone(), m);
            extra_env.extend(wt_env);
            if policy.filesystem_policy.protect_git_hooks {
                extra_deny_paths.push("/workspace/.git-common/hooks".to_string());
            }
        } else if workdir.join(".git").is_dir() && policy.filesystem_policy.protect_git_hooks {
            extra_deny_paths.push("/workspace/.git/hooks".to_string());
        }
    }

    for pm in &policy.filesystem_policy.mounts {
        let raw_host = expand_tilde_path(&pm.host)?;
        if !opts.dry_run && !raw_host.exists() {
            if pm.optional {
                tracing::warn!(
                    host = %raw_host.display(),
                    guest = %pm.guest,
                    "skipping missing optional policy mount"
                );
                continue;
            }
            return Err(format!(
                "required policy mount host path does not exist: {}",
                raw_host.display()
            ));
        }
        let host_path = if raw_host.exists() {
            fs::canonicalize(&raw_host).unwrap_or(raw_host)
        } else {
            raw_host
        };
        bind_map.insert(
            pm.guest.clone(),
            HostBindMount {
                host_path,
                guest_path: pm.guest.clone(),
                read_only: pm.read_only,
            },
        );
    }

    if let Some((host_dot, guest_dot)) = &effective_agent_dot {
        if !opts.dry_run && !host_dot.exists() {
            fs::create_dir_all(host_dot).map_err(|e| {
                format!(
                    "failed to create --agent-dot directory {}: {e}",
                    host_dot.display()
                )
            })?;
            let _ = fs::set_permissions(host_dot, fs::Permissions::from_mode(0o700));
        }
        let resolved_dot = if host_dot.exists() {
            fs::canonicalize(host_dot).unwrap_or_else(|_| host_dot.clone())
        } else {
            host_dot.clone()
        };
        bind_map.insert(
            guest_dot.clone(),
            HostBindMount {
                host_path: resolved_dot,
                guest_path: guest_dot.clone(),
                read_only: false,
            },
        );
        extra_env.insert("GSHELL_SANDBOX_DOT".to_string(), guest_dot.clone());
    }

    for m in &opts.mounts {
        if !opts.dry_run && !m.host_path.exists() {
            return Err(format!(
                "--mount host path does not exist: {}",
                m.host_path.display()
            ));
        }
        let resolved_host = if m.host_path.exists() {
            fs::canonicalize(&m.host_path).unwrap_or_else(|_| m.host_path.clone())
        } else {
            m.host_path.clone()
        };
        bind_map.insert(
            m.guest_path.clone(),
            HostBindMount {
                host_path: resolved_host,
                guest_path: m.guest_path.clone(),
                read_only: m.read_only,
            },
        );
    }

    let workdir_guest = if bind_map.contains_key("/workspace") {
        "/workspace".to_string()
    } else {
        "/sandbox".to_string()
    };

    Ok(ResolvedMounts {
        host_binds: bind_map.into_values().collect(),
        extra_env,
        extra_deny_paths,
        workdir_guest,
    })
}

/// Resolves the host runtime binary (`runsc` or `sentrydarwin`) path when installed.
fn find_runtime_binary(name: &str) -> Option<PathBuf> {
    let companion = find_companion_binary(name);
    if companion.is_file() {
        Some(companion)
    } else {
        find_executable_on_path(name)
    }
}

/// Executes `gshell run`, supporting `--standalone`, `--dry-run`, Linux `runsc`, and macOS `sentrydarwin`.
///
/// Compiles the platform plan, updates `gshelld` PID tracking, records boot
/// latency telemetry, and always cleans up bundle directories and registrations.
pub fn execute_run(opts: RunOptions, telemetry: &TelemetryHandle) -> Result<i32, String> {
    let start_instant = Instant::now();
    let workdir = fs::canonicalize(&opts.workdir).unwrap_or_else(|_| opts.workdir.clone());
    let effective_overlays = resolve_effective_overlays(
        &opts.policy_path,
        LayerKind::Policy,
        &opts.policy_overlays,
        opts.no_overlays,
    )?;
    let policy = PolicyManifest::load_with_overlays(&opts.policy_path, &effective_overlays)
        .map_err(|e| format!("failed to load policy {}: {e}", opts.policy_path.display()))?;
    if let Err(errs) = policy.validate() {
        return Err(format!(
            "policy validation failed for {}: {}",
            opts.policy_path.display(),
            errs.join("; ")
        ));
    }
    let effective_policy = match opts.agent {
        Some(a) => policy.scoped_for_agent(a),
        None => policy,
    };

    let flags = FeatureFlags::load();
    let socket_path = default_control_socket_path();
    let mut session = if opts.dry_run {
        let dry_bundle_dir = env::temp_dir().join("gshell-bundle-gs-dryrun000000");
        ActiveSession {
            sandbox_id: "gs-dryrun000000".to_string(),
            egress_uds: if cfg!(target_os = "macos") {
                None
            } else {
                Some(dry_bundle_dir.join("egress.sock"))
            },
            egress_tcp: if cfg!(target_os = "macos") {
                Some("127.0.0.1:0".parse().expect("valid loopback addr"))
            } else {
                None
            },
            hmac_secret: "0".repeat(64),
            socket_path,
            standalone_proxy: None,
            standalone_dir: None,
            deregistered: true,
        }
    } else if opts.standalone {
        start_standalone_session(&effective_policy, &flags, &socket_path)?
    } else {
        start_daemon_session(&opts, &workdir, &socket_path, &effective_overlays)?
    };

    let resolved = resolve_sandbox_mounts(&effective_policy, &opts, &workdir)?;

    let bundle_dir = env::temp_dir().join(format!("gshell-bundle-{}", session.sandbox_id));
    if !opts.dry_run {
        fs::create_dir_all(&bundle_dir)
            .map_err(|e| format!("failed to create bundle dir {}: {e}", bundle_dir.display()))?;
        let _ = fs::set_permissions(&bundle_dir, fs::Permissions::from_mode(0o700));
    }

    let runtime_bin_name = if cfg!(target_os = "macos") {
        "sentrydarwin"
    } else {
        "runsc"
    };
    let runtime_bin_dir = find_runtime_binary(runtime_bin_name).and_then(|p| {
        fs::canonicalize(&p)
            .unwrap_or(p)
            .parent()
            .map(Path::to_path_buf)
    });
    let host_home_dir = env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let systemd_bus_path =
        if cfg!(target_os = "linux") && find_executable_on_path("systemd-run").is_some() {
            env::var_os("XDG_RUNTIME_DIR")
                .map(|d| PathBuf::from(d).join("bus"))
                .filter(|p| p.exists())
        } else {
            None
        };

    let rootfs_dir = if !opts.dry_run && opts.rootfs.exists() {
        fs::canonicalize(&opts.rootfs).unwrap_or_else(|_| opts.rootfs.clone())
    } else {
        opts.rootfs.clone()
    };

    let compile_input = SandboxCompileInput {
        sandbox_id: session.sandbox_id.clone(),
        rootfs_dir,
        bundle_dir: bundle_dir.clone(),
        workdir_guest: resolved.workdir_guest,
        command: opts.command.clone(),
        extra_env: resolved.extra_env,
        host_binds: resolved.host_binds,
        egress_uds_host: session.egress_uds.clone(),
        macos_proxy_addr: session.egress_tcp,
        guest_proxy_port: 3128,
        hmac_secret: session.hmac_secret.clone(),
        extra_deny_paths: resolved.extra_deny_paths,
        runtime_bin_dir,
        host_home_dir,
        systemd_bus_path,
        active_agent: opts.agent,
    };

    let result = run_platform_plan(
        &effective_policy,
        &compile_input,
        &flags,
        &opts,
        &mut session,
        &bundle_dir,
        start_instant,
        telemetry,
    );

    session.cleanup();
    if !opts.dry_run {
        let _ = fs::remove_dir_all(&bundle_dir);
    }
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
        let dir = default_runtime_dir().join("standalone").join(&sandbox_id);
        ensure_user_scoped_dir(&dir)?;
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
    effective_overlays: &[PathBuf],
) -> Result<ActiveSession, String> {
    ensure_daemon_running(socket_path)?;
    let listen_tcp = if cfg!(target_os = "macos") {
        Some("127.0.0.1:0".to_string())
    } else {
        None
    };

    let overlay_strings: Vec<String> = effective_overlays
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let resp = send_daemon_request(
        socket_path,
        &DaemonRequest::RegisterSandbox {
            sandbox_id: None,
            name: opts.name.clone(),
            workdir: workdir.to_string_lossy().into_owned(),
            policy_path: opts.policy_path.to_string_lossy().into_owned(),
            listen_tcp,
            require_hmac: true,
            agent: opts.agent,
            policy_overlays: overlay_strings,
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
        let plan = compile_linux_runsc(policy, input, flags)?;
        if opts.dry_run {
            let out = json!({
                "platform": "linux",
                "sandbox_id": session.sandbox_id,
                "agent": opts.agent.map(|a| a.as_str()),
                "oci_config_json": plan.oci_config_json,
                "runsc_args": plan.runsc_args,
                "systemd_user_args": plan.systemd_user_args,
                "landlock_plan": plan.landlock_plan,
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
        let runsc_bin = find_runtime_binary("runsc").ok_or_else(|| {
            "required runtime `runsc` not found on PATH; run scripts/setup-gshell.sh to install gVisor"
                .to_string()
        })?;

        let config_path = bundle_dir.join("config.json");
        let config_json_str = serde_json::to_string_pretty(&plan.oci_config_json)
            .map_err(|e| format!("failed to serialize OCI config.json: {e}"))?;
        fs::write(&config_path, config_json_str.as_bytes())
            .map_err(|e| format!("failed to write {}: {e}", config_path.display()))?;

        let runsc_root = bundle_dir.join("runsc-state");
        fs::create_dir_all(&runsc_root)
            .map_err(|e| format!("failed to create {}: {e}", runsc_root.display()))?;
        let _ = fs::set_permissions(&runsc_root, fs::Permissions::from_mode(0o700));

        let bundle_tmp = bundle_dir.join("tmp");
        fs::create_dir_all(&bundle_tmp)
            .map_err(|e| format!("failed to create {}: {e}", bundle_tmp.display()))?;
        let _ = fs::set_permissions(&bundle_tmp, fs::Permissions::from_mode(0o700));

        crate::userns::probe_rootless_userns()?;

        let mut full_runsc_args = plan.runsc_args.clone();
        full_runsc_args.push("--root".to_string());
        full_runsc_args.push(runsc_root.to_string_lossy().into_owned());
        full_runsc_args.push("run".to_string());
        full_runsc_args.push("--bundle".to_string());
        full_runsc_args.push(bundle_dir.to_string_lossy().into_owned());
        full_runsc_args.push(session.sandbox_id.clone());

        let has_user_bus = env::var_os("XDG_RUNTIME_DIR")
            .map(|d| PathBuf::from(d).join("bus").exists())
            .unwrap_or(false);
        let systemd_run_opt = if !plan.systemd_user_args.is_empty() && has_user_bus {
            find_executable_on_path("systemd-run")
        } else {
            None
        };

        let prepared_ll = prepare_landlock_for_linux_runsc(&plan.landlock_plan)?;
        let (mut cmd, prepared_ll_opt) = if let Some(systemd_run) = systemd_run_opt {
            let current_exe = env::current_exe()
                .map_err(|e| format!("failed to resolve current gshell executable: {e}"))?;
            let mut c = Command::new(systemd_run);
            c.args(&plan.systemd_user_args);
            c.arg("--");
            c.arg(current_exe);
            c.arg("__exec-runsc");
            if matches!(prepared_ll, PreparedLandlock::Ready(_)) {
                let ll_plan_path = bundle_dir.join("landlock-plan.json");
                let ll_json = serde_json::to_string(&plan.landlock_plan)
                    .map_err(|e| format!("failed to serialize landlock plan: {e}"))?;
                fs::write(&ll_plan_path, ll_json.as_bytes())
                    .map_err(|e| format!("failed to write {}: {e}", ll_plan_path.display()))?;
                let _ = fs::set_permissions(&ll_plan_path, fs::Permissions::from_mode(0o600));
                c.arg("--landlock-plan");
                c.arg(&ll_plan_path);
            }
            drop(prepared_ll);
            c.arg("--");
            c.arg(&runsc_bin);
            c.args(&full_runsc_args);
            (c, None)
        } else {
            let uid = unsafe { libc::geteuid() };
            let gid = unsafe { libc::getegid() };
            let ll_fd_opt = match prepared_ll {
                PreparedLandlock::Ready(ref ruleset) => Some(ruleset.raw_fd()),
                PreparedLandlock::Disabled | PreparedLandlock::Skipped => None,
            };
            let mut c = Command::new(&runsc_bin);
            c.args(&full_runsc_args);
            if uid != 0 || ll_fd_opt.is_some() {
                unsafe {
                    c.pre_exec(move || {
                        if uid != 0 {
                            crate::userns::enter_rootless_userns_pre_exec(uid, gid)?;
                        }
                        if let Some(ll_fd) = ll_fd_opt {
                            enforce_ruleset_fd_pre_exec(ll_fd)?;
                        }
                        Ok(())
                    });
                }
            }
            (c, Some(prepared_ll))
        };
        cmd.env("TMPDIR", &bundle_tmp);
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn runsc sandbox: {e}"))?;
        drop(prepared_ll_opt);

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
                "agent": opts.agent.map(|a| a.as_str()),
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

        let sentry_bin = find_runtime_binary("sentrydarwin").ok_or_else(|| {
            "required runtime `sentrydarwin` not found on PATH; run scripts/setup-gshell.sh to install gVisor macOS runtime"
                .to_string()
        })?;
        let sandbox_exec = find_executable_on_path("sandbox-exec")
            .ok_or_else(|| "macOS `sandbox-exec` not found on PATH".to_string())?;

        let bundle_tmp = bundle_dir.join("tmp");
        fs::create_dir_all(&bundle_tmp)
            .map_err(|e| format!("failed to create {}: {e}", bundle_tmp.display()))?;
        let _ = fs::set_permissions(&bundle_tmp, fs::Permissions::from_mode(0o700));

        let mut cmd = if !plan.seatbelt_profile.is_empty() {
            let mut c = Command::new(sandbox_exec);
            c.arg("-p").arg(&plan.seatbelt_profile).arg(&sentry_bin);
            c
        } else {
            Command::new(&sentry_bin)
        };
        cmd.env("TMPDIR", &bundle_tmp);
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
