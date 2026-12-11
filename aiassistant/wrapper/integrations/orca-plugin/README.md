# Agentic Assistant (EA + TPM) — Orca IDE Plugin

Integrates Agentic Assistant (`aa-server` + `aa edge`) into Orca IDE with a
live sidebar WebUI panel, status bar EA/TPM mode indicator, auto-start launcher,
and Orca lifecycle hook forwarding.

## Features

- **Embedded WebUI panel (`agentic-assistant`):** displays `http://127.0.0.1:3847` with live EA, TPM, and `aa edge` indicators and offline startup controls.
- **Health check & auto-start:** checks `GET /api/v1/health` for `data.status === "ok"` and launches `aa-server` plus `aa edge` when unavailable.
- **Orca lifecycle hooks:** subscribes to `agent.prompt.before`, `agent.tool.before`, and `agent.tool.after`, forwarding `ORCA_PANE_KEY` over `$XDG_RUNTIME_DIR/agentic-assistant-edge.sock`.
- **Commands & status bar:** `agentic-assistant.start-server`, `agentic-assistant.status`, `agentic-assistant.toggle-ea`, `agentic-assistant.toggle-tpm`, and `agentic-assistant.handoff`, plus status bar item `agentic-assistant-status`.

## Validation

```bash
orca plugin validate .
```
