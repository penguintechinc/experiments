//! Pure-std in-sandbox PID-1 init and local `/proc`-attributing `CONNECT` bridge.
//!
//! Supports `--bridge-only` sidecar mode and default PID-1 init mode, which
//! scrubs `GSHELL_HMAC_SECRET` from the child environment before spawning the agent.

mod bridge;
mod proc_ident;
mod secure_channel;

use bridge::{BridgeConfig, McpLocalBridgeConfig, UpstreamTarget};
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread;

const SIGHUP_NUM: i32 = 1;
const SIGINT_NUM: i32 = 2;
const SIGQUIT_NUM: i32 = 3;
const SIGTERM_NUM: i32 = 15;
#[cfg(target_os = "macos")]
const SIGCONT_NUM: i32 = 19;
#[cfg(not(target_os = "macos"))]
const SIGCONT_NUM: i32 = 18;
const SIGTTIN_NUM: i32 = 21;
const SIGTTOU_NUM: i32 = 22;
const SIGWINCH_NUM: i32 = 28;
const SIG_DFL_HANDLER: usize = 0;
const SIG_IGN_HANDLER: usize = 1;
const GUEST_CLAUDE_JSON_SEED: &str = "/run/gshell/claude.json.seed";
const GUEST_GITCONFIG_SEED: &str = "/run/gshell/gitconfig.seed";
const GUEST_GIT_SIGN_TRAMPOLINE: &str = "/run/gshell/gshell-git-sign";
const MAX_GIT_SIGN_PAYLOAD_BYTES: usize = 256 * 1024;
const MAX_GIT_SIGN_HEADER_BYTES: usize = 256;

static CHILD_PID: AtomicI32 = AtomicI32::new(0);

extern "C" {
    fn signal(sig: i32, handler: usize) -> usize;
    fn kill(pid: i32, sig: i32) -> i32;
    fn setpgid(pid: i32, pgid: i32) -> i32;
    fn getpid() -> i32;
    fn isatty(fd: i32) -> i32;
    fn tcsetpgrp(fd: i32, pgrp: i32) -> i32;
}

/// Async-signal-safe handler forwarding terminal and shutdown signals to the child process group.
///
/// Signals `-CHILD_PID` first so descendants behind wrappers such as `dbus-run-session`
/// receive `SIGWINCH`, `SIGINT`, and `SIGTERM`, falling back to direct `CHILD_PID` signaling.
extern "C" fn forward_signal_handler(sig: i32) {
    let pid = CHILD_PID.load(Ordering::SeqCst);
    if pid > 0 {
        unsafe {
            if kill(-pid, sig) != 0 {
                let _ = kill(pid, sig);
            }
        }
    }
}

/// Installs signal forwarding handlers for PID-1 init mode and ignores job-control stops.
///
/// Ensures resize and shutdown signals propagate cleanly to the supervised agent
/// process group while letting PID 1 call `tcsetpgrp` without receiving `SIGTTOU`.
fn install_signal_handlers() {
    let handler_addr = forward_signal_handler as *const () as usize;
    unsafe {
        for sig in [
            SIGHUP_NUM,
            SIGINT_NUM,
            SIGQUIT_NUM,
            SIGTERM_NUM,
            SIGCONT_NUM,
            SIGWINCH_NUM,
        ] {
            let _ = signal(sig, handler_addr);
        }
        let _ = signal(SIGTTIN_NUM, SIG_IGN_HANDLER);
        let _ = signal(SIGTTOU_NUM, SIG_IGN_HANDLER);
    }
}

