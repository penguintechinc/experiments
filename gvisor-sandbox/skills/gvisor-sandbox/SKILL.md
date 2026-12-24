---
name: gvisor-sandbox
description: Use when setting up, debugging, extending, or operating the gVisor Agent Sandbox (gshell, gshelld, gshell-guest) on Linux (runsc + systrap) or macOS (mrene/gvisor sentrydarwin + Seatbelt), declarative tools.yaml rootfs builds, OpenShell v1 policy enforcement, Orca IDE integration, or the host-side Safe Fetch + SearXNG MCP.
---

# gVisor Agent Sandbox (`gshell`) — Reference & Troubleshooting

Source lives in `penguintechinc/experiments/gvisor-sandbox/` as a fast, VM-less replacement for NVIDIA OpenShell KVM microVMs.

## Architecture

| Component | Path / Binary | Purpose |
|---|---|---|
| CLI | `gshell` (`~/.local/bin/gshell`) | Runs sandboxes (`run`), lints OpenShell v1 policies (`policy lint`), verifies/builds rootfs (`tools verify`, `rootfs build`), inspects state (`ps`, `logs`, `clean`, `daemon stop`) |
| Host Daemon | `gshelld` (`~/.local/bin/gshelld`) | Manages sandbox lifecycle over a `0700` control UDS and enforces L7/TLS-SNI/SSRF/`/proc` binary-attributed egress over per-sandbox HMAC-signed UDS |
| Guest Bridge | `gshell-guest` (`/usr/local/bin/gshell-guest`) | Runs inside the sandbox, reads `GSHELL_HMAC_SECRET` from env (never argv), signs `X-GShell-Signature` on HTTP `CONNECT`, and bridges loopback proxy traffic to `egress_uds` |
| Linux Runtime | `runsc` (`release-20261222.0`, `systrap`) | Intercepts guest syscalls in userspace Sentry (`--rootless`, guest Landlock ABI v3 `--landlock=enabled`, Gofer-isolated `--directfs=false` default, `directfs: true` opt-in, in-memory overlay, air-gapped `--network=none` + UDS egress) |
| macOS Runtime | `sentrydarwin` (`mrene/gvisor` + Seatbelt) | Emulates Linux ELF syscalls via `Hypervisor.framework` (`hvf`) without a full Linux guest VM; wraps process in macOS `sandbox-exec` (Seatbelt) confining network, host writes, home reads, RO binds, and denied paths |
| Declarative Rootfs | `config/gshell/tools.yaml` + `scripts/build-gshell-rootfs.sh` | Builds unpacked `~/.local/share/gshell/rootfs` (`GSHELL_ROOTFS_DIR`) and per-agent `~/.local/share/gshell/agents/<agent>` (`GSHELL_AGENTS_DIR`) from digest-pinned Ubuntu 24.04 + SHA256-pinned binaries + host tool overlays without Docker-daemon builds |
| Policy | `config/gshell/agent-policy.yaml` | OpenShell Policy Schema v1 superset (`filesystem_policy`, `landlock`, `resources`, `gvisor`, `env`, `network_policies`) |
| Keychain Helper | `scripts/gshell-keychain-env.sh` | Injects `secret-tool` / `security` / `0600 keys.env` secrets into daemon or CLI env without exposing values on argv |
| Safe Web Fetch MCP | `~/.local/bin/gshell-safe-fetch-mcp` + `penguintech-searxng` (`127.0.0.1:18888` / `host.gshell.internal:18888`) | Host-side read-only web fetch/search/batch MCP with SSRF, DNSBL, Cloudflare Malware DoH (`1.1.1.2`), URLhaus, and prompt-injection filtering |
| Host MCP Gateway | `~/.local/bin/gshell-mcp-bridge` + `mcp_servers:` in `agent-policy.yaml` | Multiplexed encrypted `GSHELL_ENC_V1` gateway (`ChannelPurpose::McpGateway`) for remote hosted HTTP (incl. GitHub `https://api.githubcopilot.com/mcp/` with host OAuth2), local HTTP (`allow_private: true`), and local `stdio` MCPs |
| Orca Wiring | `scripts/setup-orca.sh` (`make orca ORCA_ARGS="--agents claude,codex,agy --force"`; `make update` runs full refresh + AppArmor + live + Orca `--skip-if-running`) | Updates Orca `settings.agentCmdOverrides` in `profile-state.db` when Orca is closed; prints wrapper paths if Orca is running |
| Drop-in Shims | `~/.local/bin/g{claude,codex,agy,opencode}` (`make install` / `make setup`) | Relative symlinks to `gshell-wrap-<agent>` (enables `--mirror-workdir` and Orca `chat-scratch/*` mounts; `gshell-wrap-agy` defaults to `--no-server`, opt out with `GSHELL_AGY_SHARED_SERVER=1`; matching `g<agent>` / `gs-<agent>` shell aliases) |

