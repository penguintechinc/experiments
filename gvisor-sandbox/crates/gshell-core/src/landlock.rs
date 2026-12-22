//! Linux host-side Landlock filesystem confinement for `runsc` processes.
//!
//! Builds a cross-platform [`LandlockPlan`] from policy and compile inputs, and on
//! Linux creates and enforces a Landlock ruleset via raw syscalls (`ABI v1..v3`)
//! prior to `execve` without external crate dependencies.

use crate::compiler::SandboxCompileInput;
use crate::flags::FeatureFlags;
use crate::policy::PolicyManifest;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Effective Landlock enforcement mode resolved from policy and feature flags.
///
/// Controls whether missing kernel support skips confinement or fails closed.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LandlockMode {
    /// Enforce when the host kernel supports Landlock; warn and skip otherwise.
    BestEffort,
    /// Require kernel Landlock support and fail closed if unavailable.
    HardRequirement,
    /// Do not create or apply a host-side Landlock ruleset.
    Disabled,
}

impl LandlockMode {
    /// Resolves the active [`LandlockMode`] from `policy.landlock` and `flags`.
    ///
    /// Kill-switch flag `gshell.disable-landlock` overrides the policy to
    /// [`LandlockMode::Disabled`] with a warning log.
    pub fn from_policy_and_flags(policy: &PolicyManifest, flags: &FeatureFlags) -> Self {
        if !flags.landlock_enabled() {
            tracing::warn!("Linux host Landlock disabled via feature flag");
            return Self::Disabled;
        }
        match policy.landlock.as_ref().map(|l| l.compatibility.as_str()) {
            None | Some("") | Some("best_effort") => Self::BestEffort,
            Some("hard_requirement") | Some("enforced") | Some("strict") => Self::HardRequirement,
            Some("disabled") | Some("off") => Self::Disabled,
            Some(other) => {
                tracing::warn!(
                    compatibility = other,
                    "unrecognized landlock.compatibility; falling back to best_effort"
                );
                Self::BestEffort
            }
        }
    }
}

/// Single host filesystem path rule included in a [`LandlockPlan`].
///
/// When `read_only` is `false`, write and truncate permissions are permitted on
/// the host path (and beneath it if the path is a directory).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LandlockPathRule {
    /// Host path exposed to the `runsc` process hierarchy.
    pub path: PathBuf,
    /// `true` for read/execute-only access; `false` for read-write access.
    pub read_only: bool,
}

/// Cross-platform summary of the host-side Landlock ruleset applied around `runsc`.
///
/// Embedded inside `LinuxRunscPlan` so `--dry-run` inspects the exact host path
/// allowlist on both Linux and macOS.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LandlockPlan {
    /// Enforcement posture for this sandbox launch.
    pub mode: LandlockMode,
    /// Deduplicated, sorted host path rules granted to `runsc`.
    pub rules: Vec<LandlockPathRule>,
}

/// Inserts a path rule where read-write (`false`) overrides read-only (`true`).
fn insert_rule(map: &mut BTreeMap<PathBuf, bool>, path: PathBuf, read_only: bool) {
    if path.as_os_str().is_empty() {
        return;
    }
    map.entry(path)
        .and_modify(|existing_ro| *existing_ro = *existing_ro && read_only)
        .or_insert(read_only);
}