/// Resets forwarded and job-control signal dispositions to `SIG_DFL` before child `exec`.
///
/// Strictly async-signal-safe so `SIG_IGN` on `SIGTTIN`/`SIGTTOU` never leaks into the agent.
unsafe fn reset_child_signal_handlers() {
    for sig in [
        SIGHUP_NUM,
        SIGINT_NUM,
        SIGQUIT_NUM,
        SIGTERM_NUM,
        SIGCONT_NUM,
        SIGWINCH_NUM,
        SIGTTIN_NUM,
        SIGTTOU_NUM,
    ] {
        let _ = signal(sig, SIG_DFL_HANDLER);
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
    /// Stdio-to-loopback TCP forwarder for host-side MCP bridges (`--mcp-stdio`).
    McpStdio {
        /// Optional loopback `host:port` override.
        addr: Option<String>,
        /// Optional declarative server name selecting through the multiplexed MCP gateway.
        server: Option<String>,
    },
    /// Host-side git commit/tag signing proxy client (`--git-sign [args...]`).
    GitSign {
        /// Raw arguments passed by git (`gpg.program` / `gpg.ssh.program`).
        args: Vec<String>,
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
    if raw.first().map(String::as_str) == Some("--git-sign") {
        return Ok(GuestMode::GitSign {
            args: raw[1..].to_vec(),
        });
    }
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

    if raw.iter().any(|a| a == "--mcp-stdio") {
        let mut addr: Option<String> = None;
        let mut server: Option<String> = None;
        let mut i = 0;
        while i < raw.len() {
            match raw[i].as_str() {
                "--mcp-stdio" => {}
                "--addr" => {
                    i += 1;
                    addr = Some(
                        raw.get(i)
                            .cloned()
                            .ok_or_else(|| "--addr requires host:port".to_string())?,
                    );
                }
                "--server" => {
                    i += 1;
                    let name = raw
                        .get(i)
                        .cloned()
                        .ok_or_else(|| "--server requires a server name".to_string())?;
                    if !is_valid_mcp_server_name(&name) {
                        return Err(format!("invalid MCP server name '{name}'"));
                    }
                    server = Some(name);
                }
                other => return Err(format!("unknown flag in --mcp-stdio mode: {other}")),
            }
            i += 1;
        }
        return Ok(GuestMode::McpStdio { addr, server });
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
    "Usage:\n  gshell-guest [--workdir <dir>] -- <cmd> [args...]\n  gshell-guest --bridge-only --listen 127.0.0.1:<port> (--upstream-uds <path> | --upstream-tcp <host:port>) --sandbox-id <id>\n  gshell-guest --mcp-stdio [--addr 127.0.0.1:<port>] [--server <name>]\n  gshell-guest --git-sign [git-gpg-or-ssh-args...]".to_string()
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

/// Resolves the optional MCP upstream transport from `GSHELL_MCP_UPSTREAM_UDS`/`TCP`.
///
/// Returns `Ok(None)` when neither variable is set and fails loudly if both are set.
fn mcp_upstream_from_env() -> Result<Option<UpstreamTarget>, String> {
    mcp_upstream_from_values(
        env::var("GSHELL_MCP_UPSTREAM_UDS").ok().as_deref(),
        env::var("GSHELL_MCP_UPSTREAM_TCP").ok().as_deref(),
    )
}

/// Resolves the optional multiplexed MCP gateway upstream from `GSHELL_MCP_GATEWAY_UPSTREAM_*`.
fn mcp_gateway_upstream_from_env() -> Result<Option<UpstreamTarget>, String> {
    mcp_upstream_from_values(
        env::var("GSHELL_MCP_GATEWAY_UPSTREAM_UDS").ok().as_deref(),
        env::var("GSHELL_MCP_GATEWAY_UPSTREAM_TCP").ok().as_deref(),
    )
}

/// Resolves the optional host git-sign proxy upstream from `GSHELL_GIT_SIGN_UPSTREAM_*`.
fn git_sign_upstream_from_env() -> Result<Option<UpstreamTarget>, String> {
    mcp_upstream_from_values(
        env::var("GSHELL_GIT_SIGN_UPSTREAM_UDS").ok().as_deref(),
        env::var("GSHELL_GIT_SIGN_UPSTREAM_TCP").ok().as_deref(),
    )
}

/// Reads an ASCII newline-terminated header line bounded to `max_bytes`.
fn read_line_bounded<R: Read>(reader: &mut R, max_bytes: usize) -> Result<String, String> {
    let mut out = Vec::with_capacity(64);
    let mut byte = [0u8; 1];
    loop {
        match reader.read(&mut byte) {
            Ok(0) => break,
            Ok(1) => {
                if byte[0] == b'\n' {
                    break;
                }
                if out.len() >= max_bytes {
                    return Err("git-sign response header exceeded limit".to_string());
                }
                out.push(byte[0]);
            }
            Ok(_) => unreachable!(),
            Err(err) => return Err(format!("failed reading git-sign header: {err}")),
        }
    }
    String::from_utf8(out).map_err(|_| "non-UTF8 git-sign response header".to_string())
}

/// Reads up to `limit` bytes, failing loudly if the input exceeds `limit`.
fn read_to_vec_bounded<R: Read>(
    reader: &mut R,
    limit: usize,
    label: &str,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match reader.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => {
                if out.len() + n > limit {
                    return Err(format!("{label} exceeded {limit} byte limit"));
                }
                out.extend_from_slice(&chunk[..n]);
            }
            Err(err) => return Err(format!("failed reading {label}: {err}")),
        }
    }
    Ok(out)
}

/// Parsed git-sign CLI invocation restricting use strictly to commit/tag signing.
#[derive(Debug, PartialEq, Eq)]
enum GitSignInvocation {
    /// OpenPGP commit/tag detached ASCII-armored signing (stdin -> stdout + stderr).
    OpenPgp,
    /// SSH commit/tag signing (`-Y sign -n git ... <file>` -> `<file>.sig`).
    Ssh { payload_path: PathBuf },
}

/// Validates raw `gpg` / `ssh-keygen` args passed by git and permits signing only.
fn classify_git_sign_args(args: &[String]) -> Result<GitSignInvocation, String> {
    let has_y = args.iter().any(|a| a == "-Y");
    if has_y {
        let mut op: Option<&str> = None;
        let mut ns: Option<&str> = None;
        let mut last_positional: Option<&str> = None;
        let mut i = 0;
        while i < args.len() {
            match args[i].as_str() {
                "-Y" => {
                    i += 1;
                    op = args.get(i).map(String::as_str);
                }
                "-n" => {
                    i += 1;
                    ns = args.get(i).map(String::as_str);
                }
                "-f" | "-O" | "-P" | "-r" | "-s" => {
                    i += 1;
                }
                flag if flag.starts_with('-') => {
                    return Err(format!(
                        "git-sign proxy rejected unsupported SSH flag '{flag}'"
                    ));
                }
                pos => {
                    last_positional = Some(pos);
                }
            }
            i += 1;
        }
        if op != Some("sign") || ns != Some("git") {
            return Err("git-sign proxy only permits '-Y sign -n git'".to_string());
        }
        let path = last_positional
            .ok_or_else(|| "git-sign SSH invocation missing payload file path".to_string())?;
        return Ok(GitSignInvocation::Ssh {
            payload_path: PathBuf::from(path),
        });
    }

    let mut has_detach = false;
    let mut has_sign = false;
    let mut has_armor = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--verify"
            | "--decrypt"
            | "--export"
            | "--export-secret-keys"
            | "--list-keys"
            | "--list-secret-keys"
            | "--edit-key"
            | "--gen-key"
            | "--delete-key"
            | "--import"
            | "-d"
            | "-e"
            | "-c"
            | "-K"
            | "-k" => {
                return Err(format!(
                    "git-sign proxy only permits git commit/tag signing (rejected '{arg}')"
                ));
            }
            "--detach-sign" => has_detach = true,
            "--sign" => has_sign = true,
            "--armor" => has_armor = true,
            "--status-fd" | "-u" | "--local-user" => {
                i += 1;
            }
            a if a.starts_with("--status-fd=") || a.starts_with("--local-user=") => {}
            a if a.starts_with("-u") && a.len() > 2 => {}
            a if a.starts_with('-') && !a.starts_with("--") && a.len() > 1 => {
                for ch in a[1..].chars() {
                    match ch {
                        'b' => has_detach = true,
                        's' => has_sign = true,
                        'a' => has_armor = true,
                        'u' => {
                            if a.ends_with('u') {
                                i += 1;
                            }
                            break;
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }

    if has_detach && has_sign && has_armor {
        Ok(GitSignInvocation::OpenPgp)
    } else {
        Err("git-sign proxy only permits git commit/tag signing".to_string())
    }
}

/// Executes a single git commit/tag signing request over `GSHELL_GIT_SIGN_LOCAL_ADDR`.
fn run_git_sign(args: &[String]) -> Result<i32, String> {
    let invocation = classify_git_sign_args(args)?;
    let raw_addr = env::var("GSHELL_GIT_SIGN_LOCAL_ADDR")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "missing GSHELL_GIT_SIGN_LOCAL_ADDR (git-sign proxy unavailable)".to_string()
        })?;
    let addr = validate_loopback_addr(&raw_addr)?;

    let (format, payload, sig_dest) = match invocation {
        GitSignInvocation::OpenPgp => {
            let stdin = io::stdin();
            let data = read_to_vec_bounded(&mut stdin.lock(), MAX_GIT_SIGN_PAYLOAD_BYTES, "stdin")?;
            ("openpgp", data, None)
        }
        GitSignInvocation::Ssh { payload_path } => {
            let mut file = fs::File::open(&payload_path)
                .map_err(|e| format!("failed opening payload {}: {e}", payload_path.display()))?;
            let data = read_to_vec_bounded(&mut file, MAX_GIT_SIGN_PAYLOAD_BYTES, "payload file")?;
            let mut sig_os = payload_path.into_os_string();
            sig_os.push(".sig");
            ("ssh", data, Some(PathBuf::from(sig_os)))
        }
    };

    let mut stream = TcpStream::connect(&addr)
        .map_err(|e| format!("failed connecting to local git-sign bridge at {addr}: {e}"))?;
    let _ = stream.set_nodelay(true);

    let header = format!("GIT-SIGN-V1 {format} {}\n", payload.len());
    stream
        .write_all(header.as_bytes())
        .and_then(|_| stream.write_all(&payload))
        .and_then(|_| stream.flush())
        .map_err(|e| format!("failed sending git-sign request to {addr}: {e}"))?;
    let _ = stream.shutdown(Shutdown::Write);

    let resp_line = read_line_bounded(&mut stream, MAX_GIT_SIGN_HEADER_BYTES)?;
    if let Some(err_msg) = resp_line.strip_prefix("ERR ") {
        return Err(format!("git-sign rejected: {err_msg}"));
    }
    let Some(rest) = resp_line.strip_prefix("OK ") else {
        return Err(format!(
            "unexpected git-sign response: {}",
            if resp_line.is_empty() {
                "EOF"
            } else {
                &resp_line
            }
        ));
    };
    let mut parts = rest.split_whitespace();
    let sig_len: usize = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("invalid git-sign signature length in '{resp_line}'"))?;
    let status_len: usize = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("invalid git-sign status length in '{resp_line}'"))?;
    if sig_len > MAX_GIT_SIGN_PAYLOAD_BYTES || status_len > 64 * 1024 {
        return Err("git-sign response exceeded size limit".to_string());
    }

    let mut sig_bytes = vec![0u8; sig_len];
    stream
        .read_exact(&mut sig_bytes)
        .map_err(|e| format!("failed reading git-sign signature: {e}"))?;
    let mut status_bytes = vec![0u8; status_len];
    stream
        .read_exact(&mut status_bytes)
        .map_err(|e| format!("failed reading git-sign status: {e}"))?;

    if let Some(dest) = sig_dest {
        fs::write(&dest, &sig_bytes)
            .map_err(|e| format!("failed writing SSH signature {}: {e}", dest.display()))?;
    } else {
        if !status_bytes.is_empty() {
            let mut stderr = io::stderr().lock();
            stderr
                .write_all(&status_bytes)
                .and_then(|_| stderr.flush())
                .map_err(|e| format!("failed writing git-sign status: {e}"))?;
        }
        let mut stdout = io::stdout().lock();
        stdout
            .write_all(&sig_bytes)
            .and_then(|_| stdout.flush())
            .map_err(|e| format!("failed writing git-sign signature: {e}"))?;
    }
    Ok(0)
}

/// Writes the `0755` `/run/gshell/gshell-git-sign` trampoline invoking `gshell-guest --git-sign`.
fn write_git_sign_trampoline(path: &Path, debug: bool) -> Option<String> {
    use std::os::unix::fs::PermissionsExt;

    let exe = match env::current_exe() {
        Ok(p) => p,
        Err(err) => {
            if debug {
                eprintln!("gshell-guest: warning: cannot resolve current_exe for git-sign: {err}");
            }
            return None;
        }
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let exe_quoted = exe.to_string_lossy().replace('\'', "'\\''");
    let script = format!("#!/bin/sh\nexec '{exe_quoted}' --git-sign \"$@\"\n");
    if let Err(err) = fs::write(path, script.as_bytes()) {
        if debug {
            eprintln!(
                "gshell-guest: warning: failed writing git-sign trampoline {}: {err}",
                path.display()
            );
        }
        return None;
    }
    if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o755)) {
        if debug {
            eprintln!(
                "gshell-guest: warning: failed chmod 0755 on {}: {err}",
                path.display()
            );
        }
    }
    Some(path.to_string_lossy().into_owned())
}

