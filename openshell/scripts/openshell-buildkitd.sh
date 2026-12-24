#!/usr/bin/env bash
#
# openshell-buildkitd.sh — Host launcher for hardened rootless BuildKit daemon
# serving OpenShell sandboxes over loopback TCP with mandatory mTLS.
#
# Environment variables:
#   OPENSHELL_CONFIG_DIR              Config dir containing buildkitd.toml (default: ~/.config/openshell)
#   OPENSHELL_BUILDKIT_TLS_DIR        mTLS PKI dir (default: ~/.local/state/openshell/buildkit-tls)
#   OPENSHELL_BUILDKIT_STATE_DIR      BuildKit state dir (default: ~/.local/share/openshell/buildkit)
#   OPENSHELL_BUILDKIT_LIBEXEC_DIR    Dir holding pinned buildkitd/buildkit-* (default: ~/.local/libexec/openshell-buildkit)
#   OPENSHELL_BUILDKIT_PORT           TCP listen port on 127.0.0.1 (default: 1234)
#   OPENSHELL_BUILDKIT_ALLOW_HOST_NET Set to 1 to allow --net=host fallback when slirp4netns/pasta are absent (default: 0)
#
# Bash 3.2 compatible.

set -euo pipefail

YELLOW='\033[1;33m'; RED='\033[0;31m'; NC='\033[0m'
warn() { printf '%b[WARN]%b  %s\n' "$YELLOW" "$NC" "$*" >&2; }
err()  { printf '%b[ERR]%b   %s\n' "$RED" "$NC" "$*" >&2; return 1; }

validate_port() {
  local port="$1"
  case "$port" in
    ''|0*|*[!0-9]*)
      err "openshell-buildkitd: invalid OPENSHELL_BUILDKIT_PORT '${port}' (must be integer 1..65535)"
      ;;
  esac
  if [ "$port" -lt 1 ] || [ "$port" -gt 65535 ]; then
    err "openshell-buildkitd: invalid OPENSHELL_BUILDKIT_PORT '${port}' (must be integer 1..65535)"
  fi
}

main() {
  local config_dir tls_dir state_dir libexec_dir port config_file
  local buildkitd_bin="" rootlesskit_bin=""
  local rk_args=()
  local req_file

  config_dir="${OPENSHELL_CONFIG_DIR:-$HOME/.config/openshell}"
  tls_dir="${OPENSHELL_BUILDKIT_TLS_DIR:-${XDG_STATE_HOME:-$HOME/.local/state}/openshell/buildkit-tls}"
  state_dir="${OPENSHELL_BUILDKIT_STATE_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/openshell/buildkit}"
  libexec_dir="${OPENSHELL_BUILDKIT_LIBEXEC_DIR:-$HOME/.local/libexec/openshell-buildkit}"
  port="${OPENSHELL_BUILDKIT_PORT:-1234}"
  config_file="${config_dir}/buildkitd.toml"

  validate_port "$port"

  if [ -d "$libexec_dir" ]; then
    export PATH="${libexec_dir}:${PATH}"
  fi

  if [ -x "${libexec_dir}/buildkitd" ]; then
    buildkitd_bin="${libexec_dir}/buildkitd"
  elif command -v buildkitd >/dev/null 2>&1; then
    buildkitd_bin="$(command -v buildkitd)"
  else
    err "openshell-buildkitd: buildkitd not found (run 'make openshell-buildkit')"
  fi

  if command -v rootlesskit >/dev/null 2>&1; then
    rootlesskit_bin="$(command -v rootlesskit)"
  elif [ -x "${libexec_dir}/rootlesskit" ]; then
    rootlesskit_bin="${libexec_dir}/rootlesskit"
  else
    err "openshell-buildkitd: rootlesskit not found (run 'make openshell-buildkit')"
  fi

  for req_file in \
    "$config_file" \
    "${tls_dir}/ca.pem" \
    "${tls_dir}/server-cert.pem" \
    "${tls_dir}/server-key.pem"; do
    if [ ! -f "$req_file" ] || [ ! -r "$req_file" ]; then
      err "openshell-buildkitd: missing required readable file '${req_file}' (run 'make openshell-buildkit')"
    fi
  done

  if command -v slirp4netns >/dev/null 2>&1; then
    rk_args=(
      --net=slirp4netns
      --copy-up=/etc
      --disable-host-loopback
      --port-driver=builtin
      -p "127.0.0.1:${port}:${port}/tcp4"
    )
  elif command -v pasta >/dev/null 2>&1; then
    rk_args=(
      --net=pasta
      --copy-up=/etc
      --disable-host-loopback
      --port-driver=builtin
      -p "127.0.0.1:${port}:${port}/tcp4"
    )
  elif [ "${OPENSHELL_BUILDKIT_ALLOW_HOST_NET:-0}" = "1" ]; then
    warn "Neither slirp4netns nor pasta found — falling back to --net=host (OPENSHELL_BUILDKIT_ALLOW_HOST_NET=1). Build steps can reach host loopback services."
    rk_args=(--net=host)
  else
    err "openshell-buildkitd: neither slirp4netns nor pasta found. Install slirp4netns (e.g. 'sudo apt-get install -y slirp4netns' or 'sudo dnf install -y slirp4netns') so build steps cannot reach host loopback services."
  fi

  mkdir -p "$state_dir"
  chmod 0700 "$state_dir"

  exec "$rootlesskit_bin" \
    "${rk_args[@]}" \
    "$buildkitd_bin" \
    --rootless \
    --config "$config_file" \
    --root "$state_dir" \
    --addr "tcp://127.0.0.1:${port}" \
    --tlscacert "${tls_dir}/ca.pem" \
    --tlscert "${tls_dir}/server-cert.pem" \
    --tlskey "${tls_dir}/server-key.pem"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
