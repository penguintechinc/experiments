# gVisor Agent Sandbox (`gshell`) + Safe Read-Only Web Fetch MCP

Self-contained, VM-less userspace-kernel sandbox for running AI coding agents (**Claude Code**, **Codex**, **Antigravity / `agy`**, and **OpenCode**) with **`runsc`** (`systrap` + `--directfs`) on Linux and **`mrene/gvisor` `sentrydarwin`** (`hvf` + macOS Seatbelt) on Apple Silicon macOS, paired with an HMAC-authenticated L7/TLS-SNI/SSRF egress proxy daemon (`gshelld`) and host-side **Safe Read-Only Web Fetch & SearXNG MCP** (`mcp/safe-fetch`).

## Why This Experiment Exists (`bwrap` vs. `gVisor` vs. `microVM`)

Lightweight namespace sandboxes (`bwrap`) share the host Linux kernel syscall surface directly, making them fast but vulnerable to kernel CVEs and clever namespace/proc escape paths. Full KVM/VZ microVMs (such as `openshell-driver-vm`) isolate the kernel, but impose rigid operational and resource ceilings on developer workstations. **`gshell` targets the security and ergonomics middle ground** using gVisor's memory-safe Go userspace application kernel (Sentry) paired with an air-gapped Netstack and L7/TLS-SNI/SSRF egress enforcement:

| Dimension | `bwrap` / Namespace-Only | Full microVM (`openshell-driver-vm`) | **`gshell` (`gVisor` Sentry + `gshelld`)** |
|---|---|---|---|
| **Kernel Attack Surface** | Shared host kernel (~350+ syscalls exposed directly) | Separate guest Linux kernel in VM | **Memory-safe Go userspace kernel** (Sentry intercepts syscalls; host sees narrow seccomp surface) |
| **Startup Latency** | `< 20 ms` | Multi-second microVM + gateway boot & virtio setup | **`< 80 ms`** Sentry startup (`--directfs` + memory overlay) |
| **Memory Overhead** | `~5 MB` | **4–8 GiB static VM RAM reservation** per sandbox (exhausts RAM in multi-agent swarms) | **`0 MB` idle**, **`~25–60 MB` pay-as-you-go** userspace RSS per sandbox |
| **Host Mount Ceiling** | Arbitrary mounts | **Hard 3-bind-mount limit** (breaks multi-repo / git worktree + `.agents` workflows) | **Arbitrary `ro`/`rw` mounts** in `runsc` and `sentrydarwin` |
| **Nested Sandboxes (`CLONE_NEWUSER`)** | Fragile / blocked under `NoNewPrivs` | **`NoNewPrivs`/seccomp blocks `CLONE_NEWUSER`** (breaks nested `bwrap`, `agy` Auto mode, Claude Science) | **Emulated in userspace Sentry** (`allow_userns: true`) with zero host kernel exposure |
| **Tooling Provisioning** | Host packages / ad-hoc scripts | Monolithic container image rebuild per tool change | **Declarative `tools.yaml` manifest** (digest-pinned Ubuntu 24.04 + SHA256 binaries + host overlays) |
| **Egress Enforcement** | None (shares host network unless unshared) | Gateway proxy in VM path | **Air-gapped Netstack + `gshelld`**: per-sandbox HMAC-SHA256 `CONNECT`, TLS ClientHello SNI check, SSRF guard, `/proc` binary attribution |

## Quick Start

```bash
cd gvisor-sandbox
make build            # Compile release binaries (gshell, gshelld, gshell-guest)
make install          # Install binaries + gshell-safe-fetch-mcp to ~/.local/bin
make setup            # Install pinned gVisor (runsc/sentrydarwin), daemon service, SearXNG, wrappers & rootfs
make test             # Run Rust unit tests, script tests, Orca tests, and 18 safe-fetch MCP tests
make smoke-test       # Run full end-to-end smoke test with ephemeral OTLP sink + gshelld + gshell-guest
```

Optional Orca IDE integration (run with Orca IDE closed):

```bash
make orca
```

Full pre-commit gate (9 ordered checks with summary log):

```bash
make pre-commit
```

## Architecture & Workspace Layout

- **`crates/gshell-core/`** — Shared Rust library (`rustc 1.75` compatible, zero external crypto crates):
  - `yaml.rs`: YAML 1.2 block/flow parser and serializer (`line:col` diagnostics).
  - `crypto.rs`: FIPS 180-4 SHA-256, RFC 2104 HMAC-SHA256, constant-time comparison, `/dev/urandom` 256-bit capability tokens.
  - `flags.rs`: Fail-closed PostHog opt-out kill-switches (`gshell.disable-sni-check`, `gshell.disable-binary-check`, `gshell.disable-seatbelt`).
  - `telemetry.rs`: Structured JSON `tracing` subscriber (scrubs secret/PII fields) + best-effort OTLP/HTTP JSON exporter (`/v1/logs`, `/v1/metrics`, `/v1/traces`).
