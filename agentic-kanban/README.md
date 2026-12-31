# Agentic Kanban

Local-first, multi-provider AI agent collaboration board built in **Rust + SQLite + React** with **MCP** support and **GitHub Projects v2** bidirectional sync.

Replaces ad-hoc `.TODO` and `.PLAN` files so agents across providers (**Claude**, **Antigravity**, **Codex**, and humans) can share structured plans, tasks, and handoff notes — backed locally by SQLite (WAL) and synced to GitHub Projects v2 for survivability.

## Table of Contents

- [Architecture](#architecture)
- [Quick Start](#quick-start)
- [MCP Configuration (Claude / Antigravity / Codex)](#mcp-configuration-claude--antigravity--codex)
- [GitHub Projects v2 Sync](#github-projects-v2-sync)

## Architecture

- `crates/db` — SQLite (WAL, foreign keys) storage for `boards`, `tasks` (with `plan`), and `notes` (with `author` & `kind`)
- `crates/sync` — Bidirectional GitHub Projects v2 GraphQL sync via `gh api graphql`
- `crates/mcp` — JSON-RPC 2.0 stdio MCP server (`list_boards`, `create_board`, `list_tasks`, `create_task`, `update_task`, `get_task`, `add_note`, `list_notes`, `sync_github`)
- `crates/server` — Axum REST + WebSocket API (`/api/v1/*`, `/ws`) + static UI serving
- `crates/cli` — Unified `agentic-kanban` binary (`serve`, `mcp`, `sync`, `board`, `task`, `note`)
- `webui/` — React 18 + Vite + TypeScript Kanban UI (drag-and-drop columns, plan editor, agent handoff notes, GitHub sync button)

## Quick Start

```bash
# Build Rust workspace + React UI
make build

# Run tests
make test

# Start the Kanban server + UI (default: http://127.0.0.1:3847)
cargo run --bin agentic-kanban -- serve --webui-dir webui/dist
```

## MCP Configuration (Claude / Antigravity / Codex)

```json
{
  "mcpServers": {
    "agentic-kanban": {
      "command": "agentic-kanban",
      "args": ["mcp"]
    }
  }
}
```

## GitHub Projects v2 Sync

```bash
# Create a board linked to a GitHub org Project v2
agentic-kanban board create "My Product" --repo penguintechinc/my-product --gh-org penguintechinc --gh-project 1

# Sync local SQLite <-> GitHub Projects v2
agentic-kanban sync <BOARD_ID>
```
