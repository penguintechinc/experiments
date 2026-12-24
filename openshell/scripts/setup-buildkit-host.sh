#!/usr/bin/env bash
#
# setup-buildkit-host.sh — Install pinned host rootless BuildKit (v0.35.2),
# optional RootlessKit fallback (v3.4.0), hardened buildkitd.toml, mTLS PKI,
# openshell-buildkitd launcher, and systemd user unit for OpenShell sandboxes.
#
# Environment variables:
#   OPENSHELL_INSTALL_DIR            Destination bin dir (default: ~/.local/bin)
#   OPENSHELL_CONFIG_DIR             Destination config dir (default: ~/.config/openshell)
#   OPENSHELL_BUILDKIT_LIBEXEC_DIR   Destination dir for buildkitd/buildctl/buildkit-* (default: ~/.local/libexec/openshell-buildkit)
#   OPENSHELL_BUILDKIT_TLS_DIR       mTLS PKI dir (default: ~/.local/state/openshell/buildkit-tls)
#   OPENSHELL_BUILDKIT_PORT          TCP listen port on 127.0.0.1 (default: 1234)
#   OPENSHELL_BUILDKIT_ASSET_DIR     Directory with pre-downloaded release tarballs (still sha256-verified)
#
# Flags:
#   --skip-service   Skip installing/starting openshell-buildkitd.service
#   --dry-run        Print planned actions without downloading or modifying the host
#   --help           Show usage
#
# Bash 3.2 compatible.

set -euo pipefail

BUILDKIT_VERSION="0.35.2"
BUILDKIT_BASE_URL="https://github.com/moby/buildkit/releases/download/v${BUILDKIT_VERSION}"
SHA256_BUILDKIT_LINUX_AMD64="4c4f173e211d644cc02b04f6af5701d570888edcc28509e2b2835fa1cff49b67"
SHA256_BUILDKIT_LINUX_ARM64="57def7822b3159b49843bcce41adde80f5622d0f28352acd5779a082b6ab9eb1"

ROOTLESSKIT_VERSION="3.4.0"
ROOTLESSKIT_BASE_URL="https://github.com/rootless-containers/rootlesskit/releases/download/v${ROOTLESSKIT_VERSION}"
SHA256_ROOTLESSKIT_LINUX_AMD64="1a0a0f65c557f0a4af408e2843b9d6ffbef7a14b31b97e8a0d1c42a8339a736a"
SHA256_ROOTLESSKIT_LINUX_ARM64="024c5ec14d5f90d1db5afc0498c0bad6aa7fa66d5a5b02d30608f6b01e448e4a"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck disable=SC1091
. "${SCRIPT_DIR}/setup-openshell.sh"

bk_usage() {
  cat <<EOF
setup-buildkit-host.sh — Install pinned rootless BuildKit v${BUILDKIT_VERSION} + mTLS PKI for OpenShell

Usage:
  scripts/setup-buildkit-host.sh [--skip-service] [--dry-run] [--help]

Environment:
  OPENSHELL_INSTALL_DIR           Launcher install dir (default: ~/.local/bin)
  OPENSHELL_CONFIG_DIR            Config dir for buildkitd.toml (default: ~/.config/openshell)
  OPENSHELL_BUILDKIT_LIBEXEC_DIR  Dir for buildkitd/buildctl/buildkit-* (default: ~/.local/libexec/openshell-buildkit)
  OPENSHELL_BUILDKIT_TLS_DIR      mTLS PKI dir (default: ~/.local/state/openshell/buildkit-tls)
  OPENSHELL_BUILDKIT_PORT         TCP listen port on 127.0.0.1 (default: 1234)
  OPENSHELL_BUILDKIT_ASSET_DIR    Offline tarball dir (still sha256-verified)
EOF
}

buildkit_asset_name() {
  local platform="$1"
  case "$platform" in
    linux-amd64) echo "buildkit-v${BUILDKIT_VERSION}.linux-amd64.tar.gz" ;;
    linux-arm64) echo "buildkit-v${BUILDKIT_VERSION}.linux-arm64.tar.gz" ;;
    *) err "setup-buildkit-host: unsupported BuildKit platform '${platform}'" ;;
  esac
}

buildkit_pinned_sha() {
  local platform="$1"
  case "$platform" in
    linux-amd64) echo "$SHA256_BUILDKIT_LINUX_AMD64" ;;
    linux-arm64) echo "$SHA256_BUILDKIT_LINUX_ARM64" ;;
    *) err "setup-buildkit-host: unsupported BuildKit platform '${platform}'" ;;
  esac
}

