//! Pure-std in-sandbox PID-1 init and local `/proc`-attributing `CONNECT` bridge.
//!
//! Supports `--bridge-only` sidecar mode and default PID-1 init mode, which
//! scrubs `GSHELL_HMAC_SECRET` from the child environment before spawning the agent.

mod bridge;
mod proc_ident;
mod secure_channel;

use bridge::{BridgeConfig, UpstreamTarget};
use std::env;
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Stdio};
use std::sync::atomic::{AtomicI32, Ordering};

const SIGINT_NUM: i32 = 2;
const SIGTERM_NUM: i32 = 15;

static CHILD_PID: AtomicI32 = AtomicI32::new(0);

extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
    fn kill(pid: i32, sig: i32) -> i32;
}

/// Async-signal-safe handler forwarding `SIGINT`/`SIGTERM` to the child process.
///
/// Reads `CHILD_PID` atomically and signals the direct child without allocating
/// or taking locks inside signal context.
extern "C" fn forward_signal_handler(sig: i32) {
    let pid = CHILD_PID.load(Ordering::SeqCst);
    if pid > 0 {
        unsafe {
            let _ = kill(pid, sig);
        }
    }
}

/// Installs `SIGINT` and `SIGTERM` forwarding handlers for PID-1 init mode.
///
/// Ensures sandbox shutdown signals propagate cleanly to the supervised agent
/// process rather than leaving orphaned child processes.
fn install_signal_handlers() {
    let handler_addr = forward_signal_handler as *const () as usize;
    unsafe {
        let _ = signal(SIGINT_NUM, handler_addr);
        let _ = signal(SIGTERM_NUM, handler_addr);
    }
}

/// Parsed CLI mode for `gshell-guest`.
///
/// Represents either standalone proxy bridge mode or PID-1 init wrapper mode.
#[derive(Debug, PartialEq, Eq)]
enum GuestMode {
    /// Dedicated HTTP `CONNECT` attribution bridge (`--bridge-only`).
    BridgeOnly {
        /// Loopback listen socket address (`127.0.0.1:<port>`).
        listen: String,
        /// Upstream host proxy endpoint (UDS or TCP).
        upstream: UpstreamTarget,
        /// Sandbox identifier injected into signed headers.
        sandbox_id: String,
    },
    /// PID-1 init mode spawning the bridge in-process before running `cmd`.
    Init {
        /// Optional working directory to `chdir` into before spawning `cmd`.
        workdir: Option<PathBuf>,
        /// Target command executable to spawn inside the sandbox.
        cmd: String,
        /// Positional arguments passed to `cmd`.
        args: Vec<String>,
    },
}

