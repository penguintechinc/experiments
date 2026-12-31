# gvisor-windows-sandbox (`gwshell`) Architecture & Reference

## Table of Contents

- [Execution Flow](#execution-flow)
- [Crate & Script Architecture](#crate--script-architecture)
- [Multi-Arch Matrix (Windows x86/amd64 & arm64)](#multi-arch-matrix-windows-x86amd64--arm64)
- [Host Integrations (MCP, Kubernetes, Plugins & Orca Bot Bridge)](#host-integrations-mcp-kubernetes-plugins--orca-bot-bridge)
- [Setup Details & Offline/Online Behavior](#setup-details--offlineonline-behavior)

## Execution Flow

```mermaid
flowchart LR
  Win["Windows 11 App / Orca / g*.cmd"] --> GW["gwshell.exe (winpath + resolver + args)"]
  GW -->|"Query DPAPI / Credential Manager"| Cred["gwshell-wincred.ps1"]
  Cred -->|"0600 single-use tmpfs"| Entry["gwshell-wsl-entry.sh (WSL2/WSL3)"]
  GW -->|"wsl.exe --exec (ConPTY TTY)"| Entry
  Entry --> GShell["gshell run + gshelld (runsc)"]
  GShell -->|"PortableBundle / ManagedAgent / WinePe64 / WslNative"| Guest["Sandboxed Guest"]
```

## Crate & Script Architecture

- **`crates/gwshell-core`**: Pure-Rust cross-platform library (`std`, `serde`, `serde_json`, `tracing`, `tracing-core`) with zero Unix-only or C dependencies:
  - `winpath.rs`: Platform-independent Windows (`C:\...`, `\\?\C:\...`), WSL UNC (`\\wsl.localhost\<Distro>\...`, `\\wsl$\<Distro>\...`), DrvFS (`/mnt/<drive>/...`), and POSIX path parsing with a **non-disableable** sensitive-path denylist that blocks protected directories, their ancestors (e.g. `C:\Users\Alice\AppData`, `C:\Windows\System32`, `C:\Program Files`), and `/mnt/<drive>/...` DrvFS equivalents.
  - `resolver.rs`: Four-mode resolver (`ExecutionKind`):
    1. **`PortableBundle` (1)**: Windows `.cmd`/`.bat` shims or `.js`/`.py` bundles mounted `:ro` via DrvFS (parent directory validated against the denylist) and run under sandbox `node`/`python3`.
    2. **`ManagedAgentElf` (2)**: Windows-installed coding agents (`claude`, `codex`, `agy`, `opencode`) paired with Windows state directories (`%USERPROFILE%\.claude`, `.codex`, `.gemini`, `%APPDATA%\opencode`, `%APPDATA%\Orca\agy-sessions`).
    3. **`WinePe64` (3, experimental — requires `--experimental-wine`)**: Windows PE32/PE32+ executables (`x86` `0x014c`, `x86_64` `0x8664`, `arm64`/`arm64ec` `0xAA64`/`0xA641`) mounted `:ro` at `/run/gwshell/winapp` (parent directory validated against the denylist) with ephemeral `WINEPREFIX=/tmp/gwshell-wine` inside `runsc` (no `WSLInterop` escape path).
    4. **`WslNative` (4)**: Linux ELF/script executables installed inside WSL (`\\wsl.localhost\<Distro>\...` validated against the target distro, `/usr/...`, or bare Linux commands).
  - `args.rs`: Rewrites Windows/WSL Orca IDE flags (`--add-dir`, `-add-dir`, `--plugin-dir`, `--gemini-dir`, `--app-data-dir`, `--log-file`) and `ORCA_*` env vars while probing real filesystem metadata (never guessing from dotted folder names like `my.app`), rejecting cross-distro UNC paths, and blocking `.ssh`, `.aws`, `.gnupg`, `.azure`, `.kube`, DPAPI `Microsoft/Protect`, `Microsoft/Credentials`, `Windows/System32/config`, `/mnt/<drive>` roots, and bare drive/AppData/Orca roots.
  - `wsl.rs`: Detects `WindowsHost` vs `InsideWsl` runtime, decodes UTF-16LE/UTF-8 `wsl.exe --list --verbose`, accepts WSL2 (and forward-compatible `VERSION 3`; rejects WSL1), sets `WSL_UTF8=1`, and invokes `wsl.exe --exec` directly so WSL never passes arguments through a shell.
  - `wincred.rs` & `scripts/gwshell-wincred.ps1`: Auto-discovers `gwshell-wincred.ps1` beside `gwshell.exe` (or `$GWSHELL_WINCRED_CMD`) and fails loudly on helper errors. Stages secrets out-of-band into a single-use `0600` tmpfs file (`--stage-secrets` / `--consume-secrets <token>`, overwritten and unlinked before `execvp` in `scripts/gwshell-wsl-entry.sh`), keeping **stdin inherited as a real TTY/ConPTY** for interactive sessions and keeping tokens off `argv`, Event ID 4688, `/proc/*/cmdline`, and `/mnt/c`.
  - `telemetry.rs` & `flags.rs`: Structured JSON `tracing` + best-effort OTLP/HTTP JSON exporter (`$OTEL_EXPORTER_OTLP_ENDPOINT`), plus PostHog opt-out kill-switch flags (`gwshell.disable-wine-pe-runner`, `gwshell.disable-wincred-stdin`, `gwshell.disable-path-rewrite`). The sensitive-path denylist cannot be disabled by flags.
- **`crates/gwshell`**: CLI with `run` (including `--git-parent-repo <rw|ro|none>` / `GSHELL_GIT_PARENT_REPO` forwarding to `gshell run`, default `rw`, keeping `.git/hooks` read-only and parent secrets masked), `resolve`, `doctor`, `install-shims` (`--harnesses <csv>` for custom harnesses), and WSL passthrough for `plugin`, `mcp`, `kube`, `harness`, `ps`, `stop`, `clean`, `daemon`, `session`, and `upgrade` (auto-detecting `amd64`/`arm64`, translating safe Windows local plugin paths to DrvFS, and passing `%USERPROFILE%`/`%APPDATA%` for dual-home MCP config sync).

## Multi-Arch Matrix (Windows x86/amd64 & arm64)

| Windows Host | PE Binary | WSL Arch | Guest Runner |
|---|---|---|---|
| `AMD64` (`x86_64-pc-windows-msvc`) | `x86_64` (`0x8664`) | `x86_64` | `wine64 /run/gwshell/winapp/<exe>` |
| `AMD64` (`x86_64-pc-windows-msvc`) | `x86` (`0x014c`) | `x86_64` | `wine /run/gwshell/winapp/<exe>` |
| `ARM64` (`aarch64-pc-windows-msvc`) | `arm64`/`arm64ec` (`0xAA64`/`0xA641`) | `aarch64` | `wine64 /run/gwshell/winapp/<exe>` |
| `ARM64` (`aarch64-pc-windows-msvc`) | `x86_64` (`0x8664`) | `aarch64` | `box64 wine64 /run/gwshell/winapp/<exe>` (or `wine64` with `--arm64-x64-runner wine-wow64`) |
| `ARM64` (`aarch64-pc-windows-msvc`) | `x86` (`0x014c`) | `aarch64` | `wine /run/gwshell/winapp/<exe>` |
| `AMD64` (`x86_64-pc-windows-msvc`) | `arm64` (`0xAA64`) | `x86_64` | Fails loudly (unsupported cross-arch) |

`detect_windows_host_arch` checks `PROCESSOR_ARCHITEW6432` before `PROCESSOR_ARCHITECTURE` so Windows 11 ARM64 hosts launched from an x64-emulated parent process are detected correctly.

## Host Integrations (MCP, Kubernetes, Plugins & Orca Bot Bridge)

- **Plugin marketplace (`gwshell plugin` & `gwshell harness`):** Manage MCP servers, configs, profiles, and custom agent harnesses across `windows/amd64`, `windows/arm64`, `linux/amd64`, `linux/arm64`, and `macos/arm64` directly from Windows (24 bundled plugins including `google-workspace-mcp` and `kubernetes-nonprod-only`):
  `gwshell plugin list --available`, `gwshell plugin install google-workspace-mcp kubernetes-nonprod-only harness-goose penguin-phone-a-friend`, `gwshell harness list`.
- **Kubernetes context proxy (`gwshell kube`):** Forwards `gwshell kube list|allow|readonly|deny|reset` to WSL `gshell kube ...`, exposing a credential-free sandbox kubeconfig backed by `gshelld` with live per-context access control (`read_write`, `read_only`, `deny`). Raw `.kube` remains blocked from direct Windows/WSL mounts.
- **Orca Bot Bridge (bot sessions only):** When `ORCA_BOT_TOOLS_TOKEN` is set on Windows, `gwshell` passes `--orca-bot` to `gshell run`, rewrites and mounts `--mcp-config`/`--settings`/`--system-prompt-file`/`--append-system-prompt-file` and bot-scoped config/plugin dirs read-only (guarded by the Windows sensitive-path denylist), forwards non-secret bot env vars, and transfers `ORCA_BOT_TOOLS_TOKEN`/`ORCA_MCP_TOKEN`/`ORCA_AGENT_SESSION_TOOL_TOKEN` over the `0600` tmpfs secret staging channel so they stay strictly on the WSL host (`gshelld`) and never enter the guest.
- **Host MCP inheritance (`phone-a-friend`, `github`, `google-workspace-mcp`, etc.):** Inside WSL, `gshelld` runs the multiplexed MCP gateway (`mcp_servers:`). Manage enabled host MCPs and optional per-MCP isolation (`host` default vs `os` Landlock on WSL2 Linux, `amd64` and `arm64`) via `gwshell mcp list|enable|disable|isolate|sync`; updates hot-reload live into running sandboxes. Authenticate Google Workspace once inside WSL via `gshell-mcp-bridge --login google-workspace` (supports `GSHELL_GOOGLE_OAUTH_CLIENT_ID`, `GSHELL_GOOGLE_QUOTA_PROJECT`, and `GSHELL_GOOGLE_MCP_SELF_MODE=1`).

## Setup Details & Offline/Online Behavior

- `.\scripts\setup-windows.ps1 -Distro Ubuntu -WithWine` checks `wsl.exe` (WSL2 or WSL3), installs `gshell` + `gwshell-wsl-entry` + `50-windows-host.yaml` inside WSL, builds `gwshell.exe` (`x86_64` or `aarch64`), installs `gwshell-wrap-*` and `g*` `.cmd` shims, wires `%APPDATA%\Orca\profiles\local-default\profile-state.db`, and installs the `gvisor-sandboxes` Orca plugin via `scripts\setup-orca-plugin.ps1 -SkipIfNotRunning`.
- `.\scripts\setup-hermes-windows.ps1` (supports `-Distro`, `-InstallDir`, `-NoShim`, `-SkipMcp`, `-Uninstall`, `-DryRun`) creates `%USERPROFILE%\.hermes\workspace` and defaults to a reusable persistent WSL2 gVisor session (`--persist hermes-windows`, overridable via `GSHELL_HERMES_SESSION`). Inspect or stop with `gwshell session ls|stop|clean`.
- **Works offline:** `resolve`, `install-shims`, local `doctor` checks, Windows path/denylist validation, DrvFS/WSL-native launches, and cached kill-switch flags (all controls default ON when cache is absent/unreachable).
- **Requires connectivity:** Initial `runsc`/rootfs download in `setup-gshell.sh`, external API/package calls proxied by `gshelld`, and optional OTLP telemetry export (`OTEL_EXPORTER_OTLP_ENDPOINT`; exporter failures never block launches).
