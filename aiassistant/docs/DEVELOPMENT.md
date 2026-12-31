# Development Guide

## Table of Contents

- [Prerequisites](#prerequisites)
- [Quick Start](#quick-start)
- [Legacy PostgreSQL / pgvector Lifecycle (Frozen)](#legacy-postgresql--pgvector-lifecycle-frozen)
- [Running the Docker Appliance](#running-the-docker-appliance)
- [Running the VMM Appliance](#running-the-vmm-appliance)
- [Build Artifact & Disk Hygiene](#build-artifact--disk-hygiene)

## Prerequisites

- **Rust:** `1.98.0` via `rustup` (enforced by [rust-toolchain.toml](../rust-toolchain.toml)) with `rustfmt` and `clippy`.
- **Tools:** `protoc` (`protobuf-compiler`), `cargo-deny`, `cargo-llvm-cov`, `hadolint`, `shellcheck`, `jq`, `python3` (with `PyYAML`).
- **Container Runtime:** `nerdctl` (`/home/linuxbrew/.linuxbrew/bin/nerdctl`, primary on host) or `docker` with Compose v2 support.
- **Frontend (`webui/`):** Node.js `24.x` (`npm ci`).
- **VMM (optional):** `qemu-system-x86_64`, `qemu-img`, `xorriso`, and `/dev/kvm` R/W access.

## Quick Start

```bash
# 1. Verify toolchain, scanners, and container runtime
make setup

# 2. Build Rust workspace and WebUI
make build
make webui-install
make webui-build

# 3. Initialize embedded SQLite (~/.local/share/agentic-assistant/aa.db) and start unified aia server + WSS edge
aia migrate up
aia serve
```

## Legacy PostgreSQL / pgvector Lifecycle (Frozen)

> Future PostgreSQL + `pgvector` support is discontinued as this experiment migrates under **WaddleAI**; these scripts and containers are retained intact for open-source backwards compatibility.

- `./scripts/setup-db.sh` creates `~/.config/agentic-assistant/db.env` (`0600`) with random credentials for `postgres`, `aa_migrate`, and `aa_app`, starts `pgvector` on `127.0.0.1:5433`, runs `deploy/docker/initdb/01-init-roles-ext.sh`, and polls `pg_isready` up to 45s.
- `./scripts/migrate.sh [up|down|status]` loads `db.env` and runs `aia migrate` using `AA_MIGRATE_DATABASE_URL` (`aa_migrate`).
- Stop the database container cleanly with `make db-down` (named volume `aa-pgvector-data` preserves local state).

## Running the Docker Appliance

```bash
set -a && . ~/.config/agentic-assistant/db.env && set +a
nerdctl compose -f deploy/docker/docker-compose.yml --profile appliance up -d --build
```

- `aa-server` (`aia server serve --no-edge`) listens on `127.0.0.1:50055` (Tonic gRPC) and `127.0.0.1:3847` (localhost WebUI/IDE HTTP+WS bridge) with `read_only: true` and `cap_drop: ["ALL"]`.
- `aa-distiller` runs `supercronic /etc/agentic-assistant/crontab` (`aia server distill --once` / `aia server sync-all`) as non-root user `app` (`10001:10001`).

## Running the VMM Appliance

```bash
# Verify host KVM, QEMU, and render/validate cloud-init templates without booting a VM
./deploy/vmm/launch-qemu-kvm.sh --check-host

# Launch an existing base qcow2 image (uses vhost-vsock-pci if /dev/vhost-vsock is R/W,
# or falls back explicitly to user-mode port forwarding 127.0.0.1:50055 & 127.0.0.1:3847)
./deploy/vmm/launch-qemu-kvm.sh --image /path/to/debian-12-base.qcow2 --vsock-cid 3
```

- `deploy/vmm/biome.json` defines the Gough/Biomes `lxd_vm` manifest for cluster promotion.

## Build Artifact & Disk Hygiene

- `target/` and `~/.cargo` grow rapidly across builds and worktrees; share `CARGO_TARGET_DIR` across worktrees or run `make clean` when switching branches.
- Prune dangling container volumes after iterative image builds (`nerdctl volume prune -f`).
