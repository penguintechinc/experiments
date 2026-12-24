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
      ripgrep \
      rustc \
      rustfmt \
      shellcheck \
    && python3 -c "import sys; assert sys.version_info >= (3, 12), sys.version" \
    && pip3 install --no-cache-dir --break-system-packages uv ruff \
    && rm -rf /var/lib/apt/lists/*

# Install Claude Code and Codex CLIs globally
RUN npm install -g --no-audit --no-fund \
      @anthropic-ai/claude-code \
      @openai/codex \
    && npm cache clean --force

# Optional host-staged binaries (e.g. agy, opencode, aia, penguin, openshell-safe-fetch-mcp)
COPY bin/ /usr/local/bin/
RUN rm -f /usr/local/bin/.keep && find /usr/local/bin -maxdepth 1 -type f -exec chmod 0755 {} +

# Optional host-staged MCP sources, global AGENTS.md, and public aia edge CA certificate (no private keys)
COPY penguin-home/ /home/penguin/
COPY edge-tls/ /etc/agentic-assistant/
RUN rm -f /home/penguin/.keep /etc/agentic-assistant/.keep \
    && chmod 0755 /etc/agentic-assistant \
    && find /etc/agentic-assistant -maxdepth 1 -type f -name '*.pem' -exec chmod 0644 {} + \
    && if [ -x /usr/local/bin/openshell-safe-fetch-mcp ]; then \
         mkdir -p /home/penguin/.local/bin \
         && ln -sf /usr/local/bin/openshell-safe-fetch-mcp /home/penguin/.local/bin/openshell-safe-fetch-mcp; \
       fi \
    && if [ -f /home/penguin/.claude/mcp/gemini/requirements.txt ] || [ -f /home/penguin/.claude/mcp/ollama/requirements.txt ]; then \
         export UV_PYTHON_INSTALL_DIR=/opt/uv-python; \
         uv python install 3.13; \
         for svc in gemini ollama; do \
           req="/home/penguin/.claude/mcp/${svc}/requirements.txt"; \
           if [ -f "$req" ]; then \
             uv venv --python 3.13 "/home/penguin/.claude/mcp/${svc}/.venv"; \
             uv pip install --python "/home/penguin/.claude/mcp/${svc}/.venv/bin/python" -r "$req"; \
           fi; \
         done; \
         rm -rf /root/.cache/uv; \
       fi \
    && mkdir -p /opt/uv-python /home/penguin \
    && chmod -R a+rX /opt/uv-python /home/penguin

# System git defaults for mounted host worktrees + gh credential helper
RUN git config --system safe.directory '*' \
    && git config --system credential.helper '!gh auth git-credential'

# Non-root sandbox user matching OpenShell's default process policy
RUN id -u sandbox >/dev/null 2>&1 || useradd -m -s /bin/bash sandbox \
    && mkdir -p /workspace /sandbox \
    && chown -R sandbox:sandbox /workspace /sandbox

USER sandbox
WORKDIR /workspace