/// Parses command-line arguments into either `BridgeOnly` or `Init` mode.
///
/// Rejects unknown flags, conflicting upstream transports, or empty command
/// invocations with explicit usage errors.
fn parse_args<I>(args: I) -> Result<GuestMode, String>
where
    I: IntoIterator<Item = String>,
{
    let raw: Vec<String> = args.into_iter().collect();
    if raw.iter().any(|a| a == "-h" || a == "--help") {
        return Err(usage_text());
    }

    let is_bridge_only = raw.iter().any(|a| a == "--bridge-only");
    if is_bridge_only {
        let mut listen: Option<String> = None;
        let mut upstream_uds: Option<PathBuf> = None;
        let mut upstream_tcp: Option<String> = None;
        let mut sandbox_id: Option<String> = None;

        let mut i = 0;
        while i < raw.len() {
            match raw[i].as_str() {
                "--bridge-only" => {}
                "--listen" => {
                    i += 1;
                    listen = Some(
                        raw.get(i)
                            .cloned()
                            .ok_or_else(|| "--listen requires an argument".to_string())?,
                    );
                }
                "--upstream-uds" => {
                    i += 1;
                    upstream_uds =
                        Some(PathBuf::from(raw.get(i).cloned().ok_or_else(|| {
                            "--upstream-uds requires a path".to_string()
                        })?));
                }
                "--upstream-tcp" => {
                    i += 1;
                    upstream_tcp = Some(
                        raw.get(i)
                            .cloned()
                            .ok_or_else(|| "--upstream-tcp requires host:port".to_string())?,
                    );
                }
                "--sandbox-id" => {
                    i += 1;
                    sandbox_id = Some(
                        raw.get(i)
                            .cloned()
                            .ok_or_else(|| "--sandbox-id requires a value".to_string())?,
                    );
                }
                other => return Err(format!("unknown flag in --bridge-only mode: {other}")),
            }
            i += 1;
        }

        let listen = listen.ok_or_else(|| "--listen is required with --bridge-only".to_string())?;
        let sandbox_id =
            sandbox_id.ok_or_else(|| "--sandbox-id is required with --bridge-only".to_string())?;
        let upstream = match (upstream_uds, upstream_tcp) {
            (Some(p), None) => UpstreamTarget::Uds(p),
            (None, Some(t)) => UpstreamTarget::Tcp(t),
            (Some(_), Some(_)) => {
                return Err("pass only one of --upstream-uds or --upstream-tcp".to_string())
            }
            (None, None) => {
                return Err("one of --upstream-uds or --upstream-tcp is required".to_string())
            }
        };
        return Ok(GuestMode::BridgeOnly {
            listen,
            upstream,
            sandbox_id,
        });
    }

    let mut workdir: Option<PathBuf> = None;
    let mut cmd_parts: Vec<String> = Vec::new();
    let mut i = 0;
    let mut after_sep = false;
    while i < raw.len() {
        if after_sep {
            cmd_parts.push(raw[i].clone());
            i += 1;
            continue;
        }
        match raw[i].as_str() {
            "--" => {
                after_sep = true;
            }
            "--workdir" => {
                i += 1;
                workdir =
                    Some(PathBuf::from(raw.get(i).cloned().ok_or_else(|| {
                        "--workdir requires a directory".to_string()
                    })?));
            }
            flag if flag.starts_with('-') => {
                return Err(format!("unknown flag: {flag}\n{}", usage_text()));
            }
            _ => {
                cmd_parts.extend(raw[i..].iter().cloned());
                break;
            }
        }
        i += 1;
    }

    if cmd_parts.is_empty() {
        return Err(format!("missing command to execute\n{}", usage_text()));
    }
    let cmd = cmd_parts.remove(0);
    Ok(GuestMode::Init {
        workdir,
        cmd,
        args: cmd_parts,
    })
}

/// Returns concise CLI usage help for `gshell-guest`.
///
/// Printed on `--help` or invalid command-line invocations.
fn usage_text() -> String {
    "Usage:\n  gshell-guest [--workdir <dir>] -- <cmd> [args...]\n  gshell-guest --bridge-only --listen 127.0.0.1:<port> (--upstream-uds <path> | --upstream-tcp <host:port>) --sandbox-id <id>".to_string()
}

/// Reads a required non-empty environment variable or fails loudly.
///
/// Used for `GSHELL_HMAC_SECRET` and `GSHELL_SANDBOX_ID` so missing credentials
/// never result in unsigned or unauthenticated fallback behavior.
fn require_env(name: &str) -> Result<String, String> {
    let val = env::var(name).map_err(|_| format!("missing required env var {name}"))?;
    if val.is_empty() {
        return Err(format!("required env var {name} must not be empty"));
    }
    Ok(val)
}

/// Resolves the upstream proxy transport from `GSHELL_UPSTREAM_UDS` / `GSHELL_UPSTREAM_TCP`.
///
/// Requires exactly one non-empty upstream environment variable in init mode.
fn upstream_from_env() -> Result<UpstreamTarget, String> {
    let uds = env::var("GSHELL_UPSTREAM_UDS")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let tcp = env::var("GSHELL_UPSTREAM_TCP")
        .ok()
        .filter(|s| !s.trim().is_empty());
    match (uds, tcp) {
        (Some(p), None) => Ok(UpstreamTarget::Uds(PathBuf::from(p))),
        (None, Some(t)) => Ok(UpstreamTarget::Tcp(t)),
        (Some(_), Some(_)) => Err(
            "both GSHELL_UPSTREAM_UDS and GSHELL_UPSTREAM_TCP are set; expected exactly one"
                .to_string(),
        ),
        (None, None) => {
            Err("neither GSHELL_UPSTREAM_UDS nor GSHELL_UPSTREAM_TCP is set".to_string())
        }
    }
}

