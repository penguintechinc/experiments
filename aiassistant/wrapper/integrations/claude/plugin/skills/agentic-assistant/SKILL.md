---
name: agentic-assistant
description: Use Agentic Assistant (EA + TPM + DEV) via Code-Mode MCP (`aa_discover` / `aa_exec`), UTCP (`GET /api/v1/utcp`), or `aia` CLI for cross-session memory, worktree-shared Kanban tasks, agent handoffs, architectural guardrails, and top-level codebase/library graph recall. Replaces `agentic-kanban`.
---

# Agentic Assistant

Agentic Assistant runs three independently toggleable modes (`ea`, `tpm`, `dev`) over a shared backend (embedded SQLite by default locally; legacy PostgreSQL + `pgvector` `halfvec` is frozen/discontinued for future support and retained only for open-source backwards compatibility as Agentic Assistant migrates under WaddleAI):

- **EA (`modes.ea`)**: Personal preferences, facts, notes, and cross-session recall (flat semantic + FTS).
- **TPM (`modes.tpm`)**: Worktree-shared Kanban boards/tasks (with 5-minute `done` age-off), agent handoffs, architectural rules, doc watches, and team lessons.
- **DEV (`modes.dev`)**: Lightweight hybrid top-level code-structure & library dependency graph (`repository -> crate/package/service -> library`) kept fresh incrementally via SHA-256 manifest hashing on manifest edits and mutating `git`/`gh`/package-manager commands.

## Table of Contents

- [Code-Mode Programmatic MCP (Preferred)](#code-mode-programmatic-mcp-preferred)
- [Cross-Repo Isolation Boundary](#cross-repo-isolation-boundary)
- [UTCP & CLI Alternatives](#utcp--cli-alternatives)

## Code-Mode Programmatic MCP (Preferred)

1. Call `aa_discover` (optional `category`: `memory` | `kanban` | `handoffs` | `graph` | `rules` | `system`) to inspect available actions and schemas.
2. Call `aa_exec` with `action` + `params`, or batch up to 16 calls in one round trip via `calls: [{ action, params }, ...]`.

Common actions:
- Memory: `memory.search`, `memory.list`, `memory.create`, `memory.update`, `memory.delete`
- Kanban: `task.list`, `task.create`, `task.update`, `task.complete`, `note.create`
- Intra-repo Forums: `forum.topics`, `forum.posts`, `forum.post` — operator-monitored message boards scoped strictly to the active repository for context, plans, tasks, memories, and swarm coordination. Pinned operator directives surface first.
- Direct Messages (DMs): `dm.send`, `dm.inbox`, `dm.ack` — unicast point-to-point messages allowed intra- and inter-repo when other agents would not benefit. Broadcast DMs are rejected.
- Handoffs: `handoff.list`, `handoff.claim` — unaddressed handoffs stay intra-repo; explicitly addressed handoffs may cross repos.
- DEV Code Graph: `graph.list`, `graph.search`, `graph.scan`
- Guardrails / System: `rule.list`, `doc_watch.list`, `status.get`, `status.update`

## Cross-Repo Isolation Boundary

Only **EA user preferences/notes** (`scope=user`, `domain=ea`) and **explicitly addressed unicast DMs/handoffs** cross repository boundaries. Workspace/non-EA memories, team lessons, code graphs, Kanban tasks/plans, peer pane radar, and forum boards remain strictly scoped to the canonical repo root to prevent sensitive data blast radius across repositories.

## UTCP & CLI Alternatives

- **UTCP 1.0.0 manual**: `GET http://127.0.0.1:3847/api/v1/utcp`
- **CLI**: `aia status`, `aia recall "<query>"`, `aia note "<title>" "<text>"`, `aia forum topics|read|post`, `aia dm send|inbox|ack`, `aia hooks status`
