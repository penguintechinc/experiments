#!/usr/bin/env bash
#
# package-gshell.sh — Build multi-platform distribution packages for gshell
# (gshell, gshelld, gshell-guest, gshell-safe-fetch-mcp, gshell-mcp-bridge, gshell-keychain-env,
# scripts, minimal configs, org profiles, service templates, and AppArmor 4.0).
# Does NOT bundle gVisor runsc/sentrydarwin (fetched & sha256-verified by setup).
#
# Usage:
#   scripts/package-gshell.sh [--version <ver>] --os <linux|darwin> --arch <amd64|arm64>
#                             --bin-dir <dir> --out-dir <dir> [--formats <csv>] [--help]
#
# Bash 3.2 compatible.

set -euo pipefail

usage() {
  cat <<EOF
package-gshell.sh — Package gshell binaries, scripts, configs, and profiles

Usage:
  scripts/package-gshell.sh [--version <ver>] --os <linux|darwin> --arch <amd64|arm64> \\
                            --bin-dir <dir> --out-dir <dir> [--formats <csv>] [--help]

Defaults:
  --version <ver>   Workspace version from Cargo.toml
  --formats <csv>   tar.gz,deb,rpm on linux; tar.gz,pkg on darwin (arm64 only)
EOF
}

workspace_version() {
  local cargo_toml="$1"
  python3 - "$cargo_toml" <<'PY'
import sys, tomllib
with open(sys.argv[1], "rb") as fh:
    doc = tomllib.load(fh)
ver = doc.get("workspace", {}).get("package", {}).get("version", "")
if not ver:
    sys.stderr.write("package-gshell: workspace.package.version missing in Cargo.toml\n")
    sys.exit(1)
print(ver)
PY
}

