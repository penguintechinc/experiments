# PenguinTech Experiments

A collection of scoped, experimental projects and prototypes from Penguin Tech Inc.

These experiments exist as self-contained sandboxes to test ideas quickly, and useful pieces are often merged into other PenguinTech products over time. Each experiment lives in its own top-level folder with its own `README.md`.

## Currently Maintained

| Experiment | Description | README |
|---|---|---|
| **`aiassistant/`** | Cross-harness AI Executive Assistant (EA), TPM/Kanban, and hybrid Dev code-graph sidecar (Rust + SQLite/pgvector `halfvec` + React) with Code-Mode MCP, UTCP, subagent crash recovery, and native plugins for Claude, Codex, Antigravity, OpenCode, and Orca. | [aiassistant/README.md](aiassistant/README.md) |
| **`current-urlshortener/`** | URL shortener and link management platform prototype. | [current-urlshortener/README.md](current-urlshortener/README.md) |
| **`gshell/`** | **gshell** *(a nod to OpenShell + gVisor)* — VM-less gVisor (`runsc` / `sentrydarwin`) agent sandbox + HMAC/TLS-SNI/SSRF egress proxy, Safe Fetch MCP, multiplexed host MCP gateway, Kubernetes API proxy, git sign/credential proxies, plugin marketplace, persistent Hermes sessions, and cross-platform Orca plugin — sub-80ms startup, pay-as-you-go RAM, unlimited bind mounts, and userspace `CLONE_NEWUSER` over `bwrap` or heavy microVMs. | [gshell/README.md](gshell/README.md) |
| **`gvisor-windows-sandbox/`** | Cross-platform gVisor launcher (`gwshell`) for Windows 11 native apps (`.cmd`, `.exe` x86/x86_64/arm64) and WSL2/WSL3 Linux apps via `runsc` + `gshelld`, with Windows Credential Manager stdin secret bridging and Windows Orca IDE integration. | [gvisor-windows-sandbox/README.md](gvisor-windows-sandbox/README.md) |

## Archived / No Longer Maintained

| Experiment | Description | README |
|---|---|---|
| **`agentic-kanban/`** | Local-first, multi-provider AI agent collaboration board (Rust + SQLite + React) with MCP server, GitHub Projects v2 sync, Orca IDE plugin, and Claude IDE right-side panel mod. *(Superseded by `aiassistant/`.)* | [agentic-kanban/README.md](agentic-kanban/README.md) |
| **`local-coder/`** | OpenCode auto-mode safety gate plugin (`auto-classifier.ts`) supporting NPU/GPU hybrid (FastFlowLM NPU + GPU model) and dual-GPU/Ollama (ShieldGemma-9B / Gemma) modes. | [local-coder/README.md](local-coder/README.md) |
| **`openshell/`** | Standalone OpenShell VM sandbox and Safe Fetch MCP setup. | [openshell/README.md](openshell/README.md) |
| **`orca-discord-bridge/`** | Rust CLI and Discord bridge for Orca IDE — Discord Rich Presence over local IPC plus DM and slash-command (`/orca`, `/bots`, `/status`) routing to local Orca bot webhooks. | [orca-discord-bridge/README.md](orca-discord-bridge/README.md) |
| **`squawk-multistepdns/`** | DNS-over-HTTPS (DoH) server and client with secure authentication and policy enforcement. Completed for [CSA's SDP Multistep DNS](https://cloudsecurityalliance.org/artifacts/integrating-dns-and-sdp-enhanced-zero-trust-policy-enforcement-20). | [squawk-multistepdns/README.md](squawk-multistepdns/README.md) |

## License

This repository is licensed under the **Mozilla Public License 2.0 (MPL-2.0)** — see [LICENSE](LICENSE) for details.
