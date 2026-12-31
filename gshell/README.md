# gshell — gVisor Agent Sandbox + Safe Read-Only Web Fetch MCP

**gshell** *(a nod to OpenShell + gVisor)* is a self-contained, VM-less userspace-kernel sandbox for running AI coding agents (**Claude Code**, **Codex**, **Antigravity / `agy`**, and **OpenCode**) with **`runsc`** (`systrap` + Gofer-isolated `--directfs=false` default + OCI mounts/masks + seccomp-bpf + rootless userns) on Linux and **`mrene/gvisor` `sentrydarwin`** (`hvf` + filesystem-confined macOS Seatbelt) on Apple Silicon macOS, paired with an HMAC-authenticated L7/TLS-SNI/SSRF egress proxy daemon (`gshelld`) and host-side **Safe Read-Only Web Fetch & SearXNG MCP** (`mcp/safe-fetch`).

## Why This Experiment Exists (`bwrap` vs. `gVisor` vs. `microVM`)

Lightweight namespace sandboxes (`bwrap`) share the host Linux kernel syscall surface directly, making them fast but vulnerable to kernel CVEs and clever namespace/proc escape paths. Full KVM/VZ microVMs (such as `openshell-driver-vm`) isolate the kernel, but impose rigid operational and resource ceilings on developer workstations. **`gshell` targets the security and ergonomics middle ground** using gVisor's memory-safe Go userspace application kernel (Sentry) paired with an air-gapped Netstack and L7/TLS-SNI/SSRF egress enforcement:

| Dimension | `bwrap` / Namespace-Only | Full microVM (`openshell-driver-vm`) | **`gshell` (`gVisor` Sentry + `gshelld`)** |
|---|---|---|---|
| **Kernel Attack Surface** | Shared host kernel (~350+ syscalls exposed directly) | Separate guest Linux kernel in VM | **Memory-safe Go userspace kernel** (Sentry intercepts syscalls; host sees narrow seccomp surface) |
| **Startup Latency** | `< 20 ms` | Multi-second microVM + gateway boot & virtio setup | **`< 80 ms`** Sentry startup (Gofer default `--directfs=false` + memory overlay; `directfs: true` opt-in) |
| **Memory Overhead** | `~5 MB` | **4–8 GiB static VM RAM reservation** per sandbox (exhausts RAM in multi-agent swarms) | **`0 MB` idle**, **`~25–60 MB` pay-as-you-go** userspace RSS per sandbox |
| **Host Mount Ceiling** | Arbitrary mounts | **Hard 3-bind-mount limit** (breaks multi-repo / git worktree + `.agents` workflows) | **Arbitrary `ro`/`rw` mounts** in `runsc` and `sentrydarwin` |
| **Nested Sandboxes (`CLONE_NEWUSER`)** | Fragile / blocked under `NoNewPrivs` | **`NoNewPrivs`/seccomp blocks `CLONE_NEWUSER`** (breaks nested `bwrap`, `agy` Auto mode, Claude Science) | **Emulated in userspace Sentry** (`allow_userns: true` drops guest to `1000:1000` inside virtual userns; Linux `runsc` enables Landlock ABI v3 via `--landlock=enabled`) |
| **Tooling Provisioning** | Host packages / ad-hoc scripts | Monolithic container image rebuild per tool change | **Declarative `tools.yaml` manifest** (digest-pinned Ubuntu 24.04 + SHA256 binaries + host overlays) |
| **Egress Enforcement** | None (shares host network unless unshared) | Gateway proxy in VM path | **Air-gapped Netstack + `gshelld`**: per-sandbox HMAC-SHA256 `CONNECT`, TLS ClientHello SNI check, SSRF guard, `/proc` binary attribution |

## Quick Start

```bash
cd gshell
make build            # Compile release binaries (gshell, gshelld, gshell-guest)
make install          # Drop-in install to ~/.local/bin (+ wrappers, g{claude,codex,agy,opencode} symlinks, missing default configs)
make setup            # Install pinned gVisor (runsc/sentrydarwin), daemon service, SearXNG, wrappers, g<agent> shims/aliases & rootfs
make update           # One-command post-update refresh: setup, AppArmor check, live checks (claude,codex,agy), and Orca wiring
make test             # Run Rust unit tests, script tests, Orca tests, and safe-fetch / http-bridge MCP tests
make smoke-test       # Run full end-to-end smoke test with ephemeral OTLP sink + gshelld + gshell-guest
make live-test LIVE_TEST_ARGS="--prefix /tmp/gshell-try --refresh"  # Verify live host sandbox (userns, bwrap, Landlock, egress deny)
```

On **Ubuntu 24.04+** (where `kernel.apparmor_restrict_unprivileged_userns=1`), install the targeted AppArmor 4.0 profile once so rootless `gshell`/`runsc` can enter user namespaces without lowering host-wide hardening:

```bash
sudo scripts/install-apparmor-ubuntu.sh --install-dir ~/.local/bin
```

Optional Orca IDE integration (run with Orca IDE closed; switch specific providers with `ORCA_ARGS`):

```bash
make orca ORCA_ARGS="--agents claude,codex,agy --force"
```

Orca plugin install (`make orca-plugin`, also run by `make setup` and `make update`): validates and installs the bundled cross-platform `integrations/orca-plugin` (`linux/amd64|arm64` via `systemd --user`, `macos/arm64` via `launchd`, and `windows/amd64|arm64` via `gwshell.exe` + WSL2 — installed on Windows with `gvisor-windows-sandbox\scripts\setup-orca-plugin.ps1`). The install never auto-approves. If Orca asks for approval, it prints the exact command to run yourself. Setup skips the plugin step with `--skip-orca-plugin`, and skips it when Orca is not running in the `make update` path.

The plugin adds a **gVisor Sandboxes** panel to Orca with a **Worktree** section showing the focused worktree's open tabs and their gVisor name/ID, status, version, features, and native-chat/unlinked worktree sandboxes, plus a **Clean up exited/stopped** button (and **gVisor Sandboxes: Clean Up Exited/Stopped Sandboxes** command). It offers Restart only when the sandbox matches exactly one Orca session and the agent's command override is its `gshell-wrap-*` wrapper; otherwise it offers Stop. After a restart or Start fresh it waits for a new sandbox and closes the terminal if none appears.

