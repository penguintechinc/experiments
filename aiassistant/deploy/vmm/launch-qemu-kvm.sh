#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
TEMPLATE_DIR="${SCRIPT_DIR}/cloud-init"
BIOME_FILE="${SCRIPT_DIR}/biome.json"
QEMU_BIN="/usr/bin/qemu-system-x86_64"
TMP_CHECK_DIR=""

# Remove any temporary directory created during --check-host validation.
# Preserves explicit --work-dir directories supplied by the caller.
cleanup_tmp() {
  if [ -n "${TMP_CHECK_DIR:-}" ] && [ -d "${TMP_CHECK_DIR}" ]; then
    rm -rf "${TMP_CHECK_DIR}"
  fi
}
trap cleanup_tmp EXIT

# Print CLI usage instructions and exit with the supplied status code.
# Keeps option syntax explicit for operators and CI scripts.
usage() {
  cat >&2 <<'EOF'
Usage:
  launch-qemu-kvm.sh --check-host [--vsock-cid 3] [--work-dir DIR]
  launch-qemu-kvm.sh --image PATH [--vsock-cid 3] [--work-dir DIR] [--memory MB] [--cpus N] [--hostname NAME]

Options:
  --check-host         Verify QEMU/KVM host prerequisites, render cloud-init templates, validate syntax, and exit 0.
  --image PATH         Path to base Debian/Ubuntu cloud qcow2 image to launch.
  --vsock-cid CID      AF_VSOCK guest CID (>= 3, default: 3).
  --work-dir DIR       Working directory for rendered cloud-init seed, overlay disk, and seed ISO.
  --memory MB          Guest RAM in MiB (default: 4096).
  --cpus N             Guest vCPU count (default: 2).
  --hostname NAME      Guest hostname (default: aa-appliance).
  --private-cidr CIDR  Private NIC CIDR (default: 10.42.0.10/24).
  --gateway IP         Private NIC gateway (default: 10.42.0.1).
  --dns IP             Private NIC DNS server (default: 1.1.1.1).
  --dhcp               Enable dhcp4 in rendered Netplan network-config.
  -h, --help           Show this help message.
EOF
  exit "${1:-1}"
}

# Log an informational or warning message to stderr.
# Keeps stdout reserved for clean machine-readable output when needed.
log_msg() {
  printf '[vmm] %s\n' "$*" >&2
}

# Generate a strong random hex secret from /dev/urandom without SIGPIPE.
# Uses fixed-byte dd reads so pipefail never fails on early pipe closure.
generate_secret() {
  dd if=/dev/urandom bs=24 count=1 2>/dev/null | od -An -tx1 | tr -d ' \n'
}

# Verify host binaries, /dev/kvm R/W permissions, and /dev/vhost-vsock mode.
# Fails loudly on missing QEMU/KVM and sets VSOCK_MODE explicitly.
check_host_prereqs() {
  if [ ! -x "${QEMU_BIN}" ]; then
    log_msg "ERROR: ${QEMU_BIN} not found or not executable"
    exit 1
  fi

  if [ ! -e /dev/kvm ]; then
    log_msg "ERROR: /dev/kvm does not exist (hardware virtualization unavailable)"
    exit 1
  fi

  if [ ! -r /dev/kvm ] || [ ! -w /dev/kvm ]; then
    log_msg "ERROR: /dev/kvm lacks R/W permission for current user ($(id -un))"
    exit 1
  fi

  if ! command -v qemu-img >/dev/null 2>&1; then
    log_msg "ERROR: qemu-img not found in PATH"
    exit 1
  fi

  if ! command -v python3 >/dev/null 2>&1; then
    log_msg "ERROR: python3 is required for template rendering and YAML/JSON validation"
    exit 1
  fi

  if [ -r /dev/vhost-vsock ] && [ -w /dev/vhost-vsock ]; then
    VSOCK_MODE="vhost-vsock"
    log_msg "Host check OK: ${QEMU_BIN}, /dev/kvm R/W, qemu-img, /dev/vhost-vsock R/W (vsock CID=${VSOCK_CID})"
  else
    VSOCK_MODE="hostfwd"
    log_msg "WARNING: /dev/vhost-vsock missing or lacks R/W permission for $(id -un); falling back to QEMU user-mode hostfwd 127.0.0.1:50055->50055 and 127.0.0.1:3847->3847"
    log_msg "Host check OK: ${QEMU_BIN}, /dev/kvm R/W, qemu-img (network hostfwd mode)"
  fi
}

