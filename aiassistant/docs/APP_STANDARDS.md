# Application Standards

This document supplements [CLAUDE.md](../CLAUDE.md) and `~/.claude/rules/*.md`. Global org rules take precedence on any conflict.

## Table of Contents

- [Transport & Endpoint Override](#transport--endpoint-override)
- [Rust Stack & Safety Rules](#rust-stack--safety-rules)
- [Database, Tenancy & PII Rules](#database-tenancy--pii-rules)
- [Containers, Scheduling & Licensing](#containers-scheduling--licensing)

## Transport & Endpoint Override

- **gRPC Primary:** `aia serve` (`server/` daemon module in unified `aia` binary) exposes Tonic gRPC (`proto/` `agentic_assistant.v1`) on `:50055`, Unix Domain Socket, and `AF_VSOCK`, plus native `grpc.health.v1`, alongside the embedded authenticated WSS edge listener (`wss://127.0.0.1:3848/v1/ws`, disable via `--no-edge` / `AA_SERVER_NO_EDGE=1`).
- **`client.md` / `backend-rust.md` Override:** `aia serve` serves an embedded HTTP/WebSocket bridge bound strictly to loopback (`127.0.0.1:3847`) for the React WebUI (`webui/dist`), Orca iframe, and Claude/IDE panel mods. No public/cluster external ingress is permitted on port `3847`.

## Rust Stack & Safety Rules

| Concern | Mandatory Choice | Forbidden |
|---------|-----------------|-----------|
| **Toolchain** | Rust `1.98.0` (`rust-toolchain.toml`) | Nightly toolchains, unpinned versions |
| **TLS / Crypto** | `rustls` (`aws-lc-rs` + `webpki-roots`) | `openssl`, `openssl-sys`, `native-tls`, `ring` |
| **Time** | `time` or `jiff` | `chrono` |
| **Lazy Init** | `std::sync::OnceLock` / `LazyLock` | `once_cell` |
| **Logging** | `tracing` + OTel (`opentelemetry-otlp`) | `log` crate, `println!` in server code |
| **Error Handling** | `Result` (`thiserror` / `anyhow`) | `.unwrap()` / `.expect()` outside `#[cfg(test)]` |
| **Async Concurrency** | Generation counters; release sync locks before `.await` | Holding `std::sync::Mutex`/`RwLock` guards across `.await` |
| **Placeholders** | Fail loudly on unavailable paths | `TODO`, `FIXME`, `todo!()`, `unimplemented!()`, silent fallbacks |

- Every public `struct`, `enum`, `trait`, `method`, and `fn` requires a concise 2-3 line `///` doc comment (no ASCII-art dividers).
- **Pure-Rust LLM & Secret Hygiene:** `aa-agent` uses pure-Rust `reqwest`/`rustls` (`aws-lc-rs` + `webpki-roots`) HTTP clients or `AA_HOOKS_DISABLED=1` CLI subprocesses (no embedded C++/Python inference runtime). Credentials resolve strictly via env vars, OS Keychain / `0600` encrypted `api-keys.enc`, or OpenShell Gateway — never plaintext config files.
- `Cargo.lock` must be committed and kept in sync (`--locked` builds).
- Supply-chain policy in [deny.toml](../deny.toml) bans unknown registries, unvetted git sources, PRC mirrors/dependencies, and wildcards.

## Database, Tenancy & PII Rules

- **Storage Policy (SQLite Default, Postgres/pgvector Frozen):** Embedded SQLite is the default and sole actively developed backend for standalone `aiassistant`. Future support for PostgreSQL + `pgvector` is discontinued as this experiment migrates under **WaddleAI**; existing Postgres/`pgvector` code, migrations, and scripts remain intact (never removed) under our open-source commitment, but new features must not require `pgvector`.
- **No Auto-Migrations:** `aia serve` / `aia server` never applies schema migrations at startup. Migrations run explicitly via `aia migrate up` (or `./scripts/migrate.sh` / `make migrate` connecting as `aa_migrate` on legacy Postgres).
- **Least-Privilege Runtime (Legacy Postgres):** `aia server serve` and `aia server distill` connect as `aa_app` (`NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS`) with Postgres RLS enabled on tenant-scoped tables.
- **Entity Identity:** Internal PKs are database-generated `BIGINT`; cross-boundary APIs, gRPC messages, caches, and logs use `public_id` UUIDs (never numeric PKs or mutable name/slug strings). Status/kind/role fields use integer enum codes.
- **PII Boundary:** Raw PII resides solely in `users` inside the server appliance and is never sent to thin client paths, OTel spans/logs/metrics, or external caches.
- **Cross-Repo Context Isolation & Operator Directives:** Only `ScopeCode::User` + `DomainCode::Ea` notes/preferences and explicitly addressed unicast DMs/handoffs cross repository boundaries. Broadcast DMs are rejected (`InvalidInput`), cross-repo non-operator DMs are PII/secret-sanitized, and `forum` writes with `author_kind=operator` or `post_kind=operator_directive` (or `directive`) MUST enforce `rules:admin` (`SCOPE_RULES_ADMIN`) in both gRPC and Edge WSS.

## Containers, Scheduling & Licensing

- **Base Images:** Debian 12 (`bookworm-slim`) with pinned `@sha256:` digests in every stage; non-root `app` user (`10001:10001`), `read_only: true`, stateless runtime (`PGDATA` isolated to stateful `pgvector` service with `# STATEFUL EXCEPTION (approved)`).
- **Scheduling:** Recurring tasks (`distill --once`, `sync-all`) run via `supercronic` (`v0.2.52`, SHA256-verified) in a dedicated `aa-distiller` container/service, never in-process timers or root `cron`.
- **Feature Flags & Telemetry:** Features gate behind PostHog flags (`agentic-assistant.<feature>`, default OFF) and `license.penguintech.io` entitlements (domain bypass only). OTel logs, metrics (incl. histograms), and traces export via `OTEL_EXPORTER_OTLP_*` env vars; exporter failure never breaks requests.