Daemon service control (Linux, `systemd --user`): `make service-start`, `make service-stop`, `make service-restart`, `make service-status`. Stopping or restarting the service cuts network access for running sandboxes, so the target warns how many are running and they must be restarted afterwards. To keep the daemon running without a login session, optionally run `loginctl enable-linger $USER`.

After `make install` or `make setup`, launch sandboxes directly from any shell with `gclaude`, `gcodex`, `gagy`, or `gopencode` (symlinks in `~/.local/bin/` pointing to `gshell-wrap-<agent>`, plus matching `g<agent>` and `gs-<agent>` shell aliases; `make hermes` adds `ghermes` / `gshell-wrap-hermes`). Wrappers enable `--mirror-workdir` by default (set `GSHELL_MIRROR_WORKDIR=0` to mount strictly at `/workspace`) and auto-mount Orca `chat-scratch/*` directories passed via `--add-dir`. `gshell-wrap-agy` defaults to `--no-server` for clean per-sandbox isolation (set `GSHELL_AGY_SHARED_SERVER=1` or pass `--server`/`server` to opt out).

Full pre-commit gate (11 ordered checks with summary log):

```bash
make pre-commit
```

## Architecture & Workspace Layout

- **`crates/gshell-core/`** — Shared Rust library (`rustc 1.75` compatible, zero external crypto crates):
  - `agent.rs`: Canonical per-agent profiles (`claude`, `codex`, `agy`, `opencode`), dot-dir mappings, minimal keychain keys, `/opt/gshell-agent` staged binary paths, legacy deny masks, and policy/credential scoping predicates.
  - `host_rootfs.rs`: Zero-overlay Linux host-proxied rootfs planner and skeleton materializer (`gvisor.rootfs_mode: auto|host|image`, kill-switch `gshell.disable-host-rootfs`); exposes `/usr`, usr-merge symlinks, curated non-secret `/etc` entries, safe read-only user tool directories, synthetic `/etc/{passwd,group,hosts,resolv.conf}`, and canonical host binary aliases while never proxying host secrets.
  - `yaml.rs`: YAML 1.2 block/flow parser and serializer (`line:col` diagnostics).
  - `crypto.rs`: FIPS 180-4 SHA-256, RFC 2104 HMAC-SHA256, constant-time comparison, `/dev/urandom` 256-bit capability tokens.
  - `flags.rs`: Fail-closed PostHog opt-out kill-switches (`gshell.disable-sni-check`, `gshell.disable-binary-check`, `gshell.disable-seatbelt`, `gshell.disable-landlock`, `gshell.disable-guest-landlock`, `gshell.disable-guest-userns`, `gshell.disable-host-rootfs`, `gshell.disable-vault-injection`, `gshell.disable-pty`, `gshell.disable-mcp-gateway`, `gshell.disable-git-sign`, `gshell.disable-plugins`, `gshell.disable-mcp-isolation`, `gshell.disable-persistent-sessions`, `gshell.disable-kube-proxy`, `gshell.disable-git-parent-mount`, `gshell.disable-orca-bot-bridge`, `gshell.disable-git-cred`).
  - `landlock.rs`: Cross-platform host allowlist planner and Linux raw-syscall (`ABI v1..v3`) ruleset helper; `prepare_landlock_for_linux_runsc` compiles the `--dry-run` allowlist and handles `landlock.compatibility` (`best_effort` skips pre-`runsc` Landlock due to Linux `hook_sb_mount` blocking `mount(2)`/`pivot_root(2)` with `EPERM`; `hard_requirement` fails closed).
  - `telemetry.rs`: Structured JSON `tracing` subscriber (scrubs secret/PII fields) + best-effort OTLP/HTTP JSON exporter (`/v1/logs`, `/v1/metrics`, `/v1/traces`).
- **`crates/gshelld/`** — Host daemon listening on a `0700` control UDS and per-sandbox egress UDS sockets; enforces policy allowlists, HMAC `X-GShell-Signature`, TLS ClientHello SNI match, SSRF blocking, and Linux `/proc` binary attribution.
- **`crates/gshell/`** — User CLI (`run`, `run --dry-run`, `policy lint`, `tools verify`, `tools list`, `rootfs build`, `ps`, `stop`, `logs`, `clean`, `upgrade`, `session`, `plugin`, `harness`, `mcp`, `kube`, `daemon start|stop|status|reload`, `doctor`, `healthcheck`), including interactive Linux PTY console-socket relay (`tty.rs`, `SIGWINCH`/`TIOCSWINSZ` sync, kill-switch `gshell.disable-pty`).
- **`crates/gshell-guest/`** — In-sandbox PID-1 init and loopback HTTP `CONNECT` bridge (`--bridge-only`) reading `GSHELL_HMAC_SECRET` from env, forwarding authenticated tunnels over `egress_uds`, forwarding `SIGWINCH` and job-control signals to the child process group (with `tcsetpgrp` foreground handoff so wrapped agents like `dbus-run-session` -> `claude` receive resizes), and dropping child processes to non-root `1000:1000` inside a Sentry-virtual user namespace (`GSHELL_ALLOW_USERNS=1`, `PR_SET_DUMPABLE=1`) so `bwrap` and agent inner sandboxes work while preserving `/proc` attribution.
- **`config/gshell/`**:
  - `agent-policy.yaml`: Minimal, org-neutral OpenShell Policy Schema v1 superset base (supports `openshell policy lint` parity plus `filesystem_policy.mounts`, `read_only_root`, `protect_git_hooks`, `resources`, `gvisor`, `env`, and `allow_private` rules).
  - `tools.yaml`: Minimal, org-neutral declarative rootfs manifest (`nvcr.io/nvidia/base/ubuntu:24.04` pinned by SHA256 digest, core `apt` tools, all 4 agents bundled in the singular rootfs via `npm:` / optional `host_overlays:`, and `agents: {}` with optional per-agent overlay support).
  - `profiles/penguintech/`: PenguinTech org overlay fragments (`tools.yaml` adding Rust/checkov/SHA256-pinned `hadolint`/`trivy`/`gitleaks`/`doctl`/`docker-buildx`/BuildKit wrappers/CLI overlays; `agent-policy.yaml` adding `~/.agents`, `penguintech_cloud`, and `aa_edge`).
  - `examples/`: Starter per-user override templates (`tools.local.yaml.example`, `agent-policy.local.yaml.example`).
  - `daemon.toml`: Local daemon defaults (`systrap` on Linux, `hvf` on macOS, `overlay = "memory"`, `directfs = false`, `allow_userns = true`).
  - `searxng-settings.yml`: Loopback-only SearXNG config (`127.0.0.1:18888`, DuckDuckGo + Wikipedia JSON API).
