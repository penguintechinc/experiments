//! Runtime execution plan compilation for Linux `runsc` and macOS `sentrydarwin`.
//!
//! Compiles an OpenShell [`PolicyManifest`] plus sandbox launch metadata into
//! OCI 1.0.2 `config.json` + `runsc`/`systemd-run` flags + host Landlock plan on
//! Linux, or tmpfs-root `sentrydarwin` CLI arguments + filesystem-confined
//! Seatbelt profile on macOS.

use crate::agent::{AgentKind, GUEST_AGENT_BIN_DIR, GUEST_AGENT_MOUNT_DIR};
use crate::flags::FeatureFlags;
use crate::landlock::LandlockPlan;
use crate::policy::{is_normalized_absolute_path, PolicyManifest};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

/// Host-to-guest bind mount entry compiled into OCI mounts or `sentrydarwin --mount`.
///
/// Supports both read-only system/config mounts and read-write workdir binds.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostBindMount {
    /// Absolute path on the host filesystem.
    pub host_path: PathBuf,
    /// Target absolute mount path inside the guest sandbox.
    pub guest_path: String,
    /// Whether the bind mount is read-only (`ro`) or read-write (`rw`).
    pub read_only: bool,
}

/// Complete input specification required to compile a platform sandbox plan.
///
/// Passed to [`compile_linux_runsc`] or [`compile_macos_sentrydarwin`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SandboxCompileInput {
    /// Unique sandbox instance identifier.
    pub sandbox_id: String,
    /// Unpacked Linux rootfs directory on the host.
    pub rootfs_dir: PathBuf,
    /// OCI bundle directory where `config.json` is materialized on Linux.
    pub bundle_dir: PathBuf,
    /// Working directory path inside the guest container.
    pub workdir_guest: String,
    /// Target command argv to run inside the sandbox.
    pub command: Vec<String>,
    /// Additional caller-provided environment overrides.
    pub extra_env: BTreeMap<String, String>,
    /// Host bind mounts exposed inside the guest.
    pub host_binds: Vec<HostBindMount>,
    /// Optional host Unix domain socket path for Linux egress proxy bridging.
    pub egress_uds_host: Option<PathBuf>,
    /// Optional host TCP socket address for macOS `sentrydarwin` proxy bridging.
    pub macos_proxy_addr: Option<SocketAddr>,
    /// Guest loopback TCP port listened on by `gshell-guest`.
    pub guest_proxy_port: u16,
    /// Per-sandbox 256-bit HMAC secret shared with `gshell-guest`.
    pub hmac_secret: String,
    /// Additional runtime-derived guest deny masks (such as `.git/hooks`).
    #[serde(default)]
    pub extra_deny_paths: Vec<String>,
    /// Optional parent directory containing `runsc` or `sentrydarwin`.
    #[serde(default)]
    pub runtime_bin_dir: Option<PathBuf>,
    /// Optional caller `$HOME` directory used to confine macOS Seatbelt reads.
    #[serde(default)]
    pub host_home_dir: Option<PathBuf>,
    /// Host `$XDG_RUNTIME_DIR/bus` path allowed when `systemd-run --user` is active.
    #[serde(default)]
    pub systemd_bus_path: Option<PathBuf>,
    /// Active coding agent identity when launched with `--agent`.
    #[serde(default)]
    pub active_agent: Option<AgentKind>,
}

/// Compiled Linux gVisor `runsc` execution plan.
///
/// Bundles the OCI 1.0.2 `config.json` payload alongside `runsc`,
/// `systemd-run --user --scope`, and host-side Landlock confinement plans.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinuxRunscPlan {
    /// OCI Runtime Spec 1.0.2 `config.json` document.
    pub oci_config_json: Value,
    /// Command-line flags passed to `runsc`.
    pub runsc_args: Vec<String>,
    /// Command-line arguments passed to `systemd-run` for resource enforcement.
    pub systemd_user_args: Vec<String>,
    /// Host-side Landlock allowlist applied around `runsc` via `pre_exec`.
    pub landlock_plan: LandlockPlan,
}

/// Compiled macOS `sentrydarwin` execution plan.
///
/// Uses `sentrydarwin` tmpfs-root mode (without `--rootfs`) paired with an
/// optional Seatbelt profile confining outbound network and host filesystem access.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MacosSentryPlan {
    /// Command-line flags passed to `sentrydarwin`.
    pub sentrydarwin_args: Vec<String>,
    /// Rendered Apple Seatbelt (`.sb`) profile string (empty if disabled by flag).
    pub seatbelt_profile: String,
}

/// Standard top-level Linux rootfs directories mounted read-only on macOS.
const MACOS_ROOTFS_RO_DIRS: &[&str] = &["usr", "bin", "sbin", "lib", "lib64", "etc", "opt", "var"];

/// Standard OCI read-only kernel paths applied alongside policy `read_only` entries.
const OCI_DEFAULT_READONLY_PATHS: &[&str] = &[
    "/proc/asound",
    "/proc/bus",
    "/proc/fs",
    "/proc/irq",
    "/proc/sys",
    "/proc/sysrq-trigger",
];

/// Standard OCI masked kernel paths applied alongside policy and runtime deny entries.
const OCI_DEFAULT_MASKED_PATHS: &[&str] = &[
    "/proc/kcore",
    "/proc/keys",
    "/proc/latency_stats",
    "/proc/timer_list",
    "/proc/sched_debug",
    "/sys/firmware",
];