rootlesskit_asset_name() {
  local platform="$1"
  case "$platform" in
    linux-amd64) echo "rootlesskit-x86_64.tar.gz" ;;
    linux-arm64) echo "rootlesskit-aarch64.tar.gz" ;;
    *) err "setup-buildkit-host: unsupported RootlessKit platform '${platform}'" ;;
  esac
}

rootlesskit_pinned_sha() {
  local platform="$1"
  case "$platform" in
    linux-amd64) echo "$SHA256_ROOTLESSKIT_LINUX_AMD64" ;;
    linux-arm64) echo "$SHA256_ROOTLESSKIT_LINUX_ARM64" ;;
    *) err "setup-buildkit-host: unsupported RootlessKit platform '${platform}'" ;;
  esac
}

verify_and_extract_buildkit() {
  local tarball="$1" sha="$2" libexec_dir="$3"
  (
    local work f count=0
    work="$(mktemp -d)"
    trap 'rm -rf "$work"' EXIT

    if ! verify_sha256 "$tarball" "$sha"; then
      err "setup-buildkit-host: CHECKSUM MISMATCH for $tarball — nothing installed"
    fi

    tar -xzf "$tarball" -C "$work"
    if [ ! -d "${work}/bin" ]; then
      err "setup-buildkit-host: bin/ directory missing in BuildKit tarball $tarball"
    fi

    mkdir -p "$libexec_dir"
    for f in "${work}"/bin/*; do
      [ -f "$f" ] || continue
      install -m 0755 "$f" "${libexec_dir}/$(basename "$f")"
      count=$((count + 1))
    done
    if [ "$count" -eq 0 ]; then
      err "setup-buildkit-host: no binaries extracted from $tarball"
    fi
    ok "Installed ${count} BuildKit binaries into ${libexec_dir} (v${BUILDKIT_VERSION}, sha256 verified)"
  )
}

verify_and_extract_rootlesskit() {
  local tarball="$1" sha="$2" libexec_dir="$3"
  (
    local work bin
    work="$(mktemp -d)"
    trap 'rm -rf "$work"' EXIT

    if ! verify_sha256 "$tarball" "$sha"; then
      err "setup-buildkit-host: CHECKSUM MISMATCH for $tarball — nothing installed"
    fi

    tar -xzf "$tarball" -C "$work"
    mkdir -p "$libexec_dir"
    for bin in rootlesskit rootlessctl; do
      if [ ! -f "${work}/${bin}" ]; then
        err "setup-buildkit-host: '${bin}' missing in RootlessKit tarball $tarball"
      fi
      install -m 0755 "${work}/${bin}" "${libexec_dir}/${bin}"
    done
    ok "Installed rootlesskit and rootlessctl into ${libexec_dir} (v${ROOTLESSKIT_VERSION}, sha256 verified)"
  )
}

check_rootless_prereqs_linux() {
  local user_name aa_val
  user_name="$(id -un)"

  if command -v slirp4netns >/dev/null 2>&1; then
    ok "slirp4netns found: $(command -v slirp4netns)"
  elif command -v pasta >/dev/null 2>&1; then
    ok "pasta found: $(command -v pasta)"
  else
    warn "Neither slirp4netns nor pasta found — install slirp4netns (e.g. 'sudo apt-get install -y slirp4netns' or 'sudo dnf install -y slirp4netns')"
  fi

  if [ -r /etc/subuid ] && grep -q "^${user_name}:" /etc/subuid; then
    ok "/etc/subuid entry present for ${user_name}"
  else
    warn "No /etc/subuid entry for '${user_name}' — rootless BuildKit requires subordinate UIDs (e.g. 'sudo usermod --add-subuids 100000-165535 ${user_name}')"
  fi

  if [ -r /etc/subgid ] && grep -q "^${user_name}:" /etc/subgid; then
    ok "/etc/subgid entry present for ${user_name}"
  else
    warn "No /etc/subgid entry for '${user_name}' — rootless BuildKit requires subordinate GIDs (e.g. 'sudo usermod --add-subgids 100000-165535 ${user_name}')"
  fi

  if command -v sysctl >/dev/null 2>&1; then
    aa_val="$(sysctl -n kernel.apparmor_restrict_unprivileged_userns 2>/dev/null || true)"
    if [ "$aa_val" = "1" ]; then
      warn "kernel.apparmor_restrict_unprivileged_userns=1 is enabled. Prefer distro rootlesskit with an AppArmor profile (or add a profile for ${OPENSHELL_BUILDKIT_LIBEXEC_DIR:-$HOME/.local/libexec/openshell-buildkit}/rootlesskit)."
    fi
  fi
}

install_buildkit_config_and_launcher() {
  local repo_root="$1" config_dir="$2" dest="$3" dry_run="$4"
  local cfg_src="${repo_root}/config/openshell/buildkitd.toml"
  local cfg_dst="${config_dir}/buildkitd.toml"
  local launcher_src="${repo_root}/scripts/openshell-buildkitd.sh"
  local launcher_dst="${dest}/openshell-buildkitd"

  if [ -f "$cfg_src" ]; then
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would ensure ${cfg_dst}"
    elif [ -f "$cfg_dst" ]; then
      ok "Existing buildkitd.toml preserved at ${cfg_dst}"
    else
      mkdir -p "$config_dir"
      install -m 0644 "$cfg_src" "$cfg_dst"
      ok "Installed default config: ${cfg_dst}"
    fi
  fi

  if [ -f "$launcher_src" ]; then
    if [ "$dry_run" = "1" ]; then
      info "[dry-run] Would install BuildKit launcher ${launcher_src} -> ${launcher_dst}"
    else
      mkdir -p "$dest"
      install -m 0755 "$launcher_src" "$launcher_dst"
      ok "Installed BuildKit host launcher: ${launcher_dst}"
    fi
  fi
}

print_darwin_instructions() {
  local config_dir="$1" tls_dir="$2" port="$3"
  cat <<EOF

macOS detected — run rootless BuildKit v${BUILDKIT_VERSION} bound to loopback with the generated mTLS certificates:

Option 1 (recommended on macOS 26+ Apple Silicon — Apple Containerization CLI):
  container system start
  container run -d --name openshell-buildkitd \\
    -p 127.0.0.1:${port}:1234 \\
    -v "${config_dir}/buildkitd.toml:/etc/buildkit/buildkitd.toml:ro" \\
    -v "${tls_dir}:/certs:ro" \\
    moby/buildkit:v${BUILDKIT_VERSION}-rootless \\
    --rootless --config /etc/buildkit/buildkitd.toml \\
    --addr tcp://0.0.0.0:1234 \\
    --tlscacert /certs/ca.pem \\
    --tlscert /certs/server-cert.pem \\
    --tlskey /certs/server-key.pem

Option 2 (Docker Desktop, Colima, or Lima):
  docker run -d --name openshell-buildkitd --restart unless-stopped \\
    --security-opt seccomp=unconfined --security-opt apparmor=unconfined --security-opt systempaths=unconfined \\
    -p 127.0.0.1:${port}:1234 \\
    -v "${config_dir}/buildkitd.toml:/etc/buildkit/buildkitd.toml:ro" \\
    -v "${tls_dir}:/certs:ro" \\
    moby/buildkit:v${BUILDKIT_VERSION}-rootless \\
    --rootless --config /etc/buildkit/buildkitd.toml \\
    --addr tcp://0.0.0.0:1234 \\
    --tlscacert /certs/ca.pem \\
    --tlscert /certs/server-cert.pem \\
    --tlskey /certs/server-key.pem
EOF
}

validate_bk_port() {
  local port="$1"
  case "$port" in
    ''|0*|*[!0-9]*)
      err "setup-buildkit-host: invalid OPENSHELL_BUILDKIT_PORT '${port}' (must be integer 1..65535)"
      ;;
  esac
  if [ "$port" -lt 1 ] || [ "$port" -gt 65535 ]; then
    err "setup-buildkit-host: invalid OPENSHELL_BUILDKIT_PORT '${port}' (must be integer 1..65535)"
  fi
}

main() {
  local skip_service=0 dry_run=0
  local repo_root platform dest config_dir libexec_dir tls_dir port
  local bk_asset bk_sha bk_tarball rk_asset rk_sha rk_tarball dl_dir _

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --skip-service) skip_service=1 ;;
      --dry-run)      dry_run=1 ;;
      --help|-h)      bk_usage; exit 0 ;;
      *) err "setup-buildkit-host: unknown flag '$1' (try --help)" ;;
    esac
    shift
  done

  repo_root="$(cd "${SCRIPT_DIR}/.." && pwd)"
  platform="$(detect_platform)"
  dest="${OPENSHELL_INSTALL_DIR:-$HOME/.local/bin}"
  config_dir="${OPENSHELL_CONFIG_DIR:-$HOME/.config/openshell}"
  libexec_dir="${OPENSHELL_BUILDKIT_LIBEXEC_DIR:-$HOME/.local/libexec/openshell-buildkit}"
  tls_dir="${OPENSHELL_BUILDKIT_TLS_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/openshell/buildkit-tls}"
  port="${OPENSHELL_BUILDKIT_PORT:-1234}"

  validate_bk_port "$port"

  case "$platform" in
    darwin-*)
      install_buildkit_config_and_launcher "$repo_root" "$config_dir" "$dest" "$dry_run"
      setup_buildkit_tls "$dry_run"
      print_darwin_instructions "$config_dir" "$tls_dir" "$port"
      return 0
      ;;
    linux-amd64|linux-arm64)
      ;;
    *)
      err "setup-buildkit-host: unsupported platform '${platform}'"
      ;;
  esac

  bk_asset="$(buildkit_asset_name "$platform")"
  bk_sha="$(buildkit_pinned_sha "$platform")"
  rk_asset="$(rootlesskit_asset_name "$platform")"
  rk_sha="$(rootlesskit_pinned_sha "$platform")"

  info "Setting up rootless BuildKit v${BUILDKIT_VERSION} for '${platform}'"
  info "Libexec dir: ${libexec_dir}"
  info "TLS dir:     ${tls_dir}"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would fetch ${BUILDKIT_BASE_URL}/${bk_asset} (sha256: ${bk_sha}) -> ${libexec_dir}/"
    if command -v rootlesskit >/dev/null 2>&1; then
      info "[dry-run] Using existing system rootlesskit: $(command -v rootlesskit)"
    else
      info "[dry-run] Would fetch ${ROOTLESSKIT_BASE_URL}/${rk_asset} (sha256: ${rk_sha}) -> ${libexec_dir}/"
    fi
  else
    dl_dir="$(mktemp -d)"
    # shellcheck disable=SC2064
    trap "rm -rf '$dl_dir'" EXIT

    if [ -n "${OPENSHELL_BUILDKIT_ASSET_DIR:-}" ]; then
      bk_tarball="${OPENSHELL_BUILDKIT_ASSET_DIR}/${bk_asset}"
      [ -f "$bk_tarball" ] || err "setup-buildkit-host: missing offline asset '$bk_tarball'"
    else
      bk_tarball="${dl_dir}/${bk_asset}"
      info "Downloading ${bk_asset}..."
      curl -fLsS --retry 3 --max-redirs 5 -o "$bk_tarball" "${BUILDKIT_BASE_URL}/${bk_asset}"
    fi
    verify_and_extract_buildkit "$bk_tarball" "$bk_sha" "$libexec_dir"

    if command -v rootlesskit >/dev/null 2>&1; then
      ok "Using system rootlesskit: $(command -v rootlesskit)"
    else
      if [ -n "${OPENSHELL_BUILDKIT_ASSET_DIR:-}" ]; then
        rk_tarball="${OPENSHELL_BUILDKIT_ASSET_DIR}/${rk_asset}"
        [ -f "$rk_tarball" ] || err "setup-buildkit-host: missing offline asset '$rk_tarball'"
      else
        rk_tarball="${dl_dir}/${rk_asset}"
        info "Downloading ${rk_asset}..."
        curl -fLsS --retry 3 --max-redirs 5 -o "$rk_tarball" "${ROOTLESSKIT_BASE_URL}/${rk_asset}"
      fi
      verify_and_extract_rootlesskit "$rk_tarball" "$rk_sha" "$libexec_dir"
    fi
  fi

  install_buildkit_config_and_launcher "$repo_root" "$config_dir" "$dest" "$dry_run"
  setup_buildkit_tls "$dry_run"

  if [ "$dry_run" != "1" ]; then
    check_rootless_prereqs_linux
  fi

  if [ "$skip_service" = "0" ]; then
    install_buildkit_service_linux "$dest" "$dry_run"
    if [ "$dry_run" != "1" ] && command -v systemctl >/dev/null 2>&1 && systemctl --user is-active --quiet openshell-buildkitd.service 2>/dev/null; then
      info "Running live mTLS smoke check against tcp://127.0.0.1:${port}..."
      for _ in 1 2 3 4 5; do
        if "${libexec_dir}/buildctl" --addr "tcp://127.0.0.1:${port}" --tlsdir "${tls_dir}/client" debug workers >/dev/null 2>&1; then
          ok "Verified remote BuildKit mTLS endpoint tcp://127.0.0.1:${port}"
          return 0
        fi
        sleep 1
      done
      warn "BuildKit service is active but mTLS smoke check failed; inspect 'journalctl --user -u openshell-buildkitd.service'"
    fi
  else
    info "Skipping systemd service setup (--skip-service)"
  fi
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
