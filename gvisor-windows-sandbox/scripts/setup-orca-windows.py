#!/usr/bin/env python3
"""Configure Windows Orca IDE agentCmdOverrides to point at gwshell-wrap-*.cmd.

Safety guarantees:
- Refuses to modify profile-state.db when Orca appears running (orcad.lock / SingletonLock).
- Creates a timestamped .pre-gwshell.<epoch>.bak backup before updating SQLite.
- Recomputes profile_state_documents.content_hash (SHA-256) and increments revision.
- Preserves existing non-empty agentCmdOverrides unless --force is passed.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import sqlite3
import sys
import time
from pathlib import Path

AGENT_MAP = {
    "claude": "claude",
    "codex": "codex",
    "agy": "antigravity",
    "antigravity": "antigravity",
    "opencode": "opencode",
    "opencode2": "opencode",
}

SHIM_NAME_MAP = {
    "claude": "gwshell-wrap-claude.cmd",
    "codex": "gwshell-wrap-codex.cmd",
    "antigravity": "gwshell-wrap-agy.cmd",
    "opencode": "gwshell-wrap-opencode.cmd",
}


def default_orca_config_dir() -> Path:
    appdata = os.environ.get("APPDATA")
    if appdata:
        return Path(appdata) / "Orca"
    return Path.home() / ".config" / "orca"


def pid_alive(pid: int) -> bool:
    if pid <= 0:
        return False
    if sys.platform == "win32":
        import ctypes

        PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
        STILL_ACTIVE = 259
        kernel32 = ctypes.windll.kernel32  # type: ignore[attr-defined]
        handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
        if not handle:
            return False
        try:
            exit_code = ctypes.c_ulong(0)
            if kernel32.GetExitCodeProcess(handle, ctypes.byref(exit_code)) == 0:
                return False
            return int(exit_code.value) == STILL_ACTIVE
        finally:
            kernel32.CloseHandle(handle)
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False


def is_orca_running(cfg_dir: Path) -> bool:
    lock_file = cfg_dir / "orcad.lock"
    if lock_file.is_file():
        try:
            data = json.loads(lock_file.read_text(encoding="utf-8"))
            pid = int(data.get("pid", 0))
            if pid_alive(pid):
                return True
        except (OSError, ValueError, TypeError, json.JSONDecodeError):
            pass
    singleton = cfg_dir / "SingletonLock"
    if singleton.is_symlink():
        try:
            target = os.readlink(singleton)
            tail = target.rsplit("-", 1)[-1]
            if tail.isdigit() and pid_alive(int(tail)):
                return True
        except OSError:
            pass
    return False


def parse_agents(raw: str) -> list[str]:
    result: list[str] = []
    for part in raw.split(","):
        key = part.strip().lower()
        if not key:
            continue
        if key not in AGENT_MAP:
            raise ValueError(f"unknown agent '{key}'")
        canon = AGENT_MAP[key]
        if canon not in result:
            result.append(canon)
    if not result:
        raise ValueError("--agents requires at least one agent name")
    return result


def join_shim_path(bin_dir: str, shim_file: str) -> str:
    if "\\" in bin_dir or (len(bin_dir) >= 2 and bin_dir[1] == ":"):
        return bin_dir.rstrip("\\/") + "\\" + shim_file
    return bin_dir.rstrip("/") + "/" + shim_file


def update_profile_db(
    db_path: Path,
    bin_dir: str,
    agents: list[str],
    force: bool,
    uninstall: bool,
    dry_run: bool,
) -> bool:
    if not db_path.is_file():
        raise FileNotFoundError(f"Orca profile database not found: {db_path}")

    conn = sqlite3.connect(str(db_path), timeout=1.0, isolation_level=None)
    in_tx = False
    try:
        cur = conn.cursor()
        cur.execute("BEGIN IMMEDIATE")
        in_tx = True
        row = cur.execute(
            "SELECT payload_json, revision FROM profile_state_documents WHERE domain = 'settings'"
        ).fetchone()
        if row is None:
            raise RuntimeError("settings document missing from profile_state_documents")
        raw_payload, revision = row
        data = json.loads(raw_payload)
        overrides = data.get("agentCmdOverrides")
        if not isinstance(overrides, dict):
            overrides = {}

        changed = False
        for agent in agents:
            shim_path = join_shim_path(bin_dir, SHIM_NAME_MAP[agent])
            existing = overrides.get(agent)
            if uninstall:
                if isinstance(existing, str) and "gwshell-wrap-" in existing:
                    del overrides[agent]
                    changed = True
                    sys.stderr.write(f"[OK]    Removed agentCmdOverrides.{agent}\n")
                else:
                    sys.stderr.write(f"[OK]    Preserved non-gwshell agentCmdOverrides.{agent}\n")
            else:
                if existing == shim_path:
                    continue
                if isinstance(existing, str) and existing.strip() and not force:
                    sys.stderr.write(
                        f"[OK]    Preserved existing agentCmdOverrides.{agent} = {existing} (pass --force to overwrite)\n"
                    )
                    continue
                overrides[agent] = shim_path
                changed = True
                sys.stderr.write(f"[OK]    Set agentCmdOverrides.{agent} = {shim_path}\n")

        if not changed:
            cur.execute("ROLLBACK")
            in_tx = False
            sys.stderr.write("[OK]    Orca agentCmdOverrides already up to date.\n")
            return False

        if dry_run:
            cur.execute("ROLLBACK")
            in_tx = False
            sys.stderr.write(f"[INFO]  [dry-run] Would update {db_path} (revision {revision} -> {revision + 1})\n")
            return True

        data["agentCmdOverrides"] = overrides
        new_payload = json.dumps(data, separators=(",", ":"), sort_keys=True)
        new_hash = hashlib.sha256(new_payload.encode("utf-8")).hexdigest()
        new_rev = int(revision) + 1
        backup = db_path.with_name(f"{db_path.name}.pre-gwshell.{int(time.time())}.bak")
        src_conn = sqlite3.connect(f"{db_path.as_uri()}?mode=ro", uri=True, timeout=1.0)
        bck_conn = sqlite3.connect(str(backup))
        try:
            src_conn.backup(bck_conn)
        finally:
            bck_conn.close()
            src_conn.close()
        cur.execute(
            "UPDATE profile_state_documents SET payload_json = ?, content_hash = ?, revision = ? WHERE domain = 'settings'",
            (new_payload, new_hash, new_rev),
        )
        cur.execute("COMMIT")
        in_tx = False
        sys.stderr.write(f"[OK]    Backed up DB to {backup} and wrote revision {new_rev}\n")
        return True
    except BaseException:
        if in_tx:
            try:
                conn.execute("ROLLBACK")
            except sqlite3.Error:
                pass
        raise
    finally:
        conn.close()


def main() -> int:
    parser = argparse.ArgumentParser(description="Wire gwshell Windows wrappers into Orca IDE")
    parser.add_argument("--db", help="Explicit path to profile-state.db")
    parser.add_argument("--config-dir", help="Orca config directory (default: %%APPDATA%%\\Orca)")
    parser.add_argument("--profile", default=os.environ.get("ORCA_PROFILE", "local-default"))
    parser.add_argument("--install-dir", required=True, help="Directory holding gwshell-wrap-*.cmd")
    parser.add_argument("--agents", default="claude,codex,agy,opencode")
    parser.add_argument("--force", action="store_true")
    parser.add_argument("--skip-if-running", action="store_true")
    parser.add_argument("--uninstall", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()

    cfg_dir = Path(args.config_dir) if args.config_dir else default_orca_config_dir()
    db_path = Path(args.db) if args.db else cfg_dir / "profiles" / args.profile / "profile-state.db"

    if not args.dry_run and is_orca_running(cfg_dir):
        if args.skip_if_running:
            sys.stderr.write("[WARN]  Orca IDE is running; skipping profile-state.db update.\n")
            return 0
        sys.stderr.write("[ERR]   Orca IDE appears to be running; close it or pass --skip-if-running.\n")
        return 1

    try:
        agents = parse_agents(args.agents)
        update_profile_db(db_path, args.install_dir, agents, args.force, args.uninstall, args.dry_run)
    except (OSError, ValueError, RuntimeError, sqlite3.Error) as exc:
        sys.stderr.write(f"[ERR]   {exc}\n")
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