- **`mcp/safe-fetch/`** — Host-side MCP `2025-03-26` stdio server (`safe_fetch`, `check_url_safety`, `safe_search`, `safe_exec`, plus optional opt-in `docker_*` tools) bridged into sandboxes over encrypted `GSHELL_ENC_V1` channels (mutual HMAC + ChaCha20-Poly1305, `ChannelPurpose::McpSafeFetch` / `/run/gshell/mcp.sock`, `gshell-guest --mcp-stdio`, `GSHELL_MCP_LOCAL_ADDR` forwarding in `gshell-safe-fetch-mcp`, scrubbed env with `GSHELL_SAFE_FETCH_DISABLE_RUN=1`), auto-registered in ephemeral Claude seeds and via `setup-gshell.sh` for all 4 agents (`--skip-mcp` to opt out), with `gshell doctor` SearXNG/MCP checks, `host.gshell.internal:18888` / `127.0.0.1:18888` SearXNG, CGNAT + IPv4-mapped IPv6 SSRF blocking, Spamhaus/SURBL DNSBL, Cloudflare Malware DoH (`1.1.1.2`), URLhaus, prompt-injection redaction, `hook-enforce-safe-fetch.sh`, and 196 `unittest` cases.
- **`mcp/http-bridge/`** — Pure-stdlib host-side Streamable HTTP & OAuth2 MCP bridge (`gshell-mcp-bridge`) powering the multiplexed `mcp_servers:` Host MCP Gateway (`ChannelPurpose::McpGateway` / `/run/gshell/mcp-gateway.sock`, kill-switch `gshell.disable-mcp-gateway`). Supports remote hosted HTTP (default: official GitHub MCP at `https://api.githubcopilot.com/mcp/` via host `gh auth token` or RFC 8628 device flow `gshell-mcp-bridge --login github`, plus Google Workspace MCPs via `google_oauth2` / `oauth2_pkce` / `gcloud` ADC), local host HTTP (`allow_private: true`), and local host `stdio` MCPs with zero tokens entering the sandbox, redirect auth stripping, token scrubbing (`[REDACTED_MCP_TOKEN]`), and 17 `unittest` cases.
- **`scripts/`** — `setup-gshell.sh`, `build-gshell-rootfs.sh`, `gshell-keychain-env.sh`, `install-apparmor-ubuntu.sh`, `verify-tools-digests.sh`, `package-gshell.sh`, `setup-orca.sh`, `check-no-stubs.sh`.
- **`test/`** — `smoke-test.sh` (end-to-end release-binary + OTLP telemetry gate), `live-sandbox-test.sh` (host live sandbox verification: `1000:1000` userns, `bwrap`, Landlock ABI v3, agent isolation, egress deny), and offline script/Orca tests.
- **`skills/`** — `gshell/SKILL.md`, `safe-docker/SKILL.md`, and `safe-web-fetch/SKILL.md`.

## Layered Org & User Customization

`config/gshell/tools.yaml` and `config/gshell/agent-policy.yaml` ship as minimal, org-neutral bases. Layer organization and per-user fragments without editing the base files:

1. Org defaults: `/etc/gshell/{tools,agent-policy}.yaml` (override dir via `GSHELL_ORG_CONFIG_DIR`)
2. Org drop-ins: `/etc/gshell/{tools,policy}.d/*.yaml` (sorted lexicographically)
3. User drop-ins: `~/.config/gshell/{tools,policy}.d/*.yaml` (populated by `setup-gshell.sh --profile penguintech`)
4. User local overrides: `~/.config/gshell/{tools,agent-policy}.local.yaml`
5. Env/CLI overrides: `GSHELL_TOOLS_OVERLAYS` / `GSHELL_POLICY_OVERLAYS` and repeatable `--overlay <path>` (or `--no-overlays` to disable auto-discovery)

`filesystem_policy.deny` is **additive-only** (`remove_deny` is rejected loudly so lower-trust overlays cannot strip inherited deny masks).

### Rust Toolchains (rustup, host-proxied mode)

When the agent policy allows `cargo`, every executable `~/.rustup/toolchains/*/bin/cargo` under the bound `~/.rustup` is recorded as a binary alias, so crates.io egress is attributed to rustup's toolchain binary. The guest `RUSTUP_HOME` defaults to the bound `~/.rustup`. The default is skipped when policy `env.set` or the CLI already sets `RUSTUP_HOME`, or when it is listed in `pass_through` and is set on the host. `/root/.rustup` is never aliased. Do not mount `~/.rustup` or any parent directory read-write, and do not use `$HOME` as the workdir: a sandbox that can write there could replace the trusted cargo binary. This already applies to `~/.cargo/bin`.

The toolchain must already be installed on the host, because `~/.rustup` is mounted read-only in the guest. Install it with `rustup toolchain install <version>`.

### Declarative Host MCP Gateway (`mcp_servers:`)

Add remote hosted HTTP, local host HTTP (`allow_private: true`), or local host `stdio` MCP servers in any policy overlay (`~/.config/gshell/agent-policy.local.yaml` or `policy.d/*.yaml` — see `config/gshell/examples/agent-policy.local.yaml.example`):

```yaml
mcp_servers:
  github:
    transport: http
    url: https://api.githubcopilot.com/mcp/
    auth:
      mode: github_oauth2 # uses host gh auth token or keychain (gshell-mcp-bridge --login github)
  local_docs:
    transport: http
    url: http://127.0.0.1:18999/mcp
    allow_private: true
```

Static `Authorization` headers are rejected at policy lint time — credentials stay strictly on the host (`gh auth login --web`, `gshell-mcp-bridge --login [server]`, `secret-tool`/`security`, or `0600 keys.env`). Enclosing git/worktree discovery walks upward from subdirectories (stopping before `/` and `$HOME`) to mount the repo root at `/workspace`, also mounts a non-bare worktree's parent repository root at its host path by default (`--git-parent-repo <rw|ro|none>`, `GSHELL_GIT_PARENT_REPO`, or `filesystem_policy.git_parent_repo_mount`, default `rw`; kill-switch `gshell.disable-git-parent-mount`) with `.git/hooks` read-only and bounded secret-file masks (`.env`, `.env.*` excluding templates, `secrets/`, `credentials.json`, keys/certs; active nested worktree skipped), protects existing `.git/hooks` / `.git-common/hooks` directories read-only so `pre-commit` hooks execute without allowing hook tampering (falling back to `0000` masks if missing or symlinked), and routes `git commit -S` / `git tag -s` through the encrypted host-side `gshelld` git-sign proxy (`ChannelPurpose::GitSign`, auto-detecting OpenPGP and SSH from host `~/.gitconfig`, validating commit/tag payloads, audit-logging every call, and keeping all signing keys/agent sockets outside the sandbox; kill-switch `gshell.disable-git-sign`). `agent-policy.yaml` also allows `git-remote-http` / `git-remote-https` for `github` HTTPS pushes.

