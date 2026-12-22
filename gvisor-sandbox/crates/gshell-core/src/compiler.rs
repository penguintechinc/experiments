//! Runtime execution plan compilation for Linux `runsc` and macOS `sentrydarwin`.
//!
//! Compiles an OpenShell [`PolicyManifest`] plus sandbox launch metadata into
//! OCI 1.0.2 `config.json` + `runsc`/`systemd-run` flags on Linux, or tmpfs-root
//! `sentrydarwin` CLI arguments + Seatbelt profile on macOS.

use crate::flags::FeatureFlags;
use crate::policy::PolicyManifest;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;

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
}

/// Compiled Linux gVisor `runsc` execution plan.
///
/// Bundles the OCI 1.0.2 `config.json` payload alongside `runsc` and
/// `systemd-run --user --scope` arguments.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinuxRunscPlan {
    /// OCI Runtime Spec 1.0.2 `config.json` document.
    pub oci_config_json: Value,
    /// Command-line flags passed to `runsc`.
    pub runsc_args: Vec<String>,
    /// Command-line arguments passed to `systemd-run` for resource enforcement.
    pub systemd_user_args: Vec<String>,
}

/// Compiled macOS `sentrydarwin` execution plan.
///
/// Uses `sentrydarwin` tmpfs-root mode (without `--rootfs`) paired with an
/// optional Seatbelt profile confining outbound network access to the proxy.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MacosSentryPlan {
    /// Command-line flags passed to `sentrydarwin`.
    pub sentrydarwin_args: Vec<String>,
    /// Rendered Apple Seatbelt (`.sb`) profile string (empty if disabled by flag).
    pub seatbelt_profile: String,
}

/// Standard top-level Linux rootfs directories mounted read-only on macOS.
const MACOS_ROOTFS_RO_DIRS: &[&str] = &["usr", "bin", "sbin", "lib", "lib64", "etc", "opt", "var"];

/// Builds the sanitized guest environment vector from policy and sandbox input.
fn build_sanitized_env(policy: &PolicyManifest, input: &SandboxCompileInput) -> Vec<String> {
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
    if !input.workdir_guest.starts_with('/') {
        return Err(format!(
            "workdir_guest '{}' must be an absolute path",
            input.workdir_guest
        ));
    }
    Ok(())
}