## Key Design Advantages Over OpenShell MicroVMs

1. **No 3-Bind-Mount Ceiling**: `runsc` and `sentrydarwin` accept arbitrary read-only and read-write bind mounts — multi-repo workspaces, git worktree common `.git` dirs, `~/.agents`, and agent dotdirs mount together without hitting `openshell-driver-vm`'s 3-mount limit.
2. **Nested Sandboxes Work (`CLONE_NEWUSER` + Landlock ABI v3)**: `gvisor.allow_userns: true` (kill-switch `gshell.disable-guest-userns`) makes `gshell-guest` enter a Sentry-virtual userns (`1000 -> 0`) in `pre_exec`, drop to non-root `1000:1000` with `PR_SET_DUMPABLE=1` (preserving `/proc` attribution), and let `bwrap` (with `socat` in `tools.yaml`) auto-enable `CLONE_NEWUSER`; `gvisor.guest_landlock: true` (kill-switch `gshell.disable-guest-landlock`) passes `--landlock=enabled` on Linux `runsc` `release-20261222.0`. MacOS `sentrydarwin` (`mrene/gvisor` @ `2026-09-26`) does not yet include guest Landlock, and upstream `google/gvisor#16779` / `#17813` affect nested `bwrap --unshare-net` (outer gVisor already isolates networking).
3. **Sub-80 ms Startup & Zero Idle RAM**: No multi-second VM boot or static 4–8 GiB RAM reservation per sandbox; idle sandboxes consume `0 MB` and active Sentry instances use pay-as-you-go userspace RSS.
4. **Fail-Closed Egress Security**:
   - **Per-sandbox HMAC-SHA256 (`X-GShell-Signature`)** over canonical `CONNECT host:port` + timestamp/nonce; invalid/missing signatures return `407`.
   - **TLS ClientHello SNI Inspection**: inspects the TLS ClientHello SNI on port `443` and rejects mismatches against the `CONNECT` host (`gshell.disable-sni-check` kill-switch defaults OFF).
   - **SSRF Guard**: blocks private, loopback, link-local (`169.254.169.254`), CGNAT (`100.64.0.0/10`), and IPv4-mapped IPv6 targets unless the matching rule explicitly sets `allow_private: true` (e.g. `host.gshell.internal:18888` / `:8785`).
   - **Linux `/proc` Binary Attribution**: verifies connecting binary paths against policy `binaries:` allowlists (`gshell.disable-binary-check` kill-switch defaults OFF).

## Hard-Won Conventions (Do Not Regress)

