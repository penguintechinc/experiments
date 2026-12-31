# Current URL Shortener Architecture

## Table of Contents

- [System Overview](#system-overview)
- [Components](#components)

## System Overview

```mermaid
flowchart LR
  Client["Web / API Client"] -->|"HTTPS"| WebUI["React WebUI Container"]
  Client -->|"HTTPS REST / Redirect"| API["Backend API (Go / Python)"]
  API -->|"SQL"| DB["PostgreSQL"]
  API -->|"Cache / Rate Limit"| Redis["Redis / Valkey"]
  API -->|"Entitlements"| License["license.penguintech.io"]
```

## Components

- **WebUI**: React frontend container serving the management dashboard and link analytics.
- **Backend API**: Multi-language service layer (Go 1.24+ / Python 3.12+) handling link creation, redirects, RBAC, and analytics.
- **Storage & Cache**: PostgreSQL for persistent links/tenants/audit logs and Redis/Valkey for hot-path redirect caching.
- **Deployment**: Containerized multi-arch (`amd64`/`arm64`) Kubernetes + Helm deployment (see [DEPLOYMENT.md](DEPLOYMENT.md) and [KUBERNETES.md](KUBERNETES.md)).
