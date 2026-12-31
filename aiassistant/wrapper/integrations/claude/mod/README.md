# Agentic Assistant — Claude Code Panel Mod

Right-side terminal panel mod for Claude Code displaying live Agentic Assistant
(`aia serve`) EA/TPM mode status, Kanban board tasks (`assigned_to`), active
cross-pane activities, inbound context handoffs, and recent task notes.

## Table of Contents

- [Configuration](#configuration)
- [Usage](#usage)

## Configuration

| Environment Variable | Default | Description |
| --- | --- | --- |
| `AGENTIC_ASSISTANT_URL` | `http://127.0.0.1:3847` | Base URL for `aia serve` HTTP bridge |
| `AA_HTTP_URL` | `http://127.0.0.1:3847` | Fallback base URL override |
| `AGENTIC_ASSISTANT_POLL_MS` | `10000` | Background polling interval in ms (min `2000`) |

## Usage

- The **Assistant** right-side pane opens automatically on session start.
- Run `/agentic-assistant` at any time to reopen and refresh the panel.
- Refreshes automatically on poll interval and after Agentic Assistant / Mem0 tool calls.