/// Returns the deduplicated, sorted union of policy and extra runtime deny paths.
fn effective_deny_paths(policy: &PolicyManifest, input: &SandboxCompileInput) -> Vec<String> {
    let mut set = BTreeSet::new();
    for p in &policy.filesystem_policy.deny {
        set.insert(p.clone());
    }
    for p in &input.extra_deny_paths {
        set.insert(p.clone());
    }
    set.into_iter().collect()
}

/// Returns `true` when `path` equals `prefix` or lies beneath it on a segment boundary.
fn path_is_same_or_child(path: &str, prefix: &str) -> bool {
    if path == prefix {
        return true;
    }
    if prefix == "/" {
        return path.starts_with('/');
    }
    path.strip_prefix(prefix)
        .map(|rest| rest.starts_with('/'))
        .unwrap_or(false)
}

/// Sorts bind mounts so parent guest paths always precede nested child mounts.
fn sort_host_binds(binds: &[HostBindMount]) -> Vec<HostBindMount> {
    let mut sorted = binds.to_vec();
    sorted.sort_by(|a, b| {
        let depth_a = a.guest_path.split('/').filter(|s| !s.is_empty()).count();
        let depth_b = b.guest_path.split('/').filter(|s| !s.is_empty()).count();
        depth_a
            .cmp(&depth_b)
            .then_with(|| a.guest_path.cmp(&b.guest_path))
    });
    sorted
}

/// Maps a guest absolute path to its host backing path using the longest matching bind.
///
/// Falls back to `rootfs_dir` when no bind mount covers `guest_path`.
fn resolve_guest_path_on_host(
    guest_path: &str,
    sorted_binds: &[HostBindMount],
    rootfs_dir: &Path,
) -> PathBuf {
    for bind in sorted_binds.iter().rev() {
        if guest_path == bind.guest_path {
            return bind.host_path.clone();
        }
        if let Some(rest) = guest_path.strip_prefix(&bind.guest_path) {
            if let Some(rel) = rest.strip_prefix('/') {
                return bind.host_path.join(rel);
            }
        }
    }
    rootfs_dir.join(guest_path.trim_start_matches('/'))
}

/// Escapes a string literal for inclusion inside a macOS Seatbelt SBPL profile.
///
/// Rejects NUL, CR, and LF characters so untrusted paths cannot inject rules.
fn escape_sbpl_str(s: &str) -> Result<String, String> {
    if s.bytes().any(|b| b == 0 || b == b'\r' || b == b'\n') {
        return Err(format!(
            "Seatbelt path contains forbidden control character: {s:?}"
        ));
    }
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    Ok(out)
}

/// Returns `path` plus its macOS `/private` symlink alias when applicable.
///
/// Deduplicates results while preserving deterministic ordering.
fn sbpl_path_variants(path: &Path) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    let raw = path.to_string_lossy();
    let alt = if raw == "/tmp" || raw.starts_with("/tmp/") {
        Some(PathBuf::from(format!("/private{raw}")))
    } else if raw == "/var" || raw.starts_with("/var/") {
        Some(PathBuf::from(format!("/private{raw}")))
    } else if raw == "/etc" || raw.starts_with("/etc/") {
        Some(PathBuf::from(format!("/private{raw}")))
    } else if let Some(stripped) = raw.strip_prefix("/private") {
        if stripped == "/tmp"
            || stripped.starts_with("/tmp/")
            || stripped == "/var"
            || stripped.starts_with("/var/")
            || stripped == "/etc"
            || stripped.starts_with("/etc/")
        {
            Some(PathBuf::from(stripped))
        } else {
            None
        }
    } else {
        None
    };
    if let Some(candidate) = alt {
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    out
}

/// Builds the sanitized guest environment vector from policy, compile input, and flags.
fn build_sanitized_env(
    policy: &PolicyManifest,
    input: &SandboxCompileInput,
    flags: &FeatureFlags,
) -> Vec<String> {
    let mut env_map = BTreeMap::new();

    for key in &policy.env.pass_through {
        if let Ok(val) = std::env::var(key) {
            env_map.insert(key.clone(), val);
        }
    }
    for (k, v) in &policy.env.set {
        env_map.insert(k.clone(), v.clone());
    }
    for (k, v) in &input.extra_env {
        env_map.insert(k.clone(), v.clone());
    }

    let path_val = env_map.entry("PATH".to_string()).or_insert_with(|| {
        "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".to_string()
    });
    let has_agent_mount = input.active_agent.is_some()
        || input
            .host_binds
            .iter()
            .any(|b| b.guest_path == GUEST_AGENT_MOUNT_DIR);
    let agent_prefix = format!("{GUEST_AGENT_BIN_DIR}:");
    if has_agent_mount && !path_val.starts_with(&agent_prefix) {
        *path_val = format!("{agent_prefix}{path_val}");
    }
    if let Some(agent) = input.active_agent {
        env_map.insert("GSHELL_AGENT".to_string(), agent.as_str().to_string());
    }
    let proxy_url = format!("http://127.0.0.1:{}", input.guest_proxy_port);
    env_map.insert("GSHELL_SANDBOX_ID".to_string(), input.sandbox_id.clone());
    env_map.insert("GSHELL_HMAC_SECRET".to_string(), input.hmac_secret.clone());
    env_map.insert(
        "GSHELL_PROXY_PORT".to_string(),
        input.guest_proxy_port.to_string(),
    );
    env_map.insert(
        "GSHELL_UPSTREAM_UDS".to_string(),
        "/run/gshell/egress.sock".to_string(),
    );
    env_map.insert("HTTP_PROXY".to_string(), proxy_url.clone());
    env_map.insert("HTTPS_PROXY".to_string(), proxy_url.clone());
    env_map.insert("ALL_PROXY".to_string(), proxy_url);
    let allow_userns = policy.gvisor.allow_userns && flags.guest_userns_enabled();
    env_map.insert(
        "GSHELL_ALLOW_USERNS".to_string(),
        if allow_userns { "1" } else { "0" }.to_string(),
    );
    env_map.insert(
        "NO_PROXY".to_string(),
        "localhost,127.0.0.1,::1".to_string(),
    );

    env_map
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect()
}

