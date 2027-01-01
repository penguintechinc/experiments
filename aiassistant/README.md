# Agentic Assistant (`aiassistant/`)

Cross-harness AI **Executive Assistant (EA)**, **Technical Program Manager / Kanban (TPM)**, and **hybrid Dev Code-Graph (DEV)** sidecar for **Claude Code, Codex, Antigravity (AGY), OpenCode, and Orca**. Supersedes `agentic-kanban/`.

![Agentic Assistant Orca Kanban Plugin Sidebar](docs/screenshots/orca-kanban-sidebar.png)

## Table of Contents

- [Key Capabilities](#key-capabilities)
- [Quick Start](#quick-start)
- [Architecture](#architecture)
- [Documentation](#documentation)
- [License](#license)

## Key Capabilities

- **Three Independently Toggleable Modes (`[modes]`)**:
  - **EA**: Personal preferences, facts, notes, and cross-session semantic/FTS recall with cosine `>= 0.90` contradiction superseding.
  - **TPM**: Worktree-shared Kanban boards/tasks (with 5-minute `done` age-off and `.TODO`/`.PLAN` import), cross-pane collision radar, agent handoffs, architectural guardrails, doc watches, and team lessons.
  - **DEV**: Lightweight hybrid top-level code structure & library dependency graph (`repository -> crate/package/service -> library`), refreshed incrementally via SHA-256 manifest hashing on manifest edits and mutating `git`/`gh`/package-manager commands.
- **First-Class Subagent Support, Swarm Isolation & Crash Recovery**:
  - Wires `SubagentStart`/`SubagentStop` and `agent_id` scoping across Kanban, RAG, DEV graph, and peer-collision radar, including Antigravity swarm sub-agent tracking (`conversationId`/`parentConversationId`/`rootConversationId` lineage, `workspacePaths`, PascalCase `toolCall` args, bounded 64 KiB `transcriptPath` tailing).
  - Enforces strict cross-repo isolation: **only** `ScopeCode::User` + `DomainCode::Ea` personal preferences/notes and explicitly addressed unicast DMs/handoffs cross repository boundaries. Workspace/non-EA memories, team lessons, Kanban tasks/plans, code graphs, peer pane radar, and operator-monitored intra-repo forums (`aia forum`, pinned operator directives requiring `rules:admin`) stay strictly intra-repo. Broadcast DMs are rejected and cross-repo non-operator DMs are PII-sanitized (`aia dm`).
  - Tracks live subagent breadcrumbs (`touched_files`, `completed_actions`, `in_flight_action`), auto-detects stalled/crashed subagents, marks their Kanban card `blocked`, persists a DB handoff, and injects a `Subagent Progress / Crash Recovery` report into the parent session.
- **Storage Backends**:
  - **Embedded SQLite (Default / Active)**: Zero-Docker local storage (`~/.local/share/agentic-assistant/aa.db` when `DB_TYPE`/`DATABASE_URL` are unset; WAL + FTS5 + pure-Rust exact cosine RRF).
  - **PostgreSQL 17 + `pgvector` (Legacy / Frozen)**: Future development and support are discontinued as Agentic Assistant migrates under **WaddleAI**; existing support (`halfvec(768)` HNSW indexes, Row-Level Security, optional OIDC auth) is retained as-is under our open-source commitment and is not removed.
- **Low-Overhead Tooling & Native 5-Harness Plugins**:
  - **Code-Mode Programmatic MCP** (`aia mcp` exposing `aa_discover` + `aa_exec`, ~977 bytes, up to 16 batched calls) + **UTCP 1.0.0** (`GET /api/v1/utcp`) + `aia` CLI + LSP bridge.
  - Native plugin bundles for Claude Code (`.claude-plugin/` + sidebar mod), Codex (`.codex-plugin/`), Antigravity (`plugin.json`), OpenCode (`agentic-assistant.ts`), and Orca (`local.agentic-assistant`).
- **Pure-Rust Sidecar LLM & Vector Stack (`aa-agent` + `sqlite_vec`)**:
  - Pure-Rust `reqwest`/`rustls` (`aws-lc-rs` + `webpki-roots`, zero OpenSSL/`ring`/Python) HTTP clients for Ollama (default `gemma4:e4b` + `nomic-embed-text`), Anthropic, OpenAI, and Gemini, plus headless CLI subprocess backends (`antigravity-cli` / `agy`, `claude-cli`, `codex-cli`, spawned with `AA_HOOKS_DISABLED=1`).
  - Pairs a 2,048-entry bounded LRU 768-dim embedding cache with pure-Rust exact cosine similarity + RRF in SQLite (`aa-db::sqlite_vec`); no embedded in-process weight runtime (e.g., `candle`/`llama.cpp`) is bundled in `aia`.
  - Uses 3-tier secret resolution (env var -> OS Keychain on Linux/Windows or macOS `0600` encrypted `api-keys.enc` via `aia auth set-key` -> OpenShell Gateway).

## Quick Start

```bash
# Build unified binary
cargo build --release --locked --bin aia

# Zero-Docker local SQLite setup (default when DB_TYPE / DATABASE_URL are unset)
aia migrate up
aia serve

# Install hooks, Code-Mode MCP, and native plugins for all 5 harnesses
aia hooks install --harness all
aia hooks status

# Intra-repo forums, unicast DMs, and API key management
aia forum topics
aia forum read --topic swarm
aia forum post --topic swarm "Status update"
aia dm send --to-session <session-id> [--to-workspace <path>] "Message"
aia dm inbox
aia dm ack <uuid>
aia auth set-key GEMINI_API_KEY
```

## Architecture

- `crates/protocol/` — Shared protobuf, config, enums, PII sanitizer, and OS-specific secret storage.
- `server/` — Server daemon library (`aa-daemon`, embedded inside the unified `aia` binary via `aia serve` / `aia server`): Tonic gRPC, Axum HTTP/WebSocket, embedded WSS edge listener, SeaORM SQLite/legacy-Postgres DAL, sidecar LLM worker, skill distiller, and React WebUI.
- `wrapper/` — Unified `aia` CLI (`aia serve`, `aia edge`, `aia mcp`, `aia lsp`, `aia hook`, plus EA/TPM workflows) and 5-harness plugin bundles (`wrapper/integrations/`).

## Documentation

| Guide | Contents |
|---|---|
| [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) | Protocol, Edge WSS, cross-repo isolation, forums/DMs, pure-Rust sidecar LLM/embeddings, SQLite/pgvector DAL, and 5-harness contracts |
| [docs/DEVELOPMENT.md](docs/DEVELOPMENT.md) | Local dev setup, LLM/embedding configuration, forum/DM workflows, and Docker/VMM appliances |
| [docs/TESTING.md](docs/TESTING.md) | Unit, integration, smoke, and E2E test suites |
| [docs/APP_STANDARDS.md](docs/APP_STANDARDS.md) | Coding, security, and observability standards |
| [docs/PRE_COMMIT.md](docs/PRE_COMMIT.md) | Pre-commit gates and checks |

## License

Mozilla Public License 2.0 (`MPL-2.0`) — see the repository [LICENSE](../LICENSE).
