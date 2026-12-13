---
name: openshell-sandbox
description: Use when setting up, debugging, extending, or maintaining NVIDIA OpenShell KVM microVM sandboxes (openshell-driver-vm) for AI agents (claude, codex, agy), Orca IDE wrapper integration, git worktree support, or the host-side Safe Fetch + SearXNG MCP. Captures architecture, hard-won runtime gotchas, and troubleshooting recipes.
---

# OpenShell Agent VMM Sandbox — Reference & Troubleshooting

Single source of truth lives in `penguintechinc/experiments/openshell/` and is consumed by `penguintechinc/admin` via a sparse-checkout git submodule (`submodules/experiments`) wired into `make setup`.

## Architecture

| Component | Path / Service | Purpose |
|---|---|---|
| Gateway | `openshell-gateway` (`systemd --user`, `127.0.0.1:17670`) | Local OpenShell v0.1.12 control plane + policy/proxy host |
| VM Driver | `openshell-driver-vm` (libkrun / KVM) | Runs ephemeral (`--no-keep`) microVMs per agent invocation |
| Custom Rootfs | `~/.local/share/openshell/agent-rootfs.tar.gz` | Digest-pinned Ubuntu 24.04 (`claude`, `codex`, host-staged `agy`, `gh`, `git`, `node`, `npm`, `python3 >= 3.12`, `uv`, `ruff`, `shellcheck`, `dbus`, `gnome-keyring`) |
| Agent Wrappers | `~/.local/bin/openshell-wrap-{claude,codex,agy}` | Bind mounts, git worktree detection, scoped VM keyring bootstrap, `--env-from GH_TOKEN`, telemetry-off env |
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
  1. `$PWD` → `/workspace/project` (R/W)
  2. `~/<agent_dotdir>` (`.claude`, `.codex`, `.gemini`) → `/sandbox/<agent_dotdir>` (R/W)
  3. **If `$PWD/.git` is a worktree file** (`gitdir: .../worktrees/...`): `<parent>/.git` → `/workspace/.git-common` (R/W) + `--env GIT_DIR=/workspace/.git-common/<rel>` + `--env GIT_WORK_TREE=/workspace/project`. **Otherwise**: `~/.agents` → `/sandbox/.agents` (R/O).
- **Never bake `~/.agents` into the container image** — keep the image generic and publishable. Plugin skills already live inside `~/<agent_dotdir>`.

### 3. Git Worktrees (e.g. Orca Workspaces)
- Orca places worktrees under `~/orca/workspaces/...` while the parent `.git` lives in another tree (e.g. `~/code/<repo>/.git`). Mounting `repo_root` alone still leaves `.git` broken (`stat /workspace/project/.git/HEAD: not a directory`).
- Required pieces for worktrees to work inside the VM:
  - Wrapper detects `gitdir: .../worktrees/...` in `$PWD/.git`, mounts `<parent>/.git` at `/workspace/.git-common`, and exports `GIT_DIR`, `GIT_WORK_TREE`, `GIT_AUTHOR_{NAME,EMAIL}`, `GIT_COMMITTER_{NAME,EMAIL}`.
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
  2. Runs `dbus-run-session -- sh -c 'eval "$(gnome-keyring-daemon --start --components=secrets 2>/dev/null || true)" && cd /workspace/project && exec <agent> "$@"' -- "$@"`.
  3. Never nest single quotes inside an outer `sh -c '...'`.
- Works across concurrent ephemeral (`--no-keep`) VMs without re-login.

### 9. `agy` CLI Headless Settings (`~/.gemini/antigravity-cli/settings.json`)
- `"colorScheme": "solarized dark"` — must use a **space**, not a hyphen (`solarized-dark` triggers the onboarding theme picker).
- `"enableTerminalSandbox": false` — disables `agy`'s nested Landlock sandbox, which otherwise fails inside OpenShell's Landlock boundary with `fork/exec /usr/local/bin/agy: operation not permitted`.
- `"trustedWorkspaces"` must include `"/workspace/project"`.

### 10. `gh` + `git` Auth via `--env-from GH_TOKEN`
- Never pass tokens via `--env GH_TOKEN=...` (exposes secrets in argv / `ps`).
- Wrappers resolve the token on the host in priority order:
  1. Exported `GH_TOKEN` / `GITHUB_TOKEN`
  2. Host keychain (`service=penguintech-openshell`, `account=GITHUB_TOKEN`) or `0600 ~/.config/openshell/keys.env` (recommended if you want a lower-privilege sandbox PAT)
  3. Fallback: `gh auth token` from host `gh` keyring
- Injected via `export GH_TOKEN=...` + `--env-from GH_TOKEN`. Works for both `gh` CLI and `git fetch`/`git push` via `!gh auth git-credential`.

### 11. Orca IDE SQLite Integration (`setup-orca.sh`)
- Orca already supports `settings.agentCmdOverrides` in `~/.config/orca/profiles/local-default/profile-state.db` (`profile_state_documents`, `domain='settings'`).
- Always refuse to modify while `SingletonLock` or `orcad.lock` is active.
- Always back up the DB, update `content_hash = sha256(payload)` and `revision = revision + 1` atomically.

### 12. Building & Exporting the Rootfs Image (`make openshell-image`)
- `openshell sandbox create --from <short-name>` tries Docker Hub unless given a local rootfs tarball.
- `build-openshell-image.sh` uses `nerdctl` (requires rootless `buildkitd` running) or `docker`, stages the host `agy` binary into `/usr/local/bin/agy`, and exports `~/.local/share/openshell/agent-rootfs.tar.gz`.
- Pin the base image by SHA256 digest and avoid `:latest` tags.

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
| `agy` prompts for theme/onboarding on every launch | Wrong `$HOME` mount or `colorScheme` | Mount at `/sandbox/<dotdir>` and use `"colorScheme": "solarized dark"` (space) |
| `fatal: not a git repository: .../worktrees/...` | Worktree parent `.git` not mounted | Use updated `openshell-wrap-*` (mounts `/workspace/.git-common` + sets `GIT_DIR`/`GIT_WORK_TREE`) |
| `gh: command not found` | Stale rootfs tarball | Re-run `make openshell-image` |
| `gh auth status` not logged in | No `GH_TOKEN` injected | Ensure host `gh auth status` is logged in or set `GITHUB_TOKEN` in keychain / `keys.env` |
| `bind for 127.0.0.1:18888 failed` on re-run | SearXNG already listening | Checked via `curl -sf http://127.0.0.1:18888/` in `setup-openshell.sh` |

## Verification Commands

```bash
# Offline test suite (36 tests: 19 openshell + 6 orca + 11 safe-fetch MCP)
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