## Cross-Platform Plugin Marketplace (`gshell plugin` & `gshell harness`)

`gshell` ships a Claude-compatible plugin marketplace (`.gshell-plugin/marketplace.json` + 24 bundled plugins under `plugins/`) covering **MCP servers**, **sandbox config fragments**, **profiles**, **meta-suites**, and **declarative agent harnesses** (`claude`, `codex`, `agy`, `opencode`, plus `aider`, `goose`, and `hermes`).

- Every plugin declares an explicit OS × architecture `targets` matrix and matching `<os>-<arch>` `tags`. Default build targets are **`linux/amd64`, `linux/arm64`, `windows/amd64`, `windows/arm64`, and `macos/arm64`**.
- **Security gates:** remote marketplaces require immutable 40-char commit SHAs or semver tags (mutable `main`/`latest`/`HEAD` rejected), plugins cannot downgrade isolation (`directfs: true`, `enforce_tls_sni: false`, `protect_git_hooks: false`, `remove_deny`, etc.), binaries require 64-hex SHA-256 digests matching declared architectures, `.mcp.json` rejects hardcoded secrets, and `gshell.disable-plugins` acts as an opt-out kill-switch.

```bash
gshell plugin list --available --platform linux --arch amd64
gshell plugin install harness-goose harness-hermes penguin-phone-a-friend
gshell plugin build --all --out-dir dist-plugins
gshell harness list
```

### Hermes Agent Integration (`make hermes`)

Configure **Nous Research Hermes Agent** (`hermes` / `hermes-agent`) so all CLI, tool/terminal, skill, subagent, MCP, cron, and gateway operations run inside `gshell` sandboxes:

```bash
make hermes                                  # installs harness-hermes, wrappers, shims, config, MCP sync, aliases
make hermes HERMES_ARGS="--dry-run"          # preview all changes without modifying files
make hermes HERMES_ARGS="--install-service"  # also install sandboxed gateway systemd/launchd service
make hermes HERMES_ARGS="--uninstall"        # restore original launchers and remove plugin/wrappers/aliases
```

- Installs `harness-hermes` (`yaml_mcp_servers` sync for `~/.hermes/config.yaml`, `.hermes` mirrored state, OpenRouter/Nous/local LLM egress), backs up original launchers to `*.pre-gshell`, sets `terminal.backend: local` and `terminal.container_persistent: true`, creates persistent `~/.hermes/{workspace,sessions,memories,skills,cron,profiles,logs,sandbox-state/{pip,uv,npm,cache}}`, guards launches from `$HOME` or `/` into `~/.hermes/workspace`, and includes a `GSHELL_SANDBOX` recursion guard so nested calls never double-sandbox.
- On Linux, `gshell-wrap-hermes` reuses a long-lived persistent gVisor sandbox per `(profile, workspace)` via `gshell run --persist <name>` (override with `GSHELL_HERMES_SESSION=<name>`, disable with `GSHELL_HERMES_PERSISTENT=0`). Manage live sessions with:
  ```bash
  gshell session ls
  gshell session stop <name>   # or --all
  gshell session clean
  ```
- Opt-out kill-switch flag: `gshell.disable-persistent-sessions`.

## Optional Firecrawl Rendering (Opt-In)

`safe_fetch` can render JavaScript-heavy pages through a self-hosted Firecrawl deployment when a request sets `render: true`. It is off by default.

```bash
make firecrawl   # separate opt-in step; make setup never installs it
export GSHELL_SAFE_FETCH_FIRECRAWL_URL=http://127.0.0.1:18889
```

Run `make live-test-safe-fetch` on the host to test the plain route and, when the variable is set, the Firecrawl route.

Request path: agent -> `safe_fetch` MCP -> Firecrawl (self-hosted, isolated) -> egress proxy -> internet.

- Compose project `penguintech-firecrawl`. Files live under `${GSHELL_CONFIG_DIR:-~/.config/gshell}/firecrawl/`. The only published port is `127.0.0.1:18889`.
- Firecrawl's backend runs on an internal Docker network with no route out. Only the egress proxy has an edge network path, and it enforces the egress policy.
- The MCP server runs on the host or externally, not inside the Firecrawl network.
- MCP process env: `GSHELL_SAFE_FETCH_FIRECRAWL_URL` (must be `https` unless loopback) and `GSHELL_SAFE_FETCH_FIRECRAWL_API_KEY`. Set the URL in the environment that launches the MCP; the setup script prints the export line.
- On the first render, the MCP checks that Firecrawl egresses through the proxy and refuses otherwise. Firecrawl's hosted cloud does not work because it cannot be made to use the egress proxy.
- No silent fallback: if Firecrawl is unavailable or fails the check, `render: true` requests return an error. They do not fall back to a plain fetch.
- Firecrawl is AGPL-3.0 and runs as a separate, unmodified service. gshell does not link or modify it.
- Resource needs (upstream limits): `api` 8G memory, `playwright-service` 4G memory, plus redis, rabbitmq, and nuq-postgres.
- The full container stack has not yet been run end to end.

## Optional Safe Docker (Local, Opt-In)

The `safe-fetch` MCP can build and run containers for development and testing through `docker_build`, `docker_run`, `docker_exec`, `docker_logs`, `docker_stop`, and `docker_list`. It is off by default and never part of `make setup`.

```bash
make safe-docker SAFE_DOCKER_ROOT=/abs/path/to/project                  # enable; engine auto-detected
make safe-docker SAFE_DOCKER_ROOT=/abs/path/to/project SAFE_DOCKER_ENGINE=docker   # force an engine
make safe-docker SAFE_DOCKER_ROOT=/abs/path/to/project SAFE_DOCKER_ARGS=--dry-run  # show the plan only
make safe-docker-off                                                    # remove the config only
make live-test-safe-docker                                              # selftest the installed module
```

