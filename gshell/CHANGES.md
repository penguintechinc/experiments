# gshell (gVisor Agent Sandbox) — Changelog

## Table of Contents

- [Unreleased — Playwright Plugin, Browser Egress Policy & Daemon Update Fixes](#unreleased--playwright-plugin-browser-egress-policy--daemon-update-fixes)
- [Unreleased — Host-Side Git Credential Proxy, Worktree Parent Mount & Orca Bot Bridge](#unreleased--host-side-git-credential-proxy-worktree-parent-mount--orca-bot-bridge)
- [Unreleased — Kube Proxy, Google Workspace MCP, Persistent Hermes & Plugin Marketplace](#unreleased--kube-proxy-google-workspace-mcp-persistent-hermes--plugin-marketplace)
- [Unreleased — Rustup Host-Proxied Mode](#unreleased--rustup-host-proxied-mode)
- [Unreleased — Orca Plugin Install and Service Targets](#unreleased--orca-plugin-install-and-service-targets)
- [Unreleased — Optional Safe Docker (Linux, Local Only)](#unreleased--optional-safe-docker-linux-local-only)
- [Unreleased — Optional Firecrawl Rendering](#unreleased--optional-firecrawl-rendering)
- [v0.1.0 — Initial gVisor Sandbox & Safe-Fetch MCP Implementation](#v010--initial-gvisor-sandbox--safe-fetch-mcp-implementation)

## Unreleased — Playwright Plugin, Browser Egress Policy & Daemon Update Fixes

- **Bundled `playwright` plugin (`plugins/playwright/`, 25 total bundled plugins)**: adds Playwright (`pip` + `npm`), `@playwright/mcp` (`--browser chromium --headless --no-sandbox` under `os` isolation restricted to loopback dev ports `3000, 4173, 5173, 8000, 8080, 8888`), Ubuntu 24.04 Chromium runtime `apt` dependencies, `/usr/local/bin/playwright-install-browser` (defaulting to `chromium-headless-shell`), `/usr/local/bin/chromium` (passing `--no-sandbox` inside `GSHELL_SANDBOX=1`), an optional read-only mount of `~/.cache/ms-playwright` → `/opt/ms-playwright`, and installer CDN rules (`cdn.playwright.dev`, `playwright*.azureedge.net`, `storage.googleapis.com`, `playwright.download.prss.microsoft.com`).
- **Dedicated `playwright:` browser egress policy (`policy.rs`, `layering.rs`)**: adds `PlaywrightPolicy` (`enabled`, `allow_cidrs`, `allow_fqdns`, `allow_ports`, `deny_cidrs`, `binaries`) plus IPv4/IPv6 CIDR matching across `network_policies` and `playwright:`. Browser binaries (`chrome`, `chrome-headless-shell`, `chromium`, `firefox`, `WebKit*`, `/ms-playwright/*`) are evaluated exclusively against `playwright:` (`deny_cidrs` always wins) without falling through to general `network_policies`.
- **Inode-preserving binary installs (`scripts/setup-gshell.sh`)**: `atomic_install()` skips replacing unchanged binaries via `cmp -s` so running `gshelld` does not become `(deleted)`, and `setup_service_linux()` restarts `penguintech-gshelld.service` whenever `gshell doctor` reports `WARN: running gshelld`.

## Unreleased — Host-Side Git Credential Proxy, Worktree Parent Mount & Orca Bot Bridge

- **Host-side HTTPS git credential proxy (`ChannelPurpose::GitCred`, `0x09`)**: wires `/run/gshell/gshell-git-cred` into the sandbox `.gitconfig` so `git fetch`/`pull`/`push` fetch fresh host credentials on demand (surviving mid-session token refreshes across `GSHELL_GITHUB_MCP_TOKEN`, host keychain, `oauth-tokens/github.json`, `gh auth token`, `GITHUB_TOKEN`/`GH_TOKEN`, and `GIT_CREDENTIAL_*`). Restricts requests to HTTPS `action: "get"` for `git_credentials.allow_hosts` (defaults to `github.com` and `gist.github.com`), rejects bare `"*"` / `allow_host_git_credential_fill: true` in plugins, stops forwarding static `GH_TOKEN` in wrappers by default (`GSHELL_FORWARD_GH_TOKEN=1` to opt in), and adds kill-switch `gshell.disable-git-cred`.
- **Worktree parent git repo mount (`--git-parent-repo <rw|ro|none>`)**: mounts a non-bare worktree's parent repository root at its host path by default (`GSHELL_GIT_PARENT_REPO`, `filesystem_policy.git_parent_repo_mount`, default `rw`), keeping `.git/hooks` read-only and applying bounded secret-file masks (`.env`, `.env.*` excluding templates, `secrets/`, `credentials.json`, keys/certs; active nested worktree skipped). Kill-switch: `gshell.disable-git-parent-mount`.
- **Host-side Orca Bot Bridge (bot sessions only)**: adds encrypted `OrcaBotRpc` (`0x07`) allowlisted runtime RPC proxy (injecting host `authToken`, normalizing `_meta.runtimeId`, blocking host-escape prefixes) and `OrcaBotMcp` (`0x08`) host-executed `orca mcp connect|exec` bridge for `--orca-bot` / `ORCA_BOT_TOOLS_TOKEN` / `"orcaBot"` sessions, configured via `orca_bot:` in `agent-policy.yaml` with `0600` tmpfs secret staging and kill-switch `gshell.disable-orca-bot-bridge`.
- **Live policy reload, kubeconfig hot-sync & outdated-sandbox upgrades**: adds `gshell daemon reload` (live hot-swap of `daemon.toml`, egress policies, `mcp_servers`, `orca_bot`, `git_credentials`, `kube-proxy` `policy.json`, and `/run/gshell/kube-seed/kubeconfig.seed` watched by `gshell-guest` `KubeSeedWatcher`), `gshell ps` outdated-sandbox detection (`*` / `outdated: true`), `gshell upgrade` (`--dry-run`, `--restart-sessions`, `--stop-standalone`), `gshell session restart --outdated`, and Orca panel **Reload policy** / `outdated` / **Upgrade outdated** controls.
- **Exited/stopped cleanup defaults & Orca Worktree panel**: `gshell clean` (`cleanup`, `prune`) now deletes all exited, stopped, and dead-PID sandboxes plus stale sessions by default (`--max-age-hours` optional); Orca's **gVisor Sandboxes** panel adds a **Worktree** section showing the focused worktree's open tabs, native-chat/unlinked sandboxes, and a **Clean up exited/stopped** button/command.

## Unreleased — Kube Proxy, Google Workspace MCP, Persistent Hermes & Plugin Marketplace

- **Rename to `gshell`**: renamed the experiment directory from `gvisor-sandbox` to `gshell`.
- **Host-side Kubernetes API proxy (`gshell kube`)**: keeps raw `.kube` blocked from sandbox mounts while running a per-sandbox encrypted `ChannelPurpose::KubeProxy` worker (`gshell-kube-proxy`) with credential-free `<guest_home>/.kube/config` (`0600`) and live context rules (`gshell kube list|allow|readonly|deny|reset`, `kubernetes-nonprod-only` plugin, explicit `ric1-beta` / `do-ric1-beta` / `do-ric1-ric1-beta` `read_write` allow in `profiles/penguintech`, and kill-switch `gshell.disable-kube-proxy`).
- **Google Workspace MCP (`google-workspace-mcp`)**: registers all 10 official Google-hosted Streamable HTTP Workspace MCP endpoints (`google-gmail`, `google-chat`, `google-calendar`, `google-drive`, `google-docs`, `google-sheets`, `google-slides`, `google-tasks`, `google-people`, `google-workspace-search`) with `google_oauth2` / `oauth2_pkce` / `gcloud` ADC login (`gshell-mcp-bridge --login google-workspace`) and `GSHELL_GOOGLE_MCP_SELF_MODE=1`.
- **Persistent Hermes integration (`make hermes`, `gshell session`)**: installs `harness-hermes`, persistent `~/.hermes/*` state, and `gshell-wrap-hermes` using `gshell run --persist <name>` on Linux (`gshell session ls|stop|clean`, kill-switch `gshell.disable-persistent-sessions`).
- **Cross-platform plugin marketplace & MCP isolation (`gshell plugin`, `gshell harness`, `gshell mcp isolate`)**: adds `.gshell-plugin/marketplace.json` with 24 bundled plugins across `linux/amd64|arm64`, `windows/amd64|arm64`, and `macos/arm64`, dynamic harnesses (`aider`, `goose`, `hermes`), optional per-MCP isolation (`host` vs `os` Landlock/Seatbelt), and inline JSON-RPC `allow_tools`/`deny_tools` filtering (kill-switches `gshell.disable-plugins`, `gshell.disable-mcp-isolation`).

## Unreleased — Rustup Host-Proxied Mode

- **rustup cargo reaches crates.io**: `plan_host_rootfs` records every executable `~/.rustup/toolchains/*/bin/cargo` under the bound `~/.rustup` as a binary alias when policy allows `cargo`. Symlinks are followed only when their target is also bound. `/root` and writable prefixes are still refused.
- **Guest `RUSTUP_HOME`**: defaults to the bound `~/.rustup`. The default is skipped when policy `env.set` or the CLI already sets it, or when it is in `pass_through` and set on the host.
- **Tests**: alias planning and refusal cases, the egress test in `policy.rs`, and the `RUSTUP_HOME` default and pass-through rules.

## Unreleased — Orca Plugin Install and Service Targets

- **Orca plugin (`integrations/orca-plugin`)**: a panel, status bar item and commands to watch, stop, restart and start fresh gshell sandboxes, and to control `penguintech-gshelld.service`. A restart or launch that produces no new sandbox closes its terminal. It asks for `terminal:send` and `workspace:write` in addition to the read and launch capabilities. `make test-orca-plugin` runs its tests (Node 20+).
- **Orca plugin installer (`scripts/setup-orca-plugin.sh`, `make orca-plugin`)**: validates and installs `integrations/orca-plugin` through the Orca CLI. It never passes `--approve`. When Orca requires approval (exit 3), it prints Orca's output and the command to run yourself. `--skip-if-not-running` skips the install when Orca is closed or unreachable. `--dry-run` prints the commands without running them. Bare `orca` on PATH is used only on macOS.
- **Setup and update**: `make setup` runs the plugin step after the daemon setup (`--skip-orca-plugin` opts out). `make update` runs it with `--skip-if-not-running` and reports any skipped step at the end.
- **Live sandbox warning**: before the daemon service is restarted on Linux, `setup-gshell.sh` runs `scripts/warn-running-sandboxes.sh`. Running sandboxes lose network access on restart and must be restarted afterwards.
- **Service targets (`make service-start|stop|restart|status`)**: Linux `systemd --user` control for `penguintech-gshelld.service`. `service-stop` and `service-restart` print the running-sandbox warning first.
- **Tests**: `test/test-gshell-scripts.sh` adds offline checks for the plugin installer, the warning helper, the service setup path, dry-run output, and Makefile targets. Each check uses fake CLIs and an isolated PATH.

## Unreleased — Optional Safe Docker (Linux, Local Only)

- **Safe Docker module (`mcp/safe-fetch/safe_docker.py`)**: `docker_build`, `docker_run`, `docker_exec`, `docker_logs`, `docker_stop`, and `docker_list` tools in the safe-fetch MCP. Installed as `gshell_safe_docker.py`. Containers run under gVisor (`runsc`) on a rootless engine. The build context is a read-only snapshot of one project root with secret files excluded. Internet access is off unless `internet=true`, which uses an egress proxy (public addresses, ports 80/443). Published ports bind to loopback only.
- **Setup (`make safe-docker SAFE_DOCKER_ROOT=/abs/path`)**: separate opt-in target, never run by `make setup`. Auto-detects a qualifying rootless docker or nerdctl engine, pins the base images, runs a selftest, and writes `~/.config/gshell/safe-docker.json` only on success. `SAFE_DOCKER_ENGINE`, `SAFE_DOCKER_ARGS=--dry-run`, `make safe-docker-off`, and `make live-test-safe-docker` are also available.
- **Prerequisite diagnostics**: read-only checks for AppArmor userns restriction (exact rootlesskit path profile), cgroup v2 and controller delegation, and the `containerd-shim-runsc-v1` fetch and PATH. Each failure prints a fix; nothing runs `sudo` or changes system settings.
- **Tests (`test/test-safe-docker-setup.sh`)**: 47 offline checks with fake engines and fake system files. Added to `make test` and the pre-commit gate (now 10 gates).
- **Packaging**: `scripts/package-gshell.sh` ships `gshell_safe_docker.py` and `setup-safe-docker.sh`.
- **Status**: Linux only (Ubuntu 24.04 and 26.04 targets). macOS is planned and stops with "macOS support is coming; not available yet". Not yet run against a real engine.

## Unreleased — Optional Firecrawl Rendering

- **Safe-Fetch MCP (`mcp/safe-fetch/`)**: `safe_fetch` accepts `render: true` to request JavaScript rendering through a self-hosted Firecrawl service. Configured by `GSHELL_SAFE_FETCH_FIRECRAWL_URL` (https unless loopback) and `GSHELL_SAFE_FETCH_FIRECRAWL_API_KEY`. The MCP checks on first render that Firecrawl egresses through the proxy, and returns an error instead of falling back to a plain fetch when Firecrawl is unavailable or fails the check.
- **Setup (`make firecrawl`)**: separate opt-in target, never run by `make setup`. Deploys Compose project `penguintech-firecrawl` under `${GSHELL_CONFIG_DIR:-~/.config/gshell}/firecrawl/`, with Firecrawl's backend on an internal network without an outbound route and the only published port at `127.0.0.1:18889`.
- **Docs**: `README.md` and `skills/safe-web-fetch/SKILL.md` describe the Firecrawl path, env vars, and resource needs. Firecrawl (AGPL-3.0) runs as a separate, unmodified service.
- **Status**: the full Firecrawl container stack has not yet been run end to end.

## v0.1.0 — Initial gVisor Sandbox & Safe-Fetch MCP Implementation

- **Rust Workspace (`crates/gshell-core`, `gshelld`, `gshell`, `gshell-guest`)**:
  - Implemented zero-external-crypto SHA-256 / HMAC-SHA256 (`crypto.rs`), YAML 1.2 parser/serializer (`yaml.rs`), fail-closed PostHog kill-switch flags (`flags.rs`), and OTLP HTTP/JSON telemetry + structured `tracing` (`telemetry.rs`).
  - Enforced user-scoped `0700`/`0600` control and egress UDS sockets with kernel peer UID matching (`peer_cred.rs`), mutual `GSHELL_ENC_V1` authentication, and ChaCha20-Poly1305 stream encryption (`secure_channel.rs`).
  - Added host-side system-keychain credential vault primitives (`vault.rs`) with policy-scoped routes and redacting zeroize-on-drop secret handling.
  - Built `gshelld` host daemon with encrypted control IPC lifecycle management and per-sandbox HMAC-authenticated L7/TLS-SNI/SSRF/`/proc`-attributed egress proxy.
  - Built `gshell` CLI (`run`, `run --dry-run`, `policy lint`, `tools verify/list/sync/install`, `rootfs pull/build`, `sandbox register`, `ps`, `logs`, `clean`, `daemon start/stop/status`, `doctor`, `healthcheck`) targeting Linux `runsc` (`systrap`, Gofer-default `--directfs=false`) and macOS `mrene/gvisor` `sentrydarwin` (`hvf`, Seatbelt).
  - Hardened filesystem isolation with multi-host-path `ro`/`rw` mounts (`filesystem_policy.mounts` + repeatable `--mount` with `~/` expansion and parent-first depth sorting), post-bind `deny` masks (`0000` `tmpfs` for dirs, `/dev/null` bind for files), OCI `readonlyPaths`/`maskedPaths`, optional `read_only_root` (`--overlay2=none`), automatic `.git/hooks` / `.git-common/hooks` protection, Linux host Landlock (`landlock.rs`, `gshell.disable-landlock`), and macOS Seatbelt filesystem confinement (`file-write*`, home `file-read-data`, RO binds, and mapped denied paths).
  - Added per-agent startup isolation (`agent.rs`, `--agent <claude|codex|agy|opencode>`) using a shared base rootfs plus read-only `/opt/gshell-agent` staging, scoped dotdirs, scoped `network_policies` / `model_providers` / `credentials` / binary allowlists, legacy unselected-agent deny masks, and minimal keychain `--keys` in generated wrappers.
  - Built `gshell-guest` loopback `CONNECT` bridge reading `GSHELL_HMAC_SECRET` from environment variables.
  - Added native rootless user-namespace setup (`userns.rs`) and scoped Ubuntu 24.04 AppArmor 4.0 profile installer (`scripts/install-apparmor-ubuntu.sh`) with fixed attachment syntax, `SUDO_USER` default resolution, and pre-install `apparmor_parser -Q -T -K` validation.
  - Added layered per-org and per-user manifest customization (`layering.rs` with `extends:` cycle/depth guards, `/etc/gshell/{tools,policy}.d`, `~/.config/gshell/{tools,policy}.d` & `*.local.yaml`, repeatable `--overlay`/`--no-overlays` synced to `gshelld`, and additive-only `filesystem_policy.deny`), split minimal org-neutral base configs from the PenguinTech org profile (`config/gshell/profiles/penguintech/`), added starter `examples/*.example`, improved binary SHA-256 mismatch diagnostics, updated verified `trivy v0.69.3` digests, and added `scripts/verify-tools-digests.sh`.
  - Added multi-platform binary packager (`scripts/package-gshell.sh`: `.tar.gz`/`.deb`/`.rpm` for Linux `amd64`/`arm64`, `.tar.gz`/`.pkg` for macOS `arm64`, without bundling `runsc`/`sentrydarwin`) and weekly GitHub Actions workflow (`.github/workflows/gshell-weekly-packages.yml` on `dal2alpha` + `macos-15`, SHA-pinned actions, zero `sudo`).
- **Declarative Configs & Scripts (`config/gshell/`, `scripts/`)**:
  - Authored `agent-policy.yaml` (OpenShell v1 superset with `filesystem_policy.mounts`, `read_only_root`, `protect_git_hooks`, `directfs: false`, and `credentials`), `tools.yaml` (digest-pinned Ubuntu 24.04 + SHA256-pinned security tools + BuildKit wrappers + per-agent `agents:` staging specs), `daemon.toml`, and `searxng-settings.yml`.
  - Authored Bash 3.2 setup (with `--agents` filtering), rootfs build, keychain injection, Orca SQLite integration (with `--agents` filtering), and no-stubs enforcement scripts.
- **Safe Read-Only Web Fetch MCP (`mcp/safe-fetch/`)**:
  - Ported `safe_fetch.py` with `GSHELL_*` env precedence over `OPENSHELL_*`, `host.gshell.internal:18888` / `127.0.0.1:18888` SearXNG support, `gshell run` support in `safe_exec`, and hardened CGNAT + IPv4-mapped IPv6 SSRF checks.
  - Ported Bash 3.2 `hook-enforce-safe-fetch.sh` without `|| true` masking and wrote 18 stdlib `unittest` tests in `tests/test_safe_fetch.py`.
- **Verification & Docs (`Makefile`, `test/smoke-test.sh`, `skills/`, `README.md`)**:
  - Added end-to-end `test/smoke-test.sh` verifying real release binaries, policy lint parity, dry-run specs, UDS registration, HMAC `407`, SSRF/deny `403`, allowed echo `200`, audit logs, cleanup, and non-zero OTLP signal counts.
  - Documented `bwrap` vs. `gVisor` vs. `microVM` trade-offs, architecture, and troubleshooting in `README.md` and `skills/*/SKILL.md`.
