---
name: agentic-assistant
description: Use Agentic Assistant (EA + TPM + DEV) via Code-Mode MCP (`aa_discover` / `aa_exec`), UTCP (`GET /api/v1/utcp`), or `aa` CLI for cross-session memory, worktree-shared Kanban tasks, agent handoffs, architectural guardrails, and top-level codebase/library graph recall. Replaces `agentic-kanban`.
---

# Agentic Assistant

Agentic Assistant runs three independently toggleable modes (`ea`, `tpm`, `dev`) over a shared backend (embedded SQLite locally or PostgreSQL + `pgvector` `halfvec` for teams):

- **EA (`modes.ea`)**: Personal preferences, facts, notes, and cross-session recall (flat semantic + FTS).
- **TPM (`modes.tpm`)**: Worktree-shared Kanban boards/tasks (with 5-minute `done` age-off), agent handoffs, architectural rules, doc watches, and team lessons.
- **DEV (`modes.dev`)**: Lightweight hybrid top-level code-structure & library dependency graph (`repository -> crate/package/service -> library`) kept fresh incrementally via SHA-256 manifest hashing on manifest edits and mutating `git`/`gh`/package-manager commands.

## Code-Mode Programmatic MCP (Preferred)

1. Call `aa_discover` (optional `category`: `memory` | `kanban` | `handoffs` | `graph` | `rules` | `system`) to inspect available actions and schemas.
2. Call `aa_exec` with `action` + `params`, or batch up to 16 calls in one round trip via `calls: [{ action, params }, ...]`.

Common actions:
- Memory: `memory_recall`, `memory_save`, `memory_list`, `memory_forget`
- Kanban: `board_list`, `task_list`, `task_create`, `task_update`, `task_note_add`
- Handoffs: `handoff_create`, `handoff_list`, `handoff_claim`
- DEV Code Graph: `graph_query`, `graph_scan`
- Guardrails / System: `rule_list`, `doc_watch_list`, `status`

## UTCP & CLI Alternatives

- **UTCP 1.0.0 manual**: `GET http://127.0.0.1:3847/api/v1/utcp`
- **CLI**: `aa status`, `aa recall "<query>"`, `aa note "<text>"`, `aa hooks status`
