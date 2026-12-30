#!/usr/bin/env bash
set -euo pipefail

# Packages a per-OS, per-architecture Agentic Assistant + OpenShell release
# tarball (`agentic-assistant-<version>-<os>-<arch>.tar.gz` + `.sha256`).
# Bash 3.2 compatible.

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
AI_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
EXPERIMENTS_ROOT="$(cd "${AI_ROOT}/.." && pwd)"
OPENSHELL_ROOT="${EXPERIMENTS_ROOT}/openshell"

OS_NAME=""
ARCH_NAME=""
VERSION=""
BIN_DIR=""
WEBUI_DIST=""
ROOTFS_FILE=""
OUT_DIR=""

MAX_RELEASE_ASSET_BYTES=2147483648

usage() {
  cat >&2 <<'EOF'
Usage:
  package-release.sh --os <linux|darwin|windows> --arch <amd64|arm64> \
    --bin-dir <dir> --webui-dist <dir> --rootfs <file> --out-dir <dir> [--version <ver>]
EOF
  exit 1
}

err() {
  printf '[package-release ERROR] %s\n' "$*" >&2
  exit 1
}

compute_sha256_line() {
  local file_path="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "${file_path}" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "${file_path}" | awk '{print $1}'
  else
    err "neither sha256sum nor shasum found"
  fi
}

verify_sha256_file() {
  local sum_file="$1"
  local base_dir
  base_dir="$(cd "$(dirname "${sum_file}")" && pwd)"
  local sum_name
  sum_name="$(basename "${sum_file}")"
  if command -v sha256sum >/dev/null 2>&1; then
    (cd "${base_dir}" && sha256sum -c "${sum_name}")
  elif command -v shasum >/dev/null 2>&1; then
    (cd "${base_dir}" && shasum -a 256 -c "${sum_name}")
  else
    err "neither sha256sum nor shasum found"
  fi
}

while [ "$#" -gt 0 ]; do
  case "$1" in
    --os) OS_NAME="${2:-}"; shift 2 ;;
    --arch) ARCH_NAME="${2:-}"; shift 2 ;;
    --version) VERSION="${2:-}"; shift 2 ;;
    --bin-dir) BIN_DIR="${2:-}"; shift 2 ;;
    --webui-dist) WEBUI_DIST="${2:-}"; shift 2 ;;
    --rootfs) ROOTFS_FILE="${2:-}"; shift 2 ;;
    --out-dir) OUT_DIR="${2:-}"; shift 2 ;;
    -h|--help) usage ;;
    *) err "Unknown argument: $1" ;;
  esac
done

case "${OS_NAME}" in
  linux|darwin|windows) ;;
  *) err "Unsupported or missing --os '${OS_NAME}' (expected linux, darwin, or windows)" ;;
esac

case "${ARCH_NAME}" in
  amd64|arm64) ;;
  *) err "Unsupported or missing --arch '${ARCH_NAME}' (expected amd64 or arm64)" ;;
esac

if [ -z "${VERSION}" ]; then
  [ -f "${AI_ROOT}/.version" ] || err "Missing --version and ${AI_ROOT}/.version"
  VERSION="$(tr -d '[:space:]' < "${AI_ROOT}/.version")"
fi
[ -n "${VERSION}" ] || err "Resolved release version is empty"
[ -n "${BIN_DIR}" ] || err "Missing --bin-dir"
[ -n "${WEBUI_DIST}" ] || err "Missing --webui-dist"
[ -n "${ROOTFS_FILE}" ] || err "Missing --rootfs"
[ -n "${OUT_DIR}" ] || err "Missing --out-dir"

EXE_EXT=""
if [ "${OS_NAME}" = "windows" ]; then
  EXE_EXT=".exe"
fi

