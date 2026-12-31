# OpenShell Agent VMM Setup + Safe Read-Only Web Fetch MCP

Self-contained setup for running AI coding agents (**Claude Code**, **Codex**, and **Antigravity / `agy`**) inside hardware-isolated **NVIDIA OpenShell KVM microVMs** (`openshell-driver-vm` via `/dev/kvm` on Linux or `Hypervisor.framework` on Apple Silicon macOS), paired with a host-side **Safe Read-Only Web Fetch & SearXNG MCP server** (`mcp/safe-fetch`).

## Table of Contents

- [Quick Start](#quick-start)
- [What's Included](#whats-included)
- [Security & Isolation Model](#security--isolation-model)
- [Known Limitations](#known-limitations)

## Quick Start

```bash
cd openshell
make openshell          # Install pinned OpenShell v0.1.12, gateway service, SearXNG, wrappers & safe-fetch MCP
make openshell-buildkit # Install pinned rootless BuildKit v0.35.2, mTLS PKI & openshell-buildkitd.service
make openshell-image    # Build custom Ubuntu 24.04 VM rootfs with claude, codex, agy, buildctl, buildx & linters
make test               # Run all offline unit & fixture tests
```

Optional Orca IDE integration (run with Orca IDE closed):

```bash
make orca
```

## What's Included

- **`config/openshell/agent-policy.yaml`** — OpenShell v1 policy (`filesystem_policy`, `landlock`, `network_policies` with `binaries` allowlist for OPA `require_binary_identity`, default-deny egress, including `kubernetes`, `digitalocean`, `buildkit`, `aa_edge`, `security_scanners`, and `helm`/`buildx`/`buildctl`/`trivy`/`cargo-deny`/`cargo-audit`/`zizmor` on `github`/`ghcr.io`).
- **`config/openshell/gateway.toml`** — OpenShell v2 gateway config (`compute_driver = "vm"`, `enable_bind_mounts = true`, `allow_driver_config = true`, `sandbox_uid/gid = 1000`).
- **`config/openshell/buildkitd.toml`** — Hardened host rootless BuildKit daemon config (`insecure-entitlements = []`, `[cdi] disabled = true`, `[worker.oci] rootless = true`, `[worker.containerd] enabled = false`).
- **`scripts/build-openshell-image.sh` & `config/openshell/Dockerfile`** — Digest-pinned Ubuntu 24.04 VM image with `git`, `make`, `python3` (3.12+), `python3-yaml`, `nodejs`/`npm`, `rustup` (`1.29.4`) + Rust `1.100.1` (`rustc`/`cargo`/`rustfmt`/`clippy`), `bubblewrap` (`bwrap`), `uv`, `ruff`, `bandit`, `mypy`, `pip-audit`, `semgrep`, `yamllint`, `checkov` (isolated via `uv tool install` under `/usr/local/share/uv-tools`), `shellcheck`, `hadolint`, `trivy` (`<=v0.69.3`), `gitleaks`, `trufflehog`, `osv-scanner`, `zizmor`, `kube-score`, `kubesec`, `cargo-deny`, `cargo-audit`, `kubectl` (`v1.35.12`), `helm` (`v4.3.3`), `doctl` (`v2.20.0`), `buildctl` (`v0.35.2`), `docker-buildx` (`v0.39.1`) + build-only `docker` shim, `dbus`, `gnome-keyring`, `claude`, `codex`, and optional host-staged `agy`/`opencode`/`aia`/`penguin`/`openshell-safe-fetch-mcp` and `/etc/agentic-assistant/edge-ca.pem` (skips non-ELF/macOS Mach-O binaries; supports `OPENSHELL_LINUX_BIN_DIR` and prefers Apple's `container` CLI on macOS 26+).
- **`config/openshell/searxng-settings.yml`** — Loopback-only (`127.0.0.1:18888`) SearXNG config pointing at DuckDuckGo + Wikipedia with JSON output enabled.
- **`scripts/setup-openshell.sh`** — Checksum-verified installer for OpenShell CLI/gateway/VM driver, systemd (`--user`) / macOS `launchd` service, local gateway registration, sandbox JWT PKI (`generate-certs`), BuildKit mTLS PKI, SearXNG container, `os-{claude,codex,agy}` shell aliases, and `~/.local/bin/openshell-wrap-{claude,codex,agy,opencode}` IDE wrappers (with kubeconfig sync, BuildKit client-cert sync, and `GH_TOKEN`/`DIGITALOCEAN_ACCESS_TOKEN` `--env-from` injection).
- **`scripts/setup-buildkit-host.sh` & `scripts/openshell-buildkitd.sh`** — Checksum-verified host installer and launcher for rootless BuildKit `v0.35.2` (with optional RootlessKit `v3.4.0` fallback) isolated with `slirp4netns`/`pasta` (`--disable-host-loopback`) and mandatory mTLS on `127.0.0.1:1234`.
- **`scripts/openshell-keychain-env.sh`** — Injects host system keychain secrets (`secret-tool` on Linux / `security` on macOS, with `0600` local fallback) into the OpenShell gateway proxy without exposing raw keys inside the VM.
- **`mcp/safe-fetch/`** — Host-side MCP `2025-03-26` server (`safe_fetch`, `check_url_safety`, `safe_search`, and programmatic batch `safe_exec` + `resources`/`prompts`/`instructions` skill delivery) enforcing `GET`/`HEAD`-only, SSRF/private-IP blocking, Spamhaus/SURBL DNSBL, Cloudflare Malware DNS (`1.1.1.2` DoH), URLhaus, size/content-type caps, and prompt-injection + zero-width Unicode redaction, plus `hook-enforce-safe-fetch.sh` PreToolUse hook.
- **`skills/safe-web-fetch/SKILL.md`** — Agent usage guide and safety boundaries for `safe_fetch`.

## Security & Isolation Model

1. **Per-project R/W mount**: Each wrapper mounts **only** the active project directory (`$PWD`) read-write at the same path (`$PWD`) in the VM (with a `/workspace/project` compatibility symlink), plus `~/.agents` read-only and the agent's own dotdir (`~/.claude`, `~/.codex`, or `~/.gemini`) at `/sandbox/` (matching OpenShell's VM `--env HOME=/sandbox`, within the 3-mount VM limit).
2. **Scoped VM-local keyring**: Instead of exposing the host's D-Bus keyring socket, each VM starts a private `dbus-run-session` + `gnome-keyring-daemon` backed by a pre-seeded unlocked `login.keyring` under `~/<agent_dot>/xdg-data/keyrings/` — zero access to host secrets, while persisting OAuth logins across concurrent ephemeral VMs.
3. **Scoped kubeconfig & DigitalOcean token**: Within the 3-mount VM limit, wrappers sync **only** `OPENSHELL_KUBECONFIG` (if set) or `~/.config/openshell/kubeconfig` into `~/<agent_dot>/kube/config` (`0600`). The ambient `~/.kube/config` is never used. When no source is selected (or `OPENSHELL_KUBECONFIG=none`), a previously synced copy is deleted. When a kubeconfig is synced, wrappers symlink it to `/sandbox/.kube/config` and export `KUBECONFIG=/sandbox/.kube/config`. Wrappers also inject `DIGITALOCEAN_ACCESS_TOKEN` via `--env-from`. `192.168.8.41:6443` (`dal2alpha` controller) is allowed by default in `kubernetes.endpoints`; add or update that entry in `~/.config/openshell/agent-policy.yaml` if another controller IP/port is used.
4. **Remote rootless BuildKit (build-only, mTLS)**: Instead of exposing a host Docker/containerd socket (which allows arbitrary host bind-mount escapes), `make openshell-buildkit` runs rootless `buildkitd` (`v0.35.2`) in an isolated `slirp4netns`/`pasta` netns (`--disable-host-loopback`, `insecure-entitlements = []`, `[worker.containerd] enabled = false`) behind mandatory ECDSA mTLS on `127.0.0.1:1234` (PKI in `~/.local/state/openshell/buildkit-tls`). **Off by default.** A build `RUN` step on this daemon has internet egress that OpenShell's `network_policies` do not filter, so the default `agent-policy.yaml` does not allow `host.openshell.internal:1234`. To opt in, set `OPENSHELL_BUILDKIT=1` when launching the wrapper (port: `OPENSHELL_BUILDKIT_PORT`) and add this block under `network_policies` in `~/.config/openshell/agent-policy.yaml`:

```yaml
  buildkit:
    name: buildkit
    endpoints:
      - host: host.openshell.internal
        port: 1234
    binaries:
      - path: /usr/local/bin/buildctl
      - path: /usr/local/libexec/buildctl
      - path: /usr/local/bin/docker-buildx
      - path: /usr/local/lib/docker/cli-plugins/docker-buildx
```

> **Warning:** enabling BuildKit bypasses OpenShell egress filtering for build `RUN` steps. Only opt in for trusted builds. An installed `agent-policy.yaml` keeps this block until you remove it. Re-running the installer does not overwrite it.

With `OPENSHELL_BUILDKIT=1`, wrappers sync **only** client certs (`client/{ca,cert,key}.pem`, never CA/server keys) into `~/<agent_dot>/buildkit/`, write the `openshell-remote` buildx config, and symlink individual files into `/sandbox/.buildkit` and `/sandbox/.docker/buildx/`. A missing client PKI fails loudly. Any other value of `OPENSHELL_BUILDKIT` is an error. When BuildKit is off (unset, `none`, `0`, `false`, or `off`), wrappers delete stale synced certs and buildx config and unset `BUILDKIT_HOST`. Inside the VM, `buildctl`, `docker build`, and `docker buildx` build remotely (e.g. `--output type=oci,dest=/tmp/image.tar` then `trivy image --input /tmp/image.tar`), while `docker run`, `exec`, `ps`, `compose`, and `--load` are intentionally disabled.
5. **Two-tier web access**:
   - **Approved hosts** (GitHub, model providers, package registries, custom org domains in `agent-policy.yaml`): direct R/W through OpenShell's `network_policies`.
   - **All other websites**: blocked from direct VM egress; agents use `safe_search` (local SearXNG → DuckDuckGo) and `safe_fetch` / `safe_exec` through the host-side MCP safety barrier which leverages pattern and external feeds (like ipvoid) to block known bad patterns. MCP server also leverage cloudflare malware dns endpoint by default for dns too.

## Known Limitations

- **macOS Apple Silicon container runtime vs compute driver:** On macOS 26+ Apple Silicon, `make openshell-image`, SearXNG, and the remote BuildKit instructions prefer Apple's native Containerization CLI (`container`, no Docker Desktop required). For the OpenShell sandbox compute driver itself, `openshell-driver-vm` already runs lightweight `libkrun` + `Hypervisor.framework` microVMs (not raw QEMU); upstream OpenShell `v0.1.12` does not yet bundle a first-party Apple Containerization compute driver (an out-of-tree community driver, `vyncint/openshell-driver-applecontainer`, exists).
- **Nested user namespaces (`CLONE_NEWUSER`) blocked in OpenShell sandboxes:** OpenShell's seccomp filter (`NoNewPrivs: 1`, `Seccomp: 2`) blocks creating unprivileged user namespaces inside the VM (`EPERM`), which prevents nested sandboxes from running:
  - **`agy` Auto mode & `bwrap`:** `agy` disables Auto mode and falls back to `accept-edits`, and `bwrap` fails to create a namespace — tracked in [ai-openshell/openshell#6522](https://github.com/ai-openshell/openshell/issues/6522).
  - **Claude Science:** Cannot start inside OpenShell because its mandatory `bwrap` sandbox requires user namespaces — tracked in [ai-openshell/openshell#5370](https://github.com/ai-openshell/openshell/issues/5370).
