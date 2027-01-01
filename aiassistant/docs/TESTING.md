# Testing Standards

## Table of Contents

- [Test Pyramid & Gates](#test-pyramid--gates)
- [Verification Integrity](#verification-integrity)
- [Telemetry & Logging Validation](#telemetry--logging-validation)
- [RLS & 5-Harness Coverage](#rls--5-harness-coverage)

## Test Pyramid & Gates

| Gate | Command | Scope | Blocking Threshold |
|------|---------|-------|--------------------|
| **Lint** | `make lint` | `cargo fmt --check`, `cargo clippy -- -D warnings`, `bash -n`, `hadolint` | Zero errors or warnings |
| **Security** | `make test-security` | `cargo deny check` (advisories, bans, licenses, sources), secret hygiene | Zero violations |
| **Smoke** | `make smoke-test` | Unified `aia` binary build, `--version` / `aia server healthcheck`, VMM/Compose config, OTel emission | All checks exit 0; counts >= 1 |
| **Unit** | `make test` | Active default SQLite in-memory/local roundtrip + Rust workspace unit tests + coverage (`cargo llvm-cov`) + `make webui-test` | >= 90% lines/branches/functions |
| **Integration** | `make db-up && make migrate && cargo test --workspace -- --ignored` | Legacy/frozen `pgvector` RLS isolation (OSS backwards-compatibility regression checks), Tonic gRPC/UDS/`AF_VSOCK`, WS bridge, 5-harness fixtures | Zero cross-tenant leakage; 100% pass |

## Verification Integrity

- **Zero masking:** Never append `|| true` or `|| :` to any test, linter, or scanner. Every recipe runs under `set -euo pipefail`.
- **Report counts:** Smoke, security, and lint checks report the number of items examined; zero items examined is a failure.
- **No stubs:** Unavailable dependencies or unimplemented paths must fail loudly rather than falling back silently or skipping tests.

## Telemetry & Logging Validation

Smoke and integration runs assert OpenTelemetry emission against an OTLP test sink (`OTEL_EXPORTER_OTLP_ENDPOINT`):

- **Logs:** >= 1 log record received (via `tracing` + OTel bridge; zero `println!` / `log::*` in server source).
- **Metrics:** >= 1 metric data point and >= 1 histogram latency metric received.
- **Traces:** >= 1 span received across gRPC/DB boundaries.
- **Sink failure:** If the OTLP test sink fails to bind or start, the smoke test fails immediately.

## RLS & 5-Harness Coverage

- **RLS isolation tests:** Query tenant-scoped tables as `aa_app` with different `app.tenant_id` contexts and verify cross-tenant reads return zero rows and cross-tenant writes are rejected by Postgres RLS.
- **API & filter tests:** Exercise query filters, empty result sets, invalid parameters, and pagination rather than bare endpoints alone.
- **Harness adapters:** Test stdin/stdout JSON and Edge WSS contract parity for Claude Code, Codex CLI, Gemini/AGY, Orca, and OpenCode, including timeout, error propagation, and Antigravity swarm lineage/`transcriptPath` tailing.
- **Cross-Repo Isolation, Forums & DMs:** Covered by `sqlite_cross_repo_isolation_forums_and_dms`, `cross_repo_isolation_forums_operator_directives_and_unicast_dms`, and `edge_extracts_pascalcase_antigravity_args_and_spools_invocations` — verifying `User+Ea`-only cross-repo memory recall, forum repo-spoofing rejection, broadcast DM rejection, cross-repo DM sanitization, offline Edge WSS isolation, and `PermissionDenied` on non-admin operator/directive forum writes.
- **Sidecar LLM & Embeddings:** `aa-agent` unit tests (`all_four_sidecar_llm_providers_complete_cleanly_via_wiremock`, `cli_subprocess_llms_support_gemini_claude_and_codex`, `ollama_embedder_validates_768_dim_and_caches_with_2048_lru`, `openai_and_gemini_embedders_read_env_keys_and_enforce_768_dims`, `cached_embedder_evicts_oldest_when_bounded_capacity_exceeded`, `resolve_api_key_chain_prefers_env_then_keyring_then_openshell`) cover all 4 HTTP providers, 3 CLI subprocess backends, 768-dim LRU caching, and 3-tier secret resolution.
- **Regressions:** Every bug or GitHub issue requires a regression test referencing its issue number before closure.
