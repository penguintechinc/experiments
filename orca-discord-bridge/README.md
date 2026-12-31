# orca-discord-bridge

Rust CLI and bridge connecting local Orca bots (`~/.orca/bots/`) to Discord via:
1. **Discord Rich Presence** (local Discord IPC) showing your active Orca workspace, agent, model, and elapsed time.
2. **Discord Bot Bridge** forwarding authorized user DMs and slash commands (`/orca`, `/bots`, `/status`) to local Orca bot HTTP webhooks.

Inspired by `jondmarien/orca-discord-presence` and tracked in `penguintechinc/admin#314`.

## Table of Contents

- [Environment Variables](#environment-variables)
- [Discord App Permissions](#discord-app-permissions)
- [Slash Commands & DM Routing](#slash-commands--dm-routing)
- [Usage](#usage)
- [Development](#development)

## Environment Variables

All secrets are read strictly from environment variables (never hardcoded, never passed via CLI arguments):

| Variable | Required | Description |
|----------|----------|-------------|
| `DISCORD_BOT_TOKEN` | Yes | Discord Bot token from the Discord Developer Portal (redacted in logs/Debug) |
| `DISCORD_APP_ID` | Yes | Numeric Discord Application ID |
| `ORCA_WEBHOOK_URL` | Yes | Local Orca bot webhook endpoint (e.g. `http://127.0.0.1:8787/webhook`) |
| `ALLOWED_DISCORD_USER_IDS` | Yes | Comma-separated numeric Discord user IDs allowed to invoke bots (fail-closed) |
| `PRESENCE_ENABLED` | No | Enable/disable Rich Presence (`true` by default) |
| `ORCA_BOTS_DIR` | No | Path to local Orca bots directory (defaults to `~/.orca/bots`) |
| `RUST_LOG` | No | Tracing log level filter (defaults to `info`) |

## Discord App Permissions

In the [Discord Developer Portal](https://discord.com/developers/applications):
1. Create an application and copy its **Application ID** (`DISCORD_APP_ID`).
2. Under **Bot**, create a bot and copy the **Bot Token** (`DISCORD_BOT_TOKEN`).
3. Enable **Message Content Intent** if routing DMs (`<bot>: <prompt>`).
4. Under **OAuth2 → URL Generator**, select scopes:
   - `bot`
   - `applications.commands`
5. Select minimal bot permissions:
   - `Send Messages`
   - `Read Message History`

## Slash Commands & DM Routing

- `/orca <bot> <prompt>` — Forward a prompt to a local Orca bot and return its reply.
- `/bots` — List locally configured Orca bots discovered in `ORCA_BOTS_DIR` (subdirectories containing `bot.json`).
- `/status` — Show bridge status, Rich Presence state, bot count, and allowlist size.
- **Direct Messages** — Send `<bot>: <prompt>` or `/orca <bot> <prompt>` from an allowlisted Discord user ID.

Unauthorized Discord users are rejected before any webhook call is made.

## Usage

```bash
# Register /orca, /bots, and /status with Discord
cargo run -- register-commands

# Run the Discord <-> Orca bridge
cargo run -- run

# Publish Rich Presence to local Discord desktop client
cargo run -- presence \
  --workspace orca-discord-bridge \
  --agent penguin-green \
  --model gemini-3-pro \
  --note "Building Discord bridge"
```

## Development

```bash
make check   # cargo fmt -- --check && cargo clippy --all-targets -- -D warnings && cargo test
```