TARGET_TRIPLE=""
case "${OS_NAME}-${ARCH_NAME}" in
  linux-amd64) TARGET_TRIPLE="x86_64-unknown-linux-gnu" ;;
  linux-arm64) TARGET_TRIPLE="aarch64-unknown-linux-gnu" ;;
  darwin-arm64) TARGET_TRIPLE="aarch64-apple-darwin" ;;
  darwin-amd64) TARGET_TRIPLE="x86_64-apple-darwin" ;;
  windows-amd64) TARGET_TRIPLE="x86_64-pc-windows-msvc" ;;
  windows-arm64) TARGET_TRIPLE="aarch64-pc-windows-msvc" ;;
  *) err "Unsupported OS/arch combination: ${OS_NAME}-${ARCH_NAME}" ;;
esac

[ -f "${BIN_DIR}/aia${EXE_EXT}" ] || err "Missing binary: ${BIN_DIR}/aia${EXE_EXT}"
[ -s "${BIN_DIR}/aia${EXE_EXT}" ] || err "Empty binary: ${BIN_DIR}/aia${EXE_EXT}"

[ -f "${WEBUI_DIST}/index.html" ] || err "Missing WebUI bundle: ${WEBUI_DIST}/index.html"
[ -s "${ROOTFS_FILE}" ] || err "Missing or empty OpenShell rootfs image: ${ROOTFS_FILE}"
[ -d "${OPENSHELL_ROOT}/config/openshell" ] || err "Missing ${OPENSHELL_ROOT}/config/openshell"
[ -f "${OPENSHELL_ROOT}/mcp/safe-fetch/safe_fetch.py" ] || err "Missing ${OPENSHELL_ROOT}/mcp/safe-fetch/safe_fetch.py"
[ -f "${EXPERIMENTS_ROOT}/LICENSE" ] || err "Missing ${EXPERIMENTS_ROOT}/LICENSE"
[ -f "${AI_ROOT}/README.md" ] || err "Missing ${AI_ROOT}/README.md"

PKG_NAME="agentic-assistant-${VERSION}-${OS_NAME}-${ARCH_NAME}"
STAGE_ROOT="$(mktemp -d)"
trap 'rm -rf "${STAGE_ROOT}"' EXIT
STAGE_DIR="${STAGE_ROOT}/${PKG_NAME}"

mkdir -p \
  "${STAGE_DIR}/bin" \
  "${STAGE_DIR}/webui" \
  "${STAGE_DIR}/integrations" \
  "${STAGE_DIR}/deploy" \
  "${STAGE_DIR}/openshell/config" \
  "${STAGE_DIR}/openshell/mcp" \
  "${STAGE_DIR}/openshell/bin"

cp -L "${BIN_DIR}/aia${EXE_EXT}" "${STAGE_DIR}/bin/aia${EXE_EXT}"
if [ "${OS_NAME}" != "windows" ]; then
  chmod 0755 "${STAGE_DIR}/bin/aia${EXE_EXT}"
fi

cp -RL "${WEBUI_DIST}" "${STAGE_DIR}/webui/dist"

for harness_dir in claude codex antigravity opencode-plugin orca-plugin; do
  [ -d "${AI_ROOT}/wrapper/integrations/${harness_dir}" ] \
    || err "Missing integration directory: ${AI_ROOT}/wrapper/integrations/${harness_dir}"
  cp -RL "${AI_ROOT}/wrapper/integrations/${harness_dir}" "${STAGE_DIR}/integrations/${harness_dir}"
done
find "${STAGE_DIR}/integrations" \( -name node_modules -o -name .orca \) -prune -exec rm -rf {} +

cp -RL "${AI_ROOT}/deploy/docker" "${STAGE_DIR}/deploy/docker"
cp -RL "${AI_ROOT}/deploy/vmm" "${STAGE_DIR}/deploy/vmm"

