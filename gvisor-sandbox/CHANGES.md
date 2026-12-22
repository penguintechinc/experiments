# gVisor Agent Sandbox (`gshell`) — Changelog

## v0.1.0 — Initial gVisor Sandbox & Safe-Fetch MCP Implementation

- **Rust Workspace (`crates/gshell-core`, `gshelld`, `gshell`, `gshell-guest`)**:
  - Implemented zero-external-crypto SHA-256 / HMAC-SHA256 (`crypto.rs`), YAML 1.2 parser/serializer (`yaml.rs`), fail-closed PostHog kill-switch flags (`flags.rs`), and OTLP HTTP/JSON telemetry + structured `tracing` (`telemetry.rs`).
  - Built `gshelld` host daemon with `0700` control UDS JSON-RPC lifecycle management and per-sandbox HMAC-authenticated L7/TLS-SNI/SSRF/`/proc`-attributed egress proxy.
  - Built `gshell` CLI (`run`, `run --dry-run`, `policy lint`, `tools verify/list`, `rootfs build`, `ps`, `logs`, `clean`, `daemon stop`) targeting Linux `runsc` (`systrap`, `--directfs`) and macOS `mrene/gvisor` `sentrydarwin` (`hvf`, Seatbelt).
  - Built `gshell-guest` loopback `CONNECT` bridge reading `GSHELL_HMAC_SECRET` from environment variables.
- **Declarative Configs & Scripts (`config/gshell/`, `scripts/`)**:
  - Authored `agent-policy.yaml` (OpenShell v1 superset), `tools.yaml` (digest-pinned Ubuntu 24.04 + SHA256-pinned security tools + BuildKit wrappers), `daemon.toml`, and `searxng-settings.yml`.
  - Authored Bash 3.2 setup, rootfs build, keychain injection, Orca SQLite integration, and no-stubs enforcement scripts.
- **Safe Read-Only Web Fetch MCP (`mcp/safe-fetch/`)**:
  - Ported `safe_fetch.py` with `GSHELL_*` env precedence over `OPENSHELL_*`, `host.gshell.internal:18888` / `127.0.0.1:18888` SearXNG support, `gshell run` support in `safe_exec`, and hardened CGNAT + IPv4-mapped IPv6 SSRF checks.
  - Ported Bash 3.2 `hook-enforce-safe-fetch.sh` without `|| true` masking and wrote 18 stdlib `unittest` tests in `tests/test_safe_fetch.py`.
- **Verification & Docs (`Makefile`, `test/smoke-test.sh`, `skills/`, `README.md`)**:
  - Added end-to-end `test/smoke-test.sh` verifying real release binaries, policy lint parity, dry-run specs, UDS registration, HMAC `407`, SSRF/deny `403`, allowed echo `200`, audit logs, cleanup, and non-zero OTLP signal counts.
  - Documented `bwrap` vs. `gVisor` vs. `microVM` trade-offs, architecture, and troubleshooting in `README.md` and `skills/*/SKILL.md`.
