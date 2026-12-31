# orca-discord-bridge Architecture

## Table of Contents

- [System Overview](#system-overview)
- [Components](#components)

## System Overview

```mermaid
flowchart LR
  Discord["Discord Gateway (DMs & /orca, /bots, /status)"] -->|"DISCORD_BOT_TOKEN"| Bridge["orca-discord-bridge (Rust CLI)"]
  Bridge -->|"ALLOWED_DISCORD_USER_IDS check"| Auth{"Allowlisted?"}
  Auth -->|No| Reject["Reject (Fail-Closed)"]
  Auth -->|Yes| Webhook["Local Orca Bot HTTP Webhook (ORCA_WEBHOOK_URL)"]
  Bridge -->|"Local Discord IPC"| Presence["Discord Rich Presence"]
```

## Components

- **Rich Presence**: Publishes active Orca workspace, agent, model, and elapsed time over local Discord IPC.
- **Bot Bridge**: Routes authorized Discord DMs and slash commands (`/orca`, `/bots`, `/status`) to local Orca bot HTTP webhooks discovered under `ORCA_BOTS_DIR`.
