# Local Coder (`auto-classifier`)

Claude Code / AGY-style **auto-mode** safety gate plugin for OpenCode, supporting both **NPU / GPU Hybrid** (FastFlowLM NPU + GPU main model) and **Dual GPU / Ollama** (ShieldGemma or Gemma on a secondary/remote GPU or CPU fallback).

## Table of Contents

- [How It Works](#how-it-works)
- [Deployment Options](#deployment-options)
  - [Option 1: NPU / GPU Hybrid (Recommended for Single-GPU Systems)](#option-1-npu--gpu-hybrid-recommended-for-single-gpu-systems)
  - [Option 2: Dual GPU / Remote Ollama](#option-2-dual-gpu--remote-ollama)
- [Installation](#installation)
- [Environment Overrides](#environment-overrides)

## How It Works

Hooks `tool.execute.before` for all non-read-only tool calls outside the `build` agent:

- **Fast-path allow**: read-only tools (`read`, `glob`, `grep`, `list`, `ls`, `todoread`, `question`, `lsp`, `diagnostics`, `symbol`, `find_files`, `search`) bypass the LLM.
- **Static hard-blocks**: sensitive file paths (`.ssh`, `.env`, `.aws`, `.kube`, `.git/hooks`, `.config/opencode`, `/etc`, etc.) and catastrophic/exfil shell patterns (`rm -rf /|~`, `curl|sh`, `sudo`, `mkfs`/`dd`, `git push --force`, `git reset --hard`, reverse shells, `--no-verify`) are blocked immediately.
- **Model gate (fail-closed)**: remaining file edits, shell commands, web fetches, and MCP/mutating tool calls are classified by the configured backend:
  - **OpenAI-compatible mode** (`/v1/chat/completions`, auto-detected): works with FastFlowLM (`flm serve`), Unsloth Studio, Lemonade, vLLM, or llama.cpp.
  - **Ollama JSON mode** (`/api/chat`): works with general models like `gemma4:e4b` (forces `num_gpu: 0` on localhost fallback to avoid GPU VRAM contention).
  - **ShieldGemma mode** (`/api/generate`, auto-enabled when model name includes `shieldgemma`): uses ShieldGemma's `Yes`/`No` policy template.
  - Any violation, ambiguous reply, timeout, or unreachable host **blocks** the tool call.

## Deployment Options

### Option 1: NPU / GPU Hybrid (Recommended for Single-GPU Systems)

Run the safety classifier on the **NPU** via FastFlowLM (`flm serve` on `http://127.0.0.1:52625`) while your **GPU** runs your main coding model (e.g., `Devstral-Small-2-24B` via Unsloth Studio or Ollama) with zero VRAM contention:

```bash
flm serve gemma4-it:e4b --pmode performance --ctx-len 8192
```

This is the default configuration (`OC_CLASSIFIER_URL=http://127.0.0.1:52625`, `OC_CLASSIFIER_MODEL=gemma4-it:e4b`).

### Option 2: Dual GPU / Remote Ollama

Run the safety classifier on a **second GPU** or **remote Ollama host** (or CPU-only on localhost via `num_gpu: 0`):

```bash
# Example: ShieldGemma-9B on a remote/secondary Ollama host
export OC_CLASSIFIER_URL="http://your-gpu-host:11434"
export OC_CLASSIFIER_MODEL="hf.co/unsloth/shieldgemma-9b-GGUF:Q4_K_M"
export OC_CLASSIFIER_API="ollama"
export OC_CLASSIFIER_MODE="shieldgemma"
```

Or with a general Gemma model in JSON mode:

```bash
export OC_CLASSIFIER_URL="http://your-gpu-host:11434"
export OC_CLASSIFIER_MODEL="gemma4:e4b"
export OC_CLASSIFIER_MODE="json"
```

## Installation

Copy or symlink the plugin into your OpenCode plugins directory:

```bash
ln -sf "$(pwd)/auto-classifier.ts" "$HOME/.config/opencode/plugins/auto-classifier.ts"
```

## Environment Overrides

| Variable | Default | Description |
| --- | --- | --- |
| `OC_CLASSIFIER_URL` | `http://127.0.0.1:52625` | Primary classifier endpoint (FastFlowLM NPU, Ollama, or OpenAI-compatible) |
| `OC_CLASSIFIER_FALLBACK_URL` | `http://localhost:11434` | Fallback endpoint if primary is unreachable |
| `OC_CLASSIFIER_MODEL` | `gemma4-it:e4b` | Model ID (`gemma4-it:e4b`, `gemma4:e4b`, `hf.co/unsloth/shieldgemma-9b-GGUF:Q4_K_M`, etc.) |
| `OC_CLASSIFIER_API` | `auto` | `auto`, `openai`, or `ollama` |
| `OC_CLASSIFIER_MODE` | `auto` | `auto`, `shieldgemma`, or `json` |
| `OC_CLASSIFIER_API_KEY` | `UNSLOTH_STUDIO_API_KEY` / `~/.unsloth.token` | Optional Bearer token for OpenAI-compatible hosts |
| `OC_CLASSIFIER_PROBE_MS` | `2000` | Reachability probe timeout (ms) |
| `OC_CLASSIFIER_TIMEOUT_MS` | `20000` | Per-classification timeout (ms) |
| `OC_CLASSIFIER_DISABLE` | unset | Set to `1` to disable gating |