- **`crates/gshelld/`** — Host daemon listening on a `0700` control UDS and per-sandbox egress UDS sockets; enforces policy allowlists, HMAC `X-GShell-Signature`, TLS ClientHello SNI match, SSRF blocking, and Linux `/proc` binary attribution.
- **`crates/gshell/`** — User CLI (`run`, `run --dry-run`, `policy lint`, `tools verify`, `tools list`, `rootfs build`, `ps`, `logs`, `clean`, `daemon stop`).
- **`crates/gshell-guest/`** — In-sandbox loopback HTTP `CONNECT` bridge (`--bridge-only`) reading `GSHELL_HMAC_SECRET` from env and forwarding authenticated tunnels over `egress_uds`.
- **`config/gshell/`**:
  - `agent-policy.yaml`: OpenShell Policy Schema v1 superset (supports `openshell policy lint` parity plus `resources`, `gvisor`, `env`, and `allow_private` rules).
  - `tools.yaml`: Declarative rootfs manifest (`nvcr.io/nvidia/base/ubuntu:24.04` pinned by SHA256 digest, `apt`/`pip`/`npm` packages, SHA256-pinned `hadolint`/`trivy`/`gitleaks`/`doctl`/`docker-buildx`, BuildKit wrappers, host overlays).
  - `daemon.toml`: Local daemon defaults (`systrap` on Linux, `hvf` on macOS, `overlay = "memory"`, `directfs = true`, `allow_userns = true`).
  - `searxng-settings.yml`: Loopback-only SearXNG config (`127.0.0.1:18888`, DuckDuckGo + Wikipedia JSON API).
- **`mcp/safe-fetch/`** — Host-side MCP `2025-03-26` stdio server (`safe_fetch`, `check_url_safety`, `safe_search`, `safe_exec`) with `GSHELL_*` env precedence over `OPENSHELL_*`, `host.gshell.internal:18888` / `127.0.0.1:18888` SearXNG, CGNAT + IPv4-mapped IPv6 SSRF blocking, Spamhaus/SURBL DNSBL, Cloudflare Malware DoH (`1.1.1.2`), URLhaus, prompt-injection redaction, `hook-enforce-safe-fetch.sh`, and 18 `unittest` cases.
- **`scripts/`** — `setup-gshell.sh`, `build-gshell-rootfs.sh`, `gshell-keychain-env.sh`, `setup-orca.sh`, `check-no-stubs.sh`.
- **`test/`** — `smoke-test.sh` (end-to-end release-binary + OTLP telemetry gate) and offline script/Orca tests.
- **`skills/`** — `gvisor-sandbox/SKILL.md` and `safe-web-fetch/SKILL.md`.

## CLI Reference

```bash
gshell policy lint config/gshell/agent-policy.yaml
gshell tools verify --manifest config/gshell/tools.yaml
gshell tools list --manifest config/gshell/tools.yaml
gshell rootfs build --manifest config/gshell/tools.yaml --output ~/.local/share/gshell/agent-rootfs.tar.gz
gshell run --dry-run --policy config/gshell/agent-policy.yaml -- /bin/true
gshell run --policy config/gshell/agent-policy.yaml -- claude
gshell ps --json
gshell logs --sandbox <sandbox_id> --json
gshell clean --all --json
gshell daemon stop
```

## Security & OpenShell Parity

1. **OpenShell v1 Policy Parity**: `gshell policy lint` validates both `config/gshell/agent-policy.yaml` and `../openshell/config/openshell/agent-policy.yaml`.
2. **Air-Gapped Sandbox Egress**: Sandboxes start with `--network=none`; all outbound TCP passes through `gshell-guest` -> per-sandbox `egress_uds` -> `gshelld`, which verifies HMAC-SHA256 signatures (`407` on invalid/missing), policy host/port + SSRF rules (`403` on unlisted or private/metadata IPs), TLS ClientHello SNI on port `443`, and binary identity via `/proc`.
3. **Host Keychain Hygiene**: `scripts/gshell-keychain-env.sh` injects `GH_TOKEN` and provider keys from `secret-tool` / `security` / `0600 keys.env` via `--env-from` without exposing secrets in process argv or logs.
4. **Telemetry & Fail-Closed Controls**: `gshelld` emits OpenTelemetry logs, metrics (counters, gauges, latency histograms), and spans to `$OTEL_EXPORTER_OTLP_ENDPOINT` while scrubbing secret/PII fields, and kill-switch flags (`gshell.disable-*`) default to protections enabled.
