---
name: openshell-sandbox
description: Use when setting up, debugging, extending, or maintaining NVIDIA OpenShell KVM microVM sandboxes (openshell-driver-vm) for AI agents (claude, codex, agy), Orca IDE wrapper integration, git worktree support, or the host-side Safe Fetch + SearXNG MCP. Captures architecture, hard-won runtime gotchas, and troubleshooting recipes.
---

# OpenShell Agent VMM Sandbox — Reference & Troubleshooting

Single source of truth lives in `penguintechinc/experiments/openshell/` and is consumed by `penguintechinc/admin` via a sparse-checkout git submodule (`submodules/experiments`) wired into `make setup`.

## Table of Contents

- [Architecture](#architecture)
- [Hard-Won Gotchas (Do Not Regress)](#hard-won-gotchas-do-not-regress)
  - [1. VM `$HOME` is `/sandbox` (not `/home/ubuntu`)](#1-vm-home-is-sandbox-not-homeubuntu)
  - [2. Hard 3-Bind-Mount Limit in `openshell-driver-vm`](#2-hard-3-bind-mount-limit-in-openshell-driver-vm)
  - [3. Git Worktrees (e.g. Orca Workspaces)](#3-git-worktrees-eg-orca-workspaces)
  - [4. Host Bind Mount Write Permissions (`sandbox_uid` / `sandbox_gid`)](#4-host-bind-mount-write-permissions-sandbox_uid--sandbox_gid)
  - [5. Sandbox Launch JWT Signing PKI](#5-sandbox-launch-jwt-signing-pki)
  - [6. `gateway.toml` Nesting](#6-gatewaytoml-nesting)
  - [7. `agent-policy.yaml` (OpenShell Policy Schema v1)](#7-agent-policyyaml-openshell-policy-schema-v1)
  - [8. Scoped VM-Local `dbus` + `gnome-keyring` (OAuth Persistence Without Host Keyring Exposure)](#8-scoped-vm-local-dbus--gnome-keyring-oauth-persistence-without-host-keyring-exposure)
  - [9. `agy` CLI Headless Settings (`~/.gemini/antigravity-cli/settings.json`)](#9-agy-cli-headless-settings-geminiantigravity-clisettingsjson)
  - [10. `gh`, `git`, `kubectl`/`helm`, and `doctl` Auth & Kubeconfig](#10-gh-git-kubectlhelm-and-doctl-auth--kubeconfig)
  - [11. Orca IDE SQLite Integration (`setup-orca.sh`)](#11-orca-ide-sqlite-integration-setup-orcash)
  - [12. Building & Exporting the Rootfs Image (`make openshell-image`)](#12-building--exporting-the-rootfs-image-make-openshell-image)
  - [13. Remote Rootless BuildKit (`make openshell-buildkit`)](#13-remote-rootless-buildkit-make-openshell-buildkit)
- [Troubleshooting Quick Reference](#troubleshooting-quick-reference)
- [Verification Commands](#verification-commands)

## Architecture

| Component | Path / Service | Purpose |
|---|---|---|
| Gateway | `openshell-gateway` (`systemd --user`, `127.0.0.1:17670`) | Local OpenShell v0.1.12 control plane + policy/proxy host |
| VM Driver | `openshell-driver-vm` (libkrun / KVM) | Runs ephemeral (`--no-keep`) microVMs per agent invocation |
| Custom Rootfs | `~/.local/share/openshell/agent-rootfs.tar.gz` | Digest-pinned Ubuntu 24.04 (`sandbox` UID/GID `1000:1000`; `claude`, `codex`, optional host-staged `agy`/`opencode`/`aia`/`penguin`/`openshell-safe-fetch-mcp` + `/etc/agentic-assistant/edge-ca.pem`, `gh`, `git`, `make`, `node`, `npm`, `rustup` (`1.29.4`) + Rust `1.100.1` (`rustc`, `cargo`, `rustfmt`, `clippy`), `python3 >= 3.12`, `python3-yaml`, `uv`, `ruff`, `bandit`, `mypy`, `pip-audit`, `semgrep`, `yamllint`, `checkov`, `shellcheck`, `hadolint`, `trivy <=v0.69.3`, `gitleaks`, `trufflehog`, `osv-scanner`, `zizmor`, `kube-score`, `kubesec`, `cargo-deny`, `cargo-audit`, `kubectl v1.35.12`, `helm v4.3.3`, `doctl v2.20.0`, `buildctl v0.35.2`, `docker-buildx v0.39.1`, build-only `docker` shim, `dbus`, `gnome-keyring`) |
| Remote BuildKit (opt-in) | `openshell-buildkitd.service` (`systemd --user`, `127.0.0.1:1234` mTLS; off unless `OPENSHELL_BUILDKIT=1`) | Host rootless BuildKit `v0.35.2` (`insecure-entitlements = []`, `[worker.containerd] enabled = false`, `slirp4netns`/`pasta` `--disable-host-loopback`); PKI in `~/.local/state/openshell/buildkit-tls` |
| Agent Wrappers | `~/.local/bin/openshell-wrap-{claude,codex,agy,opencode}` | Bind mounts, git worktree detection, scoped VM keyring bootstrap, kubeconfig sync (`/sandbox/.kube/config` symlink, scoped only), BuildKit client-cert sync when opted in (`/sandbox/.buildkit` + `/sandbox/.docker/buildx/`), `--env-from GH_TOKEN` / `DIGITALOCEAN_ACCESS_TOKEN`, telemetry-off env |
| Host Keychain Helper | `~/.local/bin/openshell-keychain-env` | Injects host keychain (`service=penguintech-openshell`) / `0600 keys.env` into gateway process |
| Safe Web Fetch MCP | `~/.local/bin/openshell-safe-fetch-mcp` + `penguintech-searxng` (`127.0.0.1:18888`) | Two-tier web policy: allowlisted hosts direct R/W; all other web traffic read-only through SSRF, DNSBL (Spamhaus/SURBL), Cloudflare Malware (`1.1.1.2` DoH), URLhaus, and prompt-injection filters |
| Orca IDE Wiring | `scripts/setup-orca.sh` (`make orca`) | Updates Orca `settings.agentCmdOverrides` in SQLite when Orca is closed |

## Hard-Won Gotchas (Do Not Regress)

### 1. VM `$HOME` is `/sandbox` (not `/home/ubuntu`)
- `openshell-driver-vm` sets `HOME=/sandbox` inside the guest.
- Mount `~/<agent_dotdir>` at `/sandbox/<agent_dotdir>` and set `XDG_{CONFIG,DATA,CACHE,STATE}_HOME` under `/sandbox/<agent_dotdir>/xdg-*`. Mounting at `/home/ubuntu/` causes agents to ignore host config and re-run onboarding.

### 2. Hard 3-Bind-Mount Limit in `openshell-driver-vm`
- `openshell-driver-vm` rejects >3 bind mounts (`vm sandboxes support at most 3 bind mounts`). This limit is hardcoded, not configurable in `gateway.toml`.
- Current 3-slot allocation in `openshell-wrap-*`:
  1. `$PWD` → `$PWD` (R/W, with a `/workspace/project` compatibility symlink and `--env SANDBOX_WORKDIR=$PWD`)
  2. `~/<agent_dotdir>` (`.claude`, `.codex`, `.gemini`) → `/sandbox/<agent_dotdir>` (R/W, with explicit `--env HOME=/sandbox`)
  3. **If `$PWD/.git` is a worktree file** (`gitdir: .../worktrees/...`): `<parent>/.git` → `/workspace/.git-common` (R/W) + `--env GIT_DIR=/workspace/.git-common/<rel>` + `--env GIT_WORK_TREE=$PWD`. **Otherwise**: `~/.agents` → `/sandbox/.agents` (R/O).
- **Never bake `~/.agents` into the container image** — keep the image generic and publishable. Plugin skills already live inside `~/<agent_dotdir>`.

### 3. Git Worktrees (e.g. Orca Workspaces)
- Orca places worktrees under `~/orca/workspaces/...` while the parent `.git` lives in another tree (e.g. `~/code/<repo>/.git`). Mounting `repo_root` alone still leaves `.git` broken (`stat /workspace/project/.git/HEAD: not a directory`).
- Required pieces for worktrees to work inside the VM:
  - Wrapper detects `gitdir: .../worktrees/...` in `$PWD/.git`, mounts `<parent>/.git` at `/workspace/.git-common`, and exports `GIT_DIR`, `GIT_WORK_TREE`, `SANDBOX_WORKDIR`, `GIT_AUTHOR_{NAME,EMAIL}`, `GIT_COMMITTER_{NAME,EMAIL}`.
  - `agent-policy.yaml` includes `/workspace/.git-common` under `filesystem_policy.read_write`.
  - `Dockerfile` sets `git config --system safe.directory '*'` and `git config --system credential.helper '!gh auth git-credential'`.

### 4. Host Bind Mount Write Permissions (`sandbox_uid` / `sandbox_gid`)
- Set `sandbox_uid = 1000` and `sandbox_gid = 1000` under `[openshell.drivers.vm]` in `gateway.toml`; otherwise the VM runs as a mismatched UID and gets `Permission denied` writing to host repos.

### 5. Sandbox Launch JWT Signing PKI
- `openshell-driver-vm` requires local launch-signing keys (`jwt/signing.pem`, `jwt/public.pem`, `jwt/kid`) under `~/.local/state/openshell/tls`. Listener TLS does **not** satisfy this.
- Generate via: `openshell-gateway generate-certs --output-dir ~/.local/state/openshell/tls`.

### 6. `gateway.toml` Nesting
- `allow_driver_config = true`, `enable_bind_mounts = true`, and `[openshell.drivers.vm.resource_admission] enabled = false` must be placed under `[openshell.drivers.vm]`.

### 7. `agent-policy.yaml` (OpenShell Policy Schema v1)
- No top-level `name:` field (fails with `unknown field 'name' in authored policy`).
- OPA enforces `require_binary_identity: true`: every `network_policies` block must declare an explicit `binaries:` list (include `/usr/bin/gh`, `/usr/bin/git`, `/usr/local/bin/{agy,claude,codex}`, `/usr/bin/node`, `/usr/bin/python3`, `/usr/bin/curl`).
- Include `/dev/ptmx` and `/dev/pts` in `filesystem_policy.read_write` — omitting them causes `failed to create PTY: open /dev/ptmx: permission denied`.
- Always validate offline after edits: `openshell policy lint config/openshell/agent-policy.yaml`.

### 8. Scoped VM-Local `dbus` + `gnome-keyring` (OAuth Persistence Without Host Keyring Exposure)
- `agy` (and `claude`/`codex` if using Secret Service) stores OAuth tokens in Secret Service (`gnome-keyring`), not plaintext files.
- Never mount the host keyring into the VM. Instead, each wrapper:
  1. Pre-seeds an unlocked `0600` `login.keyring` + `default` inside `~/<agent_dotdir>/xdg-data/keyrings/` (prevents headless `gcr-prompter: cannot open display:` GTK crash).
  2. Runs with explicit `--env HOME=/sandbox` and `dbus-run-session -- sh -c 'eval "$(gnome-keyring-daemon --start --components=secrets 2>/dev/null || true)" && ... && cd "${SANDBOX_WORKDIR:-/workspace/project}" && exec <agent> "$@"' -- "$@"`.
  3. Never nest single quotes inside an outer `sh -c '...'`.
- Works across concurrent ephemeral (`--no-keep`) VMs without re-login.

### 9. `agy` CLI Headless Settings (`~/.gemini/antigravity-cli/settings.json`)
- `"colorScheme": "solarized dark"` — must use a **space**, not a hyphen (`solarized-dark` triggers the onboarding theme picker).
- `"enableTerminalSandbox": false` — disables `agy`'s nested Landlock sandbox, which otherwise fails inside OpenShell's Landlock boundary with `fork/exec /usr/local/bin/agy: operation not permitted`.
- `"trustedWorkspaces"` must include `"/workspace/project"`.

### 10. `gh`, `git`, `kubectl`/`helm`, and `doctl` Auth & Kubeconfig
- Never pass tokens via `--env GH_TOKEN=...` or `--env DIGITALOCEAN_ACCESS_TOKEN=...` (exposes secrets in argv / `ps`).
- **`GH_TOKEN`** resolution order (injected via `--env-from GH_TOKEN`):
  1. Exported `GH_TOKEN` / `GITHUB_TOKEN`
  2. Host keychain (`service=penguintech-openshell`, `account=GITHUB_TOKEN`) or `0600 ~/.config/openshell/keys.env` (recommended if you want a lower-privilege sandbox PAT)
  3. Fallback: `gh auth token` from host `gh` keyring
- **`DIGITALOCEAN_ACCESS_TOKEN`** resolution order (injected via `--env-from DIGITALOCEAN_ACCESS_TOKEN`):
  1. Exported `DIGITALOCEAN_ACCESS_TOKEN`
  2. Host keychain (`service=penguintech-openshell`, `account=DIGITALOCEAN_ACCESS_TOKEN`) or `0600 ~/.config/openshell/keys.env`
  3. Single-context fallback to host `doctl` `config.yaml` (only when `context` is unset or `default`)
- **Kubeconfig sync (keeps the 3-bind-mount limit)**: wrappers use only `OPENSHELL_KUBECONFIG` (set `none` or `/dev/null` to disable) or `~/.config/openshell/kubeconfig`. The ambient `~/.kube/config` is never used. The chosen file is atomically copied (`0600`) to `~/<agent_dot>/kube/config`, `/sandbox/.kube/config` is symlinked to `/sandbox/<agent_dot>/kube/config` inside the VM, and `--env KUBECONFIG=/sandbox/.kube/config` is passed. If no source is selected, a stale copy is deleted.
- **Private `dal2alpha` API server**: `192.168.8.41:6443` (controller) is allowed by default in `kubernetes.endpoints`; add or update that entry in `~/.config/openshell/agent-policy.yaml` if another controller IP:port is used.

### 11. Orca IDE SQLite Integration (`setup-orca.sh`)
- Orca already supports `settings.agentCmdOverrides` in `~/.config/orca/profiles/local-default/profile-state.db` (`profile_state_documents`, `domain='settings'`).
- Always refuse to modify while `SingletonLock` or `orcad.lock` is active.
- Always back up the DB, update `content_hash = sha256(payload)` and `revision = revision + 1` atomically.
- Orca passes host `--gemini-dir` / `--app-data-dir` paths (under `~/.config/orca/agy-sessions/<hash>` or `~/.config/orca/acp-listing-sessions/...`). `openshell-wrap-agy` rewrites them to `/sandbox/.gemini` + `antigravity-cli`, rewrites or drops unmounted `--log-file`/`--log_file`/`--log-dir`/`--log_dir` paths (plus `--cli_log_file`/`--cli-log-file`), preserves `$PWD` for `--add-dir` (rewriting `~/.gemini` to `/sandbox/.gemini`), and copies any missing Orca-migrated `conversations/*.db` and `brain/<id>` back into `~/.gemini/antigravity-cli/` without overwriting existing canonical files or mutating `~/.config/orca/`.

### 12. Building & Exporting the Rootfs Image (`make openshell-image`)
- `openshell sandbox create --from <short-name>` tries Docker Hub unless given a local rootfs tarball.
- `build-openshell-image.sh` prefers Apple's Containerization CLI (`container`) on macOS 26+ Apple Silicon, else `nerdctl` (requires rootless `buildkitd` running) or `docker` (override with `OPENSHELL_CONTAINER_RUNTIME`). It validates staged binaries with `is_linux_guest_executable` (POSIX `od` ELF/shebang check) so macOS Mach-O or wrong-arch ELFs are skipped (`OPENSHELL_LINUX_BIN_DIR` stages pre-built Linux guest binaries; `OPENSHELL_TARGET_ARCH` overrides target arch), stages optional `agy`, `opencode`, `aia`, `penguin`, `openshell-safe-fetch-mcp`, and public `/etc/agentic-assistant/edge-ca.pem` (never private keys), aligns `sandbox` to UID/GID `1000:1000` (matching `gateway.toml`), and exports `~/.local/share/openshell/agent-rootfs.tar.gz`.
- **macOS compute driver note:** On Apple Silicon, `openshell-driver-vm` already uses `libkrun` + Apple `Hypervisor.framework` (lightweight microVMs, not raw QEMU); upstream OpenShell `v0.1.12` does not yet ship a built-in Apple Containerization compute driver (out-of-tree `vyncint/openshell-driver-applecontainer` exists).
- Pin the base image by SHA256 digest and avoid `:latest` tags.

### 13. Remote Rootless BuildKit (`make openshell-buildkit`)
- OpenShell blocks nested user namespaces (`CLONE_NEWUSER` / `EPERM`), so daemons cannot run inside the microVM, and exposing host Docker/containerd sockets permits arbitrary host bind-mount escapes.
- `make openshell-buildkit` installs pinned `moby/buildkit` `v0.35.2` (+ optional `rootlesskit` `v3.4.0` fallback when not on `PATH`), hardened `config/openshell/buildkitd.toml` (`insecure-entitlements = []`, `[cdi] disabled = true`, `[worker.oci] rootless = true`, `[worker.containerd] enabled = false`), mTLS PKI in `~/.local/state/openshell/buildkit-tls`, `openshell-buildkitd` launcher, and `openshell-buildkitd.service` (`Delegate=yes`). On macOS 26+ Apple Silicon it prints Apple `container run` instructions first (no Docker Desktop needed), followed by Docker Desktop/Colima/Lima instructions.
- `openshell-buildkitd` requires `slirp4netns` or `pasta` (`--disable-host-loopback --port-driver=builtin -p 127.0.0.1:<port>:<port>/tcp4`) so build `RUN` steps cannot reach host loopback services. **This does not filter build `RUN` egress to the internet.**
- **Opt-in only**: the default `agent-policy.yaml` has no `buildkit` network policy. Enabling it bypasses OpenShell egress filtering for build `RUN` steps. To enable: launch with `OPENSHELL_BUILDKIT=1` and add the `buildkit` block (endpoint `host.openshell.internal:1234`, binaries `buildctl` and `docker-buildx`) from `openshell/README.md` to `~/.config/openshell/agent-policy.yaml`.
- With `OPENSHELL_BUILDKIT=1`, wrappers sync **only** `client/{ca.pem,cert.pem,key.pem}` (never `ca-key.pem` or `server-key.pem`) to `~/<agent_dot>/buildkit/` and write `openshell-remote` buildx config (individual file symlinks into `/sandbox/.buildkit` and `/sandbox/.docker/buildx/` to avoid virtiofs `.lock` contention). Missing client PKI fails loudly. Override port with `OPENSHELL_BUILDKIT_PORT`. When off (default), stale synced certs and buildx config are deleted.
- Inside the VM, `buildctl` auto-injects `--tlsdir /sandbox/.buildkit` for TCP endpoints and `docker` is a build-only shim forwarding `build`/`buildx` to `docker-buildx`. Use `--output type=oci,dest=/tmp/image.tar` + `trivy image --input /tmp/image.tar` for local image scanning. `docker run`, `exec`, `ps`, `compose`, and `--load` are intentionally disabled.

## Troubleshooting Quick Reference

| Symptom | Cause | Fix |
|---|---|---|
| `unknown field 'name' in authored policy` | Non-v1 policy field | Remove top-level `name:`; check with `openshell policy lint` |
| `requires sandbox launch signing` | Missing JWT PKI | `openshell-gateway generate-certs --output-dir ~/.local/state/openshell/tls` |
| `Not authorized: .../library/agy/manifests/latest` | Missing local rootfs tarball | Run `make openshell-image` to build `~/.local/share/openshell/agent-rootfs.tar.gz` |
| `vm sandboxes support at most 3 bind mounts` | >3 mounts in `--driver-config-json` | Keep strictly to 3 mounts (project, dotdir, worktree `.git-common` or `.agents`) |
| `Permission denied` writing to `/workspace/project` | UID mismatch | Set `sandbox_uid = 1000`, `sandbox_gid = 1000` in `gateway.toml` and restart gateway |
| `fork/exec /usr/local/bin/agy: operation not permitted` | Nested Landlock in `agy` | Set `"enableTerminalSandbox": false` in `~/.gemini/antigravity-cli/settings.json` |
| `open /dev/ptmx: permission denied` | PTY devices missing from policy | Add `/dev/ptmx` and `/dev/pts` to `agent-policy.yaml` `read_write` |
| `gcr-prompter: cannot open display:` | Locked/missing `login.keyring` | Ensure `0600` unlocked `login.keyring` + `default` exist in `~/<dotdir>/xdg-data/keyrings/` |
| `mkdir /home/<user>/.config: permission denied` (Antigravity/Orca) | Orca passed host `--gemini-dir` / `--app-data-dir` pointing under `~/.config/orca/` into the VM | Reinstall wrappers (`openshell-wrap-agy` rewrites them to `/sandbox/.gemini` + `antigravity-cli` and restores missing migrated DBs) |
| `<host-pwd>: no such directory` (`run_command` / ACP `cwd`) | Project mounted only at `/workspace/project` instead of same path `$PWD` | Reinstall wrappers + `--force-config` (mounts `$PWD` at `$PWD` with `/home` in `agent-policy.yaml` and a `/workspace/project` symlink) |
| `agy` prompts for theme/onboarding on every launch | Wrong `$HOME` mount or `colorScheme` | Mount at `/sandbox/<dotdir>` and use `"colorScheme": "solarized dark"` (space) |
| `fatal: not a git repository: .../worktrees/...` | Worktree parent `.git` not mounted | Use updated `openshell-wrap-*` (mounts `/workspace/.git-common` + sets `GIT_DIR`/`GIT_WORK_TREE`) |
| `gh: command not found` | Stale rootfs tarball | Re-run `make openshell-image` |
| `gh auth status` not logged in | No `GH_TOKEN` injected | Ensure host `gh auth status` is logged in or set `GITHUB_TOKEN` in keychain / `keys.env` |
| `bind for 127.0.0.1:18888 failed` on re-run | SearXNG already listening | Checked via `curl -sf http://127.0.0.1:18888/` in `setup-openshell.sh` |

## Verification Commands

```bash
# Offline test suite (66 tests: 49 openshell + 6 orca + 11 safe-fetch MCP)
make test

# Offline policy validation
openshell policy lint config/openshell/agent-policy.yaml

# Gateway + SearXNG health
openshell status
curl -sf 'http://127.0.0.1:18888/search?q=test&format=json' | head -c 200

# Live ephemeral VM smoke test (gh auth + PTY + network policy)
GH_TOKEN="$(gh auth token)" openshell sandbox create \
  --from ~/.local/share/openshell/agent-rootfs.tar.gz \
  --policy ~/.config/openshell/agent-policy.yaml \
  --env-from GH_TOKEN --no-keep -- sh -c 'gh auth status && git --version'
```
