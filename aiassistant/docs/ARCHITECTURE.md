# Architecture

## Table of Contents

- [Two-Plane Design](#two-plane-design)
  - [Plane Responsibilities](#plane-responsibilities)
- [Two-Plane Protocol](#two-plane-protocol)
- [Cross-Repo Context Isolation, Forums & Unicast DMs](#cross-repo-context-isolation-forums--unicast-dms)
- [Pure-Rust Sidecar LLM & Embedding Pipeline](#pure-rust-sidecar-llm--embedding-pipeline)
- [Database Roles & Row-Level Security (RLS)](#database-roles--row-level-security-rls)
- [5-Harness Hook Contracts](#5-harness-hook-contracts)
- [Deployment Templates: Docker vs VMM](#deployment-templates-docker-vs-vmm)

## Two-Plane Design

```mermaid
flowchart LR
  Client["Client Plane: aia CLI / 5-Harness Hooks / aia edge"] -->|"Tonic gRPC (:50055 / UDS / AF_VSOCK) + WSS (:3848)"| Server["Server Appliance (aia serve)"]
  UI["Orca iframe / Claude & IDE Panel Mods"] -->|"HTTP/WS (127.0.0.1:3847)"| Server
  Distill["Scheduler (aa-distiller / supercronic)"] -->|"distill --once / sync-all"| Server
  Server -->|"SQL (aa_app, RLS)"| DB["SQLite (WAL + FTS5, default) / Legacy pgvector"]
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
| Edge WSS / HTTPS | `wss://127.0.0.1:3848/v1/ws` | `aia` CLI/hooks, MCP, Orca, OpenCode | Auto-generated CA (`edge-ca.pem` via `rcgen`) + `tokio-rustls` (`aws-lc-rs`), mandatory Bearer JWT + per-route OIDC scopes, CSWSH `Origin` rejection, offline L1 cache & spool |
| HTTP / WebSocket bridge | `127.0.0.1:3847` | Embedded React WebUI, Orca iframe, IDE panels | Loopback-bound only (`client.md` override) |

- Every RPC carries explicit `api_version` routing (`v1`) and tenant/user UUID identifiers (never numeric PKs or mutable name slugs across boundaries).
- Unavailable server endpoints or unimplemented protocol versions fail loudly with explicit `tonic::Status` errors.

## Cross-Repo Context Isolation, Forums & Unicast DMs

All workspace-scoped data is keyed on the canonical repository root resolved via `git::discover_git_info` so linked worktrees share context while distinct repositories stay isolated.

```mermaid
flowchart LR
  subgraph RepoA["Repo A (canonical root)"]
    AState["Memories / Lessons / Tasks / Graph / Radar / Forum"]
    ASess["Session A"]
  end
  subgraph Boundary["Allowed Cross-Repo Channels"]
    EA["ScopeCode::User + DomainCode::Ea notes & prefs"]
    DM["Addressed unicast DM / handoff (PII-sanitized if non-operator)"]
  end
  subgraph RepoB["Repo B (canonical root)"]
    BState["Memories / Lessons / Tasks / Graph / Radar / Forum"]
    BSess["Session B"]
  end
  AState x--x|"blocked"| BState
  ASess --> EA --> BSess
  ASess --> DM --> BSess
```

| Data Category | Cross-Repo? | Enforcement / Surface |
|---------------|-------------|-----------------------|
| Workspace, team, and non-EA memories & team lessons | Strictly intra-repo | Filtered by canonical `workspace_path` in Postgres, SQLite, gRPC, HTTP, and offline Edge WSS cache |
| DEV code graph entities & edges | Strictly intra-repo | Scoped by `workspace_path` in DB and `universal_action` |
| Kanban boards, tasks & unaddressed handoffs | Strictly intra-repo | Scoped by `workspace_path` in DB, hooks, and offline Edge WSS cache |
| Peer pane collision radar | Strictly intra-repo | Filtered to caller `workspace_id` (falling back to `workspace_root`) |
| Intra-repo forums (`forum_topics`, `forum_posts`) | Strictly intra-repo | `aia forum`, MCP `forum.*`; non-operator cross-repo topic access rejected |
| EA personal preferences/notes (`ScopeCode::User` + `DomainCode::Ea`) | Cross-repo allowed | `workspace_path` normalized empty so personal EA prefs travel across repos |
| Explicitly addressed unicast DMs (`direct_messages`) & handoffs | Cross-repo allowed | `to_session_id` or `to_pane_id` required; broadcast DMs rejected (`InvalidInput`) |

- **Intra-Repo Forums (migration 5: `forum_topics`, `forum_posts`):** Operator-monitored message boards scoped strictly to the active repository for plans, tasks, memories, context, and swarm coordination. Pinned operator directives sort first in reads and hook injections. Writes with `author_kind=operator` or `post_kind=operator_directive` (or `directive` on Edge WSS) require `rules:admin` (`SCOPE_RULES_ADMIN`) in both gRPC (`grpc.rs`) and Edge WSS (`ws_server.rs`).
- **Unicast Direct Messages (migration 5: `direct_messages`):** Point-to-point messages addressed to a specific `to_session_id` or `to_pane_id` (intra- or inter-repo) via `aia dm` and MCP `dm.*`. Broadcast DMs without a recipient are rejected (`InvalidInput`), and cross-repo non-operator DMs are PII/secret-sanitized before storage and delivery.

## Pure-Rust Sidecar LLM & Embedding Pipeline

`aa-agent` runs sidecar extraction and embeddings using pure-Rust `reqwest` + `rustls` (`aws-lc-rs` + `webpki-roots` — zero OpenSSL, `ring`, or Python). Inference executes via HTTP APIs or headless CLI clients; no embedded in-process weight runtime (such as `candle` or `llama.cpp`) is bundled in the `aia` binary.

| Family | Providers (`[llm].provider`) | Default Endpoint / Binary | Key Notes |
|--------|------------------------------|---------------------------|-----------|
| **Pure-Rust HTTP API** | `ollama` (default), `anthropic`, `openai`, `gemini` | `ollama`: `http://127.0.0.1:11434` (`gemma4:e4b`); `anthropic`: `/v1/messages`; `openai`: `/chat/completions`; `gemini`: `:generateContent` | Uses `rustls` (`aws-lc-rs`); Gemini supports `thinking_level` (`minimal\|low\|medium\|high\|xhigh`) |
| **Headless CLI Subprocess** | `antigravity-cli` (`agy`), `claude-cli` (`claude`), `codex-cli` (`codex`) | Local CLI binary (override via `llm.base_url`) | No API key required; spawned with `AA_HOOKS_DISABLED=1` and `kill_on_drop(true)` |

- **Embeddings & Pure-Rust Vector Search:** 768-dimensional `EmbeddingProvider` implementations (`OllamaEmbedder` `nomic-embed-text`, `OpenAiEmbedder` `text-embedding-3-small`, `GeminiEmbedder` `gemini-embedding-2`; CLI/Anthropic providers fall back to `OllamaEmbedder`) sit behind `CachedEmbedder` (2,048-entry bounded LRU cache). SQLite stores little-endian `f32` BLOBs and runs pure-Rust exact cosine similarity fused with FTS5 via RRF (`aa-db::sqlite_vec`); legacy Postgres retains `pgvector` `halfvec(768)` HNSW.
- **3-Tier Credential Resolution (no plaintext keys in TOML):** `env` (`llm.api_key_env`) -> `aa_protocol::secrets` (OS Keychain on Linux/Windows; ChaCha20-Poly1305 `0600` encrypted `api-keys.enc` on macOS via `aia auth set-key`) -> OpenShell Gateway (`openshell provider get <provider>`). Fails loudly with `MissingCredential` when none provides a secret.
- **Gating:** Runs only when `llm.enabled = true` and the kill-switch flag `agentic-assistant.disable-sidecar-llm` is OFF.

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
| **Claude Code** | JSON stdin/stdout + Edge WSS (`:3848`) | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PreCompact`, `SubagentStart`, `SubagentStop`, `Stop` | Non-zero exit/JSON decision controls tool gate |
| **OpenAI Codex CLI** | JSON / wrapper invocation | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `Stop` | Structured envelope + timeout-bounded context recall |
| **Gemini CLI / Antigravity (AGY)** | JSON stdin/stdout + Edge WSS (`:3848`) | `SessionStart`, `PreInvocation`, `PreToolUse`, `PostToolUse`, `PostInvocation`, `SubagentStart`, `SubagentStop`, `Stop` | CamelCase/env swarm lineage (`conversationId`, `parentConversationId`, `rootConversationId`), `workspacePaths`, PascalCase `toolCall` args, anchor-safe subagent `pane_id`, bounded 64 KiB `transcriptPath` tailing |
| **Orca** | Plugin hooks over Edge WSS (`:3848`) | `agent.prompt.before`, `agent.tool.before`, `agent.tool.after` | Forwards `ORCA_PANE_KEY` with Bearer JWT + `edge-ca.pem`; board-scoped sidebar panel |
| **OpenCode** | Plugin / Edge WSS (`:3848`) | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `SubagentStart`, `SubagentStop`, `Stop` | Normalized payload forwarded over authenticated WSS (`ws_server.rs`) with gRPC fallback |

## Deployment Templates: Docker vs VMM

| Aspect | Docker / nerdctl (`deploy/docker/`) | KVM / VMM (`deploy/vmm/`) |
|--------|------------------------------------|---------------------------|
| **Target use** | Local developer appliance & CI integration | Isolated hardware-virtualized appliance & Gough `lxd_vm` promotion |
| **Runtime** | `nerdctl compose` (primary) / `docker compose` | QEMU/KVM (`-accel kvm`) + cloud-init (`cidata`) + `biome.json` |
| **Database** | `pgvector/pgvector:pg17-bookworm` (`999:999`, `5433:5432`) | PostgreSQL 17 + `pgvector` inside guest (`127.0.0.1:5432`) |
| **Transport** | `127.0.0.1:50055` (gRPC) + `127.0.0.1:3847` (HTTP/WS) | `vhost-vsock-pci` (`CID:50055`) or user-mode `hostfwd` (`50055`/`3847`) |
| **Scheduler** | Dedicated `aa-distiller` container (`supercronic`) | Dedicated `aa-distiller.service` systemd unit (`supercronic`) |