Restart the MCP (start a new Claude Code session) after enabling or disabling.

- **Local only.** Containers are reachable from the host only through loopback. Published ports bind to `127.0.0.1`.
- **Everything runs under gVisor** (`runsc`) on a rootless engine, including Dockerfile `RUN` steps. Rootful engines are never used or modified.
- **Read-only snapshot.** The build context is a read-only snapshot of the one configured project root. Secret files are excluded.
- **No internet by default.** `internet=true` opens an egress proxy that allows public addresses on ports 80 and 443 only.
- **Per-session ownership, limits, and cleanup.** Each MCP session manages only the containers it created.
- **One project root at a time**, and it is visible to all agents using the MCP.
- **Linux only for now (Ubuntu 24.04 and 26.04 targets).** macOS support is planned; the script stops on macOS with a clear message.

Prerequisites: rootless Docker or rootless containerd with nerdctl, the `runsc` runtime, cgroup v2 with `cpu`, `memory`, and `pids` delegated to your user, and `containerd-shim-runsc-v1` on the rootless containerd's PATH. `scripts/setup-safe-docker.sh` checks each prerequisite read-only, prints the exact fix for anything missing, and never runs `sudo` or changes system settings.

Limits:

- Requires rootless engine plus `runsc`. Nothing else is supported.
- No build layer cache.
- `RUN --mount` depends on kaniko.
- No Docker-in-Docker, eBPF, or privileged containers.
- No hard disk quota on writable layers.
- `internet=true` allows a container to send project contents off the machine. Treat it as an exfiltration path.
- Not yet run against a real engine. The test suite uses fake engines.

## Weekly Binary Packages

`.github/workflows/gshell-weekly-packages.yml` builds weekly pre-release packages containing only `gshell*` binaries, scripts, minimal configs, org profiles, service templates, and the scoped AppArmor 4.0 profile (`runsc` / `sentrydarwin` remain SHA256-fetched by `setup-gshell.sh`):

- **Linux `amd64` & `arm64`** (`dal2alpha` runner group): `.tar.gz`, `.deb`, `.rpm`
- **macOS `arm64` Apple Silicon** (`macos-15`): `.tar.gz`, `.pkg`
- **Checksums**: combined `SHA256SUMS` verified before publishing

Build locally with `make package` (or `scripts/package-gshell.sh`).

## CLI Reference

```bash
gshell policy lint config/gshell/agent-policy.yaml
gshell tools verify --manifest config/gshell/tools.yaml
gshell tools list --manifest config/gshell/tools.yaml
gshell rootfs build --manifest config/gshell/tools.yaml --agents claude --rootfs ~/.local/share/gshell/rootfs
gshell run --dry-run --policy config/gshell/agent-policy.yaml --agent claude --mount ~/.agents:/sandbox/.agents:ro --env CUSTOM_FLAG=1 --env-from GH_TOKEN -- /bin/true
gshell run --policy config/gshell/agent-policy.yaml --agent claude --mount /opt/ref:/mnt/ref:ro
gshell run --debug --policy config/gshell/agent-policy.yaml --agent claude  # or GSHELL_DEBUG=1 for verbose logs, systemd output & guest bridge warnings
gshell ps --json
gshell logs --sandbox <sandbox_id> --json
gshell clean --json                               # delete all exited, stopped, and dead-PID sandboxes + stale sessions (aliases: cleanup, prune; use --max-age-hours <n> for age filtering)
gshell daemon stop
```

## Security & OpenShell Parity

1. **OpenShell v1 Policy Parity**: `gshell policy lint` validates both `config/gshell/agent-policy.yaml` and `../openshell/config/openshell/agent-policy.yaml`.
2. **User-Scoped, Mutually Authenticated, Encrypted Sockets (`GSHELL_ENC_V1`)**:
   - **User Scoping**: Control (`$XDG_RUNTIME_DIR/gshell/gshelld.sock` or `/tmp/gshell-<euid>/gshelld.sock`) and egress (`egress.sock`) sockets live in owner-verified non-symlink `0700` directories with `0600` socket/key modes, and every UDS connection verifies kernel peer UID (`SO_PEERCRED` on Linux, `getpeereid` on macOS) matches `geteuid()`.
   - **Mutual Authentication**: Both `gshelld.sock` (256-bit `<sock>.key` or `GSHELL_CONTROL_TOKEN`) and `egress.sock`/TCP (per-sandbox `hmac_secret`) require a domain-separated mutual HMAC-SHA256 challenge-response handshake before accepting any command or tunnel.
   - **Stream Encryption**: All control IPC payloads and egress `CONNECT`/tunnel streams (including plaintext local HTTP) are encrypted end-to-end with RFC 8439 `AEAD_CHACHA20_POLY1305` using per-connection directional RFC 5869 `HKDF-SHA256` keys, sequence-bound AAD, and authenticated EOF markers. Plaintext requests are rejected with `407` (`encryption_required`).