- **Sandbox `$HOME` & Host Login Seeding**: Linux defaults to writable `/root` tmpfs with host dot-dir mounted at `/root/.<dot>`, auto-mounted read-only `~/.agents` (when present) at `/root/.agents`, `/sandbox/.agents`, and `<host_home>/.agents` (skipped if denied, overridable via `--mount`), and OpenShell-aligned `xdg-{config,data,cache,state}` env vars (for `opencode`, `XDG_CONFIG_HOME=/root/.config`, `XDG_DATA_HOME=/root/.local/share`, and `~/.local/share/opencode` is bind-mounted `rw`). Host `~/.claude.json` (Claude) and `~/.gitconfig` are copied into `/root` from read-only `/run/gshell/*.seed` binds on Linux (keeping host files untouched and avoiding `EBUSY` on atomic renames); macOS mounts `~/.claude.json` seed `rw` and `.gitconfig` `ro`.
- **Interactive PTY & `SIGWINCH` Relay**: On Linux TTY launches (unless `gshell.disable-pty` is set), `gshell` sets OCI `process.terminal: true` + `consoleSize`, passes `--console-socket` to `runsc`, relays the `SCM_RIGHTS` PTY master in raw mode with `TIOCSWINSZ` sync and post-exit drain (`crates/gshell/src/tty.rs`), and `gshell-guest` hands off foreground TTY ownership (`tcsetpgrp`) and forwards `SIGWINCH`/shutdown signals to the child process group (`-CHILD_PID`). Safe terminal/TUI vars (`TERM_PROGRAM`, `LC_CTYPE`, `COLUMNS`, `LINES`, `CLAUDE_CODE_NO_FLICKER`, etc.) pass through in `agent-policy.yaml`.
- **Secrets Never on CLI Argv**: `GSHELL_HMAC_SECRET` and `GH_TOKEN` pass via environment variables (`--env-from KEY`), never `--env KEY=VALUE` or `--hmac-secret ...`. `gshell run --env/--env-from` rejects reserved proxy/HMAC keys and redacts secret-like keys in `--dry-run` JSON stdout.
- **Git Worktree, Hooks, Signing & Identity Support**: `gshell` walks upward from `workdir` (stopping before `/` and `$HOME`) to locate an enclosing `.git` directory or worktree pointer file, mounts the repo/worktree root at `/workspace` (preserving guest cwd `/workspace/<rel>`), mounts `<parent>/.git` at `/workspace/.git-common`, mounts existing `.git/hooks` / `.git-common/hooks` read-only (falling back to `0000` masks when missing or symlinked so `pre-commit` executes without allowing tampering), and exports `GIT_DIR` / `GIT_WORK_TREE`. `git commit -S` / `git tag -s` route over encrypted `ChannelPurpose::GitSign` (`/run/gshell/git-sign.sock` -> `/run/gshell/gshell-git-sign`, kill-switch `gshell.disable-git-sign`) to `gshelld`, which auto-detects OpenPGP vs SSH from host `~/.gitconfig`, validates strict commit/tag object payloads, rate-limits and audit-logs every call, and keeps signing keys/agent sockets on the host. `agent-policy.yaml` allowlists `git-remote-http`/`git-remote-https` under `github`; `gshell-wrap-<agent>` forwards host `GIT_AUTHOR_*`/`GIT_COMMITTER_*` and `--env-from GH_TOKEN` when present, and seeded `.gitconfig` configures `safe.directory = *` and `!gh auth git-credential`.
- **Scoped Sandbox-Local Keyring**: For non-OpenCode agent launches, `runner.rs` pre-seeds an unlocked `0600` `login.keyring` under `~/<dotdir>/xdg-data/keyrings/` and `gshell-guest` wraps the agent in `dbus-run-session` + `gnome-keyring-daemon --start --components=secrets </dev/null` when `GSHELL_ENABLE_KEYRING=1` and both binaries are installed (using `exec "$@"` so `/proc/<pid>/exe` stays the agent binary, with synthetic `/etc/machine-id` + `/etc/dbus-1/session.d` in zero-overlay host mode).
- **Proxy Reliability**: `proxy.rs` validates all resolved DNS IPs for SSRF, dials IPv4-first across up to 6 candidates (5s timeout each), reassembles multi-record TLS `ClientHello` payloads for SNI verification, and matches link/canonical/guest-mapped host binary aliases. `bridge.rs` logs non-200 `X-GShell-Reason` denials to stderr when `--debug` / `GSHELL_DEBUG=1` is enabled (quiet by default).
- **Quiet Diagnostics by Default**: `gshell` suppresses `DEBUG`/`INFO`/`WARN` stderr JSON logs, `systemd-run` scope lines (`--quiet`), `gshell-guest` non-fatal bridge/seed warnings, and `gshell-keychain-env` loaded-count notices unless `--debug` (or `GSHELL_DEBUG=1` / `RUST_LOG`) is set; OTLP capture and `gshelld` journald logging remain enabled at all times.
- **Host-Side `penguintech-safe-fetch` & Declarative `mcp_servers:` Gateway**: When `gshell-safe-fetch-mcp` is installed on the host, `gshelld` / standalone `gshell` bridges it over `ChannelPurpose::McpSafeFetch` (`/run/gshell/mcp.sock`, `GSHELL_SAFE_FETCH_DISABLE_RUN=1`). Declarative `mcp_servers:` entries (default: `github` at `https://api.githubcopilot.com/mcp/` via host `github_oauth2` — `gh auth login --web` or `gshell-mcp-bridge --login github`) route through the multiplexed `ChannelPurpose::McpGateway` listener (`/run/gshell/mcp-gateway.sock`, `MCP-SELECT <name>\n`, kill-switch `gshell.disable-mcp-gateway`) with zero tokens inside the sandbox, redirect auth stripping, and `[REDACTED_MCP_TOKEN]` scrubbing. `gshell-guest --mcp-stdio [--server <name>]` and `gshell-mcp-bridge --server <name>` forward over loopback; Claude receives ephemeral seed entries automatically, `setup-gshell.sh` registers both `penguintech-safe-fetch` and `github` for all 4 agents (skip with `--skip-mcp`), and `gshell doctor` reports MCP/SearXNG/OAuth status.
- **Fail-Closed Feature Flags**: `gshell.disable-sni-check`, `gshell.disable-binary-check`, `gshell.disable-seatbelt`, `gshell.disable-landlock`, `gshell.disable-guest-landlock`, `gshell.disable-guest-userns`, `gshell.disable-host-rootfs`, `gshell.disable-vault-injection`, `gshell.disable-pty`, `gshell.disable-mcp-gateway`, and `gshell.disable-git-sign` in `$XDG_CACHE_HOME/gshell/flags.json` default to `false` (all protections active) if missing or corrupt.
- **Filesystem Hardening & Multi-Mounts**: Linux defaults to **host-proxied zero-overlay rootfs mode** (`gvisor.rootfs_mode: auto`, `--overlay2=none`, `root.readonly: true`, synthetic `/etc/{passwd,group,hosts,resolv.conf}`, writable `/root` tmpfs, read-only Gofer binds for `/usr`, curated non-secret `/etc`, safe user tool dirs, and `/run/gshell/gshell-guest`, plus canonical host binary aliases; never proxies `/etc/shadow`, `/etc/sudoers`, `/etc/ssh`, `/etc/gshell`, raw `$HOME`, or `~/.cargo` root). Pass `--rootfs-mode image` (or `setup-gshell.sh --build-rootfs`) on Linux to use an unpacked OCI image rootfs; macOS `sentrydarwin` always uses image mode. Configure repeatable `ro`/`rw` host binds via `filesystem_policy.mounts` (supports `~/` and `optional: true`) or `--mount <host:guest[:ro|:rw]>`. Keep `deny` masks applied after `host_binds`, `protect_git_hooks: true` active for `.git/hooks` and `.git-common/hooks`, `directfs: false` default (Gofer-mediated I/O), and `read_only_root: true` optional for immutable image roots.
- **Per-Agent Startup Isolation**: Use `gshell run --agent <claude|codex|agy|opencode>` (and `setup-gshell.sh --agents <csv>` / `setup-orca.sh --agents <csv>`). Host mode discovers `~/.gemini/bin/agy` and RO-proxies only that binary at `/opt/gshell-agent/bin/agy` without exposing `~/.gemini` secrets. All 4 agents bundle into the singular rootfs (`/usr/local/bin/`) by default, while runtime isolation masks unselected agents (`0000` `tmpfs` for dirs, empty read-only `noexec` `.gshell-mask-empty` bind for regular files, `linux.maskedPaths` for symlinks) and scopes dotdir, network policies, vault credentials, and keychain keys. Optional custom `agents:` staging overlays (`~/.local/share/gshell/agents/<agent>` mounted RO at `/opt/gshell-agent`) remain supported.
- **Ubuntu 24.04 AppArmor UserNS**: On hosts with `kernel.apparmor_restrict_unprivileged_userns=1`, install the scoped profile via `sudo scripts/install-apparmor-ubuntu.sh --install-dir <bin_dir>` (or set `sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0` for quick local dev).

## Verification Commands

```bash
# Full pre-commit gate (lint, no-stubs, gitleaks, release build, smoke-test, unit/script/orca/MCP tests)
make pre-commit

# Offline policy validation (compatible with both gshell and openshell v1 policies)
gshell policy lint config/gshell/agent-policy.yaml
gshell policy lint ../openshell/config/openshell/agent-policy.yaml

# Manifest verification & dry-run runtime args
gshell tools verify --manifest config/gshell/tools.yaml
gshell run --dry-run --policy config/gshell/agent-policy.yaml -- /bin/true

# Live end-to-end smoke test (ephemeral OTLP collector + gshelld + gshell-guest bridge)
make smoke-test

# Live host sandbox check (userns 1000:1000, bwrap, Landlock ABI v3, agent isolation, egress deny/allow)
make live-test LIVE_TEST_ARGS="--prefix /tmp/gshell-try --refresh --agent claude"
# (or: test/live-sandbox-test.sh --prefix /tmp/gshell-try --rebuild-rootfs --agent claude)
```