/// Validates compile inputs shared across Linux and macOS targets.
fn validate_compile_inputs(
    policy: &PolicyManifest,
    input: &SandboxCompileInput,
) -> Result<(), String> {
    policy.validate().map_err(|errs| errs.join("; "))?;
    if input.sandbox_id.trim().is_empty() {
        return Err("sandbox_id must not be empty".to_string());
    }
    if input.command.is_empty() {
        return Err("sandbox command must not be empty".to_string());
    }
    if !is_normalized_absolute_path(&input.workdir_guest) {
        return Err(format!(
            "workdir_guest '{}' must be a normalized absolute path",
            input.workdir_guest
        ));
    }

    let mut seen_guests = BTreeSet::new();
    for bind in &input.host_binds {
        if !is_normalized_absolute_path(&bind.guest_path) || bind.guest_path == "/" {
            return Err(format!(
                "bind guest_path '{}' must be a normalized absolute path other than '/'",
                bind.guest_path
            ));
        }
        if !seen_guests.insert(bind.guest_path.clone()) {
            return Err(format!(
                "duplicate bind mount destination '{}'",
                bind.guest_path
            ));
        }
        for deny in &policy.filesystem_policy.deny {
            if path_is_same_or_child(&bind.guest_path, deny) {
                return Err(format!(
                    "bind mount destination '{}' conflicts with denied path '{deny}'",
                    bind.guest_path
                ));
            }
        }
    }

    for deny_path in effective_deny_paths(policy, input) {
        if !is_normalized_absolute_path(&deny_path) || deny_path == "/" {
            return Err(format!(
                "deny path '{deny_path}' must be a normalized absolute path other than '/'"
            ));
        }
    }
    Ok(())
}