/// Parses an optional boolean environment variable value (`"1"`/`"true"` or `"0"`/`"false"`).
///
/// Treats `None` or empty strings as `true` so security/isolation defaults stay on,
/// and fails loudly on unrecognized values.
fn parse_bool_env(name: &str, raw: Option<&str>) -> Result<bool, String> {
    let Some(val) = raw else {
        return Ok(true);
    };
    let norm = val.trim().to_ascii_lowercase();
    match norm.as_str() {
        "" | "1" | "true" => Ok(true),
        "0" | "false" => Ok(false),
        other => Err(format!(
            "invalid boolean value '{other}' for {name} (expected 1/true or 0/false)"
        )),
    }
}

/// Reads `GSHELL_ALLOW_USERNS`, defaulting to `true` when unset or empty.
fn allow_userns_from_env() -> Result<bool, String> {
    parse_bool_env(
        "GSHELL_ALLOW_USERNS",
        env::var("GSHELL_ALLOW_USERNS").ok().as_deref(),
    )
}

/// Selects a writable guest `HOME` directory matching `GSHELL_SANDBOX_DOT`.
///
/// Keeps `HOME=/root` when the agent dot-directory is mounted under `/root`, and
/// otherwise defaults to `/sandbox` so mapped non-root UID `1000` can write cleanly.
fn resolve_guest_home(dot_env: Option<&str>) -> &'static str {
    if let Some(raw) = dot_env {
        let trimmed = raw.trim();
        if trimmed == "/root" || trimmed.starts_with("/root/") {
            return "/root";
        }
    }
    "/sandbox"
}

#[cfg(target_os = "linux")]
mod guest_userns {
    use std::ffi::{c_char, c_void};
    use std::io;

    const CLONE_NEWUSER: i32 = 0x1000_0000;
    const O_WRONLY: i32 = 1;
    const O_CLOEXEC: i32 = 0x80000;
    const PR_SET_DUMPABLE: i32 = 4;
    const EINTR: i32 = 4;
    const ENOENT: i32 = 2;
    const GUEST_UNPRIV_UID: u32 = 1000;
    const GUEST_UNPRIV_GID: u32 = 1000;

    extern "C" {
        pub fn geteuid() -> u32;
        fn unshare(flags: i32) -> i32;
        fn open(path: *const c_char, flags: i32, ...) -> i32;
        fn write(fd: i32, buf: *const c_void, count: usize) -> isize;
        fn close(fd: i32) -> i32;
        fn setresgid(rgid: u32, egid: u32, sgid: u32) -> i32;
        fn setresuid(ruid: u32, euid: u32, suid: u32) -> i32;
        fn prctl(option: i32, ...) -> i32;
    }

