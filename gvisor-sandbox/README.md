# gVisor Agent Sandbox (`gshell`) + Safe Read-Only Web Fetch MCP

Self-contained, VM-less userspace-kernel sandbox for running AI coding agents (**Claude Code**, **Codex**, **Antigravity / `agy`**, and **OpenCode**) with **`runsc`** (`systrap` + Gofer-isolated `--directfs=false` default + OCI mounts/masks + seccomp-bpf + rootless userns) on Linux and **`mrene/gvisor` `sentrydarwin`** (`hvf` + filesystem-confined macOS Seatbelt) on Apple Silicon macOS, paired with an HMAC-authenticated L7/TLS-SNI/SSRF egress proxy daemon (`gshelld`) and host-side **Safe Read-Only Web Fetch & SearXNG MCP** (`mcp/safe-fetch`).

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
cd gvisor-sandbox
make build            # Compile release binaries (gshell, gshelld, gshell-guest)
make install          # Install binaries + gshell-safe-fetch-mcp to ~/.local/bin
make setup            # Install pinned gVisor (runsc/sentrydarwin), daemon service, SearXNG, wrappers & rootfs
make test             # Run Rust unit tests, script tests, Orca tests, and 18 safe-fetch MCP tests
make smoke-test       # Run full end-to-end smoke test with ephemeral OTLP sink + gshelld + gshell-guest
make live-test LIVE_TEST_ARGS="--prefix /tmp/gshell-try --refresh"  # Verify live host sandbox (userns, bwrap, Landlock, egress deny)
```

On **Ubuntu 24.04+** (where `kernel.apparmor_restrict_unprivileged_userns=1`), install the targeted AppArmor 4.0 profile once so rootless `gshell`/`runsc` can enter user namespaces without lowering host-wide hardening:

```bash
sudo scripts/install-apparmor-ubuntu.sh --install-dir ~/.local/bin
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
  - `agent.rs`: Canonical per-agent profiles (`claude`, `codex`, `agy`, `opencode`), dot-dir mappings, minimal keychain keys, `/opt/gshell-agent` staged binary paths, legacy deny masks, and policy/credential scoping predicates.
  - `yaml.rs`: YAML 1.2 block/flow parser and serializer (`line:col` diagnostics).
  - `crypto.rs`: FIPS 180-4 SHA-256, RFC 2104 HMAC-SHA256, constant-time comparison, `/dev/urandom` 256-bit capability tokens.
  - `flags.rs`: Fail-closed PostHog opt-out kill-switches (`gshell.disable-sni-check`, `gshell.disable-binary-check`, `gshell.disable-seatbelt`, `gshell.disable-landlock`, `gshell.disable-guest-landlock`, `gshell.disable-guest-userns`, `gshell.disable-vault-injection`).
  - `landlock.rs`: Cross-platform host allowlist planner and Linux raw-syscall (`ABI v1..v3`) ruleset helper; `prepare_landlock_for_linux_runsc` compiles the `--dry-run` allowlist and handles `landlock.compatibility` (`best_effort` skips pre-`runsc` Landlock due to Linux `hook_sb_mount` blocking `mount(2)`/`pivot_root(2)` with `EPERM`; `hard_requirement` fails closed).
  - `telemetry.rs`: Structured JSON `tracing` subscriber (scrubs secret/PII fields) + best-effort OTLP/HTTP JSON exporter (`/v1/logs`, `/v1/metrics`, `/v1/traces`).
