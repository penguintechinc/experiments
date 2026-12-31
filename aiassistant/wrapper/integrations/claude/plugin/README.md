# Agentic Assistant Plugin (EA + TPM + DEV)

Cross-harness Executive Assistant (EA), Technical Program Manager / Kanban (TPM), and hybrid Dev code-graph plugin for Claude Code, Codex, Antigravity, OpenCode, and Orca. Replaces `agentic-kanban`.

## Table of Contents

- [What It Provides](#what-it-provides)
- [Setup](#setup)

## What It Provides
- **Code-Mode MCP (`aia mcp`)**: Exposes `aa_discover` and `aa_exec` (~977 bytes) with up to 16 batched actions per call.
- **Lifecycle Hooks**: Automatic context recall, Auto-Kanban tracking, cross-pane collision warnings, and incremental DEV code-graph updates.
- **Shared Storage**: Embedded SQLite is the default active local backend (no DB env vars required); PostgreSQL + `pgvector` `halfvec(768)` is legacy/frozen (retained for open-source backwards compatibility as Agentic Assistant migrates under WaddleAI).

## Setup
Install the unified `aia` binary, run `aia hooks install --harness all`, and start `aia serve` (which runs server + embedded Edge WSS in one process). Licensed under MPL-2.0 (see repository `LICENSE`).