cp -L "${ROOTFS_FILE}" "${STAGE_DIR}/openshell/agent-rootfs.tar.gz"
cp -RL "${OPENSHELL_ROOT}/config/openshell" "${STAGE_DIR}/openshell/config/openshell"
cp -RL "${OPENSHELL_ROOT}/scripts" "${STAGE_DIR}/openshell/scripts"
cp -RL "${OPENSHELL_ROOT}/mcp/safe-fetch" "${STAGE_DIR}/openshell/mcp/safe-fetch"
find "${STAGE_DIR}/openshell/mcp/safe-fetch" \( -name __pycache__ -o -name .pytest_cache -o -name tests \) -prune -exec rm -rf {} +
cp -RL "${OPENSHELL_ROOT}/skills" "${STAGE_DIR}/openshell/skills"
cp -L "${OPENSHELL_ROOT}/Makefile" "${STAGE_DIR}/openshell/Makefile"
cp -L "${OPENSHELL_ROOT}/README.md" "${STAGE_DIR}/openshell/README.md"
cp -L "${OPENSHELL_ROOT}/mcp/safe-fetch/safe_fetch.py" "${STAGE_DIR}/openshell/bin/openshell-safe-fetch-mcp"
chmod 0755 "${STAGE_DIR}/openshell/bin/openshell-safe-fetch-mcp"

cp -L "${AI_ROOT}/README.md" "${STAGE_DIR}/README.md"
cp -L "${EXPERIMENTS_ROOT}/LICENSE" "${STAGE_DIR}/LICENSE"

{
  printf 'package=%s\n' "${PKG_NAME}"
  printf 'version=%s\n' "${VERSION}"
  printf 'os=%s\n' "${OS_NAME}"
  printf 'arch=%s\n' "${ARCH_NAME}"
  printf 'target=%s\n' "${TARGET_TRIPLE}"
  printf 'aia_sha256=%s\n' "$(compute_sha256_line "${STAGE_DIR}/bin/aia${EXE_EXT}")"
  printf 'openshell_rootfs_sha256=%s\n' "$(compute_sha256_line "${STAGE_DIR}/openshell/agent-rootfs.tar.gz")"
} > "${STAGE_DIR}/MANIFEST.txt"

mkdir -p "${OUT_DIR}"
ARCHIVE_PATH="${OUT_DIR}/${PKG_NAME}.tar.gz"
SHA_PATH="${OUT_DIR}/${PKG_NAME}.tar.gz.sha256"

COPYFILE_DISABLE=1 tar -C "${STAGE_ROOT}" -czf "${ARCHIVE_PATH}" "${PKG_NAME}"

archive_bytes="$(wc -c < "${ARCHIVE_PATH}" | tr -d '[:space:]')"
[ "${archive_bytes}" -gt 0 ] || err "Created empty archive: ${ARCHIVE_PATH}"
if [ "${archive_bytes}" -ge "${MAX_RELEASE_ASSET_BYTES}" ]; then
  err "Archive ${ARCHIVE_PATH} (${archive_bytes} bytes) meets or exceeds GitHub 2 GiB release asset cap"
fi

ARCHIVE_HASH="$(compute_sha256_line "${ARCHIVE_PATH}")"
printf '%s  %s\n' "${ARCHIVE_HASH}" "${PKG_NAME}.tar.gz" > "${SHA_PATH}"
verify_sha256_file "${SHA_PATH}"

contents_list="$(tar -tzf "${ARCHIVE_PATH}")"
for required_entry in \
  "${PKG_NAME}/bin/aia${EXE_EXT}" \
  "${PKG_NAME}/webui/dist/index.html" \
  "${PKG_NAME}/openshell/agent-rootfs.tar.gz" \
  "${PKG_NAME}/openshell/bin/openshell-safe-fetch-mcp" \
  "${PKG_NAME}/MANIFEST.txt"; do
  printf '%s\n' "${contents_list}" | grep -Fx "${required_entry}" >/dev/null \
    || err "Archive verification failed: missing ${required_entry}"
done

printf 'Packaged %s (%s bytes, sha256=%s)\n' "${ARCHIVE_PATH}" "${archive_bytes}" "${ARCHIVE_HASH}"