impl LandlockPlan {
    /// Builds the host-side Landlock allowlist plan for launching Linux `runsc`.
    ///
    /// Keeps system directories, `runtime_bin_dir`, and `rootfs_dir` read-only
    /// while permitting writes only to `bundle_dir`, `/proc`, essential device
    /// nodes, `egress_uds_host`, optional `systemd_bus_path`, and explicit `rw` binds.
    pub fn for_linux_runsc(
        policy: &PolicyManifest,
        input: &SandboxCompileInput,
        flags: &FeatureFlags,
        systemd_bus_path: Option<&Path>,
    ) -> Self {
        let mode = LandlockMode::from_policy_and_flags(policy, flags);
        let mut map: BTreeMap<PathBuf, bool> = BTreeMap::new();

        for sys_ro in ["/usr", "/bin", "/sbin", "/lib", "/lib64", "/etc", "/sys"] {
            insert_rule(&mut map, PathBuf::from(sys_ro), true);
        }
        if let Some(ref bin_dir) = input.runtime_bin_dir {
            insert_rule(&mut map, bin_dir.clone(), true);
        }
        insert_rule(&mut map, input.rootfs_dir.clone(), true);

        insert_rule(&mut map, input.bundle_dir.clone(), false);
        insert_rule(&mut map, PathBuf::from("/proc"), false);
        for dev_rw in [
            "/dev/null",
            "/dev/zero",
            "/dev/random",
            "/dev/urandom",
            "/dev/tty",
            "/dev/ptmx",
            "/dev/pts",
            "/dev/shm",
        ] {
            insert_rule(&mut map, PathBuf::from(dev_rw), false);
        }
        if policy.gvisor.linux_platform == "kvm" {
            insert_rule(&mut map, PathBuf::from("/dev/kvm"), false);
        }
        if let Some(ref uds) = input.egress_uds_host {
            insert_rule(&mut map, uds.clone(), false);
        }
        if let Some(bus) = systemd_bus_path {
            insert_rule(&mut map, bus.to_path_buf(), false);
        }

        for bind in &input.host_binds {
            insert_rule(&mut map, bind.host_path.clone(), bind.read_only);
        }

        let rules = map
            .into_iter()
            .map(|(path, read_only)| LandlockPathRule { path, read_only })
            .collect();

        Self { mode, rules }
    }
}

/// Owned file descriptor wrapping a prepared Linux Landlock ruleset.
///
/// Automatically closes the underlying descriptor on `Drop`; callers keep this
/// value alive across `Command::spawn()` so `pre_exec` can enforce it safely.
#[derive(Debug)]
pub struct OwnedLandlockRuleset {
    fd: libc::c_int,
    abi: u32,
}

impl OwnedLandlockRuleset {
    /// Returns the raw Landlock ruleset file descriptor for `pre_exec`.
    pub fn raw_fd(&self) -> libc::c_int {
        self.fd
    }

    /// Returns the detected host kernel Landlock ABI version.
    pub fn abi(&self) -> u32 {
        self.abi
    }
}

impl Drop for OwnedLandlockRuleset {
    /// Closes the owned Landlock ruleset file descriptor.
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe {
                let _ = libc::close(self.fd);
            }
            self.fd = -1;
        }
    }
}

/// Outcome of preparing a [`LandlockPlan`] against the current host kernel.
///
/// Distinguishes active enforcement from disabled policy or best-effort skips.
#[derive(Debug)]
pub enum PreparedLandlock {
    /// Ruleset FD is populated and ready for [`enforce_ruleset_fd_pre_exec`].
    Ready(OwnedLandlockRuleset),
    /// Landlock was disabled via policy or feature flag.
    Disabled,
    /// Host kernel lacks Landlock support in `best_effort` mode.
    Skipped,
}

#[cfg(target_os = "linux")]
mod linux_impl {
    use super::*;
    use std::ffi::CString;
    use std::mem::{size_of, zeroed};
    use std::os::unix::ffi::OsStrExt;

    const LANDLOCK_CREATE_RULESET_VERSION: libc::c_uint = 1 << 0;
    const LANDLOCK_RULE_PATH_BENEATH: libc::c_uint = 1;

    const LANDLOCK_ACCESS_FS_EXECUTE: u64 = 1 << 0;
    const LANDLOCK_ACCESS_FS_WRITE_FILE: u64 = 1 << 1;
    const LANDLOCK_ACCESS_FS_READ_FILE: u64 = 1 << 2;
    const LANDLOCK_ACCESS_FS_READ_DIR: u64 = 1 << 3;
    const LANDLOCK_ACCESS_FS_REFER: u64 = 1 << 13;
    const LANDLOCK_ACCESS_FS_TRUNCATE: u64 = 1 << 14;

