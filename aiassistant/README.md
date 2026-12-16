# Agentic Assistant (`aiassistant/`)

Cross-harness AI **Executive Assistant (EA)**, **Technical Program Manager / Kanban (TPM)**, and **hybrid Dev Code-Graph (DEV)** sidecar for **Claude Code, Codex, Antigravity (AGY), OpenCode, and Orca**. Supersedes `agentic-kanban/`.

![Agentic Assistant Orca Kanban Plugin Sidebar](docs/screenshots/orca-kanban-sidebar.png)

## Key Capabilities

- **Three Independently Toggleable Modes (`[modes]`)**:
  - **EA**: Personal preferences, facts, notes, and cross-session semantic/FTS recall with cosine `>= 0.90` contradiction superseding.
  - **TPM**: Worktree-shared Kanban boards/tasks (with 5-minute `done` age-off and `.TODO`/`.PLAN` import), cross-pane collision radar, agent handoffs, architectural guardrails, doc watches, and team lessons.
  - **DEV**: Lightweight hybrid top-level code structure & library dependency graph (`repository -> crate/package/service -> library`), refreshed incrementally via SHA-256 manifest hashing on manifest edits and mutating `git`/`gh`/package-manager commands.
- **First-Class Subagent Support & Crash Recovery**:
  - Wires `SubagentStart`/`SubagentStop` and `agent_id` scoping across Kanban, RAG, DEV graph, and peer-collision radar.
  - Tracks live subagent breadcrumbs (`touched_files`, `completed_actions`, `in_flight_action`), auto-detects stalled/crashed subagents, marks their Kanban card `blocked`, persists a DB handoff, and injects a `Subagent Progress / Crash Recovery` report into the parent session.
- **Dual Storage Backends**:
  - **Local zero-Docker mode**: Embedded SQLite (`DB_TYPE=sqlite`, WAL + FTS5 + pure-Rust exact cosine RRF).
  - **Team / K8s mode**: PostgreSQL 17 + `pgvector` (`halfvec(768)` HNSW indexes, Row-Level Security, optional OIDC auth).
- **Low-Overhead Tooling & Native 5-Harness Plugins**:
  - **Code-Mode Programmatic MCP** (`aa mcp` exposing `aa_discover` + `aa_exec`, ~977 bytes, up to 16 batched calls) + **UTCP 1.0.0** (`GET /api/v1/utcp`) + `aa` CLI + LSP bridge.
  - Native plugin bundles for Claude Code (`.claude-plugin/` + sidebar mod), Codex (`.codex-plugin/`), Antigravity (`plugin.json`), OpenCode (`agentic-assistant.ts`), and Orca (`local.agentic-assistant`).
- **Dual API-Key + CLI Sidecar LLMs**: Supports Gemini / `antigravity-cli`, Anthropic / `claude-cli`, OpenAI / `codex-cli`, and Ollama, with OS Keychain (`aa auth set-key`) and OpenShell Gateway key resolution.

## Quick Start

```bash
# Build workspace
cargo build --release --locked --bin aa --bin aa-server

# Zero-Docker local SQLite setup
DB_TYPE=sqlite aa-server migrate up
DB_TYPE=sqlite aa-server serve

# Install hooks, Code-Mode MCP, and native plugins for all 5 harnesses
aa hooks install --harness all
aa hooks status
```

## Architecture

- `crates/protocol/` — Shared protobuf, config, enums, and PII sanitizer.
- `server/` — `aa-server` daemon (Tonic gRPC, Axum HTTP/WebSocket, SeaORM dual Postgres/SQLite DAL, sidecar LLM worker, skill distiller, React WebUI).
- `wrapper/` — `aa` CLI, local UDS edge proxy (`aa edge`), Code-Mode MCP server (`aa mcp`), LSP server, and 5-harness plugin bundles (`wrapper/integrations/`).

## License

Mozilla Public License 2.0 (`MPL-2.0`) — see the repository [LICENSE](../LICENSE).