/// Compiles a Linux gVisor `runsc` OCI 1.0.2 specification, runtime flags, and Landlock plan.
///
/// Sorts host binds parent-first, applies post-bind `deny` masks (directory
/// `0000` tmpfs or file `/dev/null` bind), emits OCI `readonlyPaths` and
/// `maskedPaths`, honors `read_only_root`, passes `--rootless`,
/// `--landlock=<enabled|disabled>`, explicit `--directfs=<bool>`,
/// `GSHELL_ALLOW_USERNS`, and builds the host-side [`LandlockPlan`].
pub fn compile_linux_runsc(
    policy: &PolicyManifest,
    input: &SandboxCompileInput,
    flags: &FeatureFlags,
) -> Result<LinuxRunscPlan, String> {
    validate_compile_inputs(policy, input)?;

    let sorted_binds = sort_host_binds(&input.host_binds);
    let effective_deny = effective_deny_paths(policy, input);
    let has_sandbox_bind = sorted_binds.iter().any(|b| b.guest_path == "/sandbox");

    let mut mounts = vec![
        json!({
            "destination": "/proc",
            "type": "proc",
            "source": "proc"
        }),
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
            "destination": "/var/tmp",
            "type": "tmpfs",
            "source": "tmpfs",
            "options": ["nosuid", "nodev", "mode=1777"]
        }),
    ];

    if !has_sandbox_bind {
        mounts.push(json!({
            "destination": "/sandbox",
            "type": "tmpfs",
            "source": "tmpfs",
            "options": ["nosuid", "nodev", "mode=755"]
        }));
    }

    for bind in &sorted_binds {
        let mode_opt = if bind.read_only { "ro" } else { "rw" };
        mounts.push(json!({
            "destination": bind.guest_path,
            "type": "bind",
            "source": bind.host_path.to_string_lossy(),
            "options": ["rbind", mode_opt, "nosuid", "nodev"]
        }));
    }

    if let Some(uds_path) = &input.egress_uds_host {
        mounts.push(json!({
            "destination": "/run/gshell/egress.sock",
            "type": "bind",
            "source": uds_path.to_string_lossy(),
            "options": ["rbind", "rw"]
        }));
    }

    // Apply deny masks after all host_binds so nested secrets/hooks stay masked.
    for deny_path in &effective_deny {
        let backing = resolve_guest_path_on_host(deny_path, &sorted_binds, &input.rootfs_dir);
        match std::fs::symlink_metadata(&backing) {
            Ok(meta) if meta.file_type().is_dir() => {
                mounts.push(json!({
                    "destination": deny_path,
                    "type": "tmpfs",
                    "source": "tmpfs",
                    "options": ["ro", "nosuid", "nodev", "noexec", "mode=0000", "size=0"]
                }));
            }
            Ok(_) => {
                mounts.push(json!({
                    "destination": deny_path,
                    "type": "bind",
                    "source": "/dev/null",
                    "options": ["rbind", "ro"]
                }));
            }
            Err(_) => {
                // Skip mount creation when absent on host to avoid phantom dirs inside rw binds;
                // the path remains listed under linux.maskedPaths.
            }
        }
    }

    let guest_shim = input.rootfs_dir.join("usr/local/bin/gshell-guest");
    let process_args: Vec<String> = if guest_shim.exists() {
        let mut args = vec![
            "/usr/local/bin/gshell-guest".to_string(),
            "--workdir".to_string(),
            input.workdir_guest.clone(),
            "--".to_string(),
        ];
        args.extend(input.command.iter().cloned());
        args
    } else {
        input.command.clone()
    };

    let mut readonly_paths: BTreeSet<String> = OCI_DEFAULT_READONLY_PATHS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for p in &policy.filesystem_policy.read_only {
        readonly_paths.insert(p.clone());
    }

    let mut masked_paths: BTreeSet<String> = OCI_DEFAULT_MASKED_PATHS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for p in &effective_deny {
        masked_paths.insert(p.clone());
    }

    let root_readonly = policy.filesystem_policy.read_only_root || policy.gvisor.overlay == "none";
    let env = build_sanitized_env(policy, input, flags);
    let empty_caps: Vec<String> = Vec::new();
    let namespaces = vec![
        json!({ "type": "pid" }),
        json!({ "type": "network" }),
        json!({ "type": "ipc" }),
        json!({ "type": "uts" }),
        json!({ "type": "mount" }),
    ];

    let oci_config_json = json!({
        "ociVersion": "1.0.2",
        "root": {
            "path": input.rootfs_dir.to_string_lossy(),
            "readonly": root_readonly
        },
        "hostname": input.sandbox_id,
        "mounts": mounts,
        "process": {
            "terminal": false,
            "user": { "uid": 0, "gid": 0 },
            "args": process_args,
            "env": env,
            "cwd": input.workdir_guest,
            "noNewPrivileges": true,
            "capabilities": {
                "bounding": empty_caps,
                "effective": empty_caps,
                "inheritable": empty_caps,
                "permitted": empty_caps,
                "ambient": empty_caps
            },
            "rlimits": [{
                "type": "RLIMIT_NOFILE",
                "hard": policy.resources.nofile,
                "soft": policy.resources.nofile
            }]
        },
        "linux": {
            "namespaces": namespaces,
            "readonlyPaths": readonly_paths.into_iter().collect::<Vec<_>>(),
            "maskedPaths": masked_paths.into_iter().collect::<Vec<_>>(),
            "resources": {
                "pids": {
                    "limit": policy.resources.pids_max
                },
                "memory": {
                    "limit": policy.resources.mem_mib.saturating_mul(1024 * 1024)
                }
            }
        }
    });

    let overlay_arg = if root_readonly {
        "--overlay2=none".to_string()
    } else {
        format!("--overlay2=root:{}", policy.gvisor.overlay)
    };
    let guest_landlock = policy.gvisor.guest_landlock && flags.guest_landlock_enabled();
    let runsc_args = vec![
        "--rootless".to_string(),
        format!("--platform={}", policy.gvisor.linux_platform),
        "--network=none".to_string(),
        overlay_arg,
        "--host-uds=open".to_string(),
        "--ignore-cgroups".to_string(),
        format!(
            "--landlock={}",
            if guest_landlock {
                "enabled"
            } else {
                "disabled"
            }
        ),
        format!("--directfs={}", policy.gvisor.directfs),
    ];

    let systemd_user_args = vec![
        "--user".to_string(),
        "--scope".to_string(),
        "-p".to_string(),
        format!("MemoryMax={}M", policy.resources.mem_mib),
        "-p".to_string(),
        format!("CPUQuota={}%", policy.resources.cpus.saturating_mul(100)),
        "-p".to_string(),
        format!("TasksMax={}", policy.resources.pids_max),
    ];

    let landlock_plan =
        LandlockPlan::for_linux_runsc(policy, input, flags, input.systemd_bus_path.as_deref());

    Ok(LinuxRunscPlan {
        oci_config_json,
        runsc_args,
        systemd_user_args,
        landlock_plan,
    })
}

/// Appends `(allow|deny <op> (subpath "<variant>"))` lines for all macOS path variants.
fn push_sbpl_subpath_rules(sb: &mut String, action_op: &str, path: &Path) -> Result<(), String> {
    for variant in sbpl_path_variants(path) {
        let escaped = escape_sbpl_str(&variant.to_string_lossy())?;
        sb.push_str(&format!("({action_op} (subpath \"{escaped}\"))\n"));
    }
    Ok(())
}