    const ABI_V1_FS_MASK: u64 = 0x1FFF;

    #[repr(C)]
    struct LandlockRulesetAttr {
        handled_access_fs: u64,
    }

    #[repr(C, packed)]
    struct LandlockPathBeneathAttr {
        allowed_access: u64,
        parent_fd: i32,
    }

    /// Computes the handled filesystem access mask for the detected Landlock ABI.
    fn handled_access_fs(abi: u32) -> u64 {
        let mut mask = ABI_V1_FS_MASK;
        if abi >= 2 {
            mask |= LANDLOCK_ACCESS_FS_REFER;
        }
        if abi >= 3 {
            mask |= LANDLOCK_ACCESS_FS_TRUNCATE;
        }
        mask
    }

    /// Computes the read-only access mask matching whether `is_dir` is true.
    fn ro_access(is_dir: bool) -> u64 {
        if is_dir {
            LANDLOCK_ACCESS_FS_EXECUTE | LANDLOCK_ACCESS_FS_READ_FILE | LANDLOCK_ACCESS_FS_READ_DIR
        } else {
            LANDLOCK_ACCESS_FS_EXECUTE | LANDLOCK_ACCESS_FS_READ_FILE
        }
    }

    /// Computes the read-write access mask matching whether `is_dir` is true.
    fn rw_access(is_dir: bool, abi: u32) -> u64 {
        if is_dir {
            handled_access_fs(abi)
        } else {
            let mut mask = LANDLOCK_ACCESS_FS_EXECUTE
                | LANDLOCK_ACCESS_FS_READ_FILE
                | LANDLOCK_ACCESS_FS_WRITE_FILE;
            if abi >= 3 {
                mask |= LANDLOCK_ACCESS_FS_TRUNCATE;
            }
            mask
        }
    }