/// Validates a declarative MCP server identifier (`[A-Za-z0-9._-]{1,64}`, not `.`/`..`).
fn is_valid_mcp_server_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
}

fn mcp_upstream_from_values(
    uds_raw: Option<&str>,
    tcp_raw: Option<&str>,
) -> Result<Option<UpstreamTarget>, String> {
    let uds = uds_raw.map(str::trim).filter(|s| !s.is_empty());
    let tcp = tcp_raw.map(str::trim).filter(|s| !s.is_empty());
    match (uds, tcp) {
        (Some(p), None) => Ok(Some(UpstreamTarget::Uds(PathBuf::from(p)))),
        (None, Some(t)) => Ok(Some(UpstreamTarget::Tcp(t.to_string()))),
        (Some(_), Some(_)) => Err(
            "both GSHELL_MCP_UPSTREAM_UDS and GSHELL_MCP_UPSTREAM_TCP are set; expected at most one"
                .to_string(),
        ),
        (None, None) => Ok(None),
    }
}

/// Validates that `addr` targets a loopback TCP address (`127.0.0.1`, `localhost`, or `[::1]`).
fn validate_loopback_addr(addr: &str) -> Result<String, String> {
    let trimmed = addr.trim();
    let (host, port_str) = if let Some(rest) = trimmed.strip_prefix('[') {
        let (h, tail) = rest
            .split_once(']')
            .ok_or_else(|| format!("invalid bracketed loopback address: {trimmed}"))?;
        let p = tail
            .strip_prefix(':')
            .ok_or_else(|| format!("loopback address missing port: {trimmed}"))?;
        (h, p)
    } else {
        let (h, p) = trimmed
            .rsplit_once(':')
            .ok_or_else(|| format!("loopback address missing port: {trimmed}"))?;
        if h.contains(':') {
            return Err(format!("unbracketed IPv6 loopback address: {trimmed}"));
        }
        (h, p)
    };
    let port: u16 = port_str
        .parse()
        .map_err(|_| format!("invalid port in loopback address: {trimmed}"))?;
    if port == 0 {
        return Err(format!("loopback port must be non-zero: {trimmed}"));
    }
    if !matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost" | "::1"
    ) {
        return Err(format!(
            "refusing non-loopback MCP address '{trimmed}' (only 127.0.0.1, localhost, or [::1] allowed)"
        ));
    }
    Ok(trimmed.to_string())
}

