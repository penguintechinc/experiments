# gshell Integrations, Proxies & Optional Tools

## Table of Contents

- [Declarative Host MCP Gateway (`mcp_servers:`)](#declarative-host-mcp-gateway-mcp_servers)
  - [MCP Isolation Tiers (`host` vs `os`)](#mcp-isolation-tiers-host-vs-os)
  - [Google-Hosted Workspace MCP Servers (`google-workspace-mcp`)](#google-hosted-workspace-mcp-servers-google-workspace-mcp)
- [Host-Side Kubernetes API Proxy (`gshell kube`)](#host-side-kubernetes-api-proxy-gshell-kube)
- [Cross-Platform Plugin Marketplace (`gshell plugin` & `gshell harness`)](#cross-platform-plugin-marketplace-gshell-plugin--gshell-harness)
  - [Playwright Browser Testing Plugin (`playwright`)](#playwright-browser-testing-plugin-playwright)
- [Hermes Agent Integration (`make hermes`)](#hermes-agent-integration-make-hermes)
- [Upgrading & Reloading Live Sandboxes](#upgrading--reloading-live-sandboxes)
- [Host-Side Orca Bot Bridge (Bot Sessions Only)](#host-side-orca-bot-bridge-bot-sessions-only)
- [Optional Firecrawl Rendering (Opt-In)](#optional-firecrawl-rendering-opt-in)
- [Optional Safe Docker (Linux, Local Only, Opt-In)](#optional-safe-docker-linux-local-only-opt-in)

## Declarative Host MCP Gateway (`mcp_servers:`)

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

Static `Authorization` headers are rejected at policy lint time — credentials stay strictly on the host (`gh auth login --web`, `gshell-mcp-bridge --login [server]`, `secret-tool`/`security`, or `0600 keys.env`).

### MCP Isolation Tiers (`host` vs `os`)

Per-MCP isolation is **optional**. Omitting `isolation:` (or setting `mode: host`) leaves the MCP server host-accessible with only `env_clear()` + allowlist scrubbing. `gvisor` is intentionally **not** used for MCP servers. Kill-switch: `gshell.disable-mcp-isolation`.

| Option | `isolation.mode` | Mechanism | Best for |
|---|---|---|---|
| **Option 1 (default)** | `host` | Unsandboxed host process with scrubbed env allowlist | Remote/centralized HTTP MCP bridges (`github-mcp`, `google-workspace-mcp`), sibling-CLI orchestrators (`phone-a-friend`) |
| **Option 2 (optional)** | `os` | Linux Landlock (`ABI v1..v4` + optional TCP port filter), macOS Seatbelt (`sandbox-exec`), Windows WSL2 Landlock | Local `stdio` MCPs (`ollama`, `gemini`, `coderag`) needing narrow `fs_ro`/`fs_rw` and port controls without gVisor overhead |

Inline JSON-RPC tool gating (`allow_tools` / `deny_tools`, where `deny_tools` takes precedence) works uniformly for both `host` and `os` MCPs, filtering `tools/list` responses and rejecting denied `tools/call` requests with JSON-RPC `-32003`.

```bash
gshell mcp list
gshell mcp isolate ollama --mode host
gshell mcp isolate ollama --mode os --fs-ro ~/code --allow-tool "ollama_*"
gshell mcp isolate ollama --reset
```

### Google-Hosted Workspace MCP Servers (`google-workspace-mcp`)

The bundled `google-workspace-mcp` plugin (and `--profile penguintech`) registers all 10 official Google-hosted Streamable HTTP Workspace endpoints under `isolation.mode: host` (`auth.mode: google_oauth2`, shared `secret_key: GOOGLE_WORKSPACE_OAUTH_TOKEN`): `google-gmail`, `google-chat`, `google-calendar`, `google-drive`, `google-docs`, `google-sheets`, `google-slides`, `google-tasks`, `google-people`, and `google-workspace-search`.

Authenticate strictly on the host:

```bash
export GSHELL_GOOGLE_OAUTH_CLIENT_ID="<your-client-id>"
export GSHELL_GOOGLE_QUOTA_PROJECT="<your-gcp-project-id>"   # sent via x-goog-user-project
gshell-mcp-bridge --login google-workspace                 # PKCE loopback, or gcloud ADC if no client_id
gshell-mcp-bridge --server google-gmail --status
```

Set `GSHELL_GOOGLE_MCP_SELF_MODE=1` on the host if your client lacks interactive form elicitation (rewrites `/mcp/v1` to `/mcp/v1self`). Generic `auth.mode: oauth2_pkce` is also supported for any HTTPS MCP server.

## Host-Side Kubernetes API Proxy (`gshell kube`)

`.kube` stays blocked from direct sandbox bind-mounts so cluster private keys, tokens, and `exec:` credential plugins never enter gVisor. Instead, `gshelld` runs a per-sandbox encrypted `GSHELL_ENC_V1` proxy (`ChannelPurpose::KubeProxy`) backed by a host-only `gshell-kube-proxy` worker (`<state_dir>/kube-internal/<sandbox_id>/`) and seeds a credential-free `<guest_home>/.kube/config` (`0600`) with only non-denied contexts.

- **Precedence:** `!kubernetes.enabled` -> `deny`; exact context name -> rule; ASCII case-insensitive `*`/`?` globs -> most restrictive wins (`deny > read_only > read_write`); fallback -> `default_access` (`deny`).
- **Default policy:** `local*`, `*prealpha*`, `*alpha*`, `*beta*`, `minikube`, `kind-*`, `docker-desktop`, `colima`, `microk8s` = `read_write`; `*gamma*`, `*prod*`, `do-*` = `read_only` (`GET`/`HEAD`/`OPTIONS` only; blocks upgrades, `/exec`, `/attach`, `/portforward`, `/proxy`, `/eviction`, `/scale`, `/token`); everything else = `deny`.
- **PenguinTech profile:** Explicitly allows `ric1-beta`, `do-ric1-beta`, and `do-ric1-ric1-beta` (`read_write`) to override `do-*` even with `kubernetes-nonprod-only` enabled.
- **Live hot-sync:** Running sandboxes mount read-only `/run/gshell/kube-seed`; `gshell-guest` watches `kubeconfig.seed` and atomically refreshes `<guest_home>/.kube/config` on `gshell daemon reload` with zero restart. Kill-switch: `gshell.disable-kube-proxy`.

```bash
gshell kube list
gshell kube deny '*gamma*'
gshell kube readonly '*beta*'
gshell kube allow do-ric1-beta
gshell kube reset
gshell plugin install kubernetes-nonprod-only
```

## Cross-Platform Plugin Marketplace (`gshell plugin` & `gshell harness`)

`gshell` ships `.gshell-plugin/marketplace.json` + 25 bundled plugins under `plugins/` covering MCP servers, sandbox config fragments, profiles, testing tools, and declarative agent harnesses (`claude`, `codex`, `agy`, `opencode`, `aider`, `goose`, `hermes`) targeting **`linux/amd64`, `linux/arm64`, `windows/amd64`, `windows/arm64`, and `macos/arm64`**.

- **Security gates:** remote marketplaces require immutable 40-char commit SHAs or semver tags, plugins cannot downgrade isolation (`directfs: true`, `enforce_tls_sni: false`, `protect_git_hooks: false`, `remove_deny`, `git_parent_repo_mount: rw`, `allow_host_git_credential_fill: true`, etc.), binaries require 64-hex SHA-256 digests, `.mcp.json` rejects hardcoded secrets, and `gshell.disable-plugins` acts as an opt-out kill-switch.

```bash
gshell plugin list --available --platform linux --arch amd64
gshell plugin install harness-goose harness-hermes penguin-phone-a-friend playwright
gshell plugin build --all --out-dir dist-plugins
gshell harness list
```

### Playwright Browser Testing Plugin (`playwright`)

`gshell plugin install playwright` installs headless browser testing support without exposing host LAN or cloud metadata:

- **Tools & Browser (`tools.yaml`):** Installs Playwright (`pip` + `npm`), `@playwright/mcp`, Chromium runtime `apt` libraries, `/usr/local/bin/playwright-install-browser` (defaults to `chromium-headless-shell`), and `/usr/local/bin/chromium` (automatically passes `--no-sandbox` inside gVisor).
- **Egress & Mounts (`policy.yaml`):** Optionally mounts `~/.cache/ms-playwright` read-only at `/opt/ms-playwright`, allows browser installer CDN redirects (`cdn.playwright.dev`, `playwright*.azureedge.net`, `storage.googleapis.com`, `playwright.download.prss.microsoft.com`) for non-browser processes, and confines browser binaries strictly via the `playwright:` policy section (`allow_cidrs`, `allow_fqdns`, `allow_ports`, `deny_cidrs`).
- **MCP Server:** Registers `playwright` (`npx -y @playwright/mcp --browser chromium --headless --no-sandbox`) under `isolation.mode: os` with `allow_network: false`, `allow_loopback: true`, and `allow_tcp_ports: [3000, 4173, 5173, 8000, 8080, 8888]`.

## Hermes Agent Integration (`make hermes`)

Configure **Nous Research Hermes Agent** (`hermes` / `hermes-agent`) so all CLI, tool/terminal, skill, subagent, MCP, cron, and gateway operations run inside `gshell` sandboxes:

```bash
make hermes                                  # installs harness-hermes, wrappers, shims, config, MCP sync, aliases
make hermes HERMES_ARGS="--dry-run"          # preview changes
make hermes HERMES_ARGS="--install-service"  # also install sandboxed gateway systemd/launchd service
make hermes HERMES_ARGS="--uninstall"        # restore original launchers
```

On Linux, `gshell-wrap-hermes` reuses a long-lived persistent gVisor sandbox per `(profile, workspace)` via `gshell run --persist <name>` (override with `GSHELL_HERMES_SESSION=<name>`, disable with `GSHELL_HERMES_PERSISTENT=0`; kill-switch `gshell.disable-persistent-sessions`). Manage sessions with `gshell session ls`, `gshell session stop <name>|--all`, and `gshell session clean`.

## Upgrading & Reloading Live Sandboxes

- **Live policy & kubeconfig reload (zero downtime):** `gshell daemon reload` (or **Reload policy** in Orca's gVisor Sandboxes panel) hot-swaps `daemon.toml`, egress policies, `mcp_servers`, `orca_bot`, `git_credentials`, kube-proxy `policy.json`, and `/run/gshell/kube-seed/kubeconfig.seed` across all running sandboxes.
- **Upgrading running sandboxes:** `gshell ps` flags sandboxes whose launch `gshell-guest` SHA-256 fingerprint differs from the installed binary (`*` / `outdated: true`). Orca displays an `outdated` badge and **Upgrade outdated** button.

```bash
gshell daemon reload
gshell upgrade --dry-run
gshell upgrade --restart-sessions
gshell upgrade --stop-standalone
gshell session restart --outdated
```

## Host-Side Orca Bot Bridge (Bot Sessions Only)

Standard interactive sessions never activate this bridge or see host Orca daemon sockets. Only Orca **bot sessions** (`--orca-bot`, `ORCA_BOT_TOOLS_TOKEN`, or `"orcaBot": "1" | true`) opt in:

- **Allowlisted runtime RPC proxy (`ChannelPurpose::OrcaBotRpc`, `0x07`):** Injects host `authToken`, normalizes `_meta.runtimeId` across Orca restarts, and blocks host-escape RPCs (`terminal.*`, `computer.*`, `plugin.*`, `account.*`, `worktree.*`, `repo.*`, `project.*`, `host.*`, `environment.*`, `agent.*`, `orchestration.*`, `settings.*`, `emulator.*`, `browser.*`, `vm.*`, `mcpServers.connect`).
- **Host-executed bot MCP bridge (`ChannelPurpose::OrcaBotMcp`, `0x08`):** Guest `orca` trampoline routes `orca mcp connect|exec` over `GSHELL_ENC_V1` so `gshelld` runs `orca-ide mcp connect|exec` on the host while keeping `ORCA_BOT_TOOLS_TOKEN`, `ORCA_MCP_TOKEN`, and `ORCA_AGENT_SESSION_TOOL_TOKEN` off the guest. Kill-switch: `gshell.disable-orca-bot-bridge`.

## Optional Firecrawl Rendering (Opt-In)

`safe_fetch` can render JS-heavy pages through a self-hosted Firecrawl deployment (`render: true`, off by default):

```bash
make firecrawl   # separate opt-in step; make setup never installs it
export GSHELL_SAFE_FETCH_FIRECRAWL_URL=http://127.0.0.1:18889
```

Runs Compose project `penguintech-firecrawl` (`127.0.0.1:18889` only) on an internal Docker network routing through the egress proxy; fails loudly on unavailable/unverified proxy (never falls back to plain fetch). Requires `api` 8G + `playwright-service` 4G memory; AGPL-3.0 separate service. Not yet run end to end.

## Optional Safe Docker (Linux, Local Only, Opt-In)

`safe-fetch` MCP can build and run rootless `runsc` containers (`docker_build`, `docker_run`, `docker_exec`, `docker_logs`, `docker_stop`, `docker_list`):

```bash
make safe-docker SAFE_DOCKER_ROOT=/abs/path/to/project
make safe-docker-off
make live-test-safe-docker
```

Read-only snapshot of one configured project root, loopback-bound ports, no internet by default (`internet=true` opens an 80/443 egress proxy), per-session ownership, Linux only (Ubuntu 24.04/26.04). Test suite currently uses fake engines.