/// Compiles a Linux gVisor `runsc` OCI 1.0.2 specification and runtime flags.
///
/// Wraps `input.command` with `/usr/local/bin/gshell-guest` when staged in
/// `rootfs_dir`, masks `policy.filesystem_policy.deny` paths, sanitizes env,
/// and emits `runsc` plus `systemd-run --user --scope` arguments.
pub fn compile_linux_runsc(
    policy: &PolicyManifest,
    input: &SandboxCompileInput,
) -> Result<LinuxRunscPlan, String> {
    validate_compile_inputs(policy, input)?;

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
    ];

    for deny_path in &policy.filesystem_policy.deny {
        mounts.push(json!({
            "destination": deny_path,
            "type": "tmpfs",
            "source": "tmpfs",
            "options": ["ro", "nosuid", "nodev", "noexec", "mode=0000", "size=0"]
        }));
    }

    for bind in &input.host_binds {
        let mode_opt = if bind.read_only { "ro" } else { "rw" };
        mounts.push(json!({
            "destination": bind.guest_path,
            "type": "bind",
            "source": bind.host_path.to_string_lossy(),
            "options": ["rbind", mode_opt]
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

    let env = build_sanitized_env(policy, input);
    let empty_caps: Vec<String> = Vec::new();
    let mut namespaces = vec![
        json!({ "type": "pid" }),
        json!({ "type": "network" }),
        json!({ "type": "ipc" }),
        json!({ "type": "uts" }),
        json!({ "type": "mount" }),
    ];
    if policy.gvisor.allow_userns {
        namespaces.push(json!({ "type": "user" }));
    }

    let oci_config_json = json!({
        "ociVersion": "1.0.2",
        "root": {
            "path": input.rootfs_dir.to_string_lossy(),
            "readonly": false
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

    let mut runsc_args = vec![
        format!("--platform={}", policy.gvisor.linux_platform),
        "--network=none".to_string(),
        format!("--overlay2=root:{}", policy.gvisor.overlay),
        "--host-uds=open".to_string(),
        "--ignore-cgroups".to_string(),
    ];
    if policy.gvisor.directfs {
        runsc_args.push("--directfs".to_string());
    }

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

    Ok(LinuxRunscPlan {
        oci_config_json,
        runsc_args,
        systemd_user_args,
    })
}

/// Compiles a macOS `sentrydarwin` tmpfs-root launch plan and Seatbelt profile.
///
/// Never emits `--rootfs`; mounts standard rootfs subdirectories read-only,
/// enables `--net=proxy` only when network policies and proxy address exist,
/// and honors the `gshell.disable-seatbelt` feature flag with a warning.
pub fn compile_macos_sentrydarwin(
    policy: &PolicyManifest,
    input: &SandboxCompileInput,
    flags: &FeatureFlags,
) -> Result<MacosSentryPlan, String> {
    validate_compile_inputs(policy, input)?;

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

    for bind in &input.host_binds {
        let mode = if bind.read_only { "ro" } else { "rw" };
        args.push("--mount".to_string());
        args.push(format!(
            "{}:{}:{mode}",
            bind.host_path.display(),
            bind.guest_path
        ));
    }

    let seatbelt_profile = if flags.seatbelt_enabled() {
        let mut sb = String::from(
            "(version 1)\n(allow default)\n(deny network-outbound)\n(allow network-outbound (literal \"/private/var/run/mDNSResponder\"))\n",
        );
        if let Some(addr) = input.macos_proxy_addr {
            sb.push_str(&format!(
                "(allow network-outbound (remote tcp \"{}\"))\n",
                addr
            ));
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

        let mut policy = PolicyManifest::default();
        policy
            .filesystem_policy
            .deny
            .push("/etc/shadow".to_string());
        policy.env.pass_through.push("PATH".to_string());
        policy
            .env
            .set
            .insert("LANG".to_string(), "C.UTF-8".to_string());

        let input = base_input(rootfs.clone());
        let plan_no_shim = compile_linux_runsc(&policy, &input).expect("compile without shim");
        assert_eq!(plan_no_shim.oci_config_json["ociVersion"], "1.0.2");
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
        assert!(plan_no_shim.runsc_args.contains(&"--directfs".to_string()));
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
        assert!(env_arr.iter().any(|v| v == "LANG=C.UTF-8"));
        assert!(!env_arr
            .iter()
            .any(|v| v.as_str().unwrap_or("").starts_with("HOME=")));

        // When gshell-guest exists inside rootfs, process.args wraps command.
        fs::write(rootfs.join("usr/local/bin/gshell-guest"), b"elf").expect("write shim");
        let plan_with_shim = compile_linux_runsc(&policy, &input).expect("compile with shim");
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
    fn test_compile_macos_sentrydarwin_and_seatbelt_flag() {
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
        let input = base_input(rootfs);

        let flags_on = FeatureFlags::default();
        let plan_on =
            compile_macos_sentrydarwin(&policy, &input, &flags_on).expect("compile macos");
        assert!(!plan_on
            .sentrydarwin_args
            .iter()
            .any(|a| a.starts_with("--rootfs")));
        assert!(plan_on
            .sentrydarwin_args
            .contains(&"--net=proxy".to_string()));
        assert!(plan_on
            .sentrydarwin_args
            .contains(&"--cwd=false".to_string()));
        assert!(plan_on.seatbelt_profile.contains("(deny network-outbound)"));
        assert!(plan_on.seatbelt_profile.contains("127.0.0.1:3128"));

        let mut flags_off = FeatureFlags::default();
        flags_off
            .flags
            .insert(crate::flags::FLAG_DISABLE_SEATBELT.to_string(), true);
        let plan_off =
            compile_macos_sentrydarwin(&policy, &input, &flags_off).expect("compile off");
        assert!(plan_off.seatbelt_profile.is_empty());

        fs::remove_dir_all(&tmp).expect("cleanup");
    }
}
