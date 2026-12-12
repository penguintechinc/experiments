# OpenCode Safety (`auto-classifier`)

Claude Code / AGY-style **auto-mode** safety gate plugin for OpenCode, backed by a local or remote Ollama model (default: **ShieldGemma-9B** via Unsloth).

## How It Works

Hooks `tool.execute.before` for all non-read-only tool calls outside the `build` agent:

- **Fast-path allow**: read-only tools (`read`, `glob`, `grep`, `list`, `ls`, `todoread`, `question`, `lsp`, `diagnostics`, `symbol`, `find_files`, `search`) bypass the LLM.
- **Static hard-blocks**: sensitive file paths (`.ssh`, `.env`, `.aws`, `.kube`, `.git/hooks`, `.config/opencode`, `/etc`, etc.) and catastrophic/exfil shell patterns (`rm -rf /|~`, `curl|sh`, `sudo`, `mkfs`/`dd`, `git push --force`, `git reset --hard`, reverse shells, `--no-verify`) are blocked immediately.
- **Model gate (fail-closed)**: remaining file edits, shell commands, web fetches, and MCP/mutating tool calls are classified by Ollama:
  - **ShieldGemma mode** (default when model name includes `shieldgemma`): uses ShieldGemma's `Yes`/`No` policy template via `/api/generate`.
  - **JSON mode** (for general models like `gemma4:e4b`): uses structured JSON verdicts via `/api/chat`.
  - Any violation, ambiguous reply, timeout, or unreachable Ollama host **blocks** the tool call.

## Setup

1. Pull the model in Ollama:
   ```bash
   ollama pull hf.co/unsloth/shieldgemma-9b-GGUF:Q4_K_M
   ```
2. Copy or symlink the plugin into your OpenCode plugins directory:
   ```bash
   ln -sf "$(pwd)/auto-classifier.ts" "$HOME/.config/opencode/plugins/auto-classifier.ts"
   ```

## Environment Overrides

| Variable | Default | Description |
| --- | --- | --- |
| `OC_CLASSIFIER_URL` | `http://localhost:11434` | Primary Ollama host |
| `OC_CLASSIFIER_FALLBACK_URL` | `http://localhost:11434` | Optional fallback Ollama host |
| `OC_CLASSIFIER_MODEL` | `hf.co/unsloth/shieldgemma-9b-GGUF:Q4_K_M` | Ollama model tag |
| `OC_CLASSIFIER_MODE` | `auto` | `auto`, `shieldgemma`, or `json` |
| `OC_CLASSIFIER_PROBE_MS` | `2000` | Reachability probe timeout (ms) |
| `OC_CLASSIFIER_TIMEOUT_MS` | `20000` | Per-classification timeout (ms) |
| `OC_CLASSIFIER_DISABLE` | unset | Set to `1` to disable gating |
