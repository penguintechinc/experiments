# Agentic Kanban Architecture

*(Archived — superseded by `aiassistant/`.)*

## Table of Contents

- [System Overview](#system-overview)
- [Crates](#crates)

## System Overview

```mermaid
flowchart LR
  Agent["Claude / Antigravity / Codex"] -->|"stdio JSON-RPC 2.0"| MCP["crates/mcp (MCP Server)"]
  UI["React WebUI (webui/)"] -->|"REST + WebSocket (/api/v1, /ws)"| Server["crates/server (Axum)"]
  CLI["agentic-kanban CLI (crates/cli)"] --> DB["crates/db (SQLite WAL)"]
  MCP --> DB
  Server --> DB
  Server <-->|"GraphQL (gh api)"| GH["crates/sync (GitHub Projects v2)"]
```

## Crates

- `crates/db`: SQLite (WAL, foreign keys) for `boards`, `tasks`, and `notes`.
- `crates/sync`: Bidirectional GitHub Projects v2 GraphQL sync.
- `crates/mcp`: JSON-RPC 2.0 stdio MCP server.
- `crates/server`: Axum REST + WebSocket API + static UI serving.
- `crates/cli`: Unified `agentic-kanban` CLI binary.