/// Forwards raw stdio JSON-RPC frames to the in-guest PID-1 MCP loopback listener.
///
/// When `server_opt` is set, sends `MCP-SELECT <name>\n` through the multiplexed
/// MCP gateway (`GSHELL_MCP_GATEWAY_LOCAL_ADDR`) and requires an `OK` reply.
fn run_mcp_stdio(addr_opt: Option<String>, server_opt: Option<String>) -> Result<i32, String> {
    let env_key = if server_opt.is_some() {
        "GSHELL_MCP_GATEWAY_LOCAL_ADDR"
    } else {
        "GSHELL_MCP_LOCAL_ADDR"
    };
    let raw_addr = addr_opt
        .or_else(|| env::var(env_key).ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing MCP loopback address (pass --addr or set {env_key})"))?;
    let addr = validate_loopback_addr(&raw_addr)?;
    let mut sock_rd = TcpStream::connect(&addr)
        .map_err(|e| format!("failed connecting to local MCP bridge at {addr}: {e}"))?;
    let _ = sock_rd.set_nodelay(true);

    if let Some(ref server_name) = server_opt {
        if !is_valid_mcp_server_name(server_name) {
            return Err(format!("invalid MCP server name '{server_name}'"));
        }
        let select_cmd = format!("MCP-SELECT {server_name}\n");
        sock_rd
            .write_all(select_cmd.as_bytes())
            .and_then(|_| sock_rd.flush())
            .map_err(|e| format!("failed sending MCP-SELECT to {addr}: {e}"))?;
        let mut reply = Vec::with_capacity(64);
        let mut byte = [0u8; 1];
        loop {
            match sock_rd.read(&mut byte) {
                Ok(0) => break,
                Ok(1) => {
                    if byte[0] == b'\n' {
                        break;
                    }
                    if reply.len() >= 512 {
                        return Err("MCP gateway reply line exceeded limit".to_string());
                    }
                    reply.push(byte[0]);
                }
                Ok(_) => unreachable!(),
                Err(e) => {
                    return Err(format!(
                        "failed reading MCP gateway response from {addr}: {e}"
                    ))
                }
            }
        }
        let status_line = String::from_utf8_lossy(&reply).trim().to_string();
        if status_line != "OK" {
            return Err(format!(
                "MCP gateway rejected server '{server_name}': {}",
                if status_line.is_empty() {
                    "EOF"
                } else {
                    &status_line
                }
            ));
        }
    }

    let mut sock_wr = sock_rd
        .try_clone()
        .map_err(|e| format!("failed cloning local MCP bridge socket: {e}"))?;

    thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = [0u8; 8192];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if sock_wr.write_all(&buf[..n]).is_err() || sock_wr.flush().is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = sock_wr.shutdown(Shutdown::Write);
    });

    let mut stdout = io::stdout().lock();
    let mut buf = [0u8; 8192];
    loop {
        match sock_rd.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                stdout
                    .write_all(&buf[..n])
                    .and_then(|_| stdout.flush())
                    .map_err(|e| format!("failed writing MCP response to stdout: {e}"))?;
            }
            Err(err) => {
                return Err(format!("failed reading MCP response from {addr}: {err}"));
            }
        }
    }
    Ok(0)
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

/// Parses `GSHELL_LOCAL_FORWARDS` CSV port list, deduplicating and excluding `0` and `proxy_port`.
fn parse_local_forward_ports(raw: &str, proxy_port: u16) -> Vec<u16> {
    let mut ports = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(port) = trimmed.parse::<u16>() {
            if port > 0 && port != proxy_port && !ports.contains(&port) {
                ports.push(port);
            }
        }
    }
    ports
}