- **`crates/gshelld/`** — Host daemon listening on a `0700` control UDS and per-sandbox egress UDS sockets; enforces policy allowlists, HMAC `X-GShell-Signature`, TLS ClientHello SNI match, SSRF blocking, and Linux `/proc` binary attribution.
- **`crates/gshell/`** — User CLI (`run`, `run --dry-run`, `policy lint`, `tools verify`, `tools list`, `rootfs build`, `ps`, `logs`, `clean`, `daemon stop`).
- **`crates/gshell-guest/`** — In-sandbox PID-1 init and loopback HTTP `CONNECT` bridge (`--bridge-only`) reading `GSHELL_HMAC_SECRET` from env, forwarding authenticated tunnels over `egress_uds`, and dropping child processes to non-root `1000:1000` inside a Sentry-virtual user namespace (`GSHELL_ALLOW_USERNS=1`, `PR_SET_DUMPABLE=1`) so `bwrap` and agent inner sandboxes work while preserving `/proc` attribution.
- **`config/gshell/`**:
  - `agent-policy.yaml`: Minimal, org-neutral OpenShell Policy Schema v1 superset base (supports `openshell policy lint` parity plus `filesystem_policy.mounts`, `read_only_root`, `protect_git_hooks`, `resources`, `gvisor`, `env`, and `allow_private` rules).
  - `tools.yaml`: Minimal, org-neutral declarative rootfs manifest (`nvcr.io/nvidia/base/ubuntu:24.04` pinned by SHA256 digest, core `apt` tools, `gshell-guest` / `gshell-safe-fetch-mcp` overlays, and per-agent `agents:` staging specs).
  - `profiles/penguintech/`: PenguinTech org overlay fragments (`tools.yaml` adding Rust/checkov/SHA256-pinned `hadolint`/`trivy`/`gitleaks`/`doctl`/`docker-buildx`/BuildKit wrappers/CLI overlays; `agent-policy.yaml` adding `~/.agents`, `penguintech_cloud`, and `aa_edge`).
  - `examples/`: Starter per-user override templates (`tools.local.yaml.example`, `agent-policy.local.yaml.example`).
  - `daemon.toml`: Local daemon defaults (`systrap` on Linux, `hvf` on macOS, `overlay = "memory"`, `directfs = false`, `allow_userns = true`).
  - `searxng-settings.yml`: Loopback-only SearXNG config (`127.0.0.1:18888`, DuckDuckGo + Wikipedia JSON API).
- **`mcp/safe-fetch/`** — Host-side MCP `2025-03-26` stdio server (`safe_fetch`, `check_url_safety`, `safe_search`, `safe_exec`) with `GSHELL_*` env precedence over `OPENSHELL_*`, `host.gshell.internal:18888` / `127.0.0.1:18888` SearXNG, CGNAT + IPv4-mapped IPv6 SSRF blocking, Spamhaus/SURBL DNSBL, Cloudflare Malware DoH (`1.1.1.2`), URLhaus, prompt-injection redaction, `hook-enforce-safe-fetch.sh`, and 18 `unittest` cases.
- **`scripts/`** — `setup-gshell.sh`, `build-gshell-rootfs.sh`, `gshell-keychain-env.sh`, `install-apparmor-ubuntu.sh`, `verify-tools-digests.sh`, `package-gshell.sh`, `setup-orca.sh`, `check-no-stubs.sh`.
- **`test/`** — `smoke-test.sh` (end-to-end release-binary + OTLP telemetry gate), `live-sandbox-test.sh` (host live sandbox verification: `1000:1000` userns, `bwrap`, Landlock ABI v3, agent isolation, egress deny), and offline script/Orca tests.
- **`skills/`** — `gvisor-sandbox/SKILL.md` and `safe-web-fetch/SKILL.md`.

## Layered Org & User Customization

`config/gshell/tools.yaml` and `config/gshell/agent-policy.yaml` ship as minimal, org-neutral bases. Layer organization and per-user fragments without editing the base files:

1. Org defaults: `/etc/gshell/{tools,agent-policy}.yaml` (override dir via `GSHELL_ORG_CONFIG_DIR`)
2. Org drop-ins: `/etc/gshell/{tools,policy}.d/*.yaml` (sorted lexicographically)
3. User drop-ins: `~/.config/gshell/{tools,policy}.d/*.yaml` (populated by `setup-gshell.sh --profile penguintech`)
4. User local overrides: `~/.config/gshell/{tools,agent-policy}.local.yaml`
5. Env/CLI overrides: `GSHELL_TOOLS_OVERLAYS` / `GSHELL_POLICY_OVERLAYS` and repeatable `--overlay <path>` (or `--no-overlays` to disable auto-discovery)

