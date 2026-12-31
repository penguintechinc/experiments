---
name: safe-web-fetch
description: Use the host-side Safe Read-Only Web Fetch MCP server (`safe_fetch` / `check_url_safety`) for reading external web pages and docs instead of raw `curl`/`wget`. Explains read-only guarantees, SSRF/DNSBL/URLhaus reputation barriers, and size/content-type limits.
---

# Safe Read-Only Web Fetch (`penguintech-safe-fetch` MCP)

## Table of Contents

- [When to Use](#when-to-use)
- [Enforced Limitations & Safety Barriers](#enforced-limitations--safety-barriers)
- [Host Installation](#host-installation)

## When to Use

- Use `safe_fetch` whenever you need to read documentation, release notes, or web pages on external domains outside the OpenShell sandbox's pre-approved `network_policies` (`*.penguintech.cloud`, `github.com`, package registries, model providers).
- Use `check_url_safety` to pre-screen an unknown URL or domain before fetching.
- **Do NOT use raw `curl`, `wget`, or `httpie` for external web lookups** — the `hook-enforce-safe-fetch.sh` PreToolUse hook blocks them and redirects to `safe_fetch`.

## Enforced Limitations & Safety Barriers

| Control | Behavior |
|---|---|
| **HTTP Method** | Strictly read-only (`GET` and `HEAD` only). `POST`/`PUT`/`DELETE`/`PATCH` are rejected. |
| **Schemes** | `http://` and `https://` only (`file://`, `ftp://`, embedded credentials rejected). |
| **SSRF & DNS Rebinding** | Resolves DNS before connecting and blocks loopback, RFC1918, link-local, cloud metadata (`169.254.169.254`), and redirects to any non-public IP. |
| **Reputation / Blocklists** | Checks domain + resolved IP against Spamhaus DNSBL (`zen`/`dbl`), SURBL (`multi.surbl.org`), URLhaus (`abuse.ch`), and `SAFE_FETCH_DENY_DOMAINS` (with 15-minute TTL cache). |
| **Content & Size** | Allows `text/html`, `text/plain`, `text/markdown`, `application/json`, `application/xml`; strips `<script>`/`<style>` when `extract_text=true`; caps body at 2 MiB and 15s timeout. |

## Host Installation

`make openshell` installs the server to `~/.local/bin/openshell-safe-fetch-mcp`. Register it in Claude, Codex, or Antigravity MCP config as a stdio server running `openshell-safe-fetch-mcp`.
