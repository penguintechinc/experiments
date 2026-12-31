# Agentic Assistant (EA + TPM) — Orca IDE Plugin

Integrates the unified `aia` server and Edge WSS daemon (`aia serve`) into Orca IDE with a
live sidebar WebUI panel, status bar EA/TPM mode indicator, auto-start launcher,
and Orca lifecycle hook forwarding.

## Table of Contents

- [Features](#features)
- [Validation](#validation)

## Features

- **Embedded WebUI panel (`agentic-assistant`):** displays `http://127.0.0.1:3847` with live EA, TPM, and `aia edge` indicators, board-scoped tasks/handoffs/activities (filtered to the active board), and offline startup controls.
- **Health check & auto-start:** checks `GET /api/v1/health` for `data.status === "ok"` and launches `aia serve` (which runs HTTP/WebUI, gRPC, and embedded WSS Edge together) or standalone `aia edge` when unavailable.
- **Orca lifecycle hooks:** subscribes to `agent.prompt.before`, `agent.tool.before`, and `agent.tool.after`, forwarding `ORCA_PANE_KEY` over authenticated TLS WebSocket (`wss://127.0.0.1:3848/v1/ws` by default, configurable via `AA_EDGE_URL`, `AA_EDGE_TLS_CA`, and `AA_EDGE_JWT`).
- **Commands & status bar:** `agentic-assistant.start-server`, `agentic-assistant.status`, `agentic-assistant.toggle-ea`, `agentic-assistant.toggle-tpm`, and `agentic-assistant.handoff`, plus status bar item `agentic-assistant-status`.

## Validation

```bash
orca plugin validate .
```