3. **Air-Gapped Sandbox Egress**: Sandboxes start with `--network=none`; all outbound TCP passes through `gshell-guest` -> encrypted `egress_uds` -> `gshelld`, which verifies HMAC-SHA256 request headers (`407` on invalid/missing), policy host/port + SSRF rules (`403` on unlisted or private/metadata IPs), multi-record TLS ClientHello SNI on port `443`, IPv4-first multi-IP connect fallback (6 candidates, 5s timeout each), and binary identity via `/proc` (including host-to-guest mapped aliases in zero-overlay host mode). Non-200 proxy rejections are logged directly by `gshell-guest` with their exact `X-GShell-Reason` without entering relay.
4. **Host Login, Config & Keychain Hygiene**: `gshell run` accepts `--env KEY=VALUE` and `--env-from KEY` (rejecting reserved proxy/HMAC vars and redacting secret-like values in `--dry-run` stdout), auto-mounts existing `~/.agents` read-only at `/root/.agents`, `/sandbox/.agents`, and `<host_home>/.agents` (skipped if denied by policy, overridable by `--mount`), passes through safe terminal/TUI vars (`TERM`, `TERM_PROGRAM`, `TERM_PROGRAM_VERSION`, `COLORTERM`, `LC_CTYPE`, `COLUMNS`, `LINES`, `CLAUDE_CODE_NO_FLICKER`, `CLAUDE_CODE_FORCE_SYNC_OUTPUT`, `CLAUDE_CODE_DISABLE_MOUSE`, `CLAUDE_CODE_ALT_SCREEN_FULL_REPAINT`), seeds host `~/.claude.json` (Claude) and `~/.gitconfig` (with `safe.directory = *` and `!gh auth git-credential`) from read-only `/run/gshell/*.seed` binds onto the writable `/root` tmpfs (keeping host files untouched), mounts `~/.local/share/opencode` for OpenCode, aligns XDG paths to `xdg-{config,data,cache,state}`, pre-seeds unlocked `0600` `xdg-data/keyrings/login.keyring` for optional `dbus-run-session` + `gnome-keyring-daemon` sessions, and sets telemetry-off defaults (`DO_NOT_TRACK=1`, `DISABLE_TELEMETRY=1`, `DISABLE_ERROR_REPORTING=1`, `CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1`). `gshell-wrap-<agent>` forwards git author identity and `GH_TOKEN` via `--env-from` (never argv), while `scripts/gshell-keychain-env.sh` keeps provider API keys host-side unless explicitly passed.
5. **Layered Filesystem Isolation & Multi-Mount Confinement**:
   - **Multi-Mount (`ro`/`rw`)**: Expose multiple host paths declaratively via `filesystem_policy.mounts` (`host`, `guest`, `read_only`, `optional`) or repeatably via `--mount <host:guest[:ro|:rw]>` (with `~/` expansion and parent-first depth sorting).
   - **Guest Masking & Immutability**: Applies post-bind `deny` masks (`0000` read-only `tmpfs` for directories, empty read-only `noexec` file bind `.gshell-mask-empty` for regular files; skips symlinks and children inside already-masked dirs while retaining them in `linux.maskedPaths`), emits OCI `linux.readonlyPaths` and `linux.maskedPaths`, protects existing `.git/hooks` / `.git-common/hooks` read-only (`protect_git_hooks: true`, falling back to `0000` mask if missing or symlinked), and supports `read_only_root: true` (`--overlay2=none`).
   - **Host-Layer Defense-in-Depth**: Linux defaults to **host-proxied zero-overlay rootfs mode** (`gvisor.rootfs_mode: auto`, kill-switch `gshell.disable-host-rootfs`, `--overlay2=none`, `root.readonly: true`) using an ephemeral skeleton with synthetic `/etc/{passwd,group,hosts,resolv.conf}`, writable `/root` tmpfs, read-only Gofer binds for `/usr`, curated non-secret `/etc`, safe user tool dirs, and `/run/gshell/gshell-guest`, plus canonical host binary alias verification (`runsc --rootless` + `systrap` + guest Landlock ABI v3 `--landlock=enabled` via `gvisor.guest_landlock: true`, kill-switch `gshell.disable-guest-landlock` + Gofer-mediated I/O `--directfs=false` default; `directfs: true` opt-in + OCI mounts/masks + seccomp-bpf + rootless userns). Host secret trees (`/etc/shadow`, `/etc/sudoers`, `/etc/ssh`, `/etc/gshell`, raw `$HOME`, `~/.cargo` root credentials) are never proxied. OCI image rootfs mode remains the default on macOS `sentrydarwin` (paired with Seatbelt) and opt-in on Linux (`--rootfs-mode image` or `scripts/setup-gshell.sh --build-rootfs`). `landlock.rs` compiles the `--dry-run` host allowlist and handles `landlock.compatibility` (`best_effort` skips pre-`runsc` Landlock because Linux kernel `hook_sb_mount` blocks `mount(2)`/`pivot_root(2)` with `EPERM`, and `hard_requirement` fails closed). `tools.yaml` includes `bubblewrap` and `socat`; note upstream `google/gvisor#16779` / `#17813` affect nested `bwrap --unshare-net` (outer gVisor already isolates networking).
6. **Per-Agent Startup Isolation (`--agent <claude|codex|agy|opencode>`)**:
   - **Host-Proxied (Linux default) / Singular Bundled Rootfs (Image Mode) + Optional Staged Dir**: In host mode, the active agent is resolved from host `PATH`/safe user bin dirs (including `~/.gemini/bin/agy`, single-binary RO-proxied at `/opt/gshell-agent/bin/agy` without exposing `~/.gemini` secrets, with a synthetic `/etc/machine-id` + D-Bus session skeleton for keyring support) while unselected agents are masked across guest `PATH` (and non-shared canonical targets). In image mode, all 4 agents bundle into the singular rootfs (`/usr/local/bin/{claude,codex,agy,opencode}`) by default, and unselected agent paths and package directories are masked inside the guest (`0000` `tmpfs` for dirs, empty read-only `noexec` file bind for regular files, `linux.maskedPaths` for symlinks). Optional per-agent `agents:` staging overlays (`~/.local/share/gshell/agents/<agent>` mounted RO at `/opt/gshell-agent` with `/opt/gshell-agent/bin` prepended to `PATH`) remain supported when declared in custom overlays.
   - **Scoped Policy, Vault & Keychain**: `gshell` and `gshelld` narrow `network_policies`, `model_providers` hosts, `credentials`, and binary allowlists to the selected agent; `gshell-wrap-<agent>` passes minimal `--keys` to `gshell-keychain-env`; `setup-gshell.sh --agents <csv>` installs only the requested wrappers, aliases, and staged agent dirs.
7. **Telemetry & Fail-Closed Controls**: `gshelld` emits OpenTelemetry logs, metrics (counters, gauges, latency histograms), and spans to `$OTEL_EXPORTER_OTLP_ENDPOINT` while scrubbing secret/PII fields, and kill-switch flags (`gshell.disable-*`) default to protections enabled.

## MCP Isolation Tiers (`host` vs `os`)

Per-MCP isolation is **optional**. Omitting `isolation:` (or setting `mode: host`) leaves the MCP server fully host-accessible with only `env_clear()` + allowlist scrubbing — keeping Option 1 lightweight for remote/centralized HTTP MCPs (such as `github-mcp` and future WaddleAI centralized MCP hosting) and sibling-CLI brokers (`penguin-phone-a-friend`). `gvisor` is intentionally **not** used for MCP servers.

| Option | `isolation.mode` | Mechanism | Best for |
|---|---|---|---|
| **Option 1 (default)** | `host` | Unsandboxed host process with scrubbed env allowlist | Remote/centralized HTTP MCP bridges (`github-mcp`, future WaddleAI MCP hosting), sibling-CLI orchestrators (`phone-a-friend`) |
| **Option 2 (optional)** | `os` | Linux Landlock (`ABI v1..v4` + optional TCP port filter), macOS Seatbelt (`sandbox-exec`), Windows WSL2 Landlock | Local `stdio` MCPs (`ollama`, `gemini`, `coderag`) needing narrow `fs_ro`/`fs_rw` and port controls without gVisor overhead |

