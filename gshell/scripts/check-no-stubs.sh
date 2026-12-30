#!/usr/bin/env bash
#
# check-no-stubs.sh — Enforce no stubs, no TODO/FIXME/XXX comments, mandatory tracing
# imports in gshell-core & gshelld, and zero println!/eprintln! outside #[cfg(test)].
#
# Usage:
#   scripts/check-no-stubs.sh [root_dir]
#
# Bash 3.2 compatible.

set -euo pipefail

SELF_PATH="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")"
ROOT_DIR="${1:-$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)}"

[ -d "$ROOT_DIR" ] || { echo "check-no-stubs: root directory not found: $ROOT_DIR" >&2; exit 2; }
command -v python3 >/dev/null 2>&1 || { echo "check-no-stubs: python3 required" >&2; exit 2; }

python3 - "$ROOT_DIR" "$SELF_PATH" <<'PY'
import os
import re
import sys

root_dir = os.path.realpath(sys.argv[1])
self_path = os.path.realpath(sys.argv[2])

SKIP_DIRS = {"target", ".git", ".worktrees", "__pycache__", ".venv", "node_modules"}

rust_files = []
py_files = []
sh_files = []

for dirpath, dirnames, filenames in os.walk(root_dir):
    dirnames[:] = [d for d in dirnames if d not in SKIP_DIRS]
    for fn in sorted(filenames):
        full = os.path.realpath(os.path.join(dirpath, fn))
        if full == self_path:
            continue
        if fn.endswith(".rs"):
            rust_files.append(full)
        elif fn.endswith(".py"):
            py_files.append(full)
        elif fn.endswith(".sh"):
            sh_files.append(full)

total = len(rust_files) + len(py_files) + len(sh_files)
print(
    f"check-no-stubs: examined rust={len(rust_files)} python={len(py_files)} "
    f"shell={len(sh_files)} total={total}"
)

if total == 0 or len(rust_files) == 0 or len(sh_files) == 0:
    sys.stderr.write("check-no-stubs: zero files examined in required language set\n")
    sys.exit(1)

violations = []

RE_RUST_STUB = re.compile(r"\b(?:todo|unimplemented)!\s*\(")
RE_COMMENT_TAG = re.compile(r"\b(TODO|FIXME|XXX)\b")
RE_RUST_PRINT = re.compile(r"\b(?:println|eprintln)!\s*\(")
RE_TRACING_USE = re.compile(r"(?:\buse\s+tracing(?:::|;)|\btracing::)")

def strip_rust_strings(line: str) -> str:
    # Remove double-quoted string literals so print/stub checks do not match inside string content.
    return re.sub(r'"(?:\\.|[^"\\])*"', '""', line)

def check_rust_file(path: str) -> None:
    rel = os.path.relpath(path, root_dir)
    with open(path, "r", encoding="utf-8") as fh:
        lines = fh.readlines()
    for idx, raw in enumerate(lines, start=1):
        code_no_str = strip_rust_strings(raw)
        if RE_RUST_STUB.search(code_no_str):
            violations.append(f"{rel}:{idx}: forbidden todo!/unimplemented! macro")
        # Check comments for stub markers
        comment_idx = code_no_str.find("//")
        if comment_idx != -1 and RE_COMMENT_TAG.search(code_no_str[comment_idx:]):
            violations.append(f"{rel}:{idx}: forbidden stub comment marker in Rust file")
        if "/*" in code_no_str and RE_COMMENT_TAG.search(code_no_str):
            violations.append(f"{rel}:{idx}: forbidden block comment marker in Rust file")

def check_hash_comment_file(path: str, lang: str) -> None:
    rel = os.path.relpath(path, root_dir)
    with open(path, "r", encoding="utf-8") as fh:
        lines = fh.readlines()
    for idx, raw in enumerate(lines, start=1):
        stripped = raw.lstrip()
        # Look for # comment portion
        if "#" in raw:
            # Remove single/double quoted literals coarsely before finding #
            cleaned = re.sub(r"'(?:\\.|[^'\\])*'", "''", raw)
            cleaned = re.sub(r'"(?:\\.|[^"\\])*"', '""', cleaned)
            hash_pos = cleaned.find("#")
            if hash_pos != -1 and RE_COMMENT_TAG.search(cleaned[hash_pos:]):
                violations.append(f"{rel}:{idx}: forbidden stub comment marker in {lang} file")
        if lang == "Python" and re.search(r"\braise\s+NotImplementedError\b", stripped):
            violations.append(f"{rel}:{idx}: forbidden NotImplementedError stub in Python file")

for p in rust_files:
    check_rust_file(p)
for p in py_files:
    check_hash_comment_file(p, "Python")
for p in sh_files:
    check_hash_comment_file(p, "Shell")

def check_crate_tracing_and_prints(crate_rel: str) -> None:
    crate_src = os.path.realpath(os.path.join(root_dir, crate_rel))
    if not os.path.isdir(crate_src):
        violations.append(f"{crate_rel}: directory missing")
        return
    crate_rs = [p for p in rust_files if p.startswith(crate_src + os.sep)]
    if not crate_rs:
        violations.append(f"{crate_rel}: no Rust source files found")
        return

    has_tracing = False
    for path in crate_rs:
        rel = os.path.relpath(path, root_dir)
        with open(path, "r", encoding="utf-8") as fh:
            lines = fh.readlines()
        if any(RE_TRACING_USE.search(line) for line in lines):
            has_tracing = True

        in_cfg_test = False
        pending_cfg_test = False
        brace_depth = 0
        test_base_depth = 0
        for idx, raw in enumerate(lines, start=1):
            stripped = raw.strip()
            code_no_str = strip_rust_strings(raw)
            # Strip trailing // comment for brace & macro checks
            c_idx = code_no_str.find("//")
            code_part = code_no_str[:c_idx] if c_idx != -1 else code_no_str

            if "#[cfg(test)]" in stripped:
                pending_cfg_test = True

            opens = code_part.count("{")
            closes = code_part.count("}")

            if pending_cfg_test and not in_cfg_test and opens > 0:
                in_cfg_test = True
                pending_cfg_test = False
                test_base_depth = brace_depth

            if not in_cfg_test and RE_RUST_PRINT.search(code_part):
                violations.append(
                    f"{rel}:{idx}: println!/eprintln! forbidden in {crate_rel} outside #[cfg(test)]"
                )

            brace_depth += opens - closes
            if in_cfg_test and brace_depth <= test_base_depth:
                in_cfg_test = False

    if not has_tracing:
        violations.append(f"{crate_rel}: missing required 'tracing::' or 'use tracing' import")

check_crate_tracing_and_prints("crates/gshell-core/src")
check_crate_tracing_and_prints("crates/gshelld/src")

if violations:
    for v in violations:
        sys.stderr.write(f"check-no-stubs VIOLATION: {v}\n")
    sys.exit(1)

print("check-no-stubs: PASS (0 violations)")
PY
