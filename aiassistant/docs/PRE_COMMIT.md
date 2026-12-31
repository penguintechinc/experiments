# Pre-Commit Checklist

Run the full pre-commit gate before requesting commit review:

```bash
make pre-commit
```

## Table of Contents

- [Execution Order (Fails on First Error)](#execution-order-fails-on-first-error)
- [Manual Verification Before Commit](#manual-verification-before-commit)

## Execution Order (Fails on First Error)

1. **`make lint`**
   - `cargo fmt --all --check`
   - `cargo clippy --workspace --all-targets --locked -- -D warnings`
   - `bash -n` syntax validation across `scripts/` and `deploy/`
   - `hadolint deploy/docker/Dockerfile.server`
2. **`make test-security`**
   - `cargo deny check` (enforces [deny.toml](../deny.toml): bans `openssl`, `openssl-sys`, `native-tls`, `ring`, wildcards, unknown registries/git, PRC sources)
   - Secret hygiene and pinned-digest validation
3. **`make build`**
   - `cargo build --workspace --locked`
4. **`make smoke-test`**
   - Verifies unified binary (`aia`), Compose/VMM template syntax, and OTel telemetry checks
5. **`make test`**
   - Rust workspace test suite (coverage >= 90%) + `make webui-test`

## Manual Verification Before Commit

- [ ] `Cargo.lock` is present and tracked (never added to `.gitignore`).
- [ ] Zero `.unwrap()` or `.expect()` calls outside `#[cfg(test)] mod tests`.
- [ ] Zero `TODO`, `FIXME`, `todo!()`, `unimplemented!()`, or silent fallback branches.
- [ ] Zero `std::sync::Mutex`/`RwLock` guards held across `.await`.
- [ ] Every public `struct`, `enum`, `trait`, `method`, and `fn` has a 2-3 line `///` doc comment.
- [ ] Every Bash script starts with `set -euo pipefail`, is Bash 3.2-compatible, and avoids `|| true`.
- [ ] Every container image in `deploy/docker/` pins an immutable `@sha256:` digest and runs as non-root.
- [ ] `.version` and documentation reflect the current release cycle (`release/v0.1.X`).
- [ ] No secrets, `.env*`, `*.key`, `*.pem`, `*.qcow2`, or `.work/` artifacts are staged.
