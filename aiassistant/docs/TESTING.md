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
- **Harness adapters:** Test stdin/stdout JSON contract parity for Claude Code, Codex CLI, Gemini/AGY, Cursor, and OpenCode, including timeout and error propagation.
- **Regressions:** Every bug or GitHub issue requires a regression test referencing its issue number before closure.
