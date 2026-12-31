# OpenShell Agent VMM Architecture

## Table of Contents

- [System Overview](#system-overview)
- [Components](#components)

## System Overview

```mermaid
flowchart LR
  Wrapper["openshell-wrap-{claude,codex,agy,opencode}"] -->|"3-mount VM + mTLS BuildKit certs"| VM["OpenShell KVM / hvf microVM"]
  VM -->|"Egress Policy (agent-policy.yaml)"| Gateway["OpenShell Gateway"]
  VM -->|"Safe Web Fetch MCP"| SafeFetch["mcp/safe-fetch (Host)"]
  SafeFetch -->|"Local Search"| SearXNG["SearXNG (127.0.0.1:18888)"]
  VM -.->|"Optional mTLS (127.0.0.1:1234)"| BuildKit["Rootless buildkitd (slirp4netns)"]
```

## Components

- **`config/openshell/`**: OpenShell v1 policy, v2 gateway config, rootless BuildKit config, Ubuntu 24.04 VM `Dockerfile`, and SearXNG settings.
- **`scripts/`**: Checksum-verified installers for OpenShell, rootless BuildKit, host keychain injection, and Orca IDE wrappers.
- **`mcp/safe-fetch/`**: Host-side read-only web fetch and search MCP with SSRF, DNSBL, DoH, and prompt-injection filtering.
