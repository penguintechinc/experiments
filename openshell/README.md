# OpenShell Agent VMM Setup + Safe Read-Only Web Fetch MCP

Self-contained setup for running AI coding agents (**Claude Code**, **Codex**, and **Antigravity / `agy`**) inside hardware-isolated **NVIDIA OpenShell KVM microVMs** (`openshell-driver-vm` via `/dev/kvm` on Linux or `Hypervisor.framework` on Apple Silicon macOS), paired with a host-side **Safe Read-Only Web Fetch & SearXNG MCP server** (`mcp/safe-fetch`).

## Quick Start

```bash
cd openshell
make openshell        # Install pinned OpenShell v0.1.12, gateway service, SearXNG, wrappers & MCP
make openshell-image  # Build custom Ubuntu 24.04 VM rootfs with claude, codex, agy, keyring & linters
make test             # Run all offline unit & fixture tests
```

Optional Orca IDE integration (run with Orca IDE closed):

```bash
make orca
```

## What's Included

- **`config/openshell/agent-policy.yaml`** — OpenShell v1 policy (`filesystem_policy`, `landlock`, `network_policies` with `binaries` allowlist for OPA `require_binary_identity`, default-deny egress).
- **`config/openshell/gateway.toml`** — OpenShell v2 gateway config (`compute_driver = "vm"`, `enable_bind_mounts = true`, `allow_driver_config = true`, `sandbox_uid/gid = 1000`).
- **`config/openshell/Dockerfile`** — Digest-pinned Ubuntu 24.04 VM image with `git`, `python3` (3.12+), `nodejs`/`npm`, `rustc`/`cargo`/`rustfmt`, `bubblewrap` (`bwrap`), `uv`, `ruff`, `shellcheck`, `dbus`, `gnome-keyring`, `claude`, `codex`, and optional host-staged `agy`.
- **`config/openshell/searxng-settings.yml`** — Loopback-only (`127.0.0.1:18888`) SearXNG config pointing at DuckDuckGo + Wikipedia with JSON output enabled.
- **`scripts/setup-openshell.sh`** — Checksum-verified installer for OpenShell CLI/gateway/VM driver, systemd (`--user`) / macOS `launchd` service, local gateway registration, sandbox JWT PKI (`generate-certs`), SearXNG container, `os-{claude,codex,agy}` shell aliases, and `~/.local/bin/openshell-wrap-{claude,codex,agy}` IDE wrappers.
- **`scripts/openshell-keychain-env.sh`** — Injects host system keychain secrets (`secret-tool` on Linux / `security` on macOS, with `0600` local fallback) into the OpenShell gateway proxy without exposing raw keys inside the VM.
- **`mcp/safe-fetch/`** — Host-side MCP `2025-03-26` server (`safe_fetch`, `check_url_safety`, `safe_search`, and programmatic batch `safe_exec` + `resources`/`prompts`/`instructions` skill delivery) enforcing `GET`/`HEAD`-only, SSRF/private-IP blocking, Spamhaus/SURBL DNSBL, Cloudflare Malware DNS (`1.1.1.2` DoH), URLhaus, size/content-type caps, and prompt-injection + zero-width Unicode redaction, plus `hook-enforce-safe-fetch.sh` PreToolUse hook.
- **`skills/safe-web-fetch/SKILL.md`** — Agent usage guide and safety boundaries for `safe_fetch`.

## Security & Isolation Model

1. **Per-project R/W mount**: Each wrapper mounts **only** the active project directory (`$PWD`) read-write at `/workspace/project`, plus `~/.agents` read-only and the agent's own dotdir (`~/.claude`, `~/.codex`, or `~/.gemini`) at `/sandbox/` (matching OpenShell's VM `$HOME=/sandbox`, within the 3-mount VM limit).
2. **Scoped VM-local keyring**: Instead of exposing the host's D-Bus keyring socket, each VM starts a private `dbus-run-session` + `gnome-keyring-daemon` backed by a pre-seeded unlocked `login.keyring` under `~/<agent_dot>/xdg-data/keyrings/` — zero access to host secrets, while persisting OAuth logins across concurrent ephemeral VMs.
3. **Two-tier web access**:
   - **Approved hosts** (GitHub, model providers, package registries, custom org domains in `agent-policy.yaml`): direct R/W through OpenShell's `network_policies`.
   - **All other websites**: blocked from direct VM egress; agents use `safe_search` (local SearXNG → DuckDuckGo) and `safe_fetch` / `safe_exec` through the host-side MCP safety barrier which leverages pattern and external feeds (like ipvoid) to block known bad patterns. MCP server also leverage cloudflare malware dns endpoint by default for dns too.

## Known Limitations

- **Nested user namespaces (`CLONE_NEWUSER`) blocked in OpenShell sandboxes:** OpenShell's seccomp filter (`NoNewPrivs: 1`, `Seccomp: 2`) blocks creating unprivileged user namespaces inside the VM (`EPERM`), which prevents nested sandboxes from running:
  - **`agy` Auto mode & `bwrap`:** `agy` disables Auto mode and falls back to `accept-edits`, and `bwrap` fails to create a namespace — tracked in [ai-openshell/openshell#6522](https://github.com/ai-openshell/openshell/issues/6522).
  - **Claude Science:** Cannot start inside OpenShell because its mandatory `bwrap` sandbox requires user namespaces — tracked in [ai-openshell/openshell#5370](https://github.com/ai-openshell/openshell/issues/5370).
