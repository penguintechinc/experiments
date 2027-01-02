# PenguinTech Experiments

Self-contained prototypes and sandboxes from Penguin Tech Inc. Active projects live at the top; completed or superseded experiments are archived below.

## Table of Contents

- [Currently Maintained](#currently-maintained)
- [Archived / No Longer Maintained](#archived--no-longer-maintained)
- [License](#license)

## Currently Maintained

| Experiment | What It Solves | Docs |
|---|---|---|
| **`aiassistant/`** | Cross-harness AI Executive Assistant, Kanban/TPM, and code-graph sidecar with Code-Mode MCP, Edge WSS, and native 5-harness plugins. | [README](aiassistant/README.md) · [docs/](aiassistant/docs/) |
| **`current-urlshortener/`** | Multi-tenant URL shortener and link management platform with analytics and Kubernetes deployment. | [README](current-urlshortener/README.md) · [docs/](current-urlshortener/docs/) |
| **`gshell/`** | VM-less gVisor (`runsc` / `sentrydarwin`) agent sandbox: `<80ms` startup, `0 MB` idle RAM, HMAC/TLS-SNI egress proxy, MCP gateway, kube/git proxies, and Orca plugin. *(Being merged into `penguind` as the `ai-sandbox` module in the near future.)* | [README](gshell/README.md) · [docs/](gshell/docs/) |
| **`gvisor-windows-sandbox/`** | Windows 11 (`amd64`/`arm64`) + WSL2/WSL3 launcher (`gwshell`) running native `.cmd`/`.exe` and Linux agents inside `gshell` with Credential Manager secret bridging. | [README](gvisor-windows-sandbox/README.md) · [docs/](gvisor-windows-sandbox/docs/) |

## Archived / No Longer Maintained

| Experiment | Summary | README |
|---|---|---|
| **`agentic-kanban/`** | Local-first multi-provider AI Kanban board *(superseded by `aiassistant/`)*. | [agentic-kanban/README.md](agentic-kanban/README.md) |
| **`local-coder/`** | OpenCode auto-mode safety gate plugin (`NPU/GPU` and `Ollama` modes). | [local-coder/README.md](local-coder/README.md) |
| **`openshell/`** | Standalone OpenShell VM sandbox and Safe Fetch MCP setup. | [openshell/README.md](openshell/README.md) |
| **`orca-discord-bridge/`** | Rust CLI and Discord Rich Presence / slash-command bridge for Orca IDE. | [orca-discord-bridge/README.md](orca-discord-bridge/README.md) |
| **`squawk-multistepdns/`** | DNS-over-HTTPS (DoH) server and client for [CSA SDP Multistep DNS](https://cloudsecurityalliance.org/artifacts/integrating-dns-and-sdp-enhanced-zero-trust-policy-enforcement-20). | [squawk-multistepdns/README.md](squawk-multistepdns/README.md) |

## License

This repository is licensed under the **Mozilla Public License 2.0 (MPL-2.0)** — see [LICENSE](LICENSE) for details.
