# gshell — gVisor Agent Sandbox

> [!NOTE]
> **Roadmap:** This experiment is being merged into **`penguind`** as its **`ai-sandbox`** module in the near future.

**gshell** is a VM-less, userspace-kernel sandbox for AI coding agents (**Claude Code**, **Codex**, **Antigravity / `agy`**, **OpenCode**, and **Hermes**) using `runsc` (`systrap` + Gofer) on Linux and `sentrydarwin` (`hvf` + Seatbelt) on Apple Silicon macOS, paired with an HMAC/TLS-SNI/SSRF egress proxy (`gshelld`) and host-side MCP/kube/git proxies.

## Table of Contents

- [Why `gshell` (ROI at a Glance)](#why-gshell-roi-at-a-glance)
- [Quick Start](#quick-start)
- [Key Highlights](#key-highlights)
- [Documentation](#documentation)

## Why `gshell` (ROI at a Glance)

| Dimension | `bwrap` / Namespace-Only | Full microVM (`openshell-driver-vm`) | **`gshell` (`gVisor` + `gshelld`)** |
|---|---|---|---|
| **Kernel Attack Surface** | Shared host kernel (~350+ syscalls) | Separate guest kernel in VM | **Memory-safe Go userspace kernel** (narrow host seccomp surface) |
| **Startup Latency** | `< 20 ms` | Multi-second VM boot | **`< 80 ms`** Sentry startup (Gofer default `--directfs=false`) |
| **Memory Overhead** | `~5 MB` | **4–8 GiB static RAM** per sandbox | **`0 MB` idle**, **`~25–60 MB` pay-as-you-go** RSS |
| **Host Mount Ceiling** | Arbitrary mounts | **Hard 3-bind-mount limit** | **Arbitrary `ro`/`rw` mounts** (worktrees, `.agents`, custom paths) |
| **Nested Sandboxes** | Blocked under `NoNewPrivs` | Blocked (`NoNewPrivs`) | **Emulated `CLONE_NEWUSER`** + Linux guest Landlock ABI v3 |
| **Egress & Secrets** | None | Gateway proxy in VM path | **Encrypted `GSHELL_ENC_V1` host proxies** (zero host tokens in guest) |

## Quick Start

```bash
cd gshell
make build            # Compile release binaries (gshell, gshelld, gshell-guest)
make install          # Install to ~/.local/bin (+ g{claude,codex,agy,opencode} shims)
make setup            # Install pinned runsc/sentrydarwin, gshelld service, SearXNG, MCPs & Orca plugin
make update           # Post-update refresh: setup, AppArmor check, live tests, Orca wiring
make test             # Run Rust unit tests, script tests, Orca tests, and MCP suites
make smoke-test       # End-to-end smoke test with ephemeral OTLP sink + gshelld + gshell-guest
make pre-commit       # Full 11-step pre-commit gate
```

On **Ubuntu 24.04+** (`kernel.apparmor_restrict_unprivileged_userns=1`), install the scoped AppArmor profile once:

```bash
sudo scripts/install-apparmor-ubuntu.sh --install-dir ~/.local/bin
```

Launch sandboxes from any shell with `gclaude`, `gcodex`, `gagy`, or `gopencode` (`make hermes` adds `ghermes`). For Orca IDE integration, run `make orca` (with Orca closed) and `make orca-plugin` to add the **gVisor Sandboxes** panel (worktree tabs, **Clean up exited/stopped**, **Reload policy**, and **Upgrade outdated**).

## Key Highlights

- **Zero-Secret Guest Execution:** `.kube`, GPG/SSH signing keys, GitHub HTTPS tokens, OAuth2 tokens, and Orca bot tokens stay on the host behind encrypted `GSHELL_ENC_V1` proxies (`gshell kube`, `git_sign`, `git_cred`, `mcp_servers:`, `orca_bot:`).
- **Live Hot-Reload & Upgrades:** `gshell daemon reload` hot-swaps policies, MCPs, and `/run/gshell/kube-seed` kubeconfigs across running sandboxes with zero downtime; `gshell upgrade` and `gshell clean` manage outdated or exited sandboxes.
- **Worktree-Aware Isolation:** Auto-mounts enclosing git repos, worktree common `.git`, and parent repos (`--git-parent-repo <rw|ro|none>`) with read-only `.git/hooks` and secret-file masks.
- **Cross-Platform Plugin Marketplace:** `gshell plugin` & `gshell harness` ship 25 bundled plugins (including `playwright` for headless Chromium testing) across `linux/{amd64,arm64}`, `windows/{amd64,arm64}`, and `macos/arm64`, with optional `host` vs `os` (Landlock/Seatbelt) MCP isolation (`gshell mcp isolate`) and inline tool allow/deny gating.
- **Hermes & Optional Add-ons:** `make hermes` runs persistent Hermes sessions (`gshell session ls|stop|clean`); opt-in `make firecrawl` and `make safe-docker` extend `safe-fetch` with JS rendering and rootless `runsc` containers.

## Documentation

| Guide | Contents |
|---|---|
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Crate layout, layered org/user config, `rustup` host mode, `systemd` control, packaging, and CLI reference |
| [docs/SECURITY.md](docs/SECURITY.md) | `GSHELL_ENC_V1` sockets, air-gapped egress, filesystem/worktree confinement, git sign/cred proxies, and all 18 kill-switch flags |
| [docs/INTEGRATIONS.md](docs/INTEGRATIONS.md) | Host MCP Gateway (`mcp_servers:`), Google Workspace MCP, `gshell kube`, plugins, Hermes, Orca Bot Bridge, live upgrades, Firecrawl, Safe Docker |
| [CHANGES.md](CHANGES.md) | Release and unreleased changelog |
| [skills/gshell/SKILL.md](skills/gshell/SKILL.md) | Agent troubleshooting & operational reference |
