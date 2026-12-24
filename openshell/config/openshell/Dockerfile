# PenguinTech OpenShell Agent Sandbox Image
# Base: NVIDIA Ubuntu 24.04 (same base as OpenShell's default VM rootfs)
# Includes: git, make, python3, python3-yaml, node/npm, rustup/rustc/cargo/rustfmt/clippy, bwrap, ripgrep, jq, bandit, mypy, pip-audit, semgrep, yamllint, checkov, hadolint, trivy, gitleaks, trufflehog, osv-scanner, zizmor, kube-score, kubesec, cargo-deny, cargo-audit, kubectl, helm, doctl, buildctl, docker-buildx, claude, codex, and optional agy/opencode/aia/penguin/openshell-safe-fetch-mcp overlays.

FROM nvcr.io/nvidia/base/ubuntu:24.04@sha256:83f1b064a50512287718d82b40a56aa22f8bf79d3031aa966cc82ae863bfa01d

ENV DEBIAN_FRONTEND=noninteractive \
    DO_NOT_TRACK=1 \
    DISABLE_TELEMETRY=1 \
    DISABLE_ERROR_REPORTING=1 \
    CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC=1 \
    SEMGREP_SEND_METRICS=off \
    RUSTUP_HOME=/usr/local/rustup \
    RUST_VERSION=1.100.1 \
    PATH="/usr/local/cargo/bin:${PATH}"

