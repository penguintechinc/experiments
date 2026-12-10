#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
MODE="install"

for arg in "$@"; do
  case "$arg" in
    --dev)
      MODE="dev"
      ;;
    -h|--help)
      cat <<'EOF'
Usage: ./install.sh [--dev]

Install the Agentic Kanban plugin into Orca IDE.

Options:
  --dev   Load the plugin folder directly via `orca plugin dev load` for live development
  --help  Show this help message
EOF
      exit 0
      ;;
    *)
      echo "Unknown option: $arg" >&2
      exit 1
      ;;
  esac
done

if ! command -v orca >/dev/null 2>&1; then
  echo "Error: 'orca' CLI not found in PATH." >&2
  echo "Install Orca IDE or add the Orca CLI shim to PATH, then re-run:" >&2
  echo "  orca plugin install \"$SCRIPT_DIR\"" >&2
  exit 1
fi

echo "Validating Agentic Kanban Orca plugin..."
orca plugin validate "$SCRIPT_DIR"

if [[ "$MODE" == "dev" ]]; then
  echo "Loading Agentic Kanban plugin in development mode..."
  orca plugin dev load "$SCRIPT_DIR"
else
  echo "Installing Agentic Kanban plugin from $SCRIPT_DIR..."
  set +e
  orca plugin install "$SCRIPT_DIR"
  status=$?
  set -e
  if [[ "$status" -eq 3 ]]; then
    echo ""
    echo "Approval required: re-run the printed 'orca plugin install ... --approve <fingerprint>' command above."
    exit 0
  elif [[ "$status" -ne 0 ]]; then
    exit "$status"
  fi
fi

echo ""
echo "Done. Open the panel in Orca with:"
echo "  orca plugin open local.agentic-kanban"