Inline JSON-RPC tool gating (`allow_tools` / `deny_tools`, where `deny_tools` takes precedence) works uniformly for both `host` and `os` MCPs across remote HTTP and local `stdio` transports, filtering `tools/list` responses and rejecting denied `tools/call` requests with JSON-RPC `-32003`.

```yaml
mcp_servers:
  phone-a-friend:
    transport: stdio
    command: ~/.claude/mcp/phone-a-friend/.venv/bin/python3
    args: [~/.claude/mcp/phone-a-friend/mcp-server.py]
    isolation:
      mode: host
  coderag:
    transport: stdio
    command: ~/.claude/mcp/coderag/run-mcp.sh
    isolation:
      mode: os
      fs_ro: [~/.claude/mcp/coderag, ~/code]
      fs_rw: [~/.coderag, ~/.cache/coderag, ~/.local/share/coderag]
      allow_loopback: true
      allow_network: false
      allow_tcp_ports: [11434]
    allow_tools: ["search_*", "find_*"]
    deny_tools: ["*_delete"]
```

Live-toggle per-MCP isolation or tool filters without restarting sandboxes:

```bash
gshell mcp list
gshell mcp isolate ollama --mode host
gshell mcp isolate ollama --mode os --fs-ro ~/code --allow-tool "ollama_*"
gshell mcp isolate ollama --reset
```

### Google-Hosted Workspace MCP Servers (`google-workspace-mcp`)

The bundled `google-workspace-mcp` plugin (and `--profile penguintech`) registers all 10 official Google-hosted Streamable HTTP Workspace MCP endpoints under Option 1 (`isolation.mode: host`, `auth.mode: google_oauth2`, shared `secret_key: GOOGLE_WORKSPACE_OAUTH_TOKEN`):

| Server | Endpoint |
|---|---|
| `google-gmail` | `https://gmailmcp.googleapis.com/mcp/v1` |
| `google-chat` | `https://chatmcp.googleapis.com/mcp/v1` |
| `google-calendar` | `https://calendarmcp.googleapis.com/mcp/v1` |
| `google-drive` | `https://drivemcp.googleapis.com/mcp/v1` |
| `google-docs` | `https://docsmcp.googleapis.com/mcp/v1` |
| `google-sheets` | `https://sheetsmcp.googleapis.com/mcp/v1` |
| `google-slides` | `https://slidesmcp.googleapis.com/mcp/v1` |
| `google-tasks` | `https://tasksmcp.googleapis.com/mcp/v1` |
| `google-people` | `https://people.googleapis.com/mcp/v1` |
| `google-workspace-search` | `https://workspacemcp.googleapis.com/mcp/v1` |

The org-neutral base `config/gshell/agent-policy.yaml` includes `network_policies.google_workspace_mcp` egress rules and declares all 10 servers with `enabled: false`; enable individually (`gshell mcp enable google-gmail`), install the bundle (`gshell plugin install google-workspace-mcp`), or use `--profile penguintech` (`enabled: true`).

Authenticate strictly on the host (never put `client_secret` in YAML or inside sandboxes):

```bash
# Option A: RFC 7636 PKCE loopback OAuth2 flow (uses AI-agent OAuth client from env or 0600 keys.env)
export GSHELL_GOOGLE_OAUTH_CLIENT_ID="<your-client-id>"
# Optional: store GSHELL_GOOGLE_OAUTH_CLIENT_SECRET in host keychain or ~/.config/gshell/keys.env (0600)
export GSHELL_GOOGLE_QUOTA_PROJECT="<your-gcp-project-id>"   # sent via x-goog-user-project
gshell-mcp-bridge --login google-workspace

# Option B: gcloud Application Default Credentials (when no client_id is configured)
gshell-mcp-bridge --login google-workspace   # runs gcloud auth application-default login --scopes=...

# Check auth status without exposing tokens
gshell-mcp-bridge --server google-gmail --status
```

- Set `GSHELL_GOOGLE_MCP_SELF_MODE=1` on the host if your client lacks interactive form elicitation (rewrites `/mcp/v1` to `/mcp/v1self`).
- Generic `auth.mode: oauth2_pkce` is also supported for any HTTPS MCP server using Authorization Code + PKCE (`S256`) loopback login.

### Host-Side Kubernetes API Proxy (`gshell kube`)

`.kube` stays blocked from direct sandbox bind-mounts so cluster private keys, tokens, and `exec:` credential plugins never enter gVisor. Instead, `gshelld` runs a per-sandbox encrypted `GSHELL_ENC_V1` proxy (`ChannelPurpose::KubeProxy`) backed by a lazily spawned host-only `gshell-kube-proxy` worker (`<state_dir>/kube-internal/<sandbox_id>/`, never mounted into sandboxes) and seeds a credential-free `<guest_home>/.kube/config` (`0600`) with only non-denied contexts.

- **Context access precedence:** `!kubernetes.enabled` → `deny`; exact context name → rule; ASCII case-insensitive `*`/`?` globs → most restrictive wins (`deny > read_only > read_write`); fallback → `default_access` (`deny`).
- **Default policy (`config/gshell/agent-policy.yaml`):** `local*`, `*prealpha*`, `*alpha*`, `*beta*`, `minikube`, `kind-*`, `docker-desktop`, `colima`, `microk8s` = `read_write`; `*gamma*`, `*prod*`, `do-*` = `read_only` (safe `GET`/`HEAD`/`OPTIONS` only; blocks upgrades, `/exec`, `/attach`, `/portforward`, `/proxy`, `/eviction`, `/scale`, `/token`, etc.); everything else = `deny`.
- **PenguinTech profile (`profiles/penguintech` / `profile-penguintech`):** Explicitly allows exact contexts `ric1-beta`, `do-ric1-beta`, and `do-ric1-ric1-beta` (`read_write`) so they override `do-*` even with `kubernetes-nonprod-only` enabled, while keeping `do-ric1-gamma`, `do-ric1-prod`, and unclassified `do-*` restricted.
- **Live hot-reload, kubeconfig sync & hardening:** Always strips client `Authorization`/`Proxy-Authorization`/`Impersonate-*` headers, supports `exec:` plugins and `101 Switching Protocols` on `read_write`, rejects `..` traversal and metadata IPs, and emits non-secret JSON audit events to `gshelld`. Running sandboxes mount a separate read-only `/run/gshell/kube-seed` directory (strictly outside host-only `kube-internal/<id>/`); `gshell-guest` watches `kubeconfig.seed` and atomically refreshes `<guest_home>/.kube/config` on live reload with zero sandbox restart. Optional `deny_secrets_on_readonly: true` also blocks `/secrets` on `read_only` contexts. Kill-switch: `gshell.disable-kube-proxy`.