write_apparmor_profile() {
  local dst="$1"
  mkdir -p "$(dirname "$dst")"
  cat > "$dst" <<'EOF'
abi <abi/4.0>,
include <tunables/global>

profile gshell /usr/{bin,local/bin}/{gshell,runsc,gvisor-bin/*} flags=(unconfined) {
  userns,
}
EOF
  chmod 0644 "$dst"
}

write_systemd_unit() {
  local dst="$1"
  mkdir -p "$(dirname "$dst")"
  cat > "$dst" <<'EOF'
[Unit]
Description=PenguinTech gVisor Sandbox Daemon (gshelld)
After=network-online.target

[Service]
Type=simple
ExecStart=/usr/bin/gshell-keychain-env --keys-file %h/.config/gshell/keys.env -- /usr/bin/gshelld --config %h/.config/gshell/daemon.toml
Restart=on-failure
RestartSec=3

[Install]
WantedBy=default.target
EOF
  chmod 0644 "$dst"
}

write_launchd_plist() {
  local dst="$1"
  mkdir -p "$(dirname "$dst")"
  cat > "$dst" <<'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>io.penguintech.gshelld</string>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/local/bin/gshell-keychain-env</string>
    <string>--</string>
    <string>/usr/local/bin/gshelld</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
</dict>
</plist>
EOF
  chmod 0644 "$dst"
}

copy_common_assets() {
  local repo_root="$1" bin_dir="$2" target_bin="$3" target_scripts="$4" target_cfg="$5" target_doc="$6"
  local b s

  mkdir -p "$target_bin" "$target_scripts" "$target_cfg" "$target_doc"
  for b in gshell gshelld gshell-guest; do
    install -m 0755 "${bin_dir}/${b}" "${target_bin}/${b}"
  done
  install -m 0755 "${repo_root}/mcp/safe-fetch/safe_fetch.py" "${target_bin}/gshell-safe-fetch-mcp"
  install -m 0644 "${repo_root}/mcp/safe-fetch/safe_docker.py" "${target_bin}/gshell_safe_docker.py"
  install -m 0755 "${repo_root}/mcp/http-bridge/http_mcp_bridge.py" "${target_bin}/gshell-mcp-bridge"
  install -m 0755 "${repo_root}/kube/kube_proxy.py" "${target_bin}/gshell-kube-proxy"
  install -m 0755 "${repo_root}/scripts/gshell-keychain-env.sh" "${target_bin}/gshell-keychain-env"

  for s in setup-gshell.sh build-gshell-rootfs.sh setup-orca.sh setup-safe-docker.sh install-apparmor-ubuntu.sh verify-tools-digests.sh; do
    install -m 0755 "${repo_root}/scripts/${s}" "${target_scripts}/${s}"
  done

  for b in agent-policy.yaml tools.yaml daemon.toml searxng-settings.yml; do
    install -m 0644 "${repo_root}/config/gshell/${b}" "${target_cfg}/${b}"
  done
  mkdir -p "${target_cfg}/profiles/penguintech" "${target_cfg}/examples"
  mkdir -p "${target_cfg}/firecrawl"
  install -m 0644 "${repo_root}/config/gshell/firecrawl/compose.yaml" "${target_cfg}/firecrawl/compose.yaml"
  install -m 0644 "${repo_root}/mcp/safe-fetch/egress_proxy.py" "${target_cfg}/firecrawl/egress_proxy.py"
  install -m 0644 "${repo_root}/config/gshell/profiles/penguintech/tools.yaml" "${target_cfg}/profiles/penguintech/tools.yaml"
  install -m 0644 "${repo_root}/config/gshell/profiles/penguintech/agent-policy.yaml" "${target_cfg}/profiles/penguintech/agent-policy.yaml"
  for b in "${repo_root}"/config/gshell/examples/*.example; do
    [ -f "$b" ] || continue
    install -m 0644 "$b" "${target_cfg}/examples/$(basename "$b")"
  done

  if [ -d "${repo_root}/.gshell-plugin" ] && [ -d "${repo_root}/plugins" ]; then
    local target_mkt
    target_mkt="$(dirname "$target_cfg")/marketplace"
    mkdir -p "$target_mkt"
    cp -R "${repo_root}/.gshell-plugin" "${target_mkt}/.gshell-plugin"
    cp -R "${repo_root}/plugins" "${target_mkt}/plugins"
  fi

  install -m 0644 "${repo_root}/README.md" "${target_doc}/README.md"
  if [ -f "${repo_root}/../LICENSE" ]; then
    install -m 0644 "${repo_root}/../LICENSE" "${target_doc}/LICENSE"
  elif [ -f "${repo_root}/LICENSE" ]; then
    install -m 0644 "${repo_root}/LICENSE" "${target_doc}/LICENSE"
  fi
}

build_tarball() {
  local repo_root="$1" bin_dir="$2" out_dir="$3" version="$4" target_os="$5" target_arch="$6" work="$7"
  local pkg_name="gshell-${version}-${target_os}-${target_arch}"
  local stage="${work}/tar/${pkg_name}"
  local out_file="${out_dir}/${pkg_name}.tar.gz"

  copy_common_assets "$repo_root" "$bin_dir" \
    "${stage}/bin" "${stage}/scripts" "${stage}/config" "$stage"
  if [ "$target_os" = "linux" ]; then
    write_apparmor_profile "${stage}/apparmor/gshell"
    write_systemd_unit "${stage}/systemd/penguintech-gshelld.service"
  else
    write_launchd_plist "${stage}/launchd/io.penguintech.gshelld.plist"
  fi

  tar -czf "$out_file" -C "${work}/tar" "$pkg_name"
  echo "$out_file"
}

stage_linux_root() {
  local repo_root="$1" bin_dir="$2" stage_root="$3"
  copy_common_assets "$repo_root" "$bin_dir" \
    "${stage_root}/usr/bin" \
    "${stage_root}/usr/share/gshell/scripts" \
    "${stage_root}/usr/share/gshell/config" \
    "${stage_root}/usr/share/doc/gshell"
  write_apparmor_profile "${stage_root}/etc/apparmor.d/gshell"
  write_systemd_unit "${stage_root}/usr/lib/systemd/user/penguintech-gshelld.service"
  mkdir -p "${stage_root}/etc/gshell/tools.d" "${stage_root}/etc/gshell/policy.d" "${stage_root}/etc/gshell/harnesses.d"
  chmod 0755 "${stage_root}/etc/gshell/tools.d" "${stage_root}/etc/gshell/policy.d" "${stage_root}/etc/gshell/harnesses.d"
}

write_linux_postinst() {
  local dst="$1"
  cat > "$dst" <<'EOF'
#!/bin/sh
set -eu
mkdir -p /etc/gshell/tools.d /etc/gshell/policy.d /etc/gshell/harnesses.d
if [ -f /etc/apparmor.d/gshell ] && [ -d /sys/kernel/security/apparmor ] && command -v apparmor_parser >/dev/null 2>&1; then
  apparmor_parser -Q -T -K /etc/apparmor.d/gshell
  apparmor_parser -r /etc/apparmor.d/gshell
fi
EOF
  chmod 0755 "$dst"
}

write_linux_postrm() {
  local dst="$1"
  cat > "$dst" <<'EOF'
#!/bin/sh
set -eu
if [ "${1:-}" = "purge" ] || [ "${1:-0}" = "0" ]; then
  if [ -f /etc/apparmor.d/gshell ] && [ -d /sys/kernel/security/apparmor ] && command -v apparmor_parser >/dev/null 2>&1; then
    apparmor_parser -R /etc/apparmor.d/gshell || true
  fi
fi
EOF
  chmod 0755 "$dst"
}

build_deb() {
  local stage_root="$1" out_dir="$2" version="$3" target_arch="$4" work="$5"
  command -v dpkg-deb >/dev/null 2>&1 || {
    echo "package-gshell: dpkg-deb not found (required for --formats deb)" >&2
    return 1
  }
  local deb_ver="${version/-/\~}"
  local deb_root="${work}/deb-root"
  local out_file="${out_dir}/gshell_${deb_ver}_${target_arch}.deb"

  rm -rf "$deb_root"
  cp -a "$stage_root" "$deb_root"
  mkdir -p "${deb_root}/DEBIAN"
  cat > "${deb_root}/DEBIAN/control" <<EOF
Package: gshell
Version: ${deb_ver}
Section: devel
Priority: optional
Architecture: ${target_arch}
Maintainer: PenguinTech <support@penguintech.io>
Depends: python3, ca-certificates, curl
Description: VM-less gVisor agent sandbox CLI, egress proxy daemon, and safe-fetch MCP
 Packages gshell, gshelld, gshell-guest, gshell-safe-fetch-mcp, gshell-keychain-env,
 minimal org-neutral configs, PenguinTech profile overlays, and a scoped AppArmor 4.0
 userns profile. gVisor runsc is fetched and SHA-256 verified by setup-gshell.sh.
EOF
  chmod 0644 "${deb_root}/DEBIAN/control"
  printf '/etc/apparmor.d/gshell\n' > "${deb_root}/DEBIAN/conffiles"
  chmod 0644 "${deb_root}/DEBIAN/conffiles"
  write_linux_postinst "${deb_root}/DEBIAN/postinst"
  write_linux_postrm "${deb_root}/DEBIAN/postrm"

  dpkg-deb --root-owner-group --build "$deb_root" "$out_file" >/dev/null
  echo "$out_file"
}

build_rpm() {
  local stage_root="$1" out_dir="$2" version="$3" target_arch="$4" work="$5"
  local rpm_ver="${version//-/\~}"
  local rpm_arch="x86_64"
  if [ "$target_arch" = "arm64" ]; then
    rpm_arch="aarch64"
  fi
  local nfpm_cmd="${NFPM_BIN:-}"
  if [ -z "$nfpm_cmd" ] && command -v nfpm >/dev/null 2>&1; then
    nfpm_cmd="$(command -v nfpm)"
  fi

  local out_file="${out_dir}/gshell-${rpm_ver}-1.${rpm_arch}.rpm"
  local postinst="${work}/rpm-postinst.sh"
  local postrm="${work}/rpm-postrm.sh"
  write_linux_postinst "$postinst"
  write_linux_postrm "$postrm"

  if [ -n "$nfpm_cmd" ]; then
    local cfg="${work}/nfpm.yaml"
    python3 - "$stage_root" "$cfg" "$rpm_ver" "$rpm_arch" "$postinst" "$postrm" <<'PY'
import os, sys

stage_root, cfg_path, rpm_ver, rpm_arch, postinst, postrm = sys.argv[1:7]
lines = [
    'name: "gshell"',
    f'arch: "{rpm_arch}"',
    'platform: "linux"',
    f'version: "{rpm_ver}"',
    'release: "1"',
    'section: "devel"',
    'priority: "optional"',
    'maintainer: "PenguinTech <support@penguintech.io>"',
    'description: "VM-less gVisor agent sandbox CLI, egress proxy daemon, and safe-fetch MCP"',
    'license: "MPL-2.0"',
    'depends:',
    '  - python3',
    '  - ca-certificates',
    '  - curl',
    'scripts:',
    f'  postinstall: "{postinst}"',
    f'  postremove: "{postrm}"',
    'contents:',
    '  - dst: "/etc/gshell/tools.d"',
    '    type: "dir"',
    '    file_info:',
    '      mode: 0o755',
    '  - dst: "/etc/gshell/policy.d"',
    '    type: "dir"',
    '    file_info:',
    '      mode: 0o755',
    '  - dst: "/etc/gshell/harnesses.d"',
    '    type: "dir"',
    '    file_info:',
    '      mode: 0o755',
]
for dirpath, _dirnames, filenames in os.walk(stage_root):
    for fn in sorted(filenames):
        src = os.path.join(dirpath, fn)
        rel = os.path.relpath(src, stage_root)
        dst = "/" + rel.replace(os.sep, "/")
        mode = os.stat(src).st_mode & 0o777
        lines.append(f'  - src: "{src}"')
        lines.append(f'    dst: "{dst}"')
        if dst == "/etc/apparmor.d/gshell":
            lines.append('    type: "config|noreplace"')
        lines.append('    file_info:')
        lines.append(f'      mode: 0o{mode:o}')
with open(cfg_path, "w", encoding="utf-8") as fh:
    fh.write("\n".join(lines) + "\n")
PY
    "$nfpm_cmd" package --packager rpm --config "$cfg" --target "$out_file" >/dev/null
    echo "$out_file"
    return 0
  fi

  if command -v rpmbuild >/dev/null 2>&1; then
    local topdir="${work}/rpmbuild"
    local spec="${topdir}/SPECS/gshell.spec"
    mkdir -p "${topdir}/BUILD" "${topdir}/BUILDROOT" "${topdir}/RPMS" "${topdir}/SOURCES" "${topdir}/SPECS"
    {
      cat <<EOF
Name:           gshell
Version:        ${rpm_ver}
Release:        1
Summary:        VM-less gVisor agent sandbox CLI, egress proxy daemon, and safe-fetch MCP
License:        MPL-2.0
BuildArch:      ${rpm_arch}
Requires:       python3, ca-certificates, curl

%description
Packages gshell, gshelld, gshell-guest, gshell-safe-fetch-mcp, gshell-keychain-env,
minimal org-neutral configs, PenguinTech profile overlays, and a scoped AppArmor 4.0
userns profile. gVisor runsc is fetched and SHA-256 verified by setup-gshell.sh.

%install
rm -rf %{buildroot}
mkdir -p %{buildroot}
cp -a ${stage_root}/. %{buildroot}/

%post
mkdir -p /etc/gshell/tools.d /etc/gshell/policy.d /etc/gshell/harnesses.d
if [ -f /etc/apparmor.d/gshell ] && [ -d /sys/kernel/security/apparmor ] && command -v apparmor_parser >/dev/null 2>&1; then
  apparmor_parser -Q -T -K /etc/apparmor.d/gshell
  apparmor_parser -r /etc/apparmor.d/gshell
fi

%postun
if [ "\$1" = "0" ] && [ -f /etc/apparmor.d/gshell ] && [ -d /sys/kernel/security/apparmor ] && command -v apparmor_parser >/dev/null 2>&1; then
  apparmor_parser -R /etc/apparmor.d/gshell || true
fi

%files
%dir /etc/gshell/tools.d
%dir /etc/gshell/policy.d
%dir /etc/gshell/harnesses.d
%config(noreplace) /etc/apparmor.d/gshell
/usr/bin/*
/usr/share/gshell/*
/usr/share/doc/gshell/*
/usr/lib/systemd/user/penguintech-gshelld.service
EOF
    } > "$spec"
    rpmbuild --define "_topdir ${topdir}" --target "$rpm_arch" -bb "$spec" >/dev/null
    local built_rpm
    built_rpm="$(find "${topdir}/RPMS" -name '*.rpm' | head -n 1)"
    if [ -z "$built_rpm" ] || [ ! -f "$built_rpm" ]; then
      echo "package-gshell: rpmbuild produced no .rpm file" >&2
      return 1
    fi
    cp "$built_rpm" "$out_file"
    echo "$out_file"
    return 0
  fi

  echo "package-gshell: --formats rpm requires either nfpm or rpmbuild on PATH (or NFPM_BIN)" >&2
  return 1
}

build_macos_pkg() {
  local repo_root="$1" bin_dir="$2" out_dir="$3" version="$4" work="$5"
  command -v pkgbuild >/dev/null 2>&1 || {
    echo "package-gshell: pkgbuild not found (required on macOS for --formats pkg)" >&2
    return 1
  }
  local pkg_root="${work}/pkg-root"
  local pkg_scripts="${work}/pkg-scripts"
  local out_file="${out_dir}/gshell-${version}-darwin-arm64.pkg"
  local pkg_ver
  pkg_ver="$(python3 - "$version" <<'PY'
import re, sys
raw = sys.argv[1]
m = re.match(r"^([0-9]+(?:\.[0-9]+){0,2})", raw)
base = m.group(1) if m else "0.1.0"
d = re.search(r"(\d{8})", raw)
print(f"{base}.{d.group(1)}" if d else base)
PY
)"
  rm -rf "$pkg_root" "$pkg_scripts"
  copy_common_assets "$repo_root" "$bin_dir" \
    "${pkg_root}/bin" \
    "${pkg_root}/share/gshell/scripts" \
    "${pkg_root}/share/gshell/config" \
    "${pkg_root}/share/doc/gshell"
  write_launchd_plist "${pkg_root}/share/gshell/launchd/io.penguintech.gshelld.plist"
  mkdir -p "$pkg_scripts"
  cat > "${pkg_scripts}/postinstall" <<'EOF'
#!/bin/sh
set -eu
mkdir -p /etc/gshell/tools.d /etc/gshell/policy.d /etc/gshell/harnesses.d
EOF
  chmod 0755 "${pkg_scripts}/postinstall"

  pkgbuild \
    --root "$pkg_root" \
    --scripts "$pkg_scripts" \
    --identifier "io.penguintech.gshell" \
    --version "$pkg_ver" \
    --install-location "/usr/local" \
    "$out_file" >/dev/null
  echo "$out_file"
}

main() {
  local repo_root version="" target_os="" target_arch="" bin_dir="" out_dir="" formats=""
  repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --version)  [ "$#" -ge 2 ] || { echo "package-gshell: --version requires a value" >&2; exit 2; }; version="$2"; shift 2 ;;
      --os)       [ "$#" -ge 2 ] || { echo "package-gshell: --os requires linux or darwin" >&2; exit 2; }; target_os="$2"; shift 2 ;;
      --arch)     [ "$#" -ge 2 ] || { echo "package-gshell: --arch requires amd64 or arm64" >&2; exit 2; }; target_arch="$2"; shift 2 ;;
      --bin-dir)  [ "$#" -ge 2 ] || { echo "package-gshell: --bin-dir requires a path" >&2; exit 2; }; bin_dir="$2"; shift 2 ;;
      --out-dir)  [ "$#" -ge 2 ] || { echo "package-gshell: --out-dir requires a path" >&2; exit 2; }; out_dir="$2"; shift 2 ;;
      --formats)  [ "$#" -ge 2 ] || { echo "package-gshell: --formats requires a csv list" >&2; exit 2; }; formats="$2"; shift 2 ;;
      --help|-h)  usage; exit 0 ;;
      *) echo "package-gshell: unknown flag '$1' (try --help)" >&2; exit 2 ;;
    esac
  done

  if [ -z "$version" ]; then
    version="$(workspace_version "${repo_root}/Cargo.toml")"
  fi
  if [ -z "$target_os" ] || [ -z "$target_arch" ] || [ -z "$bin_dir" ] || [ -z "$out_dir" ]; then
    echo "package-gshell: --os, --arch, --bin-dir, and --out-dir are required (try --help)" >&2
    exit 2
  fi
  case "$target_arch" in
    x86_64) target_arch="amd64" ;;
    aarch64) target_arch="arm64" ;;
    amd64|arm64) ;;
    *) echo "package-gshell: unsupported --arch '${target_arch}' (expected amd64 or arm64)" >&2; exit 2 ;;
  esac
  case "$target_os" in
    linux)
      [ -n "$formats" ] || formats="tar.gz,deb,rpm"
      ;;
    darwin)
      if [ "$target_arch" != "arm64" ]; then
        echo "package-gshell: macOS packaging targets Apple Silicon (arm64) only; got '${target_arch}'" >&2
        exit 2
      fi
      [ -n "$formats" ] || formats="tar.gz,pkg"
      ;;
    *)
      echo "package-gshell: unsupported --os '${target_os}' (expected linux or darwin)" >&2
      exit 2
      ;;
  esac

  local req_bin
  for req_bin in gshell gshelld gshell-guest; do
    [ -x "${bin_dir}/${req_bin}" ] || {
      echo "package-gshell: required executable missing: ${bin_dir}/${req_bin}" >&2
      exit 1
    }
  done

  mkdir -p "$out_dir"
  local linux_stage="" produced=() old_ifs="$IFS" fmt built_path
  PKG_WORK_DIR="$(mktemp -d)"
  trap 'if [ -n "${PKG_WORK_DIR:-}" ]; then rm -rf "$PKG_WORK_DIR"; fi' EXIT

  if [ "$target_os" = "linux" ]; then
    linux_stage="${PKG_WORK_DIR}/linux-root"
    stage_linux_root "$repo_root" "$bin_dir" "$linux_stage"
  fi

  IFS=','
  for fmt in $formats; do
    IFS="$old_ifs"
    fmt="$(printf '%s' "$fmt" | tr -d '[:space:]')"
    [ -n "$fmt" ] || { IFS=','; continue; }
    case "${target_os}:${fmt}" in
      linux:tar.gz|darwin:tar.gz)
        built_path="$(build_tarball "$repo_root" "$bin_dir" "$out_dir" "$version" "$target_os" "$target_arch" "$PKG_WORK_DIR")"
        produced+=("$built_path")
        ;;
      linux:deb)
        built_path="$(build_deb "$linux_stage" "$out_dir" "$version" "$target_arch" "$PKG_WORK_DIR")"
        produced+=("$built_path")
        ;;
      linux:rpm)
        built_path="$(build_rpm "$linux_stage" "$out_dir" "$version" "$target_arch" "$PKG_WORK_DIR")"
        produced+=("$built_path")
        ;;
      darwin:pkg)
        built_path="$(build_macos_pkg "$repo_root" "$bin_dir" "$out_dir" "$version" "$PKG_WORK_DIR")"
        produced+=("$built_path")
        ;;
      *)
        echo "package-gshell: unsupported format '${fmt}' for os '${target_os}'" >&2
        exit 2
        ;;
    esac
    IFS=','
  done
  IFS="$old_ifs"

  [ "${#produced[@]}" -ge 1 ] || {
    echo "package-gshell: zero packages produced" >&2
    exit 1
  }

  local sum_file="${out_dir}/SHA256SUMS-${target_os}-${target_arch}.txt"
  python3 - "$sum_file" "${produced[@]}" <<'PY'
import hashlib, os, sys
sum_path = sys.argv[1]
files = sys.argv[2:]
lines = []
for fp in sorted(files):
    h = hashlib.sha256()
    with open(fp, "rb") as fh:
        for chunk in iter(lambda: fh.read(65536), b""):
            h.update(chunk)
    lines.append(f"{h.hexdigest()}  {os.path.basename(fp)}\n")
with open(sum_path, "w", encoding="utf-8") as out:
    out.writelines(lines)
PY

  echo "package-gshell: produced=${#produced[@]} checksums=${sum_file}"
  for built_path in "${produced[@]}"; do
    echo "  artifact: ${built_path}"
  done
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
