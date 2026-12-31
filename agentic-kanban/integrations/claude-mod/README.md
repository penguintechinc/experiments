# Agentic Kanban — Claude IDE Right-Side Panel Mod

A Claude IDE right-side panel mod (`agentic-kanban-panel`) that surfaces live `agentic-kanban` board status, active tasks, review items, and recent agent handoff notes alongside your Claude session.

## Table of Contents

- [Prerequisites](#prerequisites)
- [Install](#install)
- [Configuration](#configuration)
- [Usage](#usage)

## Prerequisites

Start the local `agentic-kanban` server (default `http://127.0.0.1:3847`):

```bash
agentic-kanban serve --webui-dir webui/dist
```

## Install

Symlink into `~/.claude/mods/agentic-kanban-panel`:

```bash
./install.sh
```

Other options:

```bash
./install.sh --copy       # Copy files instead of symlinking
./install.sh --uninstall  # Remove the installed mod
```

## Configuration

| Environment Variable | Default | Description |
|---|---|---|
| `AGENTIC_KANBAN_URL` | `http://127.0.0.1:3847` | Base URL of the `agentic-kanban` HTTP API |
| `AGENTIC_KANBAN_POLL_MS` | `10000` | Background refresh interval in milliseconds (minimum `2000`) |
| `CLAUDE_MODS_DIR` | `~/.claude/mods` | Override install destination for `install.sh` |

## Usage

- The **Kanban** right-side pane opens automatically on session start.
- Run `/agentic-kanban` at any time to reopen and refresh the pane.
- The pane refreshes automatically after `agentic-kanban` MCP tool calls and on the configured poll interval.
