#!/usr/bin/env bash
#
# setup-wsl-backend.sh — Install gvisor-sandbox + gwshell WSL backend inside WSL2 or WSL3.
#
# Validates runner architecture (x86_64 or aarch64), delegates runsc/gshell/gshelld/gshell-guest
# installation to ../gvisor-sandbox/scripts/setup-gshell.sh, atomically installs the Linux
# gwshell binary, gwshell-wsl-entry, and 50-windows-host.yaml policy overlay.

set -euo pipefail

ok()   { printf '[OK]    %s\n' "$*" >&2; }
info() { printf '[INFO]  %s\n' "$*" >&2; }
warn() { printf '[WARN]  %s\n' "$*" >&2; }
err()  { printf '[ERR]   %s\n' "$*" >&2; exit 1; }

atomic_install() {
  local src="$1" dst="$2" mode="$3" dst_dir tmp
  dst_dir="$(dirname "$dst")"
  mkdir -p "$dst_dir"
  tmp="$(mktemp "${dst_dir}/.gwshell-install.XXXXXX")"
  install -m "$mode" "$src" "$tmp"
  mv -f "$tmp" "$dst"
}

usage() {
  cat <<'EOF'
setup-wsl-backend.sh — Provision the WSL2/WSL3 gVisor backend for gwshell

Usage:
  scripts/setup-wsl-backend.sh [options]

Options:
  --profile <name>     Org profile passed to gvisor-sandbox setup-gshell.sh (default: penguintech)
  --install-dir <dir>  Binary install directory (default: ~/.local/bin)
  --config-dir <dir>   Config directory (default: ~/.config/gshell)
  --with-wine          Verify wine/wine64 (and box64 on aarch64) availability for PE execution
  --dry-run            Print planned steps without modifying the system
  --help, -h           Show usage
EOF
}

main() {
  local repo_root gvisor_setup profile install_dir config_dir with_wine=0 dry_run=0 host_arch
  repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
  gvisor_setup="${repo_root}/../gvisor-sandbox/scripts/setup-gshell.sh"
  profile="${GSHELL_PROFILE:-penguintech}"
  install_dir="${GSHELL_INSTALL_DIR:-$HOME/.local/bin}"
  config_dir="${GSHELL_CONFIG_DIR:-$HOME/.config/gshell}"

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --profile)
        [ "$#" -ge 2 ] || err "--profile requires a value"
        profile="$2"; shift 2 ;;
      --install-dir)
        [ "$#" -ge 2 ] || err "--install-dir requires a path"
        install_dir="$2"; shift 2 ;;
      --config-dir)
        [ "$#" -ge 2 ] || err "--config-dir requires a path"
        config_dir="$2"; shift 2 ;;
      --with-wine) with_wine=1; shift ;;
      --dry-run)   dry_run=1; shift ;;
      --help|-h)   usage; exit 0 ;;
      *) err "unknown flag '$1' (try --help)" ;;
    esac
  done

  host_arch="$(uname -m)"
  case "$host_arch" in
    x86_64|aarch64) ;;
    *) err "unsupported WSL architecture '${host_arch}' (expected x86_64 or aarch64)" ;;
  esac
  info "Detected WSL backend architecture: ${host_arch}"

  local entry_src="${repo_root}/scripts/gwshell-wsl-entry.sh"
  local entry_dst="${install_dir}/gwshell-wsl-entry"
  local policy_src="${repo_root}/config/gwshell/windows-policy.yaml"
  local policy_dst="${config_dir}/policy.d/50-windows-host.yaml"
  local gwshell_bin="${install_dir}/gwshell"

  if [ "$dry_run" = "1" ]; then
    info "[dry-run] Would run: ${gvisor_setup} --profile ${profile} --install-dir ${install_dir} --config-dir ${config_dir}"
    info "[dry-run] Would atomically install ${entry_src} -> ${entry_dst}"
    info "[dry-run] Would atomically install ${policy_src} -> ${policy_dst}"
    info "[dry-run] Would build and install Linux gwshell binary -> ${gwshell_bin}"
    if [ "$with_wine" = "1" ]; then
      if [ "$host_arch" = "aarch64" ]; then
        info "[dry-run] Would verify wine64, wine, and box64 for arm64 + x64/x86 PE execution"
      else
        info "[dry-run] Would verify wine64 and wine for x86_64/x86 PE execution"
      fi
    fi
    exit 0
  fi

  [ -f "$gvisor_setup" ] || err "missing companion setup script: ${gvisor_setup}"
  bash "$gvisor_setup" --profile "$profile" --install-dir "$install_dir" --config-dir "$config_dir"

  atomic_install "$entry_src" "$entry_dst" 0755
  ok "Installed WSL entrypoint: ${entry_dst}"

  atomic_install "$policy_src" "$policy_dst" 0644
  ok "Installed Windows host policy overlay: ${policy_dst}"

  info "Building Linux gwshell launcher (${host_arch})..."
  (
    cd "$repo_root"
    PATH="/usr/bin:/usr/local/bin:/bin:${PATH}" cargo build --release -p gwshell
  )
  atomic_install "${repo_root}/target/release/gwshell" "$gwshell_bin" 0755
  ok "Installed Linux gwshell binary: ${gwshell_bin}"

  if [ "$with_wine" = "1" ]; then
    if ! command -v wine64 >/dev/null 2>&1; then
      warn "wine64 not found; install wine64 to run 64-bit Windows PE binaries inside gVisor"
    fi
    if ! command -v wine >/dev/null 2>&1; then
      warn "wine not found; install wine to run 32-bit x86 Windows PE binaries inside gVisor"
    fi
    if [ "$host_arch" = "aarch64" ] && ! command -v box64 >/dev/null 2>&1; then
      warn "box64 not found; install box64 to run x86_64 Windows PE binaries on arm64 WSL"
    fi
  fi
}

main "$@"
