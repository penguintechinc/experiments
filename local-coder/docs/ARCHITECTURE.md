# Local Coder (`auto-classifier`) Architecture

## Table of Contents

- [Gate Flow](#gate-flow)
- [Modes](#modes)

## Gate Flow

```mermaid
flowchart TD
  Call["OpenCode tool.execute.before"] --> ReadOnly{"Read-only tool?"}
  ReadOnly -->|Yes| Allow["Allow immediately"]
  ReadOnly -->|No| HardBlock{"Matches sensitive path or dangerous shell pattern?"}
  HardBlock -->|Yes| Deny["Block immediately"]
  HardBlock -->|No| Backend["Query Classifier Backend (FastFlowLM NPU / Ollama / OpenAI-compat)"]
  Backend -->|"Safe"| Allow
  Backend -->|"Unsafe / Timeout / Error"| Deny
```

## Modes

- **OpenAI-compatible (`/v1/chat/completions`)**: FastFlowLM (`flm serve`), Unsloth Studio, Lemonade, vLLM, or `llama.cpp`.
- **Ollama JSON (`/api/chat`)**: General models (e.g. `gemma4:e4b`) with `num_gpu: 0` localhost fallback.
- **ShieldGemma (`/api/generate`)**: Auto-enabled when the model name contains `shieldgemma`.
