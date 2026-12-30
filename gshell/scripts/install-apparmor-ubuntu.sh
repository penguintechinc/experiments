#!/usr/bin/env bash
#
# install-apparmor-ubuntu.sh — Install or remove a scoped AppArmor 4.0 profile
# allowing gshell and runsc to create unprivileged user namespaces on Ubuntu 24.04+
# without disabling kernel.apparmor_restrict_unprivileged_userns globally.
#
# Usage:
#   sudo scripts/install-apparmor-ubuntu.sh [--install-dir <dir>] [--profile-path <path>] [--uninstall] [--dry-run] [--help]
#
# Bash 3.2 compatible.

set -euo pipefail

usage() {
  cat <<EOF
install-apparmor-ubuntu.sh — Install targeted AppArmor 4.0 userns profile for gshell/runsc

Usage:
  sudo scripts/install-apparmor-ubuntu.sh [--install-dir <dir>] [--profile-path <path>] [--uninstall] [--dry-run] [--help]

Flags:
  --install-dir <dir>    Directory containing gshell and runsc (default: \${GSHELL_INSTALL_DIR:-\$HOME/.local/bin})
  --profile-path <path>  Destination AppArmor profile file (default: /etc/apparmor.d/gshell)
  --uninstall            Unload and remove the installed AppArmor profile
  --dry-run              Print the generated profile and target path without modifying disk
  --help                 Show usage
EOF
}

validate_install_dir() {
  local dir="$1"
  [ -n "$dir" ] || { echo "install-apparmor-ubuntu: --install-dir must not be empty" >&2; return 1; }
  case "$dir" in
    /*) ;;
    *) echo "install-apparmor-ubuntu: --install-dir must be an absolute path: ${dir}" >&2; return 1 ;;
  esac
  case "$dir" in
    *' '*|*$'\t'*|*$'\n'*|*$'\r'*|*'{'*|*'}'*|*'"'*|*'*'*)
      echo "install-apparmor-ubuntu: --install-dir contains forbidden whitespace or glob characters: ${dir}" >&2
      return 1
      ;;
  esac
  if [ "$dir" != "/" ]; then
    dir="${dir%/}"
  fi
  printf '%s' "$dir"
}

default_install_dir() {
  if [ -n "${GSHELL_INSTALL_DIR:-}" ]; then
    printf '%s' "$GSHELL_INSTALL_DIR"
    return 0
  fi
  local user_home="$HOME"
  if [ -n "${SUDO_USER:-}" ] && [ "$SUDO_USER" != "root" ] && [ -r /etc/passwd ]; then
    local sudo_home
    sudo_home="$(awk -F: -v u="$SUDO_USER" '$1 == u { print $6; exit }' /etc/passwd)"
    if [ -n "$sudo_home" ]; then
      user_home="$sudo_home"
    fi
  fi
  printf '%s' "${user_home}/.local/bin"
}

render_profile() {
  local dir="$1"
  local prefix="$dir"
  if [ "$prefix" = "/" ]; then
    prefix=""
  fi
  cat <<EOF
abi <abi/4.0>,
include <tunables/global>

profile gshell ${prefix}/{gshell,runsc,gvisor-bin/*} flags=(unconfined) {
  userns,
}
EOF
}

main() {
  local install_dir
  install_dir="$(default_install_dir)"
  local profile_path="/etc/apparmor.d/gshell"
  local uninstall=0 dry_run=0

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --install-dir)
        [ "$#" -ge 2 ] || { echo "install-apparmor-ubuntu: --install-dir requires a directory" >&2; exit 2; }
        install_dir="$2"; shift 2 ;;
      --profile-path)
        [ "$#" -ge 2 ] || { echo "install-apparmor-ubuntu: --profile-path requires a path" >&2; exit 2; }
        profile_path="$2"; shift 2 ;;
      --uninstall) uninstall=1; shift ;;
      --dry-run)   dry_run=1; shift ;;
      --help|-h)   usage; exit 0 ;;
      *) echo "install-apparmor-ubuntu: unknown flag '$1' (try --help)" >&2; exit 2 ;;
    esac
  done

  if [ "$uninstall" = "1" ]; then
    if [ "$dry_run" = "1" ]; then
      echo "[dry-run] Would unload and remove ${profile_path}"
      exit 0
    fi
    if [ "$(id -u)" -ne 0 ]; then
      echo "install-apparmor-ubuntu: root privileges required (re-run with sudo)" >&2
      exit 1
    fi
    if [ -f "$profile_path" ]; then
      if command -v apparmor_parser >/dev/null 2>&1; then
        apparmor_parser -R "$profile_path"
      fi
      rm -f "$profile_path"
      if ! command -v apparmor_parser >/dev/null 2>&1 && command -v systemctl >/dev/null 2>&1; then
        systemctl reload apparmor
      fi
      echo "[OK]    Removed AppArmor profile: ${profile_path}"
    else
      echo "[OK]    No AppArmor profile present at ${profile_path}"
    fi
    exit 0
  fi

  install_dir="$(validate_install_dir "$install_dir")"
  if [ "$dry_run" = "1" ]; then
    echo "# target: ${profile_path}"
    render_profile "$install_dir"
    exit 0
  fi

  if [ "$(id -u)" -ne 0 ]; then
    echo "install-apparmor-ubuntu: root privileges required (re-run with sudo)" >&2
    exit 1
  fi

  local tmp_file
  tmp_file="$(mktemp)"
  render_profile "$install_dir" > "$tmp_file"
  if command -v apparmor_parser >/dev/null 2>&1; then
    if ! apparmor_parser -Q -T -K "$tmp_file"; then
      rm -f "$tmp_file"
      exit 1
    fi
  fi
  install -m 0644 "$tmp_file" "$profile_path"
  rm -f "$tmp_file"

  if command -v apparmor_parser >/dev/null 2>&1; then
    apparmor_parser -r "$profile_path"
  elif command -v systemctl >/dev/null 2>&1; then
    systemctl reload apparmor
  else
    echo "install-apparmor-ubuntu: neither apparmor_parser nor systemctl found after writing ${profile_path}" >&2
    exit 1
  fi
  echo "[OK]    Installed and loaded AppArmor profile: ${profile_path} (${install_dir}/{gshell,runsc,gvisor-bin/*})"
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
