# Agentic Kanban — Orca IDE Plugin

Integrates the [Agentic Kanban](../../README.md) board into Orca IDE as a sidebar panel with an optional local server launcher.

## Table of Contents

- [Features](#features)
- [Requirements](#requirements)
- [Installation](#installation)
- [Usage](#usage)
- [Validation](#validation)

## Features

- **Agentic Kanban sidebar panel** — embeds the Agentic Kanban WebUI (`http://127.0.0.1:3847` by default) directly in Orca.
- **Configurable URL** — respects the `AGENTIC_KANBAN_URL` environment variable.
- **One-click server launcher** — starts `agentic-kanban serve` in a background Orca terminal (or detached process) if the server is not already running.
- **Orca commands** — `Agentic Kanban: Start Server` and `Agentic Kanban: Server Status`.

## Requirements

- Orca IDE `>= 1.4.246` with `orca` CLI available in `PATH`
- `agentic-kanban` binary installed in `PATH` (for the auto-start launcher)

## Installation

```bash
./install.sh
```

For live development (reloads from this folder):

```bash
./install.sh --dev
```

Because this plugin runs a trusted worker and opens a sandboxed UI panel, Orca will print an approval fingerprint on first install. Re-run the printed `orca plugin install ... --approve <fingerprint>` command to grant access.

## Usage

Open the panel from Orca's sidebar or via CLI:

```bash
orca plugin open local.agentic-kanban
```

To point the panel at a non-default host or port, set `AGENTIC_KANBAN_URL` before launching Orca:

```bash
export AGENTIC_KANBAN_URL="http://127.0.0.1:4000"
```

## Validation

```bash
orca plugin validate .
```