    /// Queries the host Linux kernel for the supported Landlock ABI version.
    ///
    /// Returns `Ok(None)` when the kernel reports `ENOSYS` or `EOPNOTSUPP`.
    pub fn landlock_abi_version() -> Result<Option<u32>, String> {
        let rc = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                std::ptr::null::<libc::c_void>(),
                0usize,
                LANDLOCK_CREATE_RULESET_VERSION,
            )
        };
        if rc >= 1 {
            return Ok(Some(rc as u32));
        }
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::ENOSYS) | Some(libc::EOPNOTSUPP) => Ok(None),
            _ => Err(format!("landlock ABI probe failed: {err}")),
        }
    }

    /// Opens each host path rule and compiles a ready-to-enforce Landlock ruleset.
    ///
    /// Skips missing paths (`ENOENT`/`ENOTDIR`), distinguishes directories from
    /// files/sockets to avoid `EINVAL`, and fails closed when `HardRequirement`
    /// runs on a kernel without Landlock support.
    pub fn prepare_landlock_ruleset(plan: &LandlockPlan) -> Result<PreparedLandlock, String> {
        if plan.mode == LandlockMode::Disabled {
            return Ok(PreparedLandlock::Disabled);
        }

        let abi = match landlock_abi_version()? {
            Some(v) => v,
            None => match plan.mode {
                LandlockMode::BestEffort => {
                    tracing::warn!(
                        "host kernel does not support Landlock; continuing in best_effort mode"
                    );
                    return Ok(PreparedLandlock::Skipped);
                }
                LandlockMode::HardRequirement => {
                    return Err(
                        "host kernel does not support Landlock (required by landlock.compatibility)"
                            .to_string(),
                    );
                }
                LandlockMode::Disabled => return Ok(PreparedLandlock::Disabled),
            },
        };

        let attr = LandlockRulesetAttr {
            handled_access_fs: handled_access_fs(abi),
        };
        let raw_fd = unsafe {
            libc::syscall(
                libc::SYS_landlock_create_ruleset,
                (&attr as *const LandlockRulesetAttr).cast::<libc::c_void>(),
                size_of::<LandlockRulesetAttr>(),
                0 as libc::c_uint,
            )
        };
        if raw_fd < 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!("landlock_create_ruleset failed: {err}"));
        }
        let ruleset_fd = raw_fd as libc::c_int;
        let ruleset = OwnedLandlockRuleset {
            fd: ruleset_fd,
            abi,
        };
        let cloexec_rc = unsafe { libc::fcntl(ruleset.fd, libc::F_SETFD, libc::FD_CLOEXEC) };
        if cloexec_rc != 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!(
                "failed to set FD_CLOEXEC on Landlock ruleset fd: {err}"
            ));
        }

        let mut rules_applied = 0usize;
        for rule in &plan.rules {
            let c_path = CString::new(rule.path.as_os_str().as_bytes()).map_err(|_| {
                format!(
                    "Landlock path contains interior NUL byte: {}",
                    rule.path.display()
                )
            })?;
            let path_fd = unsafe { libc::open(c_path.as_ptr(), libc::O_PATH | libc::O_CLOEXEC) };
            if path_fd < 0 {
                let err = std::io::Error::last_os_error();
                match err.raw_os_error() {
                    Some(libc::ENOENT) | Some(libc::ENOTDIR) => continue,
                    _ => {
                        return Err(format!(
                            "failed to open Landlock rule path {}: {err}",
                            rule.path.display()
                        ));
                    }
                }
            }

            let mut st: libc::stat = unsafe { zeroed() };
            let fstat_rc = unsafe { libc::fstat(path_fd, &mut st) };
            if fstat_rc != 0 {
                let err = std::io::Error::last_os_error();
                unsafe {
                    let _ = libc::close(path_fd);
                }
                return Err(format!(
                    "fstat failed for Landlock rule path {}: {err}",
                    rule.path.display()
                ));
            }
            let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
            let allowed_access = if rule.read_only {
                ro_access(is_dir)
            } else {
                rw_access(is_dir, abi)
            };
            let path_beneath = LandlockPathBeneathAttr {
                allowed_access,
                parent_fd: path_fd,
            };
            let add_rc = unsafe {
                libc::syscall(
                    libc::SYS_landlock_add_rule,
                    ruleset.fd,
                    LANDLOCK_RULE_PATH_BENEATH,
                    (&path_beneath as *const LandlockPathBeneathAttr).cast::<libc::c_void>(),
                    0 as libc::c_uint,
                )
            };
            let add_err = if add_rc != 0 {
                Some(std::io::Error::last_os_error())
            } else {
                None
            };
            unsafe {
                let _ = libc::close(path_fd);
            }
            if let Some(err) = add_err {
                return Err(format!(
                    "landlock_add_rule failed for {}: {err}",
                    rule.path.display()
                ));
            }
            rules_applied += 1;
        }

        tracing::info!(abi, rules_applied, "prepared Linux host Landlock ruleset");
        Ok(PreparedLandlock::Ready(ruleset))
    }

    /// Applies `PR_SET_NO_NEW_PRIVS` and restricts the calling thread to `ruleset_fd`.
    ///
    /// Strictly async-signal-safe (no heap allocation, locks, or logging) for use
    /// inside `std::os::unix::process::CommandExt::pre_exec`.
    ///
    /// # Safety
    /// `ruleset_fd` must remain a valid open Landlock ruleset descriptor for the
    /// duration of the `pre_exec` hook.
    pub unsafe fn enforce_ruleset_fd_pre_exec(ruleset_fd: libc::c_int) -> std::io::Result<()> {
        if libc::prctl(
            libc::PR_SET_NO_NEW_PRIVS,
            1 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
            0 as libc::c_ulong,
        ) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        if libc::syscall(
            libc::SYS_landlock_restrict_self,
            ruleset_fd,
            0 as libc::c_uint,
        ) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub use linux_impl::{enforce_ruleset_fd_pre_exec, landlock_abi_version, prepare_landlock_ruleset};

/// Non-Linux stub honoring `Disabled`, `BestEffort`, and `HardRequirement` modes.
#[cfg(not(target_os = "linux"))]
pub fn prepare_landlock_ruleset(plan: &LandlockPlan) -> Result<PreparedLandlock, String> {
    match plan.mode {
        LandlockMode::Disabled => Ok(PreparedLandlock::Disabled),
        LandlockMode::BestEffort => Ok(PreparedLandlock::Skipped),
        LandlockMode::HardRequirement => {
            Err("Linux Landlock is unavailable on this operating system".to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::HostBindMount;
    use crate::policy::LandlockConfig;
    use std::collections::BTreeMap as StdBTreeMap;

    fn sample_input(base: &Path) -> SandboxCompileInput {
        SandboxCompileInput {
            sandbox_id: "sb-ll-1".to_string(),
            rootfs_dir: base.join("rootfs"),
            bundle_dir: base.join("bundle"),
            workdir_guest: "/workspace".to_string(),
            command: vec!["/bin/true".to_string()],
            extra_env: StdBTreeMap::new(),
            host_binds: vec![
                HostBindMount {
                    host_path: base.join("ro-mount"),
                    guest_path: "/mnt/ro".to_string(),
                    read_only: true,
                },
                HostBindMount {
                    host_path: base.join("rw-mount"),
                    guest_path: "/mnt/rw".to_string(),
                    read_only: false,
                },
            ],
            egress_uds_host: Some(base.join("egress.sock")),
            macos_proxy_addr: None,
            guest_proxy_port: 3128,
            hmac_secret: "secret".to_string(),
            extra_deny_paths: Vec::new(),
            runtime_bin_dir: Some(base.join("runtime-bin")),
            host_home_dir: None,
            systemd_bus_path: Some(base.join("bus")),
            active_agent: None,
        }
    }

    #[test]
    fn test_landlock_mode_selection_and_flag_override() {
        let flags_on = FeatureFlags::default();
        let mut policy = PolicyManifest::default();
        assert_eq!(
            LandlockMode::from_policy_and_flags(&policy, &flags_on),
            LandlockMode::BestEffort
        );

        policy.landlock = Some(LandlockConfig {
            compatibility: "hard_requirement".to_string(),
        });
        assert_eq!(
            LandlockMode::from_policy_and_flags(&policy, &flags_on),
            LandlockMode::HardRequirement
        );

        policy.landlock = Some(LandlockConfig {
            compatibility: "disabled".to_string(),
        });
        assert_eq!(
            LandlockMode::from_policy_and_flags(&policy, &flags_on),
            LandlockMode::Disabled
        );

        let mut flags_off = FeatureFlags::default();
        flags_off
            .flags
            .insert(crate::flags::FLAG_DISABLE_LANDLOCK.to_string(), true);
        policy.landlock = Some(LandlockConfig {
            compatibility: "hard_requirement".to_string(),
        });
        assert_eq!(
            LandlockMode::from_policy_and_flags(&policy, &flags_off),
            LandlockMode::Disabled
        );
    }

    #[test]
    fn test_landlock_plan_rules_and_rw_precedence() {
        let base = Path::new("/tmp/gshell-ll-plan-test");
        let policy = PolicyManifest::default();
        let mut input = sample_input(base);
        // Same path listed twice (ro then rw) must resolve to rw.
        input.host_binds.push(HostBindMount {
            host_path: base.join("ro-mount"),
            guest_path: "/mnt/ro-override".to_string(),
            read_only: false,
        });

        let plan = LandlockPlan::for_linux_runsc(
            &policy,
            &input,
            &FeatureFlags::default(),
            Some(&base.join("bus")),
        );
        let find = |p: PathBuf| plan.rules.iter().find(|r| r.path == p).map(|r| r.read_only);
        assert_eq!(find(base.join("rootfs")), Some(true));
        assert_eq!(find(base.join("runtime-bin")), Some(true));
        assert_eq!(find(base.join("bundle")), Some(false));
        assert_eq!(find(base.join("egress.sock")), Some(false));
        assert_eq!(find(base.join("bus")), Some(false));
        assert_eq!(find(base.join("rw-mount")), Some(false));
        assert_eq!(find(base.join("ro-mount")), Some(false));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn test_landlock_live_enforcement_or_missing_kernel_behavior() {
        use crate::crypto::generate_capability_token;
        use std::fs;
        use std::os::unix::process::CommandExt;
        use std::process::Command;

        let base = std::env::temp_dir().join(format!(
            "gshell-ll-live-{}",
            generate_capability_token().expect("rand")
        ));
        let ro_dir = base.join("ro");
        let rw_dir = base.join("rw");
        let secret_dir = base.join("secret");
        fs::create_dir_all(&ro_dir).expect("mkdir ro");
        fs::create_dir_all(&rw_dir).expect("mkdir rw");
        fs::create_dir_all(&secret_dir).expect("mkdir secret");
        fs::write(ro_dir.join("ok.txt"), b"readable").expect("write ro");
        fs::write(secret_dir.join("secret.txt"), b"hidden").expect("write secret");

        let abi = landlock_abi_version().expect("probe abi");
        if abi.is_none() {
            let best_effort = LandlockPlan {
                mode: LandlockMode::BestEffort,
                rules: Vec::new(),
            };
            assert!(matches!(
                prepare_landlock_ruleset(&best_effort).expect("best effort"),
                PreparedLandlock::Skipped
            ));
            let hard = LandlockPlan {
                mode: LandlockMode::HardRequirement,
                rules: Vec::new(),
            };
            assert!(prepare_landlock_ruleset(&hard).is_err());
            let _ = fs::remove_dir_all(&base);
            return;
        }

        let plan = LandlockPlan {
            mode: LandlockMode::HardRequirement,
            rules: vec![
                LandlockPathRule {
                    path: PathBuf::from("/usr"),
                    read_only: true,
                },
                LandlockPathRule {
                    path: PathBuf::from("/bin"),
                    read_only: true,
                },
                LandlockPathRule {
                    path: PathBuf::from("/lib"),
                    read_only: true,
                },
                LandlockPathRule {
                    path: PathBuf::from("/lib64"),
                    read_only: true,
                },
                LandlockPathRule {
                    path: PathBuf::from("/dev/null"),
                    read_only: false,
                },
                LandlockPathRule {
                    path: ro_dir.clone(),
                    read_only: true,
                },
                LandlockPathRule {
                    path: rw_dir.clone(),
                    read_only: false,
                },
            ],
        };
        let prepared = prepare_landlock_ruleset(&plan).expect("prepare live ruleset");
        let PreparedLandlock::Ready(ref ruleset) = prepared else {
            panic!("expected Ready ruleset when Landlock ABI is present");
        };
        let ll_fd = ruleset.raw_fd();

        let script = format!(
            "cat '{ro}/ok.txt' >/dev/null \
             && echo ok > '{rw}/out.txt' \
             && ! (echo nope > '{ro}/nope.txt' 2>/dev/null) \
             && ! (cat '{sec}/secret.txt' >/dev/null 2>/dev/null)",
            ro = ro_dir.display(),
            rw = rw_dir.display(),
            sec = secret_dir.display(),
        );
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg(&script);
        unsafe {
            cmd.pre_exec(move || enforce_ruleset_fd_pre_exec(ll_fd));
        }
        let status = cmd.status().expect("spawn landlocked child");
        drop(prepared);

        assert!(status.success(), "landlocked shell assertions failed");
        assert_eq!(
            fs::read_to_string(rw_dir.join("out.txt")).expect("read rw out"),
            "ok\n"
        );
        assert!(!ro_dir.join("nope.txt").exists());
        let _ = fs::remove_dir_all(&base);
    }
}
