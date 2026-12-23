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
| Orca Wiring | `scripts/setup-orca.sh` (`make orca`) | Updates Orca `settings.agentCmdOverrides` in `profile-state.db` when Orca is closed |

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

- **Sandbox `$HOME` is `/sandbox`**: Mount `~/<agent_dotdir>` at `/sandbox/<agent_dotdir>` and keep `XDG_{CONFIG,DATA,CACHE,STATE}_HOME` under `/sandbox/<agent_dotdir>/xdg-*`.
- **Secrets Never on CLI Argv**: `GSHELL_HMAC_SECRET` and `GH_TOKEN` pass via environment variables (`--env-from`), never `--env KEY=VALUE` or `--hmac-secret ...`.
- **Git Worktree Support**: Wrappers detect `gitdir: .../worktrees/...` in `$PWD/.git`, mount `<parent>/.git` at `/workspace/.git-common`, and export `GIT_DIR` / `GIT_WORK_TREE`.
- **Scoped VM-Local Keyring**: Each sandbox launches `dbus-run-session` + `gnome-keyring-daemon` with a pre-seeded unlocked `0600` `login.keyring` under `~/<dotdir>/xdg-data/keyrings/` so host keyrings stay isolated.
- **Fail-Closed Feature Flags**: `gshell.disable-sni-check`, `gshell.disable-binary-check`, `gshell.disable-seatbelt`, `gshell.disable-landlock`, `gshell.disable-guest-landlock`, `gshell.disable-guest-userns`, and `gshell.disable-vault-injection` in `$XDG_CACHE_HOME/gshell/flags.json` default to `false` (all protections active) if missing or corrupt.
- **Filesystem Hardening & Multi-Mounts**: Configure repeatable `ro`/`rw` host binds via `filesystem_policy.mounts` (supports `~/` and `optional: true`) or `--mount <host:guest[:ro|:rw]>`. Keep `deny` masks applied after `host_binds`, `protect_git_hooks: true` active for `.git/hooks` and `.git-common/hooks`, `directfs: false` default (Gofer-mediated I/O), and `read_only_root: true` optional for immutable roots.
- **Per-Agent Startup Isolation**: Use `gshell run --agent <claude|codex|agy|opencode>` (and `setup-gshell.sh --agents <csv>` / `build-gshell-rootfs.sh --agents <csv>` / `setup-orca.sh --agents <csv>`) so only the active agent's staged directory (`~/.local/share/gshell/agents/<agent>`) mounts RO at `/opt/gshell-agent`, with scoped dotdir, network policies, vault credentials, keychain keys, and legacy deny masks for unselected agents.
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

# Live host sandbox check (userns 1000:1000, bwrap, Landlock ABI v3, agent isolation, egress deny)
make live-test LIVE_TEST_ARGS="--prefix /tmp/gshell-try --refresh --agent claude"
# (or: test/live-sandbox-test.sh --prefix /tmp/gshell-try --rebuild-rootfs --agent claude)
```
