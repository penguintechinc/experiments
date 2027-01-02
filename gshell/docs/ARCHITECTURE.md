# gshell Architecture, Configuration & CLI Reference

> [!NOTE]
> **Roadmap:** `gshell` is being merged into **`penguind`** as its **`ai-sandbox`** module in the near future.

## Table of Contents

- [System Overview](#system-overview)
- [Workspace Layout](#workspace-layout)
- [Layered Org & User Customization](#layered-org--user-customization)
  - [Rust Toolchains (`rustup`, host-proxied mode)](#rust-toolchains-rustup-host-proxied-mode)
- [Daemon Service Control (Linux `systemd --user`)](#daemon-service-control-linux-systemd---user)
- [Weekly Binary Packages](#weekly-binary-packages)
- [CLI Reference](#cli-reference)

## System Overview

```mermaid
flowchart LR
  User["CLI / Orca IDE / g{claude,codex,agy,opencode,hermes}"] --> CLI["gshell CLI"]
  CLI -->|"GSHELL_ENC_V1 (UDS)"| Daemon["gshelld (Host Daemon)"]
  CLI -->|"Spawns rootless sandbox"| Guest["gVisor Sentry (runsc / sentrydarwin) + gshell-guest"]
  Guest -->|"Loopback HTTP CONNECT + GSHELL_ENC_V1"| Daemon
  Guest -->|"McpSafeFetch / McpGateway"| Mcp["safe-fetch / http-bridge (Host)"]
  Guest -->|"KubeProxy / GitSign / GitCred"| Proxies["Host Kube, GPG/SSH & Git Cred Proxies"]
  Guest -->|"OrcaBotRpc / OrcaBotMcp (bot only)"| Orca["Host Orca Runtime / CLI"]
  Daemon -->|"SNI + SSRF + /proc check"| Net["Approved Internet / Local APIs"]
```

## Workspace Layout

- **`crates/gshell-core/`** — Shared Rust library (`rustc 1.75` compatible, zero external crypto crates):
  - `agent.rs`: Canonical per-agent profiles (`claude`, `codex`, `agy`, `opencode`), dot-dir mappings, minimal keychain keys, `/opt/gshell-agent` staged binary paths, legacy deny masks, and policy/credential scoping predicates.
  - `host_rootfs.rs`: Zero-overlay Linux host-proxied rootfs planner and skeleton materializer (`gvisor.rootfs_mode: auto|host|image`, kill-switch `gshell.disable-host-rootfs`); exposes `/usr`, usr-merge symlinks, curated non-secret `/etc` entries, safe read-only user tool directories, synthetic `/etc/{passwd,group,hosts,resolv.conf}`, and canonical host binary aliases while never proxying host secrets.
  - `yaml.rs`: YAML 1.2 block/flow parser and serializer (`line:col` diagnostics).
  - `crypto.rs`: FIPS 180-4 SHA-256, RFC 2104 HMAC-SHA256, constant-time comparison, `/dev/urandom` 256-bit capability tokens.
  - `flags.rs`: Fail-closed PostHog opt-out kill-switches (see [SECURITY.md](SECURITY.md)).
  - `landlock.rs`: Cross-platform host allowlist planner and Linux raw-syscall (`ABI v1..v3`) ruleset helper; `prepare_landlock_for_linux_runsc` compiles the `--dry-run` allowlist and handles `landlock.compatibility` (`best_effort` vs `hard_requirement`).
  - `telemetry.rs`: Structured JSON `tracing` subscriber (scrubs secret/PII fields) + best-effort OTLP/HTTP JSON exporter (`/v1/logs`, `/v1/metrics`, `/v1/traces`).
- **`crates/gshelld/`** — Host daemon listening on a `0700` control UDS and per-sandbox egress UDS sockets; enforces policy allowlists, HMAC `X-GShell-Signature`, TLS ClientHello SNI match, SSRF blocking, and Linux `/proc` binary attribution.
- **`crates/gshell/`** — User CLI (`run`, `run --dry-run`, `policy lint`, `tools verify`, `tools list`, `rootfs build`, `ps`, `stop`, `logs`, `clean`, `upgrade`, `session`, `plugin`, `harness`, `mcp`, `kube`, `daemon start|stop|status|reload`, `doctor`, `healthcheck`), including interactive Linux PTY console-socket relay (`tty.rs`, `SIGWINCH`/`TIOCSWINSZ` sync, kill-switch `gshell.disable-pty`).
- **`crates/gshell-guest/`** — In-sandbox PID-1 init and loopback HTTP `CONNECT` bridge (`--bridge-only`) reading `GSHELL_HMAC_SECRET` from env, forwarding authenticated tunnels over `egress_uds`, forwarding `SIGWINCH` and job-control signals to the child process group (`tcsetpgrp` foreground handoff), and dropping child processes to non-root `1000:1000` inside a Sentry-virtual user namespace (`GSHELL_ALLOW_USERNS=1`, `PR_SET_DUMPABLE=1`).
- **`config/gshell/`**:
  - `agent-policy.yaml`: Minimal, org-neutral OpenShell Policy Schema v1 superset base (`filesystem_policy.mounts`, `read_only_root`, `protect_git_hooks`, `resources`, `gvisor`, `env`, `allow_private` rules).
  - `tools.yaml`: Minimal, org-neutral declarative rootfs manifest (`nvcr.io/nvidia/base/ubuntu:24.04` pinned by SHA256 digest, core `apt` tools, all 4 agents bundled in the singular rootfs, optional `agents: {}` overlays).
  - `profiles/penguintech/`: PenguinTech org overlay fragments (`tools.yaml` adding Rust/checkov/SHA256-pinned `hadolint`/`trivy`/`gitleaks`/`doctl`/`docker-buildx`/BuildKit wrappers; `agent-policy.yaml` adding `~/.agents`, `penguintech_cloud`, `aa_edge`, and `ric1-beta` kube contexts).
  - `examples/`: Starter per-user override templates (`tools.local.yaml.example`, `agent-policy.local.yaml.example`).
  - `daemon.toml`: Local daemon defaults (`systrap` on Linux, `hvf` on macOS, `overlay = "memory"`, `directfs = false`, `allow_userns = true`).
  - `searxng-settings.yml`: Loopback-only SearXNG config (`127.0.0.1:18888`, DuckDuckGo + Wikipedia JSON API).
- **`mcp/safe-fetch/`** — Host-side MCP `2025-03-26` stdio server (`safe_fetch`, `check_url_safety`, `safe_search`, `safe_exec`, plus optional opt-in `docker_*` tools) bridged over encrypted `GSHELL_ENC_V1` channels (`ChannelPurpose::McpSafeFetch` / `/run/gshell/mcp.sock`, `GSHELL_SAFE_FETCH_DISABLE_RUN=1`), with CGNAT + IPv4-mapped IPv6 SSRF blocking, Spamhaus/SURBL DNSBL, Cloudflare Malware DoH (`1.1.1.2`), URLhaus, prompt-injection redaction, `hook-enforce-safe-fetch.sh`, and 196 `unittest` cases.
- **`mcp/http-bridge/`** — Pure-stdlib host-side Streamable HTTP & OAuth2 MCP bridge (`gshell-mcp-bridge`) powering the multiplexed `mcp_servers:` Host MCP Gateway (`ChannelPurpose::McpGateway` / `/run/gshell/mcp-gateway.sock`), with redirect auth stripping, token scrubbing (`[REDACTED_MCP_TOKEN]`), and 17 `unittest` cases.
- **`scripts/`** — `setup-gshell.sh`, `build-gshell-rootfs.sh`, `gshell-keychain-env.sh`, `install-apparmor-ubuntu.sh`, `verify-tools-digests.sh`, `package-gshell.sh`, `setup-orca.sh`, `setup-orca-plugin.sh`, `setup-hermes.sh`, `setup-safe-docker.sh`, `check-no-stubs.sh`.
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

### Rust Toolchains (`rustup`, host-proxied mode)

When the agent policy allows `cargo`, every executable `~/.rustup/toolchains/*/bin/cargo` under the bound `~/.rustup` is recorded as a binary alias, so `crates.io` egress is attributed to `rustup`'s toolchain binary. The guest `RUSTUP_HOME` defaults to the bound `~/.rustup` (skipped if `env.set`, CLI, or `pass_through` already sets it). `/root/.rustup` is never aliased. Do not mount `~/.rustup` or any parent directory read-write, and do not use `$HOME` as the workdir.

The toolchain must already be installed on the host (`rustup toolchain install <version>`), because `~/.rustup` is mounted read-only in the guest.

## Daemon Service Control (Linux `systemd --user`)

`make service-start`, `make service-stop`, `make service-restart`, `make service-status`. Stopping or restarting the service cuts network access for running sandboxes, so the target warns how many are running and they must be restarted afterwards. To keep the daemon running without a login session, run `loginctl enable-linger $USER`.

## Weekly Binary Packages

`.github/workflows/gshell-weekly-packages.yml` builds weekly pre-release packages containing `gshell*` binaries, scripts, minimal configs, org profiles, service templates, and the scoped AppArmor 4.0 profile (`runsc` / `sentrydarwin` remain SHA256-fetched by `setup-gshell.sh`):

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
gshell run --debug --policy config/gshell/agent-policy.yaml --agent claude  # or GSHELL_DEBUG=1
gshell ps --json
gshell logs --sandbox <sandbox_id> --json
gshell clean --json                               # delete exited, stopped, and dead-PID sandboxes + stale sessions (--max-age-hours optional)
gshell daemon reload                              # live hot-swap policy + kubeconfig seeds
gshell upgrade --dry-run                          # inspect outdated sandboxes and recommended actions
```
