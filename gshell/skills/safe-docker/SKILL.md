---
name: safe-docker
description: Use the safe-fetch MCP's local Docker tools (docker_build, docker_run, docker_exec, docker_logs, docker_stop, docker_list) to build and test containers under gVisor on a rootless engine. Explains the read-only snapshot, the no-internet default, loopback-only ports, per-session ownership, and the limits.
---

# Safe Docker (Local, Opt-In)

## Table of Contents

- [When to Use](#when-to-use)
- [Tools](#tools)
- [Guarantees](#guarantees)
- [Limits](#limits)
- [Setup Status](#setup-status)

## When to Use

- Build or run a container to develop or test the project in the current session, when the operator has enabled safe docker.
- Do not use it for production deployments, for anything needing privileged mode or Docker-in-Docker, or for network access beyond the opt-in egress proxy.

## Tools

- `docker_build`: build an image from a Dockerfile in the project root snapshot.
- `docker_run`, `docker_exec`, `docker_logs`, `docker_stop`: manage containers this session created.
- `docker_list`: list containers this session owns.

## Guarantees

- **Local only.** Published ports bind to `127.0.0.1`.
- **gVisor everywhere.** Containers and Dockerfile `RUN` steps run under `runsc` on a rootless engine.
- **Read-only snapshot.** The build sees a read-only copy of the one configured project root. Secret files are excluded.
- **No internet by default.** `internet=true` enables the egress proxy: public addresses, ports 80 and 443 only. It can send project contents off the machine, so use it only when needed.
- **Own containers only.** Each session manages only what it created, within its limits.

## Limits

- No build layer cache.
- `RUN --mount` needs kaniko.
- No Docker-in-Docker, eBPF, or privileged containers.
- No hard disk quota on writable layers.
- One project root at a time, visible to all agents using the MCP.

## Setup Status

Enabled by the operator with `make safe-docker SAFE_DOCKER_ROOT=/abs/path` (Linux only). If the tools report that safe docker is not enabled, ask the operator to run that command. Do not run it yourself. It is not part of `make setup`.