    unsafe fn write_all_fd(fd: i32, data: &[u8]) -> io::Result<()> {
        let mut written = 0usize;
        while written < data.len() {
            let rc = write(
                fd,
                data[written..].as_ptr().cast::<c_void>(),
                data.len() - written,
            );
            if rc < 0 {
                let err = io::Error::last_os_error();
                if err.raw_os_error() == Some(EINTR) {
                    continue;
                }
                return Err(err);
            }
            if rc == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "short write to procfs id map",
                ));
            }
            written += rc as usize;
        }
        Ok(())
    }

    unsafe fn write_proc_file(path_nul: &[u8], data: &[u8], ignore_enoent: bool) -> io::Result<()> {
        let fd = open(path_nul.as_ptr().cast::<c_char>(), O_WRONLY | O_CLOEXEC);
        if fd < 0 {
            let err = io::Error::last_os_error();
            if ignore_enoent && err.raw_os_error() == Some(ENOENT) {
                return Ok(());
            }
            return Err(err);
        }
        let res = write_all_fd(fd, data);
        let _ = close(fd);
        res
    }

    /// Enters a Sentry-virtual user namespace mapping `1000 -> 0` and drops to UID/GID 1000.
    ///
    /// Strictly async-signal-safe (raw syscalls and static byte slices only; no heap
    /// allocation, locks, or logging) for use inside `CommandExt::pre_exec`.
    /// Restores `PR_SET_DUMPABLE=1` so PID-1 `gshell-guest` retains `/proc/<pid>/exe`
    /// attribution visibility across nested `bwrap` and Landlock domains.
    pub unsafe fn enter_unpriv_userns_pre_exec() -> io::Result<()> {
        if unshare(CLONE_NEWUSER) != 0 {
            return Err(io::Error::last_os_error());
        }
        write_proc_file(b"/proc/self/setgroups\0", b"deny", true)?;
        write_proc_file(b"/proc/self/uid_map\0", b"1000 0 1\n", false)?;
        write_proc_file(b"/proc/self/gid_map\0", b"1000 0 1\n", false)?;
        if setresgid(GUEST_UNPRIV_GID, GUEST_UNPRIV_GID, GUEST_UNPRIV_GID) != 0 {
            return Err(io::Error::last_os_error());
        }
        if setresuid(GUEST_UNPRIV_UID, GUEST_UNPRIV_UID, GUEST_UNPRIV_UID) != 0 {
            return Err(io::Error::last_os_error());
        }
        if prctl(PR_SET_DUMPABLE, 1usize, 0usize, 0usize, 0usize) != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// Computes XDG base directory overrides from `GSHELL_SANDBOX_DOT`.
///
/// Ensures config, data, cache, and state paths stay inside the sandbox dot
/// directory without touching host home state.
fn xdg_env_for_dot(dot_root: &Path) -> [(&'static str, PathBuf); 4] {
    [
        ("XDG_CONFIG_HOME", dot_root.join("config")),
        ("XDG_DATA_HOME", dot_root.join("data")),
        ("XDG_CACHE_HOME", dot_root.join("cache")),
        ("XDG_STATE_HOME", dot_root.join("state")),
    ]
}

/// Locates `gnome-keyring-daemon` on `PATH` and starts it if `GSHELL_ENABLE_KEYRING=1`.
///
/// Returns parsed `KEY=VALUE` environment exports printed by the daemon when
/// started, or an empty list when keyring support is disabled or absent.
fn maybe_start_keyring() -> Vec<(String, String)> {
    if env::var("GSHELL_ENABLE_KEYRING").as_deref() != Ok("1") {
        return Vec::new();
    }
    let Some(daemon_bin) = find_in_path("gnome-keyring-daemon") else {
        return Vec::new();
    };
    let output = match Command::new(daemon_bin)
        .args(["--start", "--components=secrets"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    {
        Ok(out) if out.status.success() => out,
        Ok(out) => {
            eprintln!(
                "gshell-guest: gnome-keyring-daemon exited with status {}",
                out.status
            );
            return Vec::new();
        }
        Err(err) => {
            eprintln!("gshell-guest: failed to spawn gnome-keyring-daemon: {err}");
            return Vec::new();
        }
    };
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim().trim_end_matches(';');
            let (k, v) = trimmed.split_once('=')?;
            if k.is_empty() {
                None
            } else {
                Some((k.to_string(), v.to_string()))
            }
        })
        .collect()
}

/// Searches `PATH` for an executable file named `binary`.
///
/// Used to probe optional sandbox helpers such as `gnome-keyring-daemon`.
fn find_in_path(binary: &str) -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Executes `gshell-guest` in either bridge-only or PID-1 init mode.
///
/// Fails loudly with a non-zero exit code on missing `GSHELL_HMAC_SECRET`,
/// invalid flags, or bridge startup failures.
fn run() -> Result<i32, String> {
    let mode = parse_args(env::args().skip(1))?;
    match mode {
        GuestMode::BridgeOnly {
            listen,
            upstream,
            sandbox_id,
        } => {
            let hmac_secret = require_env("GSHELL_HMAC_SECRET")?;
            bridge::run_bridge(BridgeConfig {
                listen_addr: listen,
                upstream,
                sandbox_id,
                hmac_secret,
            })?;
            Ok(0)
        }
        GuestMode::Init { workdir, cmd, args } => {
            let sandbox_id = require_env("GSHELL_SANDBOX_ID")?;
            let hmac_secret = require_env("GSHELL_HMAC_SECRET")?;
            let upstream = upstream_from_env()?;
            let allow_userns = allow_userns_from_env()?;
            let proxy_port: u16 = match env::var("GSHELL_PROXY_PORT") {
                Ok(raw) if !raw.trim().is_empty() => raw
                    .trim()
                    .parse::<u16>()
                    .map_err(|_| format!("invalid GSHELL_PROXY_PORT: {raw}"))?,
                _ => 3128,
            };
            if proxy_port == 0 {
                return Err("GSHELL_PROXY_PORT must be non-zero".to_string());
            }

            let listen_addr = format!("127.0.0.1:{proxy_port}");
            let bridge_handle = bridge::spawn_bridge(BridgeConfig {
                listen_addr,
                upstream,
                sandbox_id,
                hmac_secret,
            })?;
            let proxy_url = format!("http://{}", bridge_handle.local_addr());

            if let Some(wd) = workdir {
                env::set_current_dir(&wd)
                    .map_err(|e| format!("failed to chdir to workdir {}: {e}", wd.display()))?;
            }

            let mut command = Command::new(&cmd);
            command.args(&args);
            // Scrub the HMAC signing key so untrusted agent code cannot forge proxy headers.
            command.env_remove("GSHELL_HMAC_SECRET");
            command.env("HTTP_PROXY", &proxy_url);
            command.env("HTTPS_PROXY", &proxy_url);
            command.env("ALL_PROXY", &proxy_url);
            command.env("http_proxy", &proxy_url);
            command.env("https_proxy", &proxy_url);
            command.env("all_proxy", &proxy_url);
            command.env("NO_PROXY", "localhost,127.0.0.1,::1");
            command.env("no_proxy", "localhost,127.0.0.1,::1");

            let dot_env = env::var("GSHELL_SANDBOX_DOT").ok();
            if env::var_os("HOME").filter(|v| !v.is_empty()).is_none() {
                command.env("HOME", resolve_guest_home(dot_env.as_deref()));
            }
            if let Some(dot_raw) = dot_env {
                let trimmed = dot_raw.trim();
                if !trimmed.is_empty() {
                    let dot_path = PathBuf::from(trimmed);
                    for (key, dir_path) in xdg_env_for_dot(&dot_path) {
                        let _ = fs::create_dir_all(&dir_path);
                        command.env(key, dir_path);
                    }
                }
            }

            for (k, v) in maybe_start_keyring() {
                command.env(k, v);
            }

            #[cfg(target_os = "linux")]
            if allow_userns && unsafe { guest_userns::geteuid() } == 0 {
                use std::os::unix::process::CommandExt;
                unsafe {
                    command.pre_exec(|| guest_userns::enter_unpriv_userns_pre_exec());
                }
            }
            #[cfg(not(target_os = "linux"))]
            let _ = allow_userns;

            install_signal_handlers();
            let mut child = command
                .spawn()
                .map_err(|e| format!("failed to spawn command {cmd}: {e}"))?;
            CHILD_PID.store(child.id() as i32, Ordering::SeqCst);

            let status = child
                .wait()
                .map_err(|e| format!("failed waiting for child {cmd}: {e}"))?;
            CHILD_PID.store(0, Ordering::SeqCst);

            if let Some(code) = status.code() {
                Ok(code)
            } else if let Some(sig) = status.signal() {
                Ok(128 + sig)
            } else {
                Ok(1)
            }
        }
    }
}

/// Entrypoint dispatching `gshell-guest` and propagating child exit codes.
///
/// Prints fatal errors to stderr and exits non-zero when initialization fails.
fn main() {
    match run() {
        Ok(code) => process::exit(code),
        Err(err) => {
            eprintln!("gshell-guest: {err}");
            process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_bridge_only_args() {
        let mode = parse_args(
            [
                "--bridge-only",
                "--listen",
                "127.0.0.1:3128",
                "--upstream-uds",
                "/run/gshell/egress.sock",
                "--sandbox-id",
                "gs-abc123",
            ]
            .into_iter()
            .map(String::from),
        )
        .expect("parse bridge-only");

        assert_eq!(
            mode,
            GuestMode::BridgeOnly {
                listen: "127.0.0.1:3128".to_string(),
                upstream: UpstreamTarget::Uds(PathBuf::from("/run/gshell/egress.sock")),
                sandbox_id: "gs-abc123".to_string(),
            }
        );

        let err = parse_args(
            [
                "--bridge-only",
                "--listen",
                "127.0.0.1:3128",
                "--sandbox-id",
                "gs-abc",
            ]
            .into_iter()
            .map(String::from),
        )
        .expect_err("missing upstream must fail");
        assert!(err.contains("upstream"));
    }

    #[test]
    fn test_parse_init_args_and_xdg_paths() {
        let mode = parse_args(
            ["--workdir", "/workspace", "--", "/bin/sh", "-c", "echo hi"]
                .into_iter()
                .map(String::from),
        )
        .expect("parse init");

        assert_eq!(
            mode,
            GuestMode::Init {
                workdir: Some(PathBuf::from("/workspace")),
                cmd: "/bin/sh".to_string(),
                args: vec!["-c".to_string(), "echo hi".to_string()],
            }
        );

        let xdg = xdg_env_for_dot(Path::new("/tmp/dot"));
        assert_eq!(
            xdg[0],
            ("XDG_CONFIG_HOME", PathBuf::from("/tmp/dot/config"))
        );
        assert_eq!(xdg[1], ("XDG_DATA_HOME", PathBuf::from("/tmp/dot/data")));
        assert_eq!(xdg[2], ("XDG_CACHE_HOME", PathBuf::from("/tmp/dot/cache")));
        assert_eq!(xdg[3], ("XDG_STATE_HOME", PathBuf::from("/tmp/dot/state")));
    }

    #[test]
    fn test_require_env_fails_loud_when_missing() {
        let err = require_env("GSHELL_NONEXISTENT_TEST_VAR_XYZ").expect_err("should fail");
        assert!(err.contains("GSHELL_NONEXISTENT_TEST_VAR_XYZ"));
    }

    #[test]
    fn test_parse_bool_env_and_resolve_guest_home() {
        assert!(parse_bool_env("GSHELL_ALLOW_USERNS", None).expect("default true"));
        assert!(parse_bool_env("GSHELL_ALLOW_USERNS", Some("")).expect("empty true"));
        assert!(parse_bool_env("GSHELL_ALLOW_USERNS", Some("1")).expect("1 true"));
        assert!(parse_bool_env("GSHELL_ALLOW_USERNS", Some("TRUE")).expect("TRUE true"));
        assert!(!parse_bool_env("GSHELL_ALLOW_USERNS", Some("0")).expect("0 false"));
        assert!(!parse_bool_env("GSHELL_ALLOW_USERNS", Some(" false ")).expect("false"));
        assert!(parse_bool_env("GSHELL_ALLOW_USERNS", Some("maybe")).is_err());

        assert_eq!(resolve_guest_home(Some("/root/.claude")), "/root");
        assert_eq!(resolve_guest_home(Some("/root")), "/root");
        assert_eq!(resolve_guest_home(Some("/sandbox/.gemini")), "/sandbox");
        assert_eq!(resolve_guest_home(Some("/rootish/.claude")), "/sandbox");
        assert_eq!(resolve_guest_home(None), "/sandbox");
    }
}