/// Compiles a macOS `sentrydarwin` tmpfs-root launch plan and Seatbelt profile.
///
/// Never emits `--rootfs`; mounts standard rootfs subdirectories read-only,
/// sorts host binds parent-first, enables `--net=proxy` when configured, and
/// emits a Seatbelt profile confining network, host writes, home reads, RO binds,
/// and mapped `deny` paths.
pub fn compile_macos_sentrydarwin(
    policy: &PolicyManifest,
    input: &SandboxCompileInput,
    flags: &FeatureFlags,
) -> Result<MacosSentryPlan, String> {
    validate_compile_inputs(policy, input)?;

    let sorted_binds = sort_host_binds(&input.host_binds);
    let effective_deny = effective_deny_paths(policy, input);

    let mut args = vec![
        "--cwd=false".to_string(),
        "--nix-store=".to_string(),
        format!("--cpus={}", policy.resources.cpus),
    ];
    if policy.gvisor.directfs {
        args.push("--directfs".to_string());
    }
    if !policy.network_policies.is_empty() && input.macos_proxy_addr.is_some() {
        args.push("--net=proxy".to_string());
    }

    let rootfs_exists = input.rootfs_dir.exists();
    for dir in MACOS_ROOTFS_RO_DIRS {
        let host_sub = input.rootfs_dir.join(dir);
        if !rootfs_exists || host_sub.exists() {
            args.push("--mount".to_string());
            args.push(format!("{}:/{dir}:ro", host_sub.display()));
        }
    }

    for bind in &sorted_binds {
        let mode = if bind.read_only { "ro" } else { "rw" };
        args.push("--mount".to_string());
        args.push(format!(
            "{}:{}:{mode}",
            bind.host_path.display(),
            bind.guest_path
        ));
    }

    let seatbelt_profile = if flags.seatbelt_enabled() {
        let mut sb = String::from("(version 1)\n(allow default)\n");

        // 1. Network confinement.
        sb.push_str("(deny network-outbound)\n");
        sb.push_str("(allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\n");
        if let Some(addr) = input.macos_proxy_addr {
            let escaped_addr = escape_sbpl_str(&addr.to_string())?;
            sb.push_str(&format!(
                "(allow network-outbound (remote tcp \"{escaped_addr}\"))\n"
            ));
        }

        // 2. Host write confinement.
        sb.push_str("(deny file-write*)\n");
        for dev_literal in [
            "/dev/null",
            "/dev/zero",
            "/dev/random",
            "/dev/urandom",
            "/dev/dtracehelper",
            "/dev/tty",
            "/dev/ptmx",
        ] {
            sb.push_str(&format!(
                "(allow file-write* (literal \"{dev_literal}\"))\n"
            ));
        }
        sb.push_str("(allow file-write* (subpath \"/dev/pts\"))\n");
        push_sbpl_subpath_rules(&mut sb, "allow file-write*", &input.bundle_dir)?;
        for bind in &sorted_binds {
            if !bind.read_only {
                push_sbpl_subpath_rules(&mut sb, "allow file-write*", &bind.host_path)?;
            }
        }

        // 3. Home read confinement.
        let home_root = input
            .host_home_dir
            .as_deref()
            .unwrap_or_else(|| Path::new("/Users"));
        push_sbpl_subpath_rules(&mut sb, "deny file-read-data", home_root)?;
        push_sbpl_subpath_rules(&mut sb, "allow file-read-data", &input.rootfs_dir)?;
        push_sbpl_subpath_rules(&mut sb, "allow file-read-data", &input.bundle_dir)?;
        if let Some(ref bin_dir) = input.runtime_bin_dir {
            push_sbpl_subpath_rules(&mut sb, "allow file-read-data", bin_dir)?;
        }
        for bind in &sorted_binds {
            push_sbpl_subpath_rules(&mut sb, "allow file-read-data", &bind.host_path)?;
        }

        // 4. Final explicit denies (last-match precedence in SBPL).
        push_sbpl_subpath_rules(&mut sb, "deny file-write*", &input.rootfs_dir)?;
        for bind in &sorted_binds {
            if bind.read_only {
                push_sbpl_subpath_rules(&mut sb, "deny file-write*", &bind.host_path)?;
            }
        }
        for deny_path in &effective_deny {
            let backing = resolve_guest_path_on_host(deny_path, &sorted_binds, &input.rootfs_dir);
            push_sbpl_subpath_rules(&mut sb, "deny file-read* file-write*", &backing)?;
        }
        sb
    } else {
        tracing::warn!(
            sandbox_id = %input.sandbox_id,
            "macOS Seatbelt profile disabled via feature flag"
        );
        String::new()
    };

    Ok(MacosSentryPlan {
        sentrydarwin_args: args,
        seatbelt_profile,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::generate_capability_token;
    use std::fs;
    use std::net::{IpAddr, Ipv4Addr};

    fn base_input(rootfs: PathBuf) -> SandboxCompileInput {
        let mut extra = BTreeMap::new();
        extra.insert("CUSTOM_KEY".to_string(), "custom_val".to_string());
        SandboxCompileInput {
            sandbox_id: "sb-test-1".to_string(),
            rootfs_dir: rootfs.clone(),
            bundle_dir: rootfs.join("bundle"),
            workdir_guest: "/workspace/project".to_string(),
            command: vec![
                "/bin/sh".to_string(),
                "-c".to_string(),
                "echo hi".to_string(),
            ],
            extra_env: extra,
            host_binds: vec![HostBindMount {
                host_path: PathBuf::from("/tmp/proj"),
                guest_path: "/workspace/project".to_string(),
                read_only: false,
            }],
            egress_uds_host: Some(PathBuf::from("/tmp/gshell-egress.sock")),
            macos_proxy_addr: Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 3128)),
            guest_proxy_port: 18080,
            hmac_secret: "secret123".to_string(),
            extra_deny_paths: Vec::new(),
            runtime_bin_dir: Some(PathBuf::from("/home/u/.local/bin")),
            host_home_dir: Some(PathBuf::from("/home/u")),
            systemd_bus_path: None,
            active_agent: None,
        }
    }

    #[test]
    fn test_compile_linux_runsc_env_sanitization_and_guest_shim() {
        let tmp = std::env::temp_dir().join(format!(
            "gshell-compile-test-{}",
            generate_capability_token().expect("rand")
        ));
        let rootfs = tmp.join("rootfs");
        fs::create_dir_all(rootfs.join("usr/local/bin")).expect("mkdir");
        fs::create_dir_all(rootfs.join("etc")).expect("mkdir etc");
        fs::write(rootfs.join("etc/shadow"), b"root:*").expect("write shadow");

        let mut policy = PolicyManifest::default();
        policy
            .filesystem_policy
            .deny
            .push("/etc/shadow".to_string());
        policy.filesystem_policy.read_only.push("/usr".to_string());
        policy.env.pass_through.push("PATH".to_string());
        policy
            .env
            .set
            .insert("LANG".to_string(), "C.UTF-8".to_string());

        let flags = FeatureFlags::default();
        let input = base_input(rootfs.clone());
        let plan_no_shim = compile_linux_runsc(&policy, &input, &flags).expect("compile no shim");
        assert_eq!(plan_no_shim.oci_config_json["ociVersion"], "1.0.2");
        assert_eq!(plan_no_shim.oci_config_json["root"]["readonly"], false);
        assert_eq!(
            plan_no_shim.oci_config_json["process"]["args"],
            json!(["/bin/sh", "-c", "echo hi"])
        );
        assert!(plan_no_shim
            .runsc_args
            .contains(&"--network=none".to_string()));
        assert!(plan_no_shim
            .runsc_args
            .contains(&"--overlay2=root:memory".to_string()));
        assert!(plan_no_shim
            .runsc_args
            .contains(&"--host-uds=open".to_string()));
        assert!(plan_no_shim.runsc_args.contains(&"--rootless".to_string()));
        assert!(plan_no_shim
            .runsc_args
            .contains(&"--landlock=enabled".to_string()));
        assert!(plan_no_shim
            .runsc_args
            .contains(&"--directfs=false".to_string()));
        assert_eq!(
            plan_no_shim.systemd_user_args,
            vec![
                "--user",
                "--scope",
                "-p",
                "MemoryMax=4096M",
                "-p",
                "CPUQuota=400%",
                "-p",
                "TasksMax=1024"
            ]
        );

        let ro_paths = plan_no_shim.oci_config_json["linux"]["readonlyPaths"]
            .as_array()
            .expect("readonlyPaths array");
        assert!(ro_paths.iter().any(|v| v == "/usr"));
        assert!(ro_paths.iter().any(|v| v == "/proc/sys"));

        let masked = plan_no_shim.oci_config_json["linux"]["maskedPaths"]
            .as_array()
            .expect("maskedPaths array");
        assert!(masked.iter().any(|v| v == "/etc/shadow"));
        assert!(masked.iter().any(|v| v == "/proc/kcore"));

        let env_arr = plan_no_shim.oci_config_json["process"]["env"]
            .as_array()
            .expect("env array");
        assert!(env_arr.iter().any(|v| v == "GSHELL_SANDBOX_ID=sb-test-1"));
        assert!(env_arr
            .iter()
            .any(|v| v == "GSHELL_UPSTREAM_UDS=/run/gshell/egress.sock"));
        assert!(env_arr
            .iter()
            .any(|v| v == "HTTPS_PROXY=http://127.0.0.1:18080"));
        assert!(env_arr.iter().any(|v| v == "GSHELL_ALLOW_USERNS=1"));
        assert!(env_arr.iter().any(|v| v == "LANG=C.UTF-8"));
        assert!(!env_arr
            .iter()
            .any(|v| v.as_str().unwrap_or("").starts_with("HOME=")));

        // Policy toggles and kill-switch flags disable guest Landlock and userns cleanly.
        let mut policy_off = policy.clone();
        policy_off.gvisor.guest_landlock = false;
        policy_off.gvisor.allow_userns = false;
        let plan_policy_off =
            compile_linux_runsc(&policy_off, &input, &flags).expect("compile policy off");
        assert!(plan_policy_off
            .runsc_args
            .contains(&"--landlock=disabled".to_string()));
        assert!(plan_policy_off.oci_config_json["process"]["env"]
            .as_array()
            .expect("env array")
            .iter()
            .any(|v| v == "GSHELL_ALLOW_USERNS=0"));

        let mut flags_off = FeatureFlags::default();
        flags_off
            .flags
            .insert("gshell.disable-guest-landlock".to_string(), true);
        flags_off
            .flags
            .insert("gshell.disable-guest-userns".to_string(), true);
        let plan_flags_off =
            compile_linux_runsc(&policy, &input, &flags_off).expect("compile flags off");
        assert!(plan_flags_off
            .runsc_args
            .contains(&"--landlock=disabled".to_string()));
        assert!(plan_flags_off.oci_config_json["process"]["env"]
            .as_array()
            .expect("env array")
            .iter()
            .any(|v| v == "GSHELL_ALLOW_USERNS=0"));

        // When gshell-guest exists inside rootfs, process.args wraps command.
        fs::write(rootfs.join("usr/local/bin/gshell-guest"), b"elf").expect("write shim");
        let plan_with_shim =
            compile_linux_runsc(&policy, &input, &flags).expect("compile with shim");
        assert_eq!(
            plan_with_shim.oci_config_json["process"]["args"],
            json!([
                "/usr/local/bin/gshell-guest",
                "--workdir",
                "/workspace/project",
                "--",
                "/bin/sh",
                "-c",
                "echo hi"
            ])
        );

        fs::remove_dir_all(&tmp).expect("cleanup");
    }

    #[test]
    fn test_compile_linux_mount_order_post_bind_masks_and_readonly_root() {
        let tmp = std::env::temp_dir().join(format!(
            "gshell-compile-hardening-{}",
            generate_capability_token().expect("rand")
        ));
        let rootfs = tmp.join("rootfs");
        let ws = tmp.join("ws");
        let hooks = ws.join(".git/hooks");
        let nested_ro = tmp.join("docs");
        fs::create_dir_all(&rootfs).expect("mkdir rootfs");
        fs::create_dir_all(&hooks).expect("mkdir hooks");
        fs::create_dir_all(&nested_ro).expect("mkdir docs");
        fs::write(ws.join(".env"), b"SECRET=1").expect("write .env");

        let mut policy = PolicyManifest::default();
        policy.filesystem_policy.read_only_root = true;
        policy.gvisor.directfs = true;
        policy
            .filesystem_policy
            .deny
            .push("/workspace/.env".to_string());
        policy
            .filesystem_policy
            .deny
            .push("/workspace/missing-secret".to_string());

        let mut input = base_input(rootfs);
        input.workdir_guest = "/workspace".to_string();
        // Deliberately pass child mount before parent mount.
        input.host_binds = vec![
            HostBindMount {
                host_path: nested_ro,
                guest_path: "/workspace/docs".to_string(),
                read_only: true,
            },
            HostBindMount {
                host_path: ws,
                guest_path: "/workspace".to_string(),
                read_only: false,
            },
        ];
        input.extra_deny_paths = vec!["/workspace/.git/hooks".to_string()];

        let plan =
            compile_linux_runsc(&policy, &input, &FeatureFlags::default()).expect("compile plan");
        assert_eq!(plan.oci_config_json["root"]["readonly"], true);
        assert!(plan.runsc_args.contains(&"--overlay2=none".to_string()));
        assert!(plan.runsc_args.contains(&"--rootless".to_string()));
        assert!(plan.runsc_args.contains(&"--directfs=true".to_string()));

        let mounts = plan.oci_config_json["mounts"].as_array().expect("mounts");
        let pos = |dest: &str| mounts.iter().position(|m| m["destination"] == dest);
        let ws_idx = pos("/workspace").expect("ws mount");
        let docs_idx = pos("/workspace/docs").expect("docs mount");
        let hooks_idx = pos("/workspace/.git/hooks").expect("hooks mask");
        let env_idx = pos("/workspace/.env").expect("env mask");
        assert!(ws_idx < docs_idx, "parent bind must precede child bind");
        assert!(ws_idx < hooks_idx, "dir deny mask must follow parent bind");
        assert!(ws_idx < env_idx, "file deny mask must follow parent bind");
        assert_eq!(mounts[hooks_idx]["type"], "tmpfs");
        assert_eq!(mounts[env_idx]["type"], "bind");
        assert_eq!(mounts[env_idx]["source"], "/dev/null");
        assert!(
            pos("/workspace/missing-secret").is_none(),
            "missing deny path must not create mount entry"
        );
        assert!(plan.oci_config_json["linux"]["maskedPaths"]
            .as_array()
            .expect("maskedPaths")
            .iter()
            .any(|v| v == "/workspace/missing-secret"));
        // Verify /sandbox default tmpfs is present since no bind targets /sandbox.
        assert!(pos("/sandbox").is_some());

        fs::remove_dir_all(&tmp).expect("cleanup");
    }

    #[test]
    fn test_compile_rejects_duplicate_root_and_denied_binds() {
        let mut policy = PolicyManifest::default();
        policy
            .filesystem_policy
            .deny
            .push("/workspace/.git/hooks".to_string());
        let flags = FeatureFlags::default();

        let mut dup = base_input(PathBuf::from("/tmp/r"));
        dup.host_binds.push(HostBindMount {
            host_path: PathBuf::from("/tmp/proj2"),
            guest_path: "/workspace/project".to_string(),
            read_only: true,
        });
        assert!(compile_linux_runsc(&policy, &dup, &flags)
            .expect_err("dup must fail")
            .contains("duplicate"));

        let mut root_bind = base_input(PathBuf::from("/tmp/r"));
        root_bind.host_binds = vec![HostBindMount {
            host_path: PathBuf::from("/tmp/proj"),
            guest_path: "/".to_string(),
            read_only: true,
        }];
        assert!(compile_linux_runsc(&policy, &root_bind, &flags)
            .expect_err("root bind must fail")
            .contains("other than '/'"));

        let mut under_deny = base_input(PathBuf::from("/tmp/r"));
        under_deny.host_binds = vec![HostBindMount {
            host_path: PathBuf::from("/tmp/evil-hooks"),
            guest_path: "/workspace/.git/hooks/sub".to_string(),
            read_only: false,
        }];
        assert!(compile_linux_runsc(&policy, &under_deny, &flags)
            .expect_err("denied child bind must fail")
            .contains("conflicts with denied path"));
    }

    #[test]
    fn test_compile_macos_sentrydarwin_and_seatbelt_fs_confinement() {
        let tmp = std::env::temp_dir().join(format!(
            "gshell-macos-compile-{}",
            generate_capability_token().expect("rand")
        ));
        let rootfs = tmp.join("rootfs");
        fs::create_dir_all(rootfs.join("usr")).expect("mkdir usr");
        fs::create_dir_all(rootfs.join("bin")).expect("mkdir bin");

        let policy = PolicyManifest::from_yaml_str(
            "version: 1\nnetwork_policies:\n  gh:\n    endpoints:\n      - host: github.com\n        port: 443\n",
        )
        .expect("parse");
        let mut input = base_input(rootfs.clone());
        input.workdir_guest = "/workspace".to_string();
        input.host_home_dir = Some(PathBuf::from("/Users/alice"));
        // Reverse order to verify sorting on macOS --mount flags as well.
        input.host_binds = vec![
            HostBindMount {
                host_path: PathBuf::from("/Users/alice/repo/ro-docs"),
                guest_path: "/workspace/docs".to_string(),
                read_only: true,
            },
            HostBindMount {
                host_path: PathBuf::from("/Users/alice/repo"),
                guest_path: "/workspace".to_string(),
                read_only: false,
            },
        ];
        input.extra_deny_paths = vec!["/workspace/.git/hooks".to_string()];

        let flags_on = FeatureFlags::default();
        let plan_on =
            compile_macos_sentrydarwin(&policy, &input, &flags_on).expect("compile macos");
        assert!(!plan_on
            .sentrydarwin_args
            .iter()
            .any(|a| a.starts_with("--rootfs")));
        assert!(!plan_on.sentrydarwin_args.iter().any(|a| a == "--directfs"));
        assert!(plan_on
            .sentrydarwin_args
            .contains(&"--net=proxy".to_string()));
        assert!(plan_on
            .sentrydarwin_args
            .contains(&"--cwd=false".to_string()));
        let ws_pos = plan_on
            .sentrydarwin_args
            .iter()
            .position(|a| a == "/Users/alice/repo:/workspace:rw")
            .expect("ws mount");
        let docs_pos = plan_on
            .sentrydarwin_args
            .iter()
            .position(|a| a == "/Users/alice/repo/ro-docs:/workspace/docs:ro")
            .expect("docs mount");
        assert!(ws_pos < docs_pos, "parent mount must precede child mount");

        let sb = &plan_on.seatbelt_profile;
        assert!(sb.contains("(deny network-outbound)"));
        assert!(sb.contains("127.0.0.1:3128"));
        assert!(sb.contains("(deny file-write*)"));
        assert!(sb.contains("(allow file-write* (subpath \"/Users/alice/repo\"))"));
        assert!(sb.contains("(deny file-read-data (subpath \"/Users/alice\"))"));
        assert!(sb.contains("(allow file-read-data (subpath \"/Users/alice/repo/ro-docs\"))"));
        let allow_rw = sb
            .find("(allow file-write* (subpath \"/Users/alice/repo\"))")
            .expect("allow rw");
        let deny_ro = sb
            .find("(deny file-write* (subpath \"/Users/alice/repo/ro-docs\"))")
            .expect("deny ro");
        let deny_hooks = sb
            .find("(deny file-read* file-write* (subpath \"/Users/alice/repo/.git/hooks\"))")
            .expect("deny hooks");
        assert!(allow_rw < deny_ro, "RO deny must follow RW allow");
        assert!(allow_rw < deny_hooks, "hooks deny must follow RW allow");

        let mut flags_off = FeatureFlags::default();
        flags_off
            .flags
            .insert(crate::flags::FLAG_DISABLE_SEATBELT.to_string(), true);
        let plan_off =
            compile_macos_sentrydarwin(&policy, &input, &flags_off).expect("compile off");
        assert!(plan_off.seatbelt_profile.is_empty());

        // Control chars in paths must fail loudly instead of injecting SBPL rules.
        assert!(escape_sbpl_str("/bad\npath").is_err());
        assert_eq!(escape_sbpl_str("/a\"b\\c").expect("escape"), "/a\\\"b\\\\c");

        fs::remove_dir_all(&tmp).expect("cleanup");
    }

    #[test]
    fn test_compile_active_agent_sets_env_and_path_prefix() {
        let tmp = std::env::temp_dir().join(format!(
            "gshell-agent-compile-{}",
            generate_capability_token().expect("rand")
        ));
        let policy = PolicyManifest::default();
        let mut input = base_input(tmp);
        input.active_agent = Some(AgentKind::Claude);
        let plan =
            compile_linux_runsc(&policy, &input, &FeatureFlags::default()).expect("compile plan");
        let env_arr = plan.oci_config_json["process"]["env"]
            .as_array()
            .expect("env array");
        assert!(env_arr.iter().any(|v| v == "GSHELL_AGENT=claude"));
        let path_entry = env_arr
            .iter()
            .filter_map(|v| v.as_str())
            .find(|s| s.starts_with("PATH="))
            .expect("PATH entry");
        assert!(
            path_entry.starts_with("PATH=/opt/gshell-agent/bin:"),
            "unexpected PATH: {path_entry}"
        );
    }
}