# Render cloud-init templates into out_dir and validate YAML and biome.json syntax.
# Passes secrets via environment variables rather than CLI arguments.
render_and_validate_seed() {
  out_dir="$1"
  mkdir -p "${out_dir}"
  chmod 0700 "${out_dir}"

  migrate_pw="${AA_MIGRATE_PASSWORD:-}"
  if [ -z "${migrate_pw}" ]; then
    migrate_pw="$(generate_secret)"
  fi
  app_pw="${AA_APP_PASSWORD:-}"
  if [ -z "${app_pw}" ]; then
    app_pw="$(generate_secret)"
  fi

  user_tmpl="${TEMPLATE_DIR}/user-data.yaml.tmpl"
  net_tmpl="${TEMPLATE_DIR}/network-config.yaml.tmpl"

  if [ ! -f "${user_tmpl}" ] || [ ! -f "${net_tmpl}" ]; then
    log_msg "ERROR: cloud-init templates missing under ${TEMPLATE_DIR}"
    exit 1
  fi

  if [ ! -f "${BIOME_FILE}" ]; then
    log_msg "ERROR: biome manifest missing at ${BIOME_FILE}"
    exit 1
  fi

  (
    umask 077
    AA_R_HOSTNAME="${VM_HOSTNAME}" \
    AA_R_MIGRATE_PW="${migrate_pw}" \
    AA_R_APP_PW="${app_pw}" \
    AA_R_PRIVATE_BIND="${PRIVATE_BIND}" \
    AA_R_VSOCK_PORT="50055" \
    AA_R_OTEL_ENDPOINT="${OTEL_ENDPOINT}" \
    AA_R_DHCP4="${DHCP4_BOOL}" \
    AA_R_PRIVATE_CIDR="${PRIVATE_CIDR}" \
    AA_R_GATEWAY="${PRIVATE_GATEWAY}" \
    AA_R_DNS="${PRIVATE_DNS}" \
    python3 - "${user_tmpl}" "${out_dir}/user-data" "${net_tmpl}" "${out_dir}/network-config" "${out_dir}/meta-data" "${BIOME_FILE}" <<'PY'
import json
import os
import sys
import yaml

user_src, user_dst, net_src, net_dst, meta_dst, biome_path = sys.argv[1:7]

repls = {
    "__AA_HOSTNAME__": os.environ["AA_R_HOSTNAME"],
    "__AA_MIGRATE_PASSWORD__": os.environ["AA_R_MIGRATE_PW"],
    "__AA_APP_PASSWORD__": os.environ["AA_R_APP_PW"],
    "__AA_PRIVATE_BIND__": os.environ["AA_R_PRIVATE_BIND"],
    "__AA_VSOCK_PORT__": os.environ["AA_R_VSOCK_PORT"],
    "__AA_OTEL_ENDPOINT__": os.environ["AA_R_OTEL_ENDPOINT"],
    "__AA_DHCP4__": os.environ["AA_R_DHCP4"],
    "__AA_PRIVATE_CIDR__": os.environ["AA_R_PRIVATE_CIDR"],
    "__AA_GATEWAY__": os.environ["AA_R_GATEWAY"],
    "__AA_DNS__": os.environ["AA_R_DNS"],
}

def render(src, dst):
    with open(src, "r", encoding="utf-8") as fh:
        content = fh.read()
    for key, val in repls.items():
        content = content.replace(key, val)
    with open(dst, "w", encoding="utf-8") as fh:
        fh.write(content)
    with open(dst, "r", encoding="utf-8") as fh:
        parsed = yaml.safe_load(fh)
    if not isinstance(parsed, dict):
        raise ValueError(f"Expected YAML mapping in {dst}")

render(user_src, user_dst)
render(net_src, net_dst)

meta_content = (
    f"instance-id: {repls['__AA_HOSTNAME__']}-01\n"
    f"local-hostname: {repls['__AA_HOSTNAME__']}\n"
)
with open(meta_dst, "w", encoding="utf-8") as fh:
    fh.write(meta_content)
yaml.safe_load(meta_content)

with open(biome_path, "r", encoding="utf-8") as fh:
    biome_data = json.load(fh)
if biome_data.get("biome_type") != "lxd_vm":
    raise ValueError("biome.json must declare biome_type = lxd_vm")
PY
  )

  log_msg "Rendered and validated cloud-init seed YAML (user-data, network-config, meta-data) and biome.json"
}

