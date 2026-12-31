---
name: safe-web-fetch
description: Use the host-side Safe Read-Only Web Fetch MCP server (`safe_fetch`, `check_url_safety`, `safe_search`, `safe_exec`) for reading external web pages and searching instead of raw `curl`/`wget`. Explains read-only guarantees, SSRF/DNSBL/DoH/URLhaus reputation barriers, GSHELL_* env configuration, and size/content-type limits.
---

# Safe Read-Only Web Fetch (`penguintech-safe-fetch` MCP)

## Table of Contents

- [When to Use](#when-to-use)
- [Enforced Limitations & Safety Barriers](#enforced-limitations--safety-barriers)
- [Environment Variables (`GSHELL_*` Preferred, `OPENSHELL_*` Fallback)](#environment-variables-gshell_-preferred-openshell_-fallback)
- [Rendering with Firecrawl (`render: true`)](#rendering-with-firecrawl-render-true)
- [Host Installation](#host-installation)

## When to Use

- Use `safe_fetch` whenever you need to read documentation, release notes, or web pages on external domains outside the gVisor sandbox's pre-approved `network_policies` (`*.penguintech.cloud`, `*.penguintech.io`, `github.com`, package registries, model providers).
- Use `safe_search` to query the local SearXNG instance (`http://127.0.0.1:18888` on host or `http://host.gshell.internal:18888` inside a `gshell` sandbox) with prompt-injection sanitization.
- Use `safe_exec` to batch up to 10 `search`, `check`, `fetch`, or sandboxed `run` (`gshell run`) operations in a single MCP round-trip.
- Use `check_url_safety` to pre-screen an unknown URL or domain before fetching.
- **Do NOT use raw `curl`, `wget`, or `httpie` for external web lookups** — the `hook-enforce-safe-fetch.sh` PreToolUse hook blocks them and redirects to `safe_fetch` (allowing only loopback, `host.gshell.internal`, `*.penguintech.cloud`, and GitHub endpoints).

## Enforced Limitations & Safety Barriers

| Control | Behavior |
|---|---|
| **HTTP Method** | Strictly read-only (`GET` and `HEAD` only). `POST`/`PUT`/`DELETE`/`PATCH` are rejected. |
| **Schemes** | `http://` and `https://` only (`file://`, `ftp://`, embedded credentials rejected). |
| **SSRF & DNS Rebinding** | Resolves DNS before connecting and blocks loopback, RFC1918 private, link-local, cloud metadata (`169.254.169.254`), RFC 6598 CGNAT (`100.64.0.0/10`), multicast, reserved, IPv4-mapped IPv6 (`::ffff:*`), and 3xx redirects to any non-public IP. |
| **Reputation / Blocklists** | Checks domain + resolved IP against Spamhaus DNSBL (`zen`/`dbl`), SURBL (`multi.surbl.org`), Cloudflare Malware DNS (`1.1.1.2` DoH), URLhaus (`abuse.ch`), and `GSHELL_SAFE_FETCH_DENY_DOMAINS` (with 15-minute TTL cache). |
| **Prompt-Injection Guard** | Strips zero-width Unicode characters (`\u200b-\u200f`, `\u202a-\u202e`, `\u2060`, `\ufeff`) and redacts common instruction-override, chat-template, and prompt-leak patterns. |
| **Content & Size** | Allows `text/html`, `text/plain`, `text/markdown`, `text/xml`, `application/json`, `application/xml`; strips `<script>`/`<style>`/`<noscript>` when `extract_text=true`; caps body at 2 MiB and 15s timeout. |

## Environment Variables (`GSHELL_*` Preferred, `OPENSHELL_*` Fallback)

- `GSHELL_SAFE_FETCH_SEARXNG_URL` / `GSHELL_SEARXNG_URL` (fallback: `SAFE_FETCH_SEARXNG_URL`, `OPENSHELL_SAFE_FETCH_SEARXNG_URL`)
- `GSHELL_SAFE_FETCH_DENY_DOMAINS` (fallback: `SAFE_FETCH_DENY_DOMAINS`, `OPENSHELL_SAFE_FETCH_DENY_DOMAINS`)
- `GSHELL_SAFE_FETCH_SKIP_REPUTATION=1` (disable DNSBL/DoH/URLhaus for air-gapped tests)
- `GSHELL_SAFE_FETCH_URLHAUS` / `GSHELL_SAFE_FETCH_CLOUDFLARE_DNS` (`1` default, `0` to disable)
- `GSHELL_SANDBOX=1` (defaults SearXNG URL to `http://host.gshell.internal:18888`)
- `GSHELL_SAFE_FETCH_FIRECRAWL_URL` (must be `https` unless loopback, e.g. `http://127.0.0.1:18889`) and `GSHELL_SAFE_FETCH_FIRECRAWL_API_KEY` (used only by `render: true`)

## Rendering with Firecrawl (`render: true`)

- `safe_fetch` with `render: true` requests JavaScript rendering through the opt-in self-hosted Firecrawl service. The option is hidden from agents unless `GSHELL_SAFE_FETCH_FIRECRAWL_URL` is set. Omitting `render` keeps the plain fetch path unchanged.
- Request path: agent -> `safe_fetch` MCP -> Firecrawl -> egress proxy -> internet. Firecrawl's backend has no direct route out; only the egress proxy does.
- Enable with `make firecrawl` (separate opt-in step, never part of `make setup`), then export `GSHELL_SAFE_FETCH_FIRECRAWL_URL=http://127.0.0.1:18889` in the environment that launches the MCP.
- On the first render, the MCP verifies that Firecrawl egresses through the proxy and refuses otherwise. Firecrawl's hosted cloud is not supported.
- No silent fallback: if Firecrawl is unavailable or fails the check, `render: true` returns an error instead of a plain fetch.
- The full container stack has not yet been run end to end.

## Host Installation

`make install` / `make setup` installs the MCP server to `~/.local/bin/gshell-safe-fetch-mcp`. Register it in Claude, Codex, or Antigravity MCP config as a stdio server running `gshell-safe-fetch-mcp`.
