#!/usr/bin/env bash
#
# check-no-stubs.sh — Enforce zero stubs, no TODO/FIXME/XXX comments, mandatory tracing
# imports in gwshell-core, and zero println!/eprintln! outside #[cfg(test)].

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
skip_dirs = {"target", ".git", ".worktrees", "__pycache__", ".venv", "node_modules"}

rust_files, py_files, sh_files, ps_files = [], [], [], []
for dirpath, dirnames, filenames in os.walk(root_dir):
    dirnames[:] = [d for d in dirnames if d not in skip_dirs]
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
        elif fn.endswith(".ps1"):
            ps_files.append(full)

total = len(rust_files) + len(py_files) + len(sh_files) + len(ps_files)
print(
    f"check-no-stubs: examined rust={len(rust_files)} python={len(py_files)} "
    f"shell={len(sh_files)} powershell={len(ps_files)} total={total}"
)
if not (rust_files and py_files and sh_files and ps_files):
    sys.stderr.write("check-no-stubs: zero files examined in one or more required language sets\n")
    sys.exit(1)

violations = []
re_rust_stub = re.compile(r"\b(?:todo|unimplemented)!\s*\(")
re_comment_tag = re.compile(r"\b(TODO|FIXME|XXX)\b")
re_rust_print = re.compile(r"\b(?:println|eprintln)!\s*\(")
re_tracing = re.compile(r"(?:\buse\s+tracing(?:::|;)|\btracing::)")

def strip_double_quoted(line: str) -> str:
    return re.sub(r'"(?:\\.|[^"\\])*"', '""', line)

for path in rust_files:
    rel = os.path.relpath(path, root_dir)
    lines = open(path, encoding="utf-8").readlines()
    for idx, raw in enumerate(lines, start=1):
        code = strip_double_quoted(raw)
        if re_rust_stub.search(code):
            violations.append(f"{rel}:{idx}: forbidden todo!/unimplemented! macro")
        cpos = code.find("//")
        if cpos != -1 and re_comment_tag.search(code[cpos:]):
            violations.append(f"{rel}:{idx}: forbidden stub marker in Rust comment")
        if "/*" in code and re_comment_tag.search(code):
            violations.append(f"{rel}:{idx}: forbidden stub marker in Rust block comment")

def check_hash_files(paths, lang):
    for path in paths:
        rel = os.path.relpath(path, root_dir)
        lines = open(path, encoding="utf-8").readlines()
        for idx, raw in enumerate(lines, start=1):
            cleaned = re.sub(r"'(?:\\.|[^'\\])*'", "''", raw)
            cleaned = strip_double_quoted(cleaned)
            pos = cleaned.find("#")
            if pos != -1 and re_comment_tag.search(cleaned[pos:]):
                violations.append(f"{rel}:{idx}: forbidden stub marker in {lang} comment")
            if lang == "Python" and re.search(r"\braise\s+NotImplementedError\b", raw):
                violations.append(f"{rel}:{idx}: forbidden NotImplementedError stub")

check_hash_files(py_files, "Python")
check_hash_files(sh_files, "Shell")
check_hash_files(ps_files, "PowerShell")

core_src = os.path.realpath(os.path.join(root_dir, "crates/gwshell-core/src"))
core_rs = [p for p in rust_files if p.startswith(core_src + os.sep)]
if not core_rs:
    violations.append("crates/gwshell-core/src: no Rust source files found")
else:
    has_tracing = False
    for path in core_rs:
        rel = os.path.relpath(path, root_dir)
        lines = open(path, encoding="utf-8").readlines()
        in_cfg_test = False
        for idx, raw in enumerate(lines, start=1):
            if "#[cfg(test)]" in raw:
                in_cfg_test = True
            if re_tracing.search(raw):
                has_tracing = True
            if not in_cfg_test:
                code = strip_double_quoted(raw)
                code = code.split("//", 1)[0]
                if re_rust_print.search(code):
                    violations.append(f"{rel}:{idx}: forbidden println!/eprintln! outside #[cfg(test)]")
    if not has_tracing:
        violations.append("crates/gwshell-core/src: missing tracing usage")

if violations:
    for v in violations:
        sys.stderr.write(f"VIOLATION: {v}\n")
    sys.stderr.write(f"check-no-stubs: FAIL ({len(violations)} violation(s))\n")
    sys.exit(1)

print("check-no-stubs: PASS (0 violations)")
PY
