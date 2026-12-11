# Agentic Assistant — OpenCode Plugin (`@opencode-ai/plugin@1.18.25`)

Native OpenCode plugin connecting directly to `$XDG_RUNTIME_DIR/agentic-assistant-edge.sock`
via HTTP-over-UDS (`node:http` `socketPath`) with zero child-process spawns on the hot path,
falling back to `aa hook opencode <Event>` only when the edge daemon socket is not running.

## Capabilities

- **Lifecycle hooks:** `session.created`, `session.idle`, `session.compacted`, `chat.message`
- **Delta system prompt injection:** `experimental.chat.system.transform` injects deduplicated EA/TPM recall, inbound handoffs, and pre-tool warnings into `output.system`
- **Compaction anchor:** `experimental.session.compacting` writes a structured `<state_anchor>` into `output.context`
- **Pre/post tool checks:** `tool.execute.before` and `tool.execute.after` emit cross-pane collision warnings, `MEMORY.md` hygiene warnings, and architectural rule diagnostics
- **Native tool:** registers the unified `assistant` tool covering `memory`, `task`, `note`, `rule`, `proposal`, `package`, `doc_watch`, `handoff`, `activity`, and `status`

## Installation

Copy or symlink `agentic-assistant.ts` into `~/.config/opencode/plugins/agentic-assistant.ts`:

```bash
ln -sf "$(pwd)/agentic-assistant.ts" "$HOME/.config/opencode/plugins/agentic-assistant.ts"
```

## Environment Overrides

| Variable | Default | Description |
| --- | --- | --- |
| `AA_EDGE_SOCKET` | `$XDG_RUNTIME_DIR/agentic-assistant-edge.sock` | Override `aa edge` UDS path |
| `AA_DISABLE` | unset | Set to `1` to disable all hooks and `assistant` actions |
