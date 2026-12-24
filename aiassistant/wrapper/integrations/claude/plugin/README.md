# Agentic Assistant Plugin (EA + TPM + DEV)

Cross-harness Executive Assistant (EA), Technical Program Manager / Kanban (TPM), and hybrid Dev code-graph plugin for Claude Code, Codex, Antigravity, OpenCode, and Orca. Replaces `agentic-kanban`.

## What It Provides
- **Code-Mode MCP (`aa mcp`)**: Exposes `aa_discover` and `aa_exec` (~977 bytes) with up to 16 batched actions per call.
- **Lifecycle Hooks**: Automatic context recall, Auto-Kanban tracking, cross-pane collision warnings, and incremental DEV code-graph updates.
- **Shared Storage**: Embedded SQLite locally (`DB_TYPE=sqlite`) or PostgreSQL + `pgvector` `halfvec(768)` for shared teams.

## Setup
Install the `aa` binary, run `aa hooks install --harness all`, and start `aa-server` + `aa edge`. Licensed under MPL-2.0 (see repository `LICENSE`).