`filesystem_policy.deny` is **additive-only** (`remove_deny` is rejected loudly so lower-trust overlays cannot strip inherited deny masks).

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
gshell run --dry-run --policy config/gshell/agent-policy.yaml --agent claude --mount ~/.agents:/sandbox/.agents:ro -- /bin/true
gshell run --policy config/gshell/agent-policy.yaml --agent claude --mount /opt/ref:/mnt/ref:ro
gshell ps --json
gshell logs --sandbox <sandbox_id> --json
gshell clean --all --json
gshell daemon stop
```

## Security & OpenShell Parity

1. **OpenShell v1 Policy Parity**: `gshell policy lint` validates both `config/gshell/agent-policy.yaml` and `../openshell/config/openshell/agent-policy.yaml`.
2. **User-Scoped, Mutually Authenticated, Encrypted Sockets (`GSHELL_ENC_V1`)**:
   - **User Scoping**: Control (`$XDG_RUNTIME_DIR/gshell/gshelld.sock` or `/tmp/gshell-<euid>/gshelld.sock`) and egress (`egress.sock`) sockets live in owner-verified non-symlink `0700` directories with `0600` socket/key modes, and every UDS connection verifies kernel peer UID (`SO_PEERCRED` on Linux, `getpeereid` on macOS) matches `geteuid()`.
   - **Mutual Authentication**: Both `gshelld.sock` (256-bit `<sock>.key` or `GSHELL_CONTROL_TOKEN`) and `egress.sock`/TCP (per-sandbox `hmac_secret`) require a domain-separated mutual HMAC-SHA256 challenge-response handshake before accepting any command or tunnel.
   - **Stream Encryption**: All control IPC payloads and egress `CONNECT`/tunnel streams (including plaintext local HTTP) are encrypted end-to-end with RFC 8439 `AEAD_CHACHA20_POLY1305` using per-connection directional RFC 5869 `HKDF-SHA256` keys, sequence-bound AAD, and authenticated EOF markers. Plaintext requests are rejected with `407` (`encryption_required`).
3. **Air-Gapped Sandbox Egress**: Sandboxes start with `--network=none`; all outbound TCP passes through `gshell-guest` -> encrypted `egress_uds` -> `gshelld`, which verifies HMAC-SHA256 request headers (`407` on invalid/missing), policy host/port + SSRF rules (`403` on unlisted or private/metadata IPs), TLS ClientHello SNI on port `443`, and binary identity via `/proc`.
4. **Host Keychain Hygiene**: `scripts/gshell-keychain-env.sh` injects `GH_TOKEN` and provider keys from `secret-tool` / `security` / `0600 keys.env` via `--env-from` without exposing secrets in process argv or logs.
5. **Layered Filesystem Isolation & Multi-Mount Confinement**:
   - **Multi-Mount (`ro`/`rw`)**: Expose multiple host paths declaratively via `filesystem_policy.mounts` (`host`, `guest`, `read_only`, `optional`) or repeatably via `--mount <host:guest[:ro|:rw]>` (with `~/` expansion and parent-first depth sorting).
   - **Guest Masking & Immutability**: Applies post-bind `deny` masks (`0000` read-only `tmpfs` for directories, `/dev/null` bind for files), emits OCI `linux.readonlyPaths` and `linux.maskedPaths`, auto-masks `.git/hooks` / `.git-common/hooks` (`protect_git_hooks: true`), and supports `read_only_root: true` (`--overlay2=none`).
   - **Host-Layer Defense-in-Depth**: Linux relies on `runsc` (`--rootless` + `systrap` + guest Landlock ABI v3 `--landlock=enabled` via `gvisor.guest_landlock: true`, kill-switch `gshell.disable-guest-landlock` + Gofer-mediated I/O `--directfs=false` default; `directfs: true` opt-in + OCI mounts/masks + seccomp-bpf + rootless userns), while `landlock.rs` compiles the `--dry-run` host allowlist and handles `landlock.compatibility` (kill-switch `gshell.disable-landlock`; `best_effort` skips pre-`runsc` Landlock because Linux kernel `hook_sb_mount` blocks `mount(2)`/`pivot_root(2)` with `EPERM`, and `hard_requirement` fails closed); macOS Seatbelt confines `network-outbound`, `file-write*`, home `file-read-data`, RO binds, and mapped denied paths (`sentrydarwin` Landlock awaits `mrene/gvisor` rebase past `2026-09-26`). `tools.yaml` includes `bubblewrap` and `socat`; note upstream `google/gvisor#16779` / `#17813` affect nested `bwrap --unshare-net` (outer gVisor already isolates networking).
6. **Per-Agent Startup Isolation (`--agent <claude|codex|agy|opencode>`)**:
   - **Shared Base + Staged RO Agent Dir**: Only the active agent's staged directory (`~/.local/share/gshell/agents/<agent>`) is mounted read-only at `/opt/gshell-agent` (with `/opt/gshell-agent/bin` prepended to `PATH`), and unselected legacy agent paths are masked inside the guest.
   - **Scoped Policy, Vault & Keychain**: `gshell` and `gshelld` narrow `network_policies`, `model_providers` hosts, `credentials`, and binary allowlists to the selected agent; `gshell-wrap-<agent>` passes minimal `--keys` to `gshell-keychain-env`; `setup-gshell.sh --agents <csv>` installs only the requested wrappers, aliases, and staged agent dirs.
7. **Telemetry & Fail-Closed Controls**: `gshelld` emits OpenTelemetry logs, metrics (counters, gauges, latency histograms), and spans to `$OTEL_EXPORTER_OTLP_ENDPOINT` while scrubbing secret/PII fields, and kill-switch flags (`gshell.disable-*`) default to protections enabled.
