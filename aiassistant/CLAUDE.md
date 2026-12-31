# Agentic Assistant — Repository Standards

**Precedence:** `~/.claude/rules/*.md` overrides this file on any conflict. Application-specific details live in [docs/APP_STANDARDS.md](docs/APP_STANDARDS.md).

## Table of Contents

- [Two-Plane Architecture](#two-plane-architecture)
- [Explicit `client.md` / `backend-rust.md` Transport Override](#explicit-clientmd--backend-rustmd-transport-override)
- [Host Runtime & Database Migrations](#host-runtime--database-migrations)
- [Mandatory Implementation Constraints](#mandatory-implementation-constraints)
- [Quick Commands](#quick-commands)

## Two-Plane Architecture

| Plane | Path | Binary | Responsibility |
|-------|------|--------|----------------|
| **Client** | `wrapper/` | `aia` | Single unified Rust binary: CLI, 5-harness hooks, MCP, LSP, and remote WSS Edge proxy (`aia edge`); no direct DB drivers in wrapper crates |
| **Server Appliance** | `server/` + `webui/` | `aia` (`aia serve` / `aia server`) | Built into the single `aia` binary: runs Tonic gRPC (`:50055`), HTTP/WebUI (`:3847`), embedded WSS Edge (`:3848` by default, `--no-edge` for headless containers), embedded SQLite default (plus legacy/frozen PostgreSQL + `pgvector`), OIDC, LLM providers, distiller, and GitHub sync |

- Shared wire contracts live in `proto/`; shared domain types live in `crates/`.
- `wrapper/` (`aia`) communicates with `aia serve` via local WSS Edge (`wss://127.0.0.1:3848/v1/ws`) and Tonic gRPC over UDS, TCP (`127.0.0.1:50055`), or `AF_VSOCK` (`CID:50055`).

## Explicit `client.md` / `backend-rust.md` Transport Override

- **Override:** While `backend-rust.md` restricts in-cluster Rust services to Tonic gRPC only, `aia serve` runs as a local/VMM appliance and **additionally serves a localhost-only (`127.0.0.1:3847`) HTTP/WebSocket bridge** for the embedded React WebUI, Orca iframe, and IDE/Claude panel mods.
- **Boundary:** Port `3847` MUST bind to loopback (`127.0.0.1` inside host/container port mapping or private VMM bridge only) and never expose unauthenticated external ingress. All `aia` hook/CLI and programmatic appliance calls remain Tonic gRPC (`:50055` / UDS / `AF_VSOCK`) or authenticated localhost WSS (`:3848`).

## Host Runtime & Database Migrations

- **Storage Policy (SQLite Default, Postgres/pgvector Frozen):** Embedded SQLite (`aia migrate up` / `aia serve`, no env vars required) is the default and actively supported backend. Future PostgreSQL + `pgvector` development/support is discontinued as this experiment migrates under **WaddleAI**; existing Postgres/`pgvector` code, migrations, and scripts MUST NOT be removed due to the open-source commitment.
- **Container Runtime:** Host uses `nerdctl` (`/home/linuxbrew/.linuxbrew/bin/nerdctl`); `docker` is absent on this workstation. All scripts and `Makefile` targets detect `nerdctl` first and fall back to `docker`.
- **No Auto-Migrations:** `aia serve` / `aia server` **never** runs schema migrations automatically on startup. Run `aia migrate up` (or `./scripts/migrate.sh` / `make migrate` for legacy Postgres as `aa_migrate`) explicitly before starting the server.

## Mandatory Implementation Constraints

- **Toolchain:** Rust `1.98.0` (`rust-toolchain.toml`), `Cargo.lock` committed (never gitignored).
- **TLS & Crypto:** `rustls` with `aws-lc-rs` and `webpki-roots` only — zero `openssl`, `openssl-sys`, `native-tls`, or `ring` (enforced by `deny.toml`).
- **Std & Crates:** `time`/`jiff` (never `chrono`), `std::sync::OnceLock`/`LazyLock` (never `once_cell`), `tracing` (never `log`).
- **Error Handling:** Zero `.unwrap()` or `.expect()` outside `#[cfg(test)] mod tests`. Zero stubs, `TODO`/`FIXME`/`unimplemented!()`/`todo!()`, or silent fallbacks — unavailable paths fail loudly.
- **Async Locks:** Never hold `std::sync::Mutex`/`RwLock` guards across `.await`; use generation counters on cached state.
- **Observability:** Mandatory OTel logs + metrics + traces via `OTEL_*` env vars; dead exporter never fails requests.
- **Coordination:** Multi-platform crash-recovery state uses gitignored `.TODO` and `.PLAN`.
- **Shell Scripts:** Bash 3.2-compatible (`set -euo pipefail`, no `declare -A`, `mapfile`, `&>>`, zero `|| true`).

## Quick Commands

```bash
make setup       # Verify toolchain, cargo-deny, hadolint, and container CLI
make db-up       # Provision db.env (0600) and start pgvector container (legacy Postgres/pgvector)
make migrate     # Apply DB migrations explicitly via aa_migrate (legacy Postgres/pgvector)
make build       # Build Rust workspace (--locked)
make test        # Run unit tests + webui tests
make pre-commit  # Run lint, test-security, build, smoke-test, and test
```