RUN apt-get update && apt-get install -y --no-install-recommends \
      bubblewrap \
      ca-certificates \
      curl \
      dbus \
      gcc \
      gh \
      git \
      gnome-keyring \
      jq \
      libc6-dev \
      libsecret-tools \
      make \
      nodejs \
      npm \
      openssh-client \
      python3 \
      python3-pip \
      python3-venv \
      python3-yaml \
      ripgrep \
      shellcheck \
    && python3 -c "import sys; assert sys.version_info >= (3, 12), sys.version" \
    && pip3 install --no-cache-dir --break-system-packages uv ruff \
    && rm -rf /var/lib/apt/lists/*

# Install security & lint CLIs (isolated Python CLIs via uv tool + SHA256-verified binaries)
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
# Install isolated Python security & lint CLIs via uv tool (avoids checkov/semgrep dependency conflicts; under /usr for Landlock read_only)
RUN set -euo pipefail; \
    export UV_TOOL_DIR=/usr/local/share/uv-tools UV_TOOL_BIN_DIR=/usr/local/bin UV_CACHE_DIR=/tmp/uv-cache; \
    for pkg in \
      bandit==1.9.4 \
      checkov==3.4.15 \
      mypy==2.5.0 \
      pip-audit==2.10.1 \
      semgrep==1.190.0 \
      yamllint==1.38.0; do \
      uv tool install --python /usr/bin/python3 --no-cache "${pkg}"; \
    done; \
    rm -rf /tmp/uv-cache; \
    chmod -R a+rX /usr/local/share/uv-tools; \
    bandit --version && checkov --version && mypy --version && pip-audit --version && semgrep --version && yamllint --version

# Install pinned rustup (1.29.4) + Rust 1.100.1 (rustc, cargo, rustfmt, clippy) with SHA256 verification
RUN set -euo pipefail; \
    arch="$(dpkg --print-architecture)"; \
    case "${arch}" in \
      amd64) \
        rust_arch="x86_64-unknown-linux-gnu"; \
        rustup_sha="dd881cd289f588cae10e098b675fe77e2dc66cba7246a2ef2381f33a0f363c13"; \
        ;; \
      arm64) \
        rust_arch="aarch64-unknown-linux-gnu"; \
        rustup_sha="62688ed6e38d7331725d3d7d6029811188350be85d74f07f6edf22929a8a9125"; \
        ;; \
      *) echo "Unsupported architecture: ${arch}" >&2; exit 1 ;; \
    esac; \
    tmpdir="$(mktemp -d)"; \
    trap 'rm -rf "${tmpdir}"' EXIT; \
    curl -fsSL "https://static.rust-lang.org/rustup/archive/1.29.4/${rust_arch}/rustup-init" -o "${tmpdir}/rustup-init"; \
    echo "${rustup_sha}  ${tmpdir}/rustup-init" | sha256sum -c -; \
    chmod 0755 "${tmpdir}/rustup-init"; \
    CARGO_HOME=/usr/local/cargo "${tmpdir}/rustup-init" -y \
      --no-modify-path \
      --profile minimal \
      --default-toolchain "${RUST_VERSION}" \
      --default-host "${rust_arch}" \
      --component rustfmt \
      --component clippy; \
    chmod -R a+rX /usr/local/rustup /usr/local/cargo; \
    for bin in rustup cargo rustc rustdoc rustfmt cargo-fmt cargo-clippy clippy-driver; do \
      if [ -x "/usr/local/cargo/bin/${bin}" ]; then \
        printf '%s\n' \
          '#!/bin/sh' \
          'export RUSTUP_HOME="${RUSTUP_HOME:-/usr/local/rustup}"' \
          "exec /usr/local/cargo/bin/${bin} \"\$@\"" \
          > "/usr/local/bin/${bin}"; \
        chmod 0755 "/usr/local/bin/${bin}"; \
      fi; \
    done; \
    env -u RUSTUP_HOME -u CARGO_HOME /usr/local/bin/rustup --version \
      && env -u RUSTUP_HOME -u CARGO_HOME /usr/local/bin/rustc --version \
      && env -u RUSTUP_HOME -u CARGO_HOME /usr/local/bin/cargo --version \
      && env -u RUSTUP_HOME -u CARGO_HOME /usr/local/bin/rustfmt --version \
      && env -u RUSTUP_HOME -u CARGO_HOME /usr/local/bin/cargo clippy --version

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

# Install additional security-auditor CLIs (trufflehog, osv-scanner, zizmor, kube-score, kubesec, cargo-deny, cargo-audit) with SHA256 verification
RUN set -euo pipefail; \
    arch="$(dpkg --print-architecture)"; \
    case "${arch}" in \
      amd64) \
        trufflehog_pkg="trufflehog_3.100.2_linux_amd64.tar.gz"; trufflehog_sha="95768c11ecada399e88df145e9ea00fee3a83f473a63498892b492b168b06ee6"; \
        osv_scanner_bin="osv-scanner_linux_amd64"; osv_scanner_sha="57f5f728d1d2e5fe74c38e9e900d3ce707316b206360cfc3a798eb997d183b1f"; \
        zizmor_pkg="zizmor-x86_64-unknown-linux-gnu.tar.gz"; zizmor_sha="3e6a301c7a820a2501915f5a9de8c0486da82bdec7965f068477538a98743d43"; \
        kube_score_bin="kube-score_1.20.0_linux_amd64"; kube_score_sha="a1dbb75fa02707ece54c4bb01bc2ff1c7425b4503fc52c808f149745b587308a"; \
        kubesec_pkg="kubesec_linux_amd64.tar.gz"; kubesec_sha="69a03d83c53112499971755de4741d149d9ed0ab5cdea4682efb5cf95c6ef8e7"; \
        cargo_deny_dir="cargo-deny-0.22.3-x86_64-unknown-linux-musl"; cargo_deny_sha="f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c"; \
        cargo_audit_dir="cargo-audit-x86_64-unknown-linux-gnu-v0.23.0"; cargo_audit_sha="b77993532b253fcbf550996d7716465ec3d734d4e74e7f87bfb65a19add0fb59"; \
        ;; \
      arm64) \
        trufflehog_pkg="trufflehog_3.100.2_linux_arm64.tar.gz"; trufflehog_sha="50c31206b9a4e8db118b673af3085d5b4d326d73e472219232724bf0a2685a63"; \
        osv_scanner_bin="osv-scanner_linux_arm64"; osv_scanner_sha="883a9bd165b837e92a745ec87d7a307d663420009f553d1a78415a399a7d63fc"; \
        zizmor_pkg="zizmor-aarch64-unknown-linux-gnu.tar.gz"; zizmor_sha="aa487c792a7cbbe86e4f8dccd3b66de33b3b51813c090aaa0842d7ea08a3fc35"; \
        kube_score_bin="kube-score_1.20.0_linux_arm64"; kube_score_sha="cc5a894674d50a918e0ce8c4b88f346c2f0dd7a7811fdcd63286c13d4d44a497"; \
        kubesec_pkg="kubesec_linux_arm64.tar.gz"; kubesec_sha="062022450df830854747e705421b307b7d0db1ea2527a37a104d27cd0681936d"; \
        cargo_deny_dir="cargo-deny-0.22.3-aarch64-unknown-linux-musl"; cargo_deny_sha="7058ed596d0c395c793f8b9da2a5f9c1701bcf80988bead0e3774b30fc15b68d"; \
        cargo_audit_dir="cargo-audit-aarch64-unknown-linux-gnu-v0.23.0"; cargo_audit_sha="00eff3158429b9629abe8748e971f29f99ee53d4cff54a25072cbb15167bdda8"; \
        ;; \
      *) echo "Unsupported architecture: ${arch}" >&2; exit 1 ;; \
    esac; \
    tmpdir="$(mktemp -d)"; \
    trap 'rm -rf "${tmpdir}"' EXIT; \
    curl -fsSL "https://github.com/trufflesecurity/trufflehog/releases/download/v3.100.2/${trufflehog_pkg}" -o "${tmpdir}/${trufflehog_pkg}"; \
    echo "${trufflehog_sha}  ${tmpdir}/${trufflehog_pkg}" | sha256sum -c -; \
    tar -xzf "${tmpdir}/${trufflehog_pkg}" -C "${tmpdir}" trufflehog; \
    install -m 0755 "${tmpdir}/trufflehog" /usr/local/bin/trufflehog; \
    curl -fsSL "https://github.com/google/osv-scanner/releases/download/v2.8.1/${osv_scanner_bin}" -o "${tmpdir}/osv-scanner"; \
    echo "${osv_scanner_sha}  ${tmpdir}/osv-scanner" | sha256sum -c -; \
    install -m 0755 "${tmpdir}/osv-scanner" /usr/local/bin/osv-scanner; \
    curl -fsSL "https://github.com/zizmorcore/zizmor/releases/download/v1.33.1/${zizmor_pkg}" -o "${tmpdir}/${zizmor_pkg}"; \
    echo "${zizmor_sha}  ${tmpdir}/${zizmor_pkg}" | sha256sum -c -; \
    tar -xzf "${tmpdir}/${zizmor_pkg}" -C "${tmpdir}" zizmor; \
    install -m 0755 "${tmpdir}/zizmor" /usr/local/bin/zizmor; \
    curl -fsSL "https://github.com/zegl/kube-score/releases/download/v1.20.0/${kube_score_bin}" -o "${tmpdir}/kube-score"; \
    echo "${kube_score_sha}  ${tmpdir}/kube-score" | sha256sum -c -; \
    install -m 0755 "${tmpdir}/kube-score" /usr/local/bin/kube-score; \
    curl -fsSL "https://github.com/controlplaneio/kubesec/releases/download/v2.15.0/${kubesec_pkg}" -o "${tmpdir}/${kubesec_pkg}"; \
    echo "${kubesec_sha}  ${tmpdir}/${kubesec_pkg}" | sha256sum -c -; \
    tar -xzf "${tmpdir}/${kubesec_pkg}" -C "${tmpdir}" kubesec; \
    install -m 0755 "${tmpdir}/kubesec" /usr/local/bin/kubesec; \
    cargo_deny_pkg="${cargo_deny_dir}.tar.gz"; \
    curl -fsSL "https://github.com/EmbarkStudios/cargo-deny/releases/download/0.22.3/${cargo_deny_pkg}" -o "${tmpdir}/${cargo_deny_pkg}"; \
    echo "${cargo_deny_sha}  ${tmpdir}/${cargo_deny_pkg}" | sha256sum -c -; \
    tar -xzf "${tmpdir}/${cargo_deny_pkg}" -C "${tmpdir}" "${cargo_deny_dir}/cargo-deny"; \
    install -m 0755 "${tmpdir}/${cargo_deny_dir}/cargo-deny" /usr/local/bin/cargo-deny; \
    cargo_audit_pkg="${cargo_audit_dir}.tgz"; \
    curl -fsSL "https://github.com/rustsec/rustsec/releases/download/cargo-audit/v0.23.0/${cargo_audit_pkg}" -o "${tmpdir}/${cargo_audit_pkg}"; \
    echo "${cargo_audit_sha}  ${tmpdir}/${cargo_audit_pkg}" | sha256sum -c -; \
    tar -xzf "${tmpdir}/${cargo_audit_pkg}" -C "${tmpdir}" "${cargo_audit_dir}/cargo-audit"; \
    install -m 0755 "${tmpdir}/${cargo_audit_dir}/cargo-audit" /usr/local/bin/cargo-audit; \
    trufflehog --version && osv-scanner --version && zizmor --version && kube-score version && kubesec version && cargo-deny --version && cargo-audit --version

# Install Kubernetes & DigitalOcean CLIs (kubectl v1.35.12, helm v4.3.3, doctl v2.20.0) with checksum verification
RUN set -euo pipefail; \
    arch="$(dpkg --print-architecture)"; \
    case "${arch}" in \
      amd64) \
        kubectl_pkg="kubernetes-client-linux-amd64.tar.gz"; kubectl_sha512="8a26e2f09b859028d1f025287947318389178bc4dbc16cfd0f06eaa6ef8c092cfc652d5532f0b694d30789332da627feaa64d9afd479a8ede71f11c10a752fe8"; \
        helm_pkg="helm-v4.3.3-linux-amd64.tar.gz"; helm_sha="6cdf79e68da335e67f615c89c9ff090ff4733dbfef5ee8fd5f93ffbdd7460656"; \
        doctl_pkg="doctl-2.20.0-linux-amd64.tar.gz"; doctl_sha="02dead5a1aa0322ab2404530d8ec1288c37b95bf88376b27cfe5d0981143b415"; \
        ;; \
      arm64) \
        kubectl_pkg="kubernetes-client-linux-arm64.tar.gz"; kubectl_sha512="c5dbe5a06dd689f57db9374e1029001b5206895d9103967635952dd8ef0d4d35b133738a86c64e1072495c6a5fbd5c3be03c13e92517365862b960b2e9aa62b3"; \
        helm_pkg="helm-v4.3.3-linux-arm64.tar.gz"; helm_sha="4df87b2eb63600185b960efb3eb16524e4cc50a0165555943639fae4ca462637"; \
        doctl_pkg="doctl-2.20.0-linux-arm64.tar.gz"; doctl_sha="08addff99fa25677b3ea5a88e08da3d67e8f2dfc690bd95997cb5f762b06d85d"; \
        ;; \
      *) echo "Unsupported architecture: ${arch}" >&2; exit 1 ;; \
    esac; \
    tmpdir="$(mktemp -d)"; \
    trap 'rm -rf "${tmpdir}"' EXIT; \
    curl -fsSL "https://dl.k8s.io/v1.35.12/${kubectl_pkg}" -o "${tmpdir}/${kubectl_pkg}"; \
    echo "${kubectl_sha512}  ${tmpdir}/${kubectl_pkg}" | sha512sum -c -; \
    tar -xzf "${tmpdir}/${kubectl_pkg}" -C "${tmpdir}" kubernetes/client/bin/kubectl; \
    install -m 0755 "${tmpdir}/kubernetes/client/bin/kubectl" /usr/local/bin/kubectl; \
    curl -fsSL "https://get.helm.sh/${helm_pkg}" -o "${tmpdir}/${helm_pkg}"; \
    echo "${helm_sha}  ${tmpdir}/${helm_pkg}" | sha256sum -c -; \
    tar -xzf "${tmpdir}/${helm_pkg}" -C "${tmpdir}" "linux-${arch}/helm"; \
    install -m 0755 "${tmpdir}/linux-${arch}/helm" /usr/local/bin/helm; \
    curl -fsSL "https://github.com/digitalocean/doctl/releases/download/v2.20.0/${doctl_pkg}" -o "${tmpdir}/${doctl_pkg}"; \
    echo "${doctl_sha}  ${tmpdir}/${doctl_pkg}" | sha256sum -c -; \
    tar -xzf "${tmpdir}/${doctl_pkg}" -C "${tmpdir}" doctl; \
    install -m 0755 "${tmpdir}/doctl" /usr/local/bin/doctl; \
    kubectl version --client && helm version --short && doctl version

# Install remote BuildKit client tools (buildctl v0.35.2, docker-buildx v0.39.1) + build-only docker shim
RUN set -euo pipefail; \
    arch="$(dpkg --print-architecture)"; \
    case "${arch}" in \
      amd64) \
        buildkit_pkg="buildkit-v0.35.2.linux-amd64.tar.gz"; buildkit_sha="4c4f173e211d644cc02b04f6af5701d570888edcc28509e2b2835fa1cff49b67"; \
        buildx_bin="buildx-v0.39.1.linux-amd64"; buildx_sha="903090816da68f8bc1a2ff5346dd163a5adacfce4548d003c75df42cd47a9bf4"; \
        ;; \
      arm64) \
        buildkit_pkg="buildkit-v0.35.2.linux-arm64.tar.gz"; buildkit_sha="57def7822b3159b49843bcce41adde80f5622d0f28352acd5779a082b6ab9eb1"; \
        buildx_bin="buildx-v0.39.1.linux-arm64"; buildx_sha="05c88e0f9152825e609a1cdb391faf14d5f94d23d071eaecb87bae69d98da8b8"; \
        ;; \
      *) echo "Unsupported architecture: ${arch}" >&2; exit 1 ;; \
    esac; \
    tmpdir="$(mktemp -d)"; \
    trap 'rm -rf "${tmpdir}"' EXIT; \
    curl -fsSL "https://github.com/moby/buildkit/releases/download/v0.35.2/${buildkit_pkg}" -o "${tmpdir}/${buildkit_pkg}"; \
    echo "${buildkit_sha}  ${tmpdir}/${buildkit_pkg}" | sha256sum -c -; \
    tar -xzf "${tmpdir}/${buildkit_pkg}" -C "${tmpdir}" bin/buildctl; \
    mkdir -p /usr/local/libexec /usr/local/lib/docker/cli-plugins; \
    install -m 0755 "${tmpdir}/bin/buildctl" /usr/local/libexec/buildctl; \
    curl -fsSL "https://github.com/docker/buildx/releases/download/v0.39.1/${buildx_bin}" -o "${tmpdir}/docker-buildx"; \
    echo "${buildx_sha}  ${tmpdir}/docker-buildx" | sha256sum -c -; \
    install -m 0755 "${tmpdir}/docker-buildx" /usr/local/bin/docker-buildx; \
    ln -sfn /usr/local/bin/docker-buildx /usr/local/lib/docker/cli-plugins/docker-buildx; \
    ln -sfn /usr/local/bin/docker-buildx /usr/local/bin/buildx; \
    printf '%s\n' \
      '#!/bin/sh' \
      'set -eu' \
      'tls_dir="${BUILDKIT_TLS_DIR:-/sandbox/.buildkit}"' \
      'skip_tls=0' \
      'use_tcp=0' \
      'case "${BUILDKIT_HOST:-}" in' \
      '  tcp://*) use_tcp=1 ;;' \
      'esac' \
      'prev=""' \
      'for arg in "$@"; do' \
      '  if [ "$prev" = "--addr" ]; then' \
      '    case "$arg" in' \
      '      tcp://*) use_tcp=1 ;;' \
      '      *) use_tcp=0 ;;' \
      '    esac' \
      '    prev=""' \
      '    continue' \
      '  fi' \
      '  case "$arg" in' \
      '    --addr) prev="--addr" ;;' \
      '    --addr=tcp://*) use_tcp=1 ;;' \
      '    --addr=*) use_tcp=0 ;;' \
      '    --tlsdir|--tlsdir=*|--tlscacert|--tlscacert=*|--tlscert|--tlscert=*|--tlskey|--tlskey=*|--help|-h|--version|-v|help)' \
      '      skip_tls=1' \
      '      ;;' \
      '  esac' \
      'done' \
      'if [ "$skip_tls" -eq 0 ] && [ "$use_tcp" -eq 1 ] && [ -r "$tls_dir/ca.pem" ] && [ -r "$tls_dir/cert.pem" ] && [ -r "$tls_dir/key.pem" ]; then' \
      '  exec /usr/local/libexec/buildctl --tlsdir "$tls_dir" "$@"' \
      'fi' \
      'exec /usr/local/libexec/buildctl "$@"' \
      > /usr/local/bin/buildctl; \
    chmod 0755 /usr/local/bin/buildctl; \
    printf '%s\n' \
      '#!/bin/sh' \
      'set -eu' \
      'cmd="${1:-}"' \
      'case "$cmd" in' \
      '  buildx)' \
      '    shift' \
      '    exec /usr/local/bin/docker-buildx "$@"' \
      '    ;;' \
      '  build)' \
      '    shift' \
      '    exec /usr/local/bin/docker-buildx build "$@"' \
      '    ;;' \
      '  --version|-v|version)' \
      '    printf '\''%s\n'\'' '\''Docker CLI (OpenShell BuildKit-only shim)'\''' \
      '    exec /usr/local/bin/docker-buildx version' \
      '    ;;' \
      '  --help|-h|help|"")' \
      '    printf '\''%s\n'\'' \' \
      '      '\''OpenShell BuildKit-only docker shim'\'' \' \
      '      '\'''\'' \' \
      '      '\''Supported commands:'\'' \' \
      '      '\''  docker build [OPTIONS] PATH | URL | -   Build via remote rootless BuildKit (docker-buildx)'\'' \' \
      '      '\''  docker buildx [COMMAND] [OPTIONS]       Manage/run remote BuildKit builds'\'' \' \
      '      '\''  docker version                          Show shim and buildx version'\'' \' \
      '      '\'''\'' \' \
      '      '\''Daemon commands (run, exec, ps, compose, etc.) are intentionally disabled'\'' \' \
      '      '\''inside OpenShell microVMs. Run container runtime commands on the host.'\''' \
      '    ;;' \
      '  *)' \
      '    printf '\''docker: subcommand "%s" is disabled in OpenShell sandboxes (build-only via remote BuildKit; run container runtime commands on the host).\n'\'' "$cmd" >&2' \
      '    exit 1' \
      '    ;;' \
      'esac' \
      > /usr/local/bin/docker; \
    chmod 0755 /usr/local/bin/docker; \
    buildctl --version && docker-buildx version && docker --version

# Install Claude Code and Codex CLIs globally
RUN npm install -g --no-audit --no-fund \
      @anthropic-ai/claude-code \
      @openai/codex \
    && npm cache clean --force

# Optional host-staged binaries (e.g. agy, opencode, aia, penguin, openshell-safe-fetch-mcp)
COPY bin/ /usr/local/bin/
COPY etc-agentic-assistant/ /etc/agentic-assistant/
RUN rm -f /usr/local/bin/.keep /etc/agentic-assistant/.keep \
    && chmod 0755 /usr/local/bin/* \
    && if [ -f /etc/agentic-assistant/edge-ca.pem ]; then chmod 0644 /etc/agentic-assistant/edge-ca.pem; fi \
    && if [ -x /usr/local/bin/agy ]; then /usr/local/bin/agy update; fi

# System git defaults for mounted host worktrees + gh credential helper
RUN git config --system safe.directory '*' \
    && git config --system credential.helper '!gh auth git-credential'

# Non-root sandbox user matching gateway.toml sandbox_uid/gid (1000:1000)
RUN getent group 1000 >/dev/null 2>&1 || groupadd -g 1000 sandbox \
    && (id -u sandbox >/dev/null 2>&1 || useradd -o -u 1000 -g 1000 -M -d /sandbox -s /bin/bash sandbox) \
    && mkdir -p /workspace /sandbox /sandbox/.kube /sandbox/.buildkit /sandbox/.docker \
    && chmod 0700 /sandbox/.kube /sandbox/.buildkit /sandbox/.docker \
    && chown -R 1000:1000 /workspace /sandbox

USER sandbox
WORKDIR /workspace