```bash
gshell kube list                              # inspect effective access per host context
gshell kube deny '*gamma*'                    # block gamma live (writes 90-kube-overrides.yaml + reloads gshelld)
gshell kube deny '*prod*'
gshell kube readonly '*beta*'
gshell kube allow dal2alpha
gshell kube allow do-ric1-beta                # exact name overrides do-* globs (CLI warns if a glob is shadowed)
gshell kube reset                             # remove 90-kube-overrides.yaml and reload
gshell plugin install kubernetes-nonprod-only # deny *gamma*, *prod*, do-* as a reusable bundle
```

### Upgrading & Reloading Live Sandboxes

- **Live policy & kubeconfig reload (zero downtime):** Run `gshell daemon reload` (or click **Reload policy** in Orca's gVisor Sandboxes panel) to hot-swap `daemon.toml`, egress policies, MCP gateway servers, kube-proxy `policy.json`, and live `/run/gshell/kube-seed/kubeconfig.seed` across all running sandboxes without stopping them.
- **Upgrading running sandboxes to new `gshell-guest` features:** `gshell ps` flags running sandboxes whose launch `gshell-guest` SHA-256 fingerprint differs from the installed binary (`*` in table output, `outdated: true` in `--json`), and Orca shows an `outdated` badge plus an **Upgrade outdated** button that stops and resumes only resumable Orca-linked sessions (leaving unlinked sandboxes untouched).

```bash
gshell daemon reload                          # live hot-swap policy + kubeconfig seeds
gshell upgrade --dry-run                      # inspect outdated sandboxes and recommended actions
gshell upgrade --restart-sessions             # reload live + restart outdated persistent sessions
gshell upgrade --stop-standalone              # reload live + stop outdated standalone sandboxes (prints resume cmds)
gshell session restart --outdated             # tear down outdated persistent containers; next command boots fresh
```

### Host-Side Orca Bot Bridge (Bot Sessions Only)

Standard interactive sessions never activate this bridge or see host Orca daemon sockets. Only Orca **bot sessions** (`--orca-bot`, `ORCA_BOT_TOOLS_TOKEN`, or shared-process `orca-sessions/<id>.json` files with `"orcaBot": "1" | true`) opt in:

- **Allowlisted runtime RPC proxy (`ChannelPurpose::OrcaBotRpc`):** Exposes a `0600` guest Unix socket inside a `0700` dir backed by `gshelld`. Injects the real host `authToken` from `orca-runtime.json` on the host, forwards keepalives and live-reloaded policy decisions, normalizes `_meta.runtimeId` across host Orca restarts, and keeps host-escape RPCs blocked (`terminal.*`, `computer.*`, `plugin.*`, `account.*`, `worktree.*`, `repo.*`, `project.*`, `host.*`, `environment.*`, `agent.*`, `orchestration.*`, `settings.*`, `emulator.*`, `browser.*`, `vm.*`, `mcpServers.connect`).
- **Host-executed bot MCP bridge (`ChannelPurpose::OrcaBotMcp`):** The guest `orca` trampoline routes `orca mcp connect` and `orca mcp exec` over `GSHELL_ENC_V1` so `gshelld` runs the real host `orca-ide mcp connect|exec` with `ORCA_CLI_HANDOFF` and host-only tokens (`ORCA_BOT_TOOLS_TOKEN`, `ORCA_MCP_TOKEN`, `ORCA_AGENT_SESSION_TOOL_TOKEN` stay off the guest).
- **Bot-only mounts & policy:** Wrappers mount `--mcp-config`, `--settings`, `--system-prompt-file`, `--append-system-prompt-file`, bot-scoped injected config/plugin dirs, and `${_orca_cfg}/skills` read-only (never bare `${_orca_cfg}` or `bots/`). Configure via `orca_bot:` in `agent-policy.yaml` (live hot-swapped via `gshell daemon reload`; plugins cannot allow `"*"` or host-escape prefixes). Kill-switch: `gshell.disable-orca-bot-bridge` (defaults ON when unseen or offline).

### Host-Side Git Credential Proxy

Like `git_sign` (GPG/SSH commit signing on `0x05`), `gshelld` runs a per-sandbox encrypted HTTPS **git credential proxy** (`ChannelPurpose::GitCred`, `0x09`) wired into the sandbox `.gitconfig` as `/run/gshell/gshell-git-cred` (overriding both `[credential]` and host-specific `[credential "<url>"]` entries).

- **Survives mid-session token refreshes:** Each `git fetch`/`pull`/`push` fetches fresh host credentials on demand — checking `GSHELL_GITHUB_MCP_TOKEN`, host keychain `GITHUB_OAUTH_TOKEN`, `0600` `<config_dir>/oauth-tokens/github.json` (unexpired), live `gh auth token --hostname github.com` (with stale env tokens stripped), keychain/env `GITHUB_TOKEN`/`GH_TOKEN`, or `GIT_CREDENTIAL_<HOST_UPPER_SNAKE>` for other allowlisted hosts (plus optional `allow_host_git_credential_fill: true` outside plugins).
- **HTTPS-only & read-only:** Allows only `action: "get"` over `protocol: "https"` for hosts matching `git_credentials.allow_hosts` (defaults to `github.com` and `gist.github.com`; deny wins; bare `"*"` and `allow_host_git_credential_fill: true` are rejected in plugins). `store`/`erase` are no-ops; audit logs never record token values.
- **No static `GH_TOKEN` in guest env by default:** Wrappers no longer forward `GH_TOKEN` unless you explicitly opt in with `GSHELL_FORWARD_GH_TOKEN=1`. Configure via `git_credentials:` in `agent-policy.yaml` (hot-reloaded via `gshell daemon reload`). Kill-switch: `gshell.disable-git-cred` (defaults ON when unseen or offline).

Kill-switch: `gshell.disable-mcp-isolation` (defaults ON when unseen or offline).
