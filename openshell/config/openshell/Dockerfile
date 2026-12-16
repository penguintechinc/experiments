# PenguinTech OpenShell Agent Sandbox Image
# Base: NVIDIA Ubuntu 24.04 (same base as OpenShell's default VM rootfs)
# Includes: git, python3, node/npm, rust/cargo/rustfmt, bwrap, ripgrep, jq, claude, codex, and optional agy/opencode overlays.

FROM nvcr.io/nvidia/base/ubuntu:24.04@sha256:83f1b064a50512287718d82b40a56aa22f8bf79d3031aa966cc82ae863bfa01d

ENV DEBIAN_FRONTEND=noninteractive \
    DO_NOT_TRACK=1 \
    DISABLE_TELEMETRY=1 \
    DISABLE_ERROR_REPORTING=1 \
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1

RUN apt-get update && apt-get install -y --no-install-recommends \
      bubblewrap \
      ca-certificates \
      cargo \
      curl \
      dbus \
      gcc \
      gh \
      git \
      gnome-keyring \
      jq \
      libc6-dev \
      libsecret-tools \
      nodejs \
      npm \
      openssh-client \
      python3 \
      python3-pip \
      python3-venv \
      python3-yaml \
      ripgrep \
      rustc \
      rustfmt \
      shellcheck \
    && python3 -c "import sys; assert sys.version_info >= (3, 12), sys.version" \
    && pip3 install --no-cache-dir --break-system-packages uv ruff checkov \
    && rm -rf /var/lib/apt/lists/*

# Install security & lint CLIs (hadolint, trivy <=v0.69.3, gitleaks) with SHA256 verification
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
RUN set -euo pipefail; \
    arch="$(dpkg --print-architecture)"; \
    case "${arch}" in \
      amd64) \
        hadolint_bin="hadolint-linux-x86_64"; hadolint_sha="a61d39d96e6567f80066a978f37374116392ebae7024f1e09130eb1c96402244"; \
        trivy_pkg="trivy_0.69.3_Linux-64bit.tar.gz"; trivy_sha="1816b632dfe529869c740c0913e36bd1629cb7688bd5634f4a858c1d57c88b75"; \
        gitleaks_pkg="gitleaks_8.30.1_linux_x64.tar.gz"; gitleaks_sha="551f6fc83ea457d62a0d98237cbad105af8d557003051f41f3e7ca7b3f2470eb"; \
        ;; \
      arm64) \
        hadolint_bin="hadolint-linux-arm64"; hadolint_sha="1456de767eff1cdd566a4a2f73d600f98d9f7af7e010212de98b40a02e02802e"; \
        trivy_pkg="trivy_0.69.3_Linux-ARM64.tar.gz"; trivy_sha="7e3924a974e912e57b4a99f65ece7931f8079584dae12eb7845024f97087bdfd"; \
        gitleaks_pkg="gitleaks_8.30.1_linux_arm64.tar.gz"; gitleaks_sha="e4a487ee7ccd7d3a7f7ec08657610aa3606637dab924210b3aee62570fb4b080"; \
        ;; \
      *) echo "Unsupported architecture: ${arch}" >&2; exit 1 ;; \
    esac; \
    tmpdir="$(mktemp -d)"; \
    trap 'rm -rf "${tmpdir}"' EXIT; \
    curl -fsSL "https://github.com/hadolint/hadolint/releases/download/v2.16.1/${hadolint_bin}" -o /usr/local/bin/hadolint; \
    echo "${hadolint_sha}  /usr/local/bin/hadolint" | sha256sum -c -; \
    chmod 0755 /usr/local/bin/hadolint; \
    curl -fsSL "https://github.com/aquasecurity/trivy/releases/download/v0.69.3/${trivy_pkg}" -o "${tmpdir}/${trivy_pkg}"; \
    echo "${trivy_sha}  ${tmpdir}/${trivy_pkg}" | sha256sum -c -; \
    tar -xzf "${tmpdir}/${trivy_pkg}" -C /usr/local/bin trivy; \
    chmod 0755 /usr/local/bin/trivy; \
    curl -fsSL "https://github.com/gitleaks/gitleaks/releases/download/v8.30.1/${gitleaks_pkg}" -o "${tmpdir}/${gitleaks_pkg}"; \
    echo "${gitleaks_sha}  ${tmpdir}/${gitleaks_pkg}" | sha256sum -c -; \
    tar -xzf "${tmpdir}/${gitleaks_pkg}" -C /usr/local/bin gitleaks; \
    chmod 0755 /usr/local/bin/gitleaks

# Install Claude Code and Codex CLIs globally
RUN npm install -g --no-audit --no-fund \
      @anthropic-ai/claude-code \
      @openai/codex \
    && npm cache clean --force

# Optional host-staged binaries (e.g. agy standalone binary during local build)
COPY bin/ /usr/local/bin/
RUN chmod 0755 /usr/local/bin/* \
    && if [ -x /usr/local/bin/agy ]; then /usr/local/bin/agy update; fi

# System git defaults for mounted host worktrees + gh credential helper
RUN git config --system safe.directory '*' \
    && git config --system credential.helper '!gh auth git-credential'

# Non-root sandbox user matching OpenShell's default process policy
RUN id -u sandbox >/dev/null 2>&1 || useradd -m -s /bin/bash sandbox \
    && mkdir -p /workspace /sandbox \
    && chown -R sandbox:sandbox /workspace /sandbox

USER sandbox
WORKDIR /workspace
