# Agentic Assistant — OpenAI Codex CLI (`0.173.0`) Hooks

`hooks-template.json` defines the Codex `0.173.0` hook manifest (`{"hooks": {...}}`)
wiring all seven Agentic Assistant lifecycle hooks (`SessionStart`,
`UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PreCompact`, `PostCompact`,
and `Stop`) to `aia hook codex <Event>`.

If the `aia` binary is not yet installed in `PATH`, each hook command outputs
`{}` and exits `0` so interactive Codex sessions never crash on startup or tool
calls.

## Table of Contents

- [Trust State (`[hooks.state]` SHA-256 Entries)](#trust-state-hooksstate-sha-256-entries)
- [Installation](#installation)

## Trust State (`[hooks.state]` SHA-256 Entries)

Codex `0.173.0` verifies every command hook in `~/.codex/hooks.json` against
SHA-256 trust records stored in `~/.codex/config.toml` under `[hooks.state]`:

```toml
[hooks.state."/home/<user>/.codex/hooks.json:pre_tool_use:0:0"]
enabled = true
trusted_hash = "sha256:<digest>"
```

**Do not edit `[hooks.state]` hashes manually.** `aia hooks install` computes the
canonical SHA-256 digest for each installed handler entry (indexed as
`<hooks_json_path>:<snake_case_event>:<group_index>:<handler_index>`) and writes
or updates the corresponding `[hooks.state]` trust entries in
`~/.codex/config.toml` automatically.

## Installation

```bash
aia hooks install --harness codex
```

Re-run `aia hooks install --harness codex` after upgrading `aia` or modifying
`~/.codex/hooks.json` so Codex's `[hooks.state]` trust digests stay in sync.
