#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MOD_NAME="agentic-kanban-panel"
MODS_DIR="${CLAUDE_MODS_DIR:-$HOME/.claude/mods}"
TARGET="${MODS_DIR}/${MOD_NAME}"

usage() {
  cat <<EOF
Usage: $(basename "$0") [--copy | --uninstall]

Installs the ${MOD_NAME} Claude IDE right-side-panel mod into:
  ${TARGET}

Options:
  --copy       Copy files instead of creating a symlink
  --uninstall  Remove ${TARGET}
  -h, --help   Show this help message
EOF
}

MODE="symlink"
case "${1:-}" in
  "") ;;
  --copy) MODE="copy" ;;
  --uninstall) MODE="uninstall" ;;
  -h|--help) usage; exit 0 ;;
  *) echo "Unknown option: $1" >&2; usage >&2; exit 1 ;;
esac

if [[ "${MODE}" == "uninstall" ]]; then
  if [[ -L "${TARGET}" || -e "${TARGET}" ]]; then
    rm -rf "${TARGET}"
    echo "Removed ${TARGET}"
  else
    echo "Not installed at ${TARGET}"
  fi
  exit 0
fi

mkdir -p "${MODS_DIR}"

if [[ -L "${TARGET}" || -e "${TARGET}" ]]; then
  rm -rf "${TARGET}"
fi

if [[ "${MODE}" == "symlink" ]]; then
  ln -s "${SCRIPT_DIR}" "${TARGET}"
  echo "Linked ${TARGET} -> ${SCRIPT_DIR}"
else
  cp -R "${SCRIPT_DIR}" "${TARGET}"
  echo "Copied ${SCRIPT_DIR} -> ${TARGET}"
fi

echo "Restart Claude IDE or run /agentic-kanban to open the right-side Kanban panel."
