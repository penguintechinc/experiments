# Architecture

## Two-Plane Design

```
+-------------------------------------------+      Tonic gRPC (rustls / UDS / AF_VSOCK)      +--------------------------------------------------+
| Client Plane (`wrapper/` -> `aia`)        | ---------------------------------------------> | Server Appliance (`aia serve` / `aia server`)    |
| - 5-Harness Hook Adapters & Edge WSS      |   :50055 | unix.sock | vsock CID:50055         | - Tonic gRPC Server + `grpc.health.v1` + WSS     |
| - Zero DB / Zero LLM dependencies         |                                                | - Localhost WebUI/IDE HTTP+WS Bridge (:3847)     |
+-------------------------------------------+                                                | - OIDC / Tenant Isolation / Tokenization         |
                                                                                             | - LLM Providers / Vector Search / GitHub Sync    |
+-------------------------------------------+                                                +------------------------+-------------------------+
| Orca iframe / Claude & IDE Panel Mods     | ---- HTTP/WS (127.0.0.1:3847) ----------------->                          | SQL (`aa_app`, RLS enforced)
+-------------------------------------------+      + Tonic gRPC (:50055 / AF_VSOCK)                                   v
                                                                                             +---------------------------------------------------------+
+-------------------------------------------+                                                | Embedded SQLite (default, WAL + FTS5)                   |
| Scheduler (`aa-distiller` / supercronic)  | ---- `distill --once` / `sync-all` ----------> | Legacy: PostgreSQL 17 + pgvector (frozen, OSS compat)   |
+-------------------------------------------+                                                +---------------------------------------------------------+
```

### Plane Responsibilities

- **Client Plane (`wrapper/` -> `aia` CLI / hooks / remote edge):** Thin CLI and hook dispatcher compiled into the single unified `aia` binary (can also run standalone `aia edge` against a remote server). Translates harness-specific hook payloads into canonical `proto/` gRPC/WSS requests.
- **Server Appliance (`server/` -> `aia serve` / `aia server` + `webui/`):** Compiled into the unified `aia` binary; runs Tonic gRPC (`:50055`), HTTP/WebUI (`:3847`), and the embedded WSS Edge listener (`:3848` by default, `--no-edge` for headless containers), alongside persistence (**Embedded SQLite (default, WAL + FTS5)** plus **Legacy PostgreSQL 17 + `pgvector` (frozen, retained for OSS compatibility)**), OIDC authentication, tenant authorization, LLM provider routing, background distillation, GitHub issue/PR synchronization, and the embedded React WebUI.
- **Shared Crates (`crates/` & `proto/`):** Protobuf definitions (`agentic_assistant.v1`) and shared pure-Rust domain models/helpers.

## Two-Plane Protocol

| Transport | Endpoint | Consumers | Auth / TLS |
|-----------|----------|-----------|------------|
| Tonic gRPC over TCP | `127.0.0.1:50055` (or VMM private NIC) | `aia` CLI/hooks, Orca, panel mods | `rustls` (`aws-lc-rs`) + JWT/OIDC or local socket trust |
| Tonic gRPC over UDS | `$XDG_RUNTIME_DIR/agentic-assistant/aa.sock` | Local `aia` hooks | Peer UID + OIDC context |
| Tonic gRPC over `AF_VSOCK` | `vsock://<cid>:50055` | Host `aia` -> isolated KVM guest | `rustls` + JWT/OIDC |
| HTTP / WebSocket bridge | `127.0.0.1:3847` | Embedded React WebUI, Orca iframe, IDE panels | Loopback-bound only (`client.md` override) |

- Every RPC carries explicit `api_version` routing (`v1`) and tenant/user UUID identifiers (never numeric PKs or mutable name slugs across boundaries).
- Unavailable server endpoints or unimplemented protocol versions fail loudly with explicit `tonic::Status` errors.

## Database Roles & Row-Level Security (RLS)

> **Note:** PostgreSQL + `pgvector` is frozen and future support is discontinued as Agentic Assistant migrates under **WaddleAI**; it is retained intact for open-source backwards compatibility, while standalone local deployments default to embedded SQLite.

| Role | Privileges | Purpose | Used By |
|------|-----------|---------|---------|
| `aa_migrate` | `NOSUPERUSER NOCREATEDB NOCREATEROLE`, owns schema DDL | Runs schema migrations (`up`/`down`/`status`) | `./scripts/migrate.sh` (`make migrate`) ONLY |
| `aa_app` | `NOSUPERUSER NOCREATEDB NOCREATEROLE NOBYPASSRLS`, DML only (`SELECT`, `INSERT`, `UPDATE`, `DELETE`) | Runtime reads/writes subject to Postgres RLS | `aia server serve`, `aia server distill` |

- `aia serve` / `aia server` **never** executes DDL or automatic migrations on startup.
- Default privileges granted in `deploy/docker/initdb/01-init-roles-ext.sh` ensure future tables, sequences, and functions created by `aa_migrate` are accessible to `aa_app` while preserving RLS enforcement (`NOBYPASSRLS` + non-owner).
- Tenant isolation binds `app.tenant_id` per transaction/session; PII lives strictly in the `users` table and crosses boundaries only as `public_id` UUIDs.

## 5-Harness Hook Contracts

`wrapper/` (`aia`) normalizes stdin/stdout hook protocols across five coding harnesses into canonical `agentic_assistant.v1` events:

| Harness | Transport | Mapped Canonical Events | Hook Contract |
|---------|-----------|------------------------|---------------|
| **Claude Code** | JSON stdin/stdout | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PreCompact`, `Stop` | Non-zero exit/JSON decision controls tool gate |
| **OpenAI Codex CLI** | JSON / wrapper invocation | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop` | Structured envelope + timeout-bounded context recall |
| **Gemini CLI / Antigravity (AGY)** | JSON stdin/stdout | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PreCompact`, `Stop` | Injects recalled context; captures tool telemetry |
| **Cursor** | Hook JSON stdin/stdout | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop` | Returns `continue` / `permission` decisions |
| **OpenCode** | Plugin / CLI hook JSON | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop` | Normalized payload forwarded via Tonic gRPC |

## Deployment Templates: Docker vs VMM

| Aspect | Docker / nerdctl (`deploy/docker/`) | KVM / VMM (`deploy/vmm/`) |
|--------|------------------------------------|---------------------------|
| **Target use** | Local developer appliance & CI integration | Isolated hardware-virtualized appliance & Gough `lxd_vm` promotion |
| **Runtime** | `nerdctl compose` (primary) / `docker compose` | QEMU/KVM (`-accel kvm`) + cloud-init (`cidata`) + `biome.json` |
| **Database** | `pgvector/pgvector:pg17-bookworm` (`999:999`, `5433:5432`) | PostgreSQL 17 + `pgvector` inside guest (`127.0.0.1:5432`) |
| **Transport** | `127.0.0.1:50055` (gRPC) + `127.0.0.1:3847` (HTTP/WS) | `vhost-vsock-pci` (`CID:50055`) or user-mode `hostfwd` (`50055`/`3847`) |
| **Scheduler** | Dedicated `aa-distiller` container (`supercronic`) | Dedicated `aa-distiller.service` systemd unit (`supercronic`) |