# Build the cidata ISO9660 seed image from rendered cloud-init files.
# Fails loudly if neither xorriso, genisoimage, nor cloud-localds is available.
build_seed_iso() {
  seed_dir="$1"
  iso_path="$2"

  if command -v xorriso >/dev/null 2>&1; then
    xorriso -as genisoimage \
      -output "${iso_path}" \
      -volid cidata \
      -joliet -rock \
      "${seed_dir}/user-data" "${seed_dir}/meta-data" "${seed_dir}/network-config" >/dev/null 2>&1
  elif command -v genisoimage >/dev/null 2>&1; then
    genisoimage \
      -output "${iso_path}" \
      -volid cidata \
      -joliet -rock \
      "${seed_dir}/user-data" "${seed_dir}/meta-data" "${seed_dir}/network-config" >/dev/null 2>&1
  elif command -v cloud-localds >/dev/null 2>&1; then
    cloud-localds -N "${seed_dir}/network-config" "${iso_path}" "${seed_dir}/user-data" "${seed_dir}/meta-data"
  else
    log_msg "ERROR: xorriso, genisoimage, or cloud-localds is required to build cidata ISO"
    exit 1
  fi
}

# Parse command-line flags, verify prerequisites, and either exit after
# --check-host validation or exec QEMU KVM with vsock or user-mode hostfwd.
main() {
  CHECK_HOST=0
  IMAGE_PATH=""
  VSOCK_CID="3"
  WORK_DIR=""
  MEMORY_MB="4096"
  CPUS="2"
  VM_HOSTNAME="aa-appliance"
  PRIVATE_BIND="0.0.0.0"
  PRIVATE_CIDR="10.42.0.10/24"
  PRIVATE_GATEWAY="10.42.0.1"
  PRIVATE_DNS="1.1.1.1"
  DHCP4_BOOL="false"
  OTEL_ENDPOINT="${OTEL_EXPORTER_OTLP_ENDPOINT:-http://127.0.0.1:4317}"

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --check-host)
        CHECK_HOST=1
        shift
        ;;
      --image)
        [ "$#" -ge 2 ] || usage 1
        IMAGE_PATH="$2"
        shift 2
        ;;
      --vsock-cid)
        [ "$#" -ge 2 ] || usage 1
        VSOCK_CID="$2"
        shift 2
        ;;
      --work-dir)
        [ "$#" -ge 2 ] || usage 1
        WORK_DIR="$2"
        shift 2
        ;;
      --memory)
        [ "$#" -ge 2 ] || usage 1
        MEMORY_MB="$2"
        shift 2
        ;;
      --cpus)
        [ "$#" -ge 2 ] || usage 1
        CPUS="$2"
        shift 2
        ;;
      --hostname)
        [ "$#" -ge 2 ] || usage 1
        VM_HOSTNAME="$2"
        shift 2
        ;;
      --private-cidr)
        [ "$#" -ge 2 ] || usage 1
        PRIVATE_CIDR="$2"
        shift 2
        ;;
      --gateway)
        [ "$#" -ge 2 ] || usage 1
        PRIVATE_GATEWAY="$2"
        shift 2
        ;;
      --dns)
        [ "$#" -ge 2 ] || usage 1
        PRIVATE_DNS="$2"
        shift 2
        ;;
      --dhcp)
        DHCP4_BOOL="true"
        shift
        ;;
      -h|--help)
        usage 0
        ;;
      *)
        log_msg "ERROR: unknown argument: $1"
        usage 1
        ;;
    esac
  done

  case "${VSOCK_CID}" in
    ''|*[!0-9]*)
      log_msg "ERROR: --vsock-cid must be a numeric integer >= 3"
      exit 1
      ;;
  esac
  if [ "${VSOCK_CID}" -lt 3 ]; then
    log_msg "ERROR: --vsock-cid must be >= 3 (CIDs 0-2 are reserved)"
    exit 1
  fi

  check_host_prereqs

  if [ "${CHECK_HOST}" -eq 1 ]; then
    if [ -n "${WORK_DIR}" ]; then
      seed_out="${WORK_DIR}/seed"
    else
      TMP_CHECK_DIR="$(mktemp -d)"
      seed_out="${TMP_CHECK_DIR}/seed"
    fi
    render_and_validate_seed "${seed_out}"
    log_msg "--check-host passed (${VSOCK_MODE} ready)"
    exit 0
  fi

  if [ -z "${IMAGE_PATH}" ]; then
    log_msg "ERROR: --image PATH is required unless --check-host is set"
    usage 1
  fi

  if [ ! -f "${IMAGE_PATH}" ]; then
    log_msg "ERROR: base image does not exist: ${IMAGE_PATH}"
    exit 1
  fi

  if [ -z "${WORK_DIR}" ]; then
    WORK_DIR="${SCRIPT_DIR}/.work"
  fi
  mkdir -p "${WORK_DIR}"
  chmod 0700 "${WORK_DIR}"

  if [ "${VSOCK_MODE}" = "hostfwd" ]; then
    DHCP4_BOOL="true"
  fi

  seed_dir="${WORK_DIR}/seed"
  render_and_validate_seed "${seed_dir}"

  seed_iso="${WORK_DIR}/seed.iso"
  build_seed_iso "${seed_dir}" "${seed_iso}"

  abs_image="$(cd "$(dirname "${IMAGE_PATH}")" && pwd)/$(basename "${IMAGE_PATH}")"
  overlay_qcow2="${WORK_DIR}/disk.qcow2"
  if [ ! -f "${overlay_qcow2}" ]; then
    qemu-img create -f qcow2 -F qcow2 -b "${abs_image}" "${overlay_qcow2}" >/dev/null
  fi

  if [ "${VSOCK_MODE}" = "vhost-vsock" ]; then
    log_msg "Launching QEMU KVM appliance with vhost-vsock-pci (guest-cid=${VSOCK_CID})"
    exec "${QEMU_BIN}" \
      -name "${VM_HOSTNAME}" \
      -machine q35,accel=kvm \
      -accel kvm \
      -cpu host \
      -smp "${CPUS}" \
      -m "${MEMORY_MB}" \
      -nographic \
      -drive "file=${overlay_qcow2},format=qcow2,if=virtio" \
      -drive "file=${seed_iso},media=cdrom,readonly=on,if=virtio" \
      -netdev "user,id=net0" \
      -device "virtio-net-pci,netdev=net0" \
      -device "vhost-vsock-pci,guest-cid=${VSOCK_CID}"
  else
    log_msg "Launching QEMU KVM appliance with user-mode port forwarding (127.0.0.1:50055, 127.0.0.1:3847)"
    exec "${QEMU_BIN}" \
      -name "${VM_HOSTNAME}" \
      -machine q35,accel=kvm \
      -accel kvm \
      -cpu host \
      -smp "${CPUS}" \
      -m "${MEMORY_MB}" \
      -nographic \
      -drive "file=${overlay_qcow2},format=qcow2,if=virtio" \
      -drive "file=${seed_iso},media=cdrom,readonly=on,if=virtio" \
      -netdev "user,id=net0,hostfwd=tcp:127.0.0.1:50055-:50055,hostfwd=tcp:127.0.0.1:3847-:3847" \
      -device "virtio-net-pci,netdev=net0"
  fi
}

main "$@"