/// Reads `GSHELL_DEBUG`, returning `true` when set to `1` or `true` (case-insensitive).
fn debug_from_env() -> bool {
    env::var("GSHELL_DEBUG")
        .map(|v| {
            let norm = v.trim().to_ascii_lowercase();
            norm == "1" || norm == "true"
        })
        .unwrap_or(false)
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
/// Aligns with OpenShell's `xdg-{config,data,cache,state}` layout so existing
/// logins and `xdg-data/keyrings/` carry over directly without touching host home state.
fn xdg_env_for_dot(dot_root: &Path) -> [(&'static str, PathBuf); 4] {
    [
        ("XDG_CONFIG_HOME", dot_root.join("xdg-config")),
        ("XDG_DATA_HOME", dot_root.join("xdg-data")),
        ("XDG_CACHE_HOME", dot_root.join("xdg-cache")),
        ("XDG_STATE_HOME", dot_root.join("xdg-state")),
    ]
}

/// Computes XDG base directory overrides aware of agent-specific layouts (such as OpenCode).
///
/// For `opencode` (or dot roots ending in `.config/opencode`), keeps
/// `XDG_CONFIG_HOME=<home>/.config` and `XDG_DATA_HOME=<home>/.local/share` so
/// config and `auth.json` resolve at their native locations.
fn xdg_env_for_agent_dot(
    dot_root: &Path,
    agent: Option<&str>,
    guest_home: &Path,
) -> [(&'static str, PathBuf); 4] {
    if agent == Some("opencode") || dot_root.ends_with(".config/opencode") {
        [
            ("XDG_CONFIG_HOME", guest_home.join(".config")),
            ("XDG_DATA_HOME", guest_home.join(".local/share")),
            ("XDG_CACHE_HOME", dot_root.join("xdg-cache")),
            ("XDG_STATE_HOME", dot_root.join("xdg-state")),
        ]
    } else {
        xdg_env_for_dot(dot_root)
    }
}

/// Best-effort seeding of `.claude.json` and `.gitconfig` into the writable guest `HOME`.
///
/// Copies read-only seed files from `/run/gshell/*.seed` onto the ephemeral `/root`
/// `tmpfs` so atomic `rename()` succeeds without `EBUSY` and host files stay untouched.
fn seed_guest_home_files_from(
    home_dir: &Path,
    claude_seed: &Path,
    gitconfig_seed: &Path,
    git_sign_program: Option<&str>,
    git_sign_format: Option<&str>,
    debug: bool,
) {
    use std::os::unix::fs::PermissionsExt;

    if !home_dir.is_dir() {
        return;
    }

    let claude_dst = home_dir.join(".claude.json");
    if claude_seed.is_file() && !claude_dst.exists() {
        match fs::read(claude_seed).and_then(|bytes| fs::write(&claude_dst, bytes)) {
            Ok(()) => {
                if let Err(err) =
                    fs::set_permissions(&claude_dst, fs::Permissions::from_mode(0o600))
                {
                    if debug {
                        eprintln!(
                            "gshell-guest: warning: failed to chmod {}: {err}",
                            claude_dst.display()
                        );
                    }
                }
            }
            Err(err) => {
                if debug {
                    eprintln!(
                        "gshell-guest: warning: failed to seed {}: {err}",
                        claude_dst.display()
                    );
                }
            }
        }
    }

    let gitconfig_dst = home_dir.join(".gitconfig");
    if !gitconfig_dst.exists() {
        let mut content = if gitconfig_seed.is_file() {
            match fs::read_to_string(gitconfig_seed) {
                Ok(text) => text,
                Err(err) => {
                    if debug {
                        eprintln!(
                            "gshell-guest: warning: failed to read {}: {err}",
                            gitconfig_seed.display()
                        );
                    }
                    String::new()
                }
            }
        } else {
            String::new()
        };
        content.push_str(
            "\n[safe]\n\tdirectory = *\n[credential]\n\thelper =\n\thelper = !gh auth git-credential\n",
        );
        if let Some(prog) = git_sign_program {
            let needs_ssh_format =
                git_sign_format == Some("ssh") && !content.contains("format = ssh");
            let needs_signing_key =
                git_sign_format == Some("ssh") && !content.contains("signingkey");
            content.push_str(&format!("[gpg]\n\tprogram = {prog}\n"));
            if needs_ssh_format {
                content.push_str("\tformat = ssh\n");
            }
            content.push_str(&format!("[gpg \"ssh\"]\n\tprogram = {prog}\n"));
            if needs_signing_key {
                content.push_str("[user]\n\tsigningkey = gshell-host-signing-key\n");
            }
        }
        match fs::write(&gitconfig_dst, content.as_bytes()) {
            Ok(()) => {
                if let Err(err) =
                    fs::set_permissions(&gitconfig_dst, fs::Permissions::from_mode(0o644))
                {
                    if debug {
                        eprintln!(
                            "gshell-guest: warning: failed to chmod {}: {err}",
                            gitconfig_dst.display()
                        );
                    }
                }
            }
            Err(err) => {
                if debug {
                    eprintln!(
                        "gshell-guest: warning: failed to seed {}: {err}",
                        gitconfig_dst.display()
                    );
                }
            }
        }
    }
}

/// Builds the child executable and argv, optionally wrapping in a scoped D-Bus keyring session.
///
/// When `GSHELL_ENABLE_KEYRING=1` and `dbus-run-session`, `gnome-keyring-daemon`, and
/// `/bin/sh` are all present, runs a private session D-Bus + unlocked keyring inside
/// the child UID 1000 userns and `exec`s `cmd` directly so `/proc/<pid>/exe` matches.
fn build_child_command(
    cmd: &str,
    args: &[String],
    enable_keyring: bool,
    dbus_bin: Option<PathBuf>,
    has_keyring: bool,
    has_sh: bool,
) -> (String, Vec<String>) {
    if enable_keyring && has_keyring && has_sh {
        if let Some(dbus) = dbus_bin {
            let mut wrapped = vec![
                "--".to_string(),
                "/bin/sh".to_string(),
                "-c".to_string(),
                "eval \"$(gnome-keyring-daemon --start --components=secrets </dev/null 2>/dev/null || true)\" && exec \"$@\"".to_string(),
                "--".to_string(),
                cmd.to_string(),
            ];
            wrapped.extend(args.iter().cloned());
            return (dbus.to_string_lossy().into_owned(), wrapped);
        }
    }
    (cmd.to_string(), args.to_vec())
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
                debug: debug_from_env(),
            })?;
            Ok(0)
        }
        GuestMode::McpStdio { addr, server } => run_mcp_stdio(addr, server),
        GuestMode::GitSign { args } => run_git_sign(&args),
        GuestMode::Init { workdir, cmd, args } => {
            let sandbox_id = require_env("GSHELL_SANDBOX_ID")?;
            let hmac_secret = require_env("GSHELL_HMAC_SECRET")?;
            let upstream = upstream_from_env()?;
            let mcp_upstream = mcp_upstream_from_env()?;
            let mcp_gw_upstream = mcp_gateway_upstream_from_env()?;
            let git_sign_upstream = git_sign_upstream_from_env()?;
            let allow_userns = allow_userns_from_env()?;
            let debug = debug_from_env();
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
                upstream: upstream.clone(),
                sandbox_id: sandbox_id.clone(),
                hmac_secret: hmac_secret.clone(),
                debug,
            })?;
            let proxy_url = format!("http://{}", bridge_handle.local_addr());

            let mcp_bridge_handle = if let Some(mcp_up) = mcp_upstream {
                Some(bridge::spawn_mcp_bridge(McpLocalBridgeConfig {
                    listen_addr: "127.0.0.1:0".to_string(),
                    upstream: mcp_up,
                    hmac_secret: hmac_secret.clone(),
                    purpose: secure_channel::PURPOSE_MCP,
                    debug,
                })?)
            } else {
                None
            };

            let mcp_gw_bridge_handle = if let Some(gw_up) = mcp_gw_upstream {
                Some(bridge::spawn_mcp_bridge(McpLocalBridgeConfig {
                    listen_addr: "127.0.0.1:0".to_string(),
                    upstream: gw_up,
                    hmac_secret: hmac_secret.clone(),
                    purpose: secure_channel::PURPOSE_MCP_GATEWAY,
                    debug,
                })?)
            } else {
                None
            };

            let git_sign_bridge_handle = if let Some(gs_up) = git_sign_upstream {
                Some(bridge::spawn_mcp_bridge(McpLocalBridgeConfig {
                    listen_addr: "127.0.0.1:0".to_string(),
                    upstream: gs_up,
                    hmac_secret: hmac_secret.clone(),
                    purpose: secure_channel::PURPOSE_GIT_SIGN,
                    debug,
                })?)
            } else {
                None
            };

            let mut _local_forward_handles = Vec::new();
            if let Ok(raw_forwards) = env::var("GSHELL_LOCAL_FORWARDS") {
                for fwd_port in parse_local_forward_ports(&raw_forwards, proxy_port) {
                    match bridge::spawn_local_port_forward(bridge::LocalPortForwardConfig {
                        listen_addr: format!("127.0.0.1:{fwd_port}"),
                        target_port: fwd_port,
                        upstream: upstream.clone(),
                        sandbox_id: sandbox_id.clone(),
                        hmac_secret: hmac_secret.clone(),
                        debug,
                    }) {
                        Ok(handle) => _local_forward_handles.push(handle),
                        Err(err) => {
                            if debug {
                                eprintln!(
                                    "gshell-guest: skipping local forward on 127.0.0.1:{fwd_port}: {err}"
                                );
                            }
                        }
                    }
                }
            }

            if let Some(wd) = workdir {
                env::set_current_dir(&wd)
                    .map_err(|e| format!("failed to chdir to workdir {}: {e}", wd.display()))?;
            }

            let dot_env = env::var("GSHELL_SANDBOX_DOT").ok();
            let home_env = env::var("HOME").ok().filter(|v| !v.is_empty());
            let guest_home = home_env
                .clone()
                .unwrap_or_else(|| resolve_guest_home(dot_env.as_deref()).to_string());
            let git_sign_prog = if git_sign_bridge_handle.is_some() {
                write_git_sign_trampoline(Path::new(GUEST_GIT_SIGN_TRAMPOLINE), debug)
            } else {
                None
            };
            let git_sign_format = env::var("GSHELL_GIT_SIGN_FORMAT").ok();
            seed_guest_home_files_from(
                Path::new(&guest_home),
                Path::new(GUEST_CLAUDE_JSON_SEED),
                Path::new(GUEST_GITCONFIG_SEED),
                git_sign_prog.as_deref(),
                git_sign_format.as_deref(),
                debug,
            );

            let enable_keyring = env::var("GSHELL_ENABLE_KEYRING").as_deref() == Ok("1");
            let (spawn_cmd, spawn_args) = build_child_command(
                &cmd,
                &args,
                enable_keyring,
                find_in_path("dbus-run-session"),
                find_in_path("gnome-keyring-daemon").is_some(),
                Path::new("/bin/sh").is_file(),
            );

            let mut command = Command::new(&spawn_cmd);
            command.args(&spawn_args);
            // Scrub signing key and host MCP/git-sign upstream pointers from untrusted child env.
            command.env_remove("GSHELL_HMAC_SECRET");
            command.env_remove("GSHELL_MCP_UPSTREAM_UDS");
            command.env_remove("GSHELL_MCP_UPSTREAM_TCP");
            command.env_remove("GSHELL_MCP_GATEWAY_UPSTREAM_UDS");
            command.env_remove("GSHELL_MCP_GATEWAY_UPSTREAM_TCP");
            command.env_remove("GSHELL_GIT_SIGN_UPSTREAM_UDS");
            command.env_remove("GSHELL_GIT_SIGN_UPSTREAM_TCP");
            command.env_remove("GSHELL_LOCAL_FORWARDS");
            command.env("GSHELL_SANDBOX", "1");
            if let Some(ref mcp_handle) = mcp_bridge_handle {
                command.env("GSHELL_MCP_LOCAL_ADDR", mcp_handle.local_addr().to_string());
            }
            if let Some(ref gw_handle) = mcp_gw_bridge_handle {
                command.env(
                    "GSHELL_MCP_GATEWAY_LOCAL_ADDR",
                    gw_handle.local_addr().to_string(),
                );
            }
            if let Some(ref gs_handle) = git_sign_bridge_handle {
                command.env(
                    "GSHELL_GIT_SIGN_LOCAL_ADDR",
                    gs_handle.local_addr().to_string(),
                );
            }
            command.env("HTTP_PROXY", &proxy_url);
            command.env("HTTPS_PROXY", &proxy_url);
            command.env("ALL_PROXY", &proxy_url);
            command.env("http_proxy", &proxy_url);
            command.env("https_proxy", &proxy_url);
            command.env("all_proxy", &proxy_url);
            command.env("NO_PROXY", "localhost,127.0.0.1,::1");
            command.env("no_proxy", "localhost,127.0.0.1,::1");

            if home_env.is_none() {
                command.env("HOME", &guest_home);
            }
            if let Some(dot_raw) = dot_env {
                let trimmed = dot_raw.trim();
                if !trimmed.is_empty() {
                    let dot_path = PathBuf::from(trimmed);
                    let agent_env = env::var("GSHELL_AGENT").ok();
                    for (key, dir_path) in xdg_env_for_agent_dot(
                        &dot_path,
                        agent_env.as_deref(),
                        Path::new(&guest_home),
                    ) {
                        let _ = fs::create_dir_all(&dir_path);
                        command.env(key, dir_path);
                    }
                }
            }

            install_signal_handlers();
            let stdin_is_tty = unsafe { isatty(0) == 1 };
            #[cfg(target_os = "linux")]
            let enter_userns = allow_userns && unsafe { guest_userns::geteuid() } == 0;
            #[cfg(unix)]
            {
                use std::os::unix::process::CommandExt;
                unsafe {
                    command.pre_exec(move || {
                        let _ = setpgid(0, 0);
                        if stdin_is_tty {
                            let _ = tcsetpgrp(0, getpid());
                        }
                        reset_child_signal_handlers();
                        #[cfg(target_os = "linux")]
                        if enter_userns {
                            guest_userns::enter_unpriv_userns_pre_exec()?;
                        }
                        Ok(())
                    });
                }
            }
            #[cfg(not(target_os = "linux"))]
            let _ = allow_userns;

            let mut child = command
                .spawn()
                .map_err(|e| format!("failed to spawn command {cmd}: {e}"))?;
            let cpid = child.id() as i32;
            let _ = unsafe { setpgid(cpid, cpid) };
            if stdin_is_tty {
                let _ = unsafe { tcsetpgrp(0, cpid) };
            }
            CHILD_PID.store(cpid, Ordering::SeqCst);

            let status = child
                .wait()
                .map_err(|e| format!("failed waiting for child {cmd}: {e}"))?;
            CHILD_PID.store(0, Ordering::SeqCst);
            if stdin_is_tty {
                let _ = unsafe { tcsetpgrp(0, getpid()) };
            }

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
            ("XDG_CONFIG_HOME", PathBuf::from("/tmp/dot/xdg-config"))
        );
        assert_eq!(
            xdg[1],
            ("XDG_DATA_HOME", PathBuf::from("/tmp/dot/xdg-data"))
        );
        assert_eq!(
            xdg[2],
            ("XDG_CACHE_HOME", PathBuf::from("/tmp/dot/xdg-cache"))
        );
        assert_eq!(
            xdg[3],
            ("XDG_STATE_HOME", PathBuf::from("/tmp/dot/xdg-state"))
        );
    }

    #[test]
    fn test_xdg_env_for_agent_dot_opencode_vs_claude() {
        let guest_home = Path::new("/root");
        let oc_xdg = xdg_env_for_agent_dot(
            Path::new("/root/.config/opencode"),
            Some("opencode"),
            guest_home,
        );
        assert_eq!(
            oc_xdg[0],
            ("XDG_CONFIG_HOME", PathBuf::from("/root/.config"))
        );
        assert_eq!(
            oc_xdg[1],
            ("XDG_DATA_HOME", PathBuf::from("/root/.local/share"))
        );
        assert_eq!(
            oc_xdg[2],
            (
                "XDG_CACHE_HOME",
                PathBuf::from("/root/.config/opencode/xdg-cache")
            )
        );
        assert_eq!(
            oc_xdg[3],
            (
                "XDG_STATE_HOME",
                PathBuf::from("/root/.config/opencode/xdg-state")
            )
        );

        let claude_xdg =
            xdg_env_for_agent_dot(Path::new("/root/.claude"), Some("claude"), guest_home);
        assert_eq!(
            claude_xdg[0],
            ("XDG_CONFIG_HOME", PathBuf::from("/root/.claude/xdg-config"))
        );
        assert_eq!(
            claude_xdg[1],
            ("XDG_DATA_HOME", PathBuf::from("/root/.claude/xdg-data"))
        );
    }

    #[test]
    fn test_seed_guest_home_files_from() {
        use std::os::unix::fs::PermissionsExt;

        let base = env::temp_dir().join(format!("gshell-guest-seed-{}", process::id()));
        let _ = fs::remove_dir_all(&base);
        let home = base.join("home");
        fs::create_dir_all(&home).expect("mkdir home");
        let claude_seed = base.join("claude.json.seed");
        let git_seed = base.join("gitconfig.seed");
        fs::write(&claude_seed, b"{\"oauthAccount\":\"ok\"}").expect("write claude seed");
        fs::write(&git_seed, b"[user]\n\tname = Ada\n").expect("write git seed");

        seed_guest_home_files_from(
            &home,
            &claude_seed,
            &git_seed,
            Some("/run/gshell/gshell-git-sign"),
            Some("ssh"),
            false,
        );

        let dst_claude = home.join(".claude.json");
        assert_eq!(
            fs::read_to_string(&dst_claude).expect("read claude"),
            "{\"oauthAccount\":\"ok\"}"
        );
        assert_eq!(
            fs::metadata(&dst_claude)
                .expect("stat claude")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );

        let dst_git = home.join(".gitconfig");
        let git_txt = fs::read_to_string(&dst_git).expect("read gitconfig");
        assert!(git_txt.contains("name = Ada"));
        assert!(git_txt.contains("directory = *"));
        assert!(git_txt.contains("!gh auth git-credential"));
        assert!(git_txt.contains("program = /run/gshell/gshell-git-sign"));
        assert!(git_txt.contains("format = ssh"));
        assert!(git_txt.contains("signingkey = gshell-host-signing-key"));
        assert_eq!(
            fs::metadata(&dst_git)
                .expect("stat gitconfig")
                .permissions()
                .mode()
                & 0o777,
            0o644
        );

        // Existing files must not be overwritten.
        fs::write(&dst_claude, b"{\"custom\":true}").expect("overwrite");
        seed_guest_home_files_from(&home, &claude_seed, &git_seed, None, None, false);
        assert_eq!(
            fs::read_to_string(&dst_claude).expect("re-read"),
            "{\"custom\":true}"
        );

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn test_build_child_command_keyring_wrapping() {
        let args = vec!["--help".to_string()];
        let (bin_plain, args_plain) = build_child_command(
            "claude",
            &args,
            false,
            Some(PathBuf::from("/usr/bin/dbus-run-session")),
            true,
            true,
        );
        assert_eq!(bin_plain, "claude");
        assert_eq!(args_plain, args);

        let (bin_no_kr, args_no_kr) = build_child_command(
            "claude",
            &args,
            true,
            Some(PathBuf::from("/usr/bin/dbus-run-session")),
            false,
            true,
        );
        assert_eq!(bin_no_kr, "claude");
        assert_eq!(args_no_kr, args);

        let (bin_wrap, args_wrap) = build_child_command(
            "claude",
            &args,
            true,
            Some(PathBuf::from("/usr/bin/dbus-run-session")),
            true,
            true,
        );
        assert_eq!(bin_wrap, "/usr/bin/dbus-run-session");
        assert_eq!(args_wrap[0], "--");
        assert_eq!(args_wrap[1], "/bin/sh");
        assert_eq!(args_wrap[2], "-c");
        assert!(args_wrap[3].contains("gnome-keyring-daemon --start"));
        assert!(args_wrap[3].contains("</dev/null"));
        assert!(args_wrap[3].contains("exec \"$@\""));
        assert_eq!(&args_wrap[4..], &["--", "claude", "--help"]);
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

    #[test]
    fn test_parse_mcp_stdio_and_upstream_env() {
        let m1 = parse_args(["--mcp-stdio"].into_iter().map(String::from)).expect("parse default");
        assert_eq!(
            m1,
            GuestMode::McpStdio {
                addr: None,
                server: None,
            }
        );
        let m2 = parse_args(
            [
                "--mcp-stdio",
                "--addr",
                "127.0.0.1:41234",
                "--server",
                "github",
            ]
            .into_iter()
            .map(String::from),
        )
        .expect("parse explicit addr and server");
        assert_eq!(
            m2,
            GuestMode::McpStdio {
                addr: Some("127.0.0.1:41234".to_string()),
                server: Some("github".to_string()),
            }
        );
        assert!(parse_args(
            ["--mcp-stdio", "--server", "../bad"]
                .into_iter()
                .map(String::from)
        )
        .is_err());
        assert!(parse_args(["--mcp-stdio", "--bogus"].into_iter().map(String::from)).is_err());

        assert_eq!(mcp_upstream_from_values(None, None).expect("none"), None);
        assert_eq!(
            mcp_upstream_from_values(Some("/run/gshell/mcp.sock"), None).expect("uds"),
            Some(UpstreamTarget::Uds(PathBuf::from("/run/gshell/mcp.sock")))
        );
        assert_eq!(
            mcp_upstream_from_values(None, Some("127.0.0.1:9999")).expect("tcp"),
            Some(UpstreamTarget::Tcp("127.0.0.1:9999".to_string()))
        );
        assert!(mcp_upstream_from_values(Some("/a.sock"), Some("127.0.0.1:1")).is_err());

        assert!(validate_loopback_addr("127.0.0.1:41234").is_ok());
        assert!(validate_loopback_addr("localhost:41234").is_ok());
        assert!(validate_loopback_addr("[::1]:41234").is_ok());
        assert!(validate_loopback_addr("evil.example.com:41234").is_err());
        assert!(validate_loopback_addr("127.0.0.1:0").is_err());
    }

    #[test]
    fn test_forward_signal_to_child_process_group_grandchild() {
        use std::os::unix::process::CommandExt;
        use std::time::{Duration, Instant};

        let base = env::temp_dir().join(format!("gshell-guest-sigwinch-{}", process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).expect("mkdir");
        let ready = base.join("ready");
        let marker = base.join("marker");

        // Simulate dbus-run-session sitting between PID-1 gshell-guest and the agent.
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(
                r#"sh -c 'marker="$1"; ready="$2"; trap "echo winch-ok > \"$marker\"; exit 0" WINCH; echo ready > "$ready"; i=0; while [ "$i" -lt 100 ]; do sleep 0.05; i=$((i + 1)); done; exit 1' _ "$1" "$2" & wait $!"#,
            )
            .arg("_")
            .arg(&marker)
            .arg(&ready);
        unsafe {
            cmd.pre_exec(|| {
                let _ = setpgid(0, 0);
                reset_child_signal_handlers();
                Ok(())
            });
        }
        let mut child = cmd.spawn().expect("spawn parent wrapper");
        let cpid = child.id() as i32;
        let _ = unsafe { setpgid(cpid, cpid) };
        CHILD_PID.store(cpid, Ordering::SeqCst);

        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready.is_file() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(ready.is_file(), "grandchild did not become ready in time");

        let pgid_probe = unsafe { kill(-cpid, 0) };
        let probe_err = if pgid_probe != 0 {
            Some(io::Error::last_os_error())
        } else {
            None
        };

        if let Some(err) = probe_err {
            let _ = child.kill();
            let _ = child.wait();
            CHILD_PID.store(0, Ordering::SeqCst);
            if err.raw_os_error() != Some(1) {
                let _ = fs::remove_dir_all(&base);
                panic!("unexpected error probing child process group -{cpid}: {err}");
            }

            // Seccomp-restricted containers can deny kill(-pgid, sig) with EPERM;
            // still exercise forward_signal_handler's direct-PID fallback end-to-end.
            let direct_ready = base.join("direct-ready");
            let direct_marker = base.join("direct-marker");
            let mut direct_cmd = Command::new("/bin/sh");
            direct_cmd
                .arg("-c")
                .arg(
                    r#"marker="$1"; ready="$2"; trap 'echo direct-winch-ok > "$marker"; exit 0' WINCH; echo ready > "$ready"; i=0; while [ "$i" -lt 100 ]; do sleep 0.05; i=$((i + 1)); done; exit 1"#,
                )
                .arg("_")
                .arg(&direct_marker)
                .arg(&direct_ready);
            unsafe {
                direct_cmd.pre_exec(|| {
                    let _ = setpgid(0, 0);
                    reset_child_signal_handlers();
                    Ok(())
                });
            }
            let mut direct_child = direct_cmd.spawn().expect("spawn direct child");
            let dpid = direct_child.id() as i32;
            let _ = unsafe { setpgid(dpid, dpid) };
            CHILD_PID.store(dpid, Ordering::SeqCst);

            let d_deadline = Instant::now() + Duration::from_secs(5);
            while !direct_ready.is_file() && Instant::now() < d_deadline {
                thread::sleep(Duration::from_millis(20));
            }
            assert!(
                direct_ready.is_file(),
                "direct child did not become ready in time"
            );

            forward_signal_handler(SIGWINCH_NUM);

            let d_status = direct_child.wait().expect("wait direct child");
            CHILD_PID.store(0, Ordering::SeqCst);
            let d_got = fs::read_to_string(&direct_marker).unwrap_or_default();
            let _ = fs::remove_dir_all(&base);
            assert!(
                d_status.success(),
                "direct child did not exit cleanly after SIGWINCH fallback: {d_status}"
            );
            assert_eq!(d_got.trim(), "direct-winch-ok");
            return;
        }

        forward_signal_handler(SIGWINCH_NUM);

        let status = child.wait().expect("wait child");
        CHILD_PID.store(0, Ordering::SeqCst);
        let got = fs::read_to_string(&marker).unwrap_or_default();
        let _ = fs::remove_dir_all(&base);

        assert!(
            status.success(),
            "grandchild did not exit cleanly after SIGWINCH: {status}"
        );
        assert_eq!(got.trim(), "winch-ok");
    }

    #[test]
    fn test_mcp_stdio_select_handshake_against_mock_gateway() {
        use std::io::BufRead;
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gw");
        let addr = listener.local_addr().expect("addr").to_string();
        let srv = thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut reader = io::BufReader::new(sock.try_clone().expect("clone"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read select");
            if line.trim() == "MCP-SELECT github" {
                sock.write_all(b"OK\n").expect("write ok");
            } else {
                sock.write_all(b"ERR unknown_mcp_server\n")
                    .expect("write err");
            }
            sock.flush().expect("flush");
        });
        // Reject unknown server name loudly before spawning stdio relay.
        let addr_err = addr.clone();
        let srv_err = thread::spawn(move || {
            let mut sock = TcpStream::connect(&addr_err).expect("connect dummy");
            let _ = sock.write_all(b"noop\n");
        });
        srv_err.join().expect("join dummy");
        srv.join().expect("join srv");

        let listener2 = TcpListener::bind("127.0.0.1:0").expect("bind mock gw2");
        let addr2 = listener2.local_addr().expect("addr2").to_string();
        let srv2 = thread::spawn(move || {
            let (mut sock, _) = listener2.accept().expect("accept2");
            let mut reader = io::BufReader::new(sock.try_clone().expect("clone2"));
            let mut line = String::new();
            reader.read_line(&mut line).expect("read select2");
            assert_eq!(line.trim(), "MCP-SELECT nonexistent");
            sock.write_all(b"ERR unknown_mcp_server\n")
                .expect("write err2");
            sock.flush().expect("flush2");
        });
        let err = run_mcp_stdio(Some(addr2), Some("nonexistent".to_string()))
            .expect_err("unknown server must fail");
        assert!(err.contains("unknown_mcp_server"), "unexpected: {err}");
        srv2.join().expect("join srv2");
    }

    #[test]
    fn test_parse_git_sign_args_and_roundtrip_mock_bridge() {
        use std::net::TcpListener;

        assert_eq!(
            parse_args(
                ["--git-sign", "--status-fd=2", "-bsau", "KEY123"]
                    .into_iter()
                    .map(String::from)
            )
            .expect("parse git-sign"),
            GuestMode::GitSign {
                args: vec![
                    "--status-fd=2".to_string(),
                    "-bsau".to_string(),
                    "KEY123".to_string(),
                ]
            }
        );

        assert_eq!(
            classify_git_sign_args(&[
                "--status-fd=2".to_string(),
                "-bsau".to_string(),
                "KEY123".to_string()
            ])
            .expect("gpg args"),
            GitSignInvocation::OpenPgp
        );
        assert_eq!(
            classify_git_sign_args(&[
                "-Y".to_string(),
                "sign".to_string(),
                "-n".to_string(),
                "git".to_string(),
                "-f".to_string(),
                "/nope".to_string(),
                "/tmp/payload".to_string()
            ])
            .expect("ssh args"),
            GitSignInvocation::Ssh {
                payload_path: PathBuf::from("/tmp/payload")
            }
        );
        assert!(classify_git_sign_args(&["--verify".to_string()]).is_err());
        assert!(classify_git_sign_args(&["--decrypt".to_string()]).is_err());
        assert!(classify_git_sign_args(&[
            "-Y".to_string(),
            "verify".to_string(),
            "-n".to_string(),
            "git".to_string(),
            "/tmp/payload".to_string()
        ])
        .is_err());

        // SSH round-trip against mock loopback bridge.
        let base = env::temp_dir().join(format!("gshell-guest-gitsign-{}", process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).expect("mkdir");
        let payload_file = base.join("commit.txt");
        let payload = b"tree 0000000000000000000000000000000000000000\nauthor A <a@b> 1 +0000\ncommitter A <a@b> 1 +0000\n\nhi\n";
        fs::write(&payload_file, payload).expect("write payload");

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock gs");
        let addr = listener.local_addr().expect("addr").to_string();
        let fake_sig = b"-----BEGIN SSH SIGNATURE-----\nMOCK\n-----END SSH SIGNATURE-----\n";
        let srv = thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let line = read_line_bounded(&mut sock, 256).expect("read hdr");
            assert_eq!(line, format!("GIT-SIGN-V1 ssh {}", payload.len()));
            let mut got = vec![0u8; payload.len()];
            sock.read_exact(&mut got).expect("read payload");
            assert_eq!(got, payload);
            let resp = format!("OK {} 0\n", fake_sig.len());
            sock.write_all(resp.as_bytes()).expect("write resp hdr");
            sock.write_all(fake_sig).expect("write sig");
            sock.flush().expect("flush");
        });
        env::set_var("GSHELL_GIT_SIGN_LOCAL_ADDR", &addr);
        let rc = run_git_sign(&[
            "-Y".to_string(),
            "sign".to_string(),
            "-n".to_string(),
            "git".to_string(),
            "-f".to_string(),
            "/nonexistent".to_string(),
            payload_file.to_string_lossy().into_owned(),
        ])
        .expect("ssh sign ok");
        env::remove_var("GSHELL_GIT_SIGN_LOCAL_ADDR");
        srv.join().expect("join srv");
        assert_eq!(rc, 0);
        let sig_out = fs::read(base.join("commit.txt.sig")).expect("read sig");
        assert_eq!(sig_out, fake_sig);
        let _ = fs::remove_dir_all(&base);
    }
}
