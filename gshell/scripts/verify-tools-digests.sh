#!/usr/bin/env bash
#
# verify-tools-digests.sh — Verify (and optionally update in-place) SHA-256
# digests for pinned binary downloads in config/gshell/tools.yaml using only
# Bash, curl, and Python 3 stdlib (no PyYAML required).
#
# Usage:
#   scripts/verify-tools-digests.sh [--manifest <path>] [--arch <all|amd64|arm64>] [--update] [--dry-run] [--allow-file-urls] [--help]
#
# Bash 3.2 compatible.

set -euo pipefail

usage() {
  cat <<EOF
verify-tools-digests.sh — Verify or update binary SHA-256 digests in tools.yaml

Usage:
  scripts/verify-tools-digests.sh [--manifest <path>] [--arch <all|amd64|arm64>] [--update] [--dry-run] [--allow-file-urls] [--help]

Flags:
  --manifest <path>  Path to a single tools.yaml manifest (default: base tools.yaml + profiles/*/tools.yaml)
  --arch <arch>      Target architecture filter: all, amd64/x86_64, or arm64/aarch64 (default: all)
  --update           Update mismatched sha256 entries in-place while preserving comments/formatting
  --dry-run          Parse and list matching binary entries without downloading
  --allow-file-urls  Allow file:// URLs in addition to https:// (for offline testing)
  --help             Show usage
EOF
}

main() {
  local repo_root manifest="" manifests=() arch="all" update=0 dry_run=0 allow_file_urls=0
  local prof_yaml
  repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --manifest)
        [ "$#" -ge 2 ] || { echo "verify-tools-digests: --manifest requires a path" >&2; exit 2; }
        manifest="$2"; shift 2 ;;
      --arch)
        [ "$#" -ge 2 ] || { echo "verify-tools-digests: --arch requires a value" >&2; exit 2; }
        arch="$2"; shift 2 ;;
      --update)          update=1; shift ;;
      --dry-run)         dry_run=1; shift ;;
      --allow-file-urls) allow_file_urls=1; shift ;;
      --help|-h)         usage; exit 0 ;;
      *) echo "verify-tools-digests: unknown flag '$1' (try --help)" >&2; exit 2 ;;
    esac
  done

  if [ -n "$manifest" ]; then
    [ -f "$manifest" ] || { echo "verify-tools-digests: manifest not found: ${manifest}" >&2; exit 2; }
    manifests=("$manifest")
  else
    if [ -f "${repo_root}/config/gshell/tools.yaml" ]; then
      manifests+=("${repo_root}/config/gshell/tools.yaml")
    fi
    for prof_yaml in "${repo_root}"/config/gshell/profiles/*/tools.yaml; do
      if [ -f "$prof_yaml" ]; then
        manifests+=("$prof_yaml")
      fi
    done
    if [ "${#manifests[@]}" -eq 0 ]; then
      echo "verify-tools-digests: no tools.yaml manifests found under ${repo_root}/config/gshell" >&2
      exit 2
    fi
  fi
  command -v python3 >/dev/null 2>&1 || { echo "verify-tools-digests: python3 required" >&2; exit 2; }
  if [ "$dry_run" = "0" ]; then
    command -v curl >/dev/null 2>&1 || { echo "verify-tools-digests: curl required" >&2; exit 2; }
  fi

  python3 - "$arch" "$update" "$dry_run" "$allow_file_urls" "${manifests[@]}" <<'PY'
import hashlib
import os
import re
import stat
import subprocess
import sys
import tempfile

raw_arch = sys.argv[1].strip().lower()
do_update = sys.argv[2] == "1"
dry_run = sys.argv[3] == "1"
allow_file_urls = sys.argv[4] == "1"
manifest_paths = sys.argv[5:]


def norm_arch(value: str) -> str:
    if value in ("amd64", "x86_64"):
        return "amd64"
    if value in ("arm64", "aarch64"):
        return "arm64"
    if value == "all":
        return "all"
    sys.stderr.write(
        f"verify-tools-digests: unsupported --arch '{value}' (expected all, amd64/x86_64, or arm64/aarch64)\n"
    )
    sys.exit(2)


def strip_scalar(raw: str) -> str:
    text = raw.strip()
    if not text:
        return ""
    if text[0] in ("'", '"'):
        quote = text[0]
        end = text.find(quote, 1)
        if end != -1:
            return text[1:end]
        return text[1:]
    # Strip trailing inline comment separated by whitespace.
    parts = re.split(r"\s+#", text, maxsplit=1)
    return parts[0].strip()


def parse_entries(lines: list[str]) -> list[dict]:
    entries = []
    in_binaries = False
    bin_indent = 0
    item_indent = None
    in_targets = False
    targets_indent = None
    cur_arch = None
    cur_arch_indent = None
    cur_item = None
    cur_target = None

    def flush_target() -> None:
        nonlocal cur_target
        if cur_target is None:
            return
        if "url" not in cur_target or "sha256" not in cur_target:
            sys.stderr.write(
                f"verify-tools-digests: binary '{cur_item.get('name', '?')}' arch '{cur_target['arch']}' "
                "missing required url or sha256 field\n"
            )
            sys.exit(2)
        entries.append(
            {
                "name": cur_item.get("name", ""),
                "version": cur_item.get("version", ""),
                "arch": cur_target["arch"],
                "url": cur_target["url"],
                "sha256": cur_target["sha256"].lower(),
                "sha_line_idx": cur_target["sha_line_idx"],
            }
        )
        cur_target = None

    def flush_item() -> None:
        nonlocal cur_item, in_targets, targets_indent, cur_arch, cur_arch_indent
        flush_target()
        cur_item = None
        in_targets = False
        targets_indent = None
        cur_arch = None
        cur_arch_indent = None

    for idx, raw_line in enumerate(lines):
        stripped = raw_line.strip()
        if not stripped or stripped.startswith("#"):
            continue
        indent = len(raw_line) - len(raw_line.lstrip(" "))

        if not in_binaries:
            if re.match(r"^binaries\s*:\s*(?:#.*)?$", stripped):
                in_binaries = True
                bin_indent = indent
            continue

        # Leaving top-level binaries section.
        if indent <= bin_indent and not stripped.startswith("-"):
            flush_item()
            break

        # Detect start of a new binary list item.
        is_list_item = False
        rest = stripped
        if stripped.startswith("- ") or stripped == "-":
            if item_indent is None or indent <= item_indent:
                is_list_item = True
                item_indent = indent
                rest = stripped[1:].lstrip(" ") if stripped.startswith("- ") else ""

        if is_list_item:
            flush_item()
            cur_item = {"name": "", "version": ""}
            if rest and ":" in rest:
                key, val = rest.split(":", 1)
                key = key.strip()
                if key in ("name", "version"):
                    cur_item[key] = strip_scalar(val)
                elif key in ("platforms", "targets"):
                    in_targets = True
                    targets_indent = indent
            continue

        if cur_item is None:
            continue

        if in_targets:
            if targets_indent is not None and indent <= targets_indent:
                flush_target()
                in_targets = False
                targets_indent = None
                cur_arch = None
                cur_arch_indent = None
            elif cur_arch is not None and cur_arch_indent is not None and indent <= cur_arch_indent:
                flush_target()
                cur_arch = None
                cur_arch_indent = None

        if in_targets:
            if ":" in stripped:
                key, val = stripped.split(":", 1)
                key = key.strip()
                val_stripped = val.strip()
                if cur_arch is None and (not val_stripped or val_stripped.startswith("#")):
                    cur_arch = key
                    cur_arch_indent = indent
                    cur_target = {"arch": key}
                elif cur_target is not None:
                    if key == "url":
                        cur_target["url"] = strip_scalar(val)
                    elif key == "sha256":
                        cur_target["sha256"] = strip_scalar(val)
                        cur_target["sha_line_idx"] = idx
            continue

        if ":" in stripped:
            key, val = stripped.split(":", 1)
            key = key.strip()
            if key in ("name", "version"):
                cur_item[key] = strip_scalar(val)
            elif key in ("platforms", "targets"):
                in_targets = True
                targets_indent = indent

    flush_item()
    return entries


def sha256_file(path: str) -> str:
    digest = hashlib.sha256()
    with open(path, "rb") as fh:
        while True:
            chunk = fh.read(65536)
            if not chunk:
                break
            digest.update(chunk)
    return digest.hexdigest()


def replace_sha_line(raw_line: str, new_sha: str) -> str:
    match = re.match(r"^(\s*sha256\s*:\s*)(['\"]?)([^'\"\s#]+)(\2)(.*)$", raw_line, re.DOTALL)
    if not match:
        sys.stderr.write(f"verify-tools-digests: cannot safely rewrite sha256 line: {raw_line.rstrip()}\n")
        sys.exit(2)
    return f"{match.group(1)}{match.group(2)}{new_sha}{match.group(4)}{match.group(5)}"


arch_filter = norm_arch(raw_arch)

manifest_lines = {}
selected = []
for mpath in manifest_paths:
    with open(mpath, "r", encoding="utf-8", newline="") as fh:
        mlines = fh.readlines()
    manifest_lines[mpath] = mlines
    for entry in parse_entries(mlines):
        entry_norm = entry["arch"].lower()
        if entry_norm == "x86_64":
            entry_norm = "amd64"
        elif entry_norm == "aarch64":
            entry_norm = "arm64"
        if arch_filter == "all" or entry_norm == arch_filter:
            entry["manifest_path"] = mpath
            selected.append(entry)

if not selected:
    sys.stderr.write(
        f"verify-tools-digests: zero binary entries matched --arch '{raw_arch}' in {manifest_paths}\n"
    )
    sys.exit(2)

for entry in selected:
    url = entry["url"]
    if url.startswith("https://"):
        continue
    if allow_file_urls and url.startswith("file://"):
        continue
    sys.stderr.write(
        f"verify-tools-digests: rejected non-https URL for {entry['name']} ({entry['arch']}): {url}\n"
    )
    sys.exit(2)

examined = len(selected)
if dry_run:
    for entry in selected:
        print(
            f"[dry-run] {entry['name']} {entry['version']} ({entry['arch']}) "
            f"[{os.path.basename(entry['manifest_path'])}] {entry['url']} sha256={entry['sha256']}"
        )
    print(f"verify-tools-digests: examined={examined} (dry-run)")
    sys.exit(0)

proto_spec = "=file,https" if allow_file_urls else "=https"
passed = 0
updated = 0
updated_paths = set()
failed = 0

with tempfile.TemporaryDirectory(prefix="gshell-digests-") as tmp_dir:
    for idx, entry in enumerate(selected):
        out_path = os.path.join(tmp_dir, f"asset-{idx}")
        cmd = [
            "curl",
            "-fsSL",
            "--proto",
            proto_spec,
            "--proto-redir",
            "=https",
            "-o",
            out_path,
            entry["url"],
        ]
        res = subprocess.run(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True)
        if res.returncode != 0:
            sys.stderr.write(
                f"[ERR]      {entry['name']} {entry['version']} ({entry['arch']}) "
                f"download failed (rc={res.returncode}): {entry['url']}\n"
            )
            failed += 1
            continue

        actual_sha = sha256_file(out_path)
        pinned_sha = entry["sha256"]
        mpath = entry["manifest_path"]
        if actual_sha == pinned_sha:
            print(f"[OK]       {entry['name']} {entry['version']} ({entry['arch']})")
            passed += 1
        elif do_update:
            manifest_lines[mpath][entry["sha_line_idx"]] = replace_sha_line(
                manifest_lines[mpath][entry["sha_line_idx"]], actual_sha
            )
            updated_paths.add(mpath)
            print(
                f"[UPDATED]  {entry['name']} {entry['version']} ({entry['arch']}) "
                f"{pinned_sha} -> {actual_sha}"
            )
            updated += 1
        else:
            sys.stderr.write(
                f"[MISMATCH] {entry['name']} {entry['version']} ({entry['arch']}) "
                f"pinned={pinned_sha} actual={actual_sha} url={entry['url']}\n"
            )
            failed += 1

if do_update and updated_paths:
    for mpath in sorted(updated_paths):
        manifest_dir = os.path.dirname(os.path.abspath(mpath))
        orig_mode = stat.S_IMODE(os.stat(mpath).st_mode)
        fd, tmp_manifest = tempfile.mkstemp(prefix=".tools-yaml-", dir=manifest_dir)
        try:
            with os.fdopen(fd, "w", encoding="utf-8", newline="") as out_fh:
                out_fh.writelines(manifest_lines[mpath])
            os.chmod(tmp_manifest, orig_mode)
            os.replace(tmp_manifest, mpath)
        except Exception:
            if os.path.exists(tmp_manifest):
                os.unlink(tmp_manifest)
            raise

if do_update:
    print(
        f"verify-tools-digests: examined={examined} ok={passed} updated={updated} failed={failed}"
    )
else:
    print(f"verify-tools-digests: examined={examined} passed={passed} failed={failed}")

if examined == 0 or failed > 0:
    sys.exit(1)
PY
}

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  main "$@"
fi
