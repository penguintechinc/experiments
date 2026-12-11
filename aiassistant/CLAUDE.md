# Agentic Assistant — Repository Standards

**Precedence:** `~/.claude/rules/*.md` overrides this file on any conflict. Application-specific details live in [docs/APP_STANDARDS.md](docs/APP_STANDARDS.md).

## Two-Plane Architecture

| Plane | Path | Binary | Responsibility |
|-------|------|--------|----------------|
| **Client** | `wrapper/` | `aa` | Lightweight Rust CLI + 5-harness hook adapter; **zero DB or LLM deps** |
| **Server Appliance** | `server/` + `webui/` | `aa-server` | Stateful appliance owning PostgreSQL + `pgvector`, OIDC, LLM providers, distiller, GitHub sync, and React WebUI |

- Shared wire contracts live in `proto/`; shared domain types live in `crates/`.
- `wrapper/` (`aa`) communicates with `aa-server` exclusively via Tonic gRPC over UDS, TCP (`127.0.0.1:50055`), or `AF_VSOCK` (`CID:50055`).

## Explicit `client.md` / `backend-rust.md` Transport Override

- **Override:** While `backend-rust.md` restricts in-cluster Rust services to Tonic gRPC only, `aa-server` runs as a local/VMM appliance and **additionally serves a localhost-only (`127.0.0.1:3847`) HTTP/WebSocket bridge** for the embedded React WebUI, Orca iframe, and IDE/Claude panel mods.
- **Boundary:** Port `3847` MUST bind to loopback (`127.0.0.1` inside host/container port mapping or private VMM bridge only) and never expose unauthenticated external ingress. All `aa` hook/CLI and programmatic appliance calls remain Tonic gRPC (`:50055` / UDS / `AF_VSOCK`).

## Host Runtime & Database Migrations

- **Container Runtime:** Host uses `nerdctl` (`/home/linuxbrew/.linuxbrew/bin/nerdctl`); `docker` is absent on this workstation. All scripts and `Makefile` targets detect `nerdctl` first and fall back to `docker`.
- **No Auto-Migrations:** `aa-server` **never** runs schema migrations automatically on startup. Run `./scripts/migrate.sh` (or `make migrate`) explicitly as `aa_migrate` before starting `aa-server` (which connects as `aa_app` with `NOBYPASSRLS`).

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
make db-up       # Provision db.env (0600) and start pgvector container
make migrate     # Apply DB migrations explicitly via aa_migrate
make build       # Build Rust workspace (--locked)
make test        # Run unit tests + webui tests
make pre-commit  # Run lint, test-security, build, smoke-test, and test
```
