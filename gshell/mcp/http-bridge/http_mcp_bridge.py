#!/usr/bin/env python3
"""Host-side generic Streamable HTTP MCP bridge with OAuth2/vault auth and sandbox forwarding.

Runs in two modes:
- Sandbox mode (GSHELL_SANDBOX=1): validates GSHELL_MCP_GATEWAY_LOCAL_ADDR is loopback,
  sends "MCP-SELECT <name>\\n", and relays raw stdio bytes to the encrypted gateway.
  Never reads host tokens or opens outbound network connections inside the sandbox.
- Host mode (GSHELL_SANDBOX!=1): resolves OAuth2 or vault credentials strictly on the host,
  enforces HTTPS + SSRF protections, and relays NDJSON JSON-RPC 2.0 over MCP Streamable HTTP.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import hmac
import html
import http.client
import http.server
import ipaddress
import json
import os
import re
import secrets
import shutil
import socket
import stat
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
import webbrowser
from pathlib import Path
from typing import Any

SERVER_NAME_RE = re.compile(r"^[A-Za-z0-9._-]{1,64}$")
GCP_PROJECT_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.:-]{0,127}$")
CGNAT_NET = ipaddress.ip_network("100.64.0.0/10")
REDACTED_MARKER = "[REDACTED_MCP_TOKEN]"
DEFAULT_GITHUB_MCP_URL = "https://api.githubcopilot.com/mcp/"
GITHUB_DEVICE_CODE_URL = "https://github.com/login/device/code"
GITHUB_TOKEN_URL = "https://github.com/login/oauth/access_token"
GITHUB_DEFAULT_SCOPES = ["repo", "read:org", "workflow"]
GOOGLE_AUTH_URL = "https://accounts.google.com/o/oauth2/v2/auth"
GOOGLE_TOKEN_URL = "https://oauth2.googleapis.com/token"
GOOGLE_WORKSPACE_DEFAULT_SECRET_KEY = "GOOGLE_WORKSPACE_OAUTH_TOKEN"
GOOGLE_WORKSPACE_DEFAULT_SCOPES = [
    "https://www.googleapis.com/auth/gmail.modify",
    "https://www.googleapis.com/auth/gmail.compose",
    "https://www.googleapis.com/auth/chat.spaces.readonly",
    "https://www.googleapis.com/auth/chat.messages",
    "https://www.googleapis.com/auth/calendar",
    "https://www.googleapis.com/auth/drive",
    "https://www.googleapis.com/auth/documents",
    "https://www.googleapis.com/auth/spreadsheets",
    "https://www.googleapis.com/auth/presentations",
    "https://www.googleapis.com/auth/tasks",
    "https://www.googleapis.com/auth/contacts.readonly",
    "https://www.googleapis.com/auth/drive.readonly",
    "https://www.googleapis.com/auth/gmail.readonly",
    "https://www.googleapis.com/auth/chat.messages.readonly",
]
DEFAULT_KEYCHAIN_SERVICE = "penguintech-gshell"
HTTP_TIMEOUT_SECS = 30.0
DELETE_TIMEOUT_SECS = 3.0


class BridgeError(RuntimeError):
    """Raised on validation, SSRF, or transport errors in the MCP HTTP bridge."""


def is_valid_server_name(name: str) -> bool:
    """Validate declarative MCP server identifiers ([A-Za-z0-9._-]{1,64}, not . or ..)."""
    return bool(SERVER_NAME_RE.match(name)) and name not in {".", ".."}


def scrub_secret(text: str, token: str | None) -> str:
    """Replace any occurrence of raw credential text with a stable redaction marker."""
    if not token or not text:
        return text
    return text.replace(token, REDACTED_MARKER)


def _config_dir() -> Path:
    explicit = os.environ.get("GSHELL_CONFIG_DIR", "").strip()
    if explicit:
        return Path(explicit)
    xdg = os.environ.get("XDG_CONFIG_HOME", "").strip()
    if xdg:
        return Path(xdg) / "gshell"
    return Path.home() / ".config" / "gshell"


def _keys_file_path() -> Path:
    explicit = os.environ.get("GSHELL_KEYS_FILE", "").strip()
    if explicit:
        return Path(explicit)
    return _config_dir() / "keys.env"


def _keychain_service() -> str:
    explicit = os.environ.get("GSHELL_KEYCHAIN_SERVICE", "").strip()
    return explicit or DEFAULT_KEYCHAIN_SERVICE


def _token_file_path(server_name: str, auth: dict[str, Any] | None = None) -> Path:
    if not is_valid_server_name(server_name):
        raise BridgeError(f"invalid MCP server name: {server_name!r}")
    if auth and str(auth.get("mode") or "").strip() == "google_oauth2":
        raw_sk = str(auth.get("secret_key") or "").strip()
        if raw_sk:
            sanitized = re.sub(r"[^a-z0-9._-]", "_", raw_sk.lower())
            if sanitized and sanitized not in {".", ".."}:
                return _config_dir() / "oauth-tokens" / f"{sanitized}.json"
    return _config_dir() / "oauth-tokens" / f"{server_name}.json"


def _parse_loopback_addr(raw: str) -> tuple[str, int]:
    """Validate that raw targets 127.0.0.1, localhost, or [::1] with a non-zero port."""
    trimmed = raw.strip()
    if trimmed.startswith("["):
        end = trimmed.find("]")
        if end == -1 or end + 1 >= len(trimmed) or trimmed[end + 1] != ":":
            raise BridgeError(f"invalid bracketed loopback address: {trimmed!r}")
        host = trimmed[1:end]
        port_str = trimmed[end + 2 :]
    else:
        if ":" not in trimmed:
            raise BridgeError(f"loopback address missing port: {trimmed!r}")
        host, port_str = trimmed.rsplit(":", 1)
        if ":" in host:
            raise BridgeError(f"unbracketed IPv6 loopback address: {trimmed!r}")
    if host.lower() not in {"127.0.0.1", "localhost", "::1"}:
        raise BridgeError(
            f"refusing non-loopback MCP gateway address {trimmed!r} (loopback only)"
        )
    try:
        port = int(port_str)
    except ValueError as exc:
        raise BridgeError(f"invalid port in loopback address: {trimmed!r}") from exc
    if port < 1 or port > 65535:
        raise BridgeError(f"port out of range in loopback address: {trimmed!r}")
    return host, port


def _check_ip_allowed(
    ip_obj: ipaddress.IPv4Address | ipaddress.IPv6Address, allow_private: bool
) -> None:
    """Reject forbidden destination IPs (always blocking link-local/metadata/multicast)."""
    if isinstance(ip_obj, ipaddress.IPv6Address) and ip_obj.ipv4_mapped is not None:
        ip_obj = ip_obj.ipv4_mapped
    if ip_obj.is_link_local or ip_obj.is_multicast or ip_obj.is_unspecified:
        raise BridgeError(f"blocked forbidden IP address {ip_obj}")
    if allow_private:
        return
    if ip_obj.is_loopback or ip_obj.is_private or ip_obj.is_reserved:
        raise BridgeError(f"blocked non-public IP address {ip_obj}")
    if isinstance(ip_obj, ipaddress.IPv4Address) and ip_obj in CGNAT_NET:
        raise BridgeError(f"blocked CGNAT IP address {ip_obj}")


def validate_http_url_and_ssrf(url: str, allow_private: bool) -> urllib.parse.SplitResult:
    """Validate URL scheme/authority and verify all resolved IPs pass SSRF rules."""
    if not url or any(ord(ch) <= 0x20 or ord(ch) == 0x7F for ch in url):
        raise BridgeError("MCP URL must be non-empty without control/whitespace characters")
    parsed = urllib.parse.urlsplit(url)
    scheme = parsed.scheme.lower()
    if scheme not in {"https", "http"}:
        raise BridgeError(f"unsupported MCP URL scheme: {scheme!r}")
    if scheme == "http" and not allow_private:
        raise BridgeError("plain http:// MCP URL requires allow_private=true")
    if parsed.username is not None or parsed.password is not None:
        raise BridgeError("MCP URL must not embed userinfo credentials")
    host = parsed.hostname
    if not host:
        raise BridgeError("MCP URL is missing a hostname")
    try:
        port = parsed.port or (443 if scheme == "https" else 80)
    except ValueError as exc:
        raise BridgeError(f"invalid port in MCP URL: {exc}") from exc
    if port < 1 or port > 65535:
        raise BridgeError(f"invalid port {port} in MCP URL")

    # Fast path for IP literals so SSRF rejection happens without DNS lookups.
    try:
        literal_ip = ipaddress.ip_address(host)
    except ValueError:
        literal_ip = None

    if literal_ip is not None:
        _check_ip_allowed(literal_ip, allow_private)
        return parsed

    try:
        infos = socket.getaddrinfo(host, port, type=socket.SOCK_STREAM)
    except OSError as exc:
        raise BridgeError(f"DNS resolution failed for {host}: {exc}") from exc
    if not infos:
        raise BridgeError(f"DNS returned no addresses for {host}")
    for info in infos:
        raw_ip = str(info[4][0]).split("%", 1)[0]
        try:
            ip_obj = ipaddress.ip_address(raw_ip)
        except ValueError as exc:
            raise BridgeError(f"invalid resolved IP {raw_ip!r} for {host}") from exc
        _check_ip_allowed(ip_obj, allow_private)
    return parsed


class _SafeRedirectHandler(urllib.request.HTTPRedirectHandler):
    """Redirect handler re-validating SSRF rules and stripping auth on cross-host hops."""

    def __init__(
        self,
        origin_host: str,
        allow_private: bool,
        auth_header_name: str,
    ) -> None:
        super().__init__()
        self._origin_host = origin_host.lower()
        self._allow_private = allow_private
        self._auth_header_name = auth_header_name.lower()

    def redirect_request(  # type: ignore[override]
        self,
        req: urllib.request.Request,
        fp: Any,
        code: int,
        msg: str,
        headers: Any,
        newurl: str,
    ) -> urllib.request.Request:
        parsed = validate_http_url_and_ssrf(newurl, self._allow_private)
        new_req = super().redirect_request(req, fp, code, msg, headers, newurl)
        if new_req is None:
            raise BridgeError(f"redirect rejected: {code} {msg}")
        new_host = (parsed.hostname or "").lower()
        if new_host != self._origin_host:
            for hdr_map in (new_req.headers, new_req.unredirected_hdrs):
                for key in list(hdr_map.keys()):
                    if key.lower() in {"authorization", self._auth_header_name}:
                        hdr_map.pop(key, None)
        return new_req


def _read_strict_0600_file(path: Path) -> str | None:
    """Read a regular non-symlink file owned by the current user with mode 0600 or stricter."""
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return None
    except OSError:
        return None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        return None
    if st.st_uid != os.getuid():
        return None
    if (stat.S_IMODE(st.st_mode) & 0o077) != 0:
        sys.stderr.write(
            f"gshell-mcp-bridge: refusing insecure file {path} (expected chmod 0600)\n"
        )
        return None
    try:
        return path.read_text(encoding="utf-8")
    except OSError:
        return None


def _write_strict_0600_file(path: Path, content: str) -> None:
    """Atomically persist content to a 0600 regular file inside a 0700 parent directory."""
    parent = path.parent
    parent.mkdir(parents=True, exist_ok=True)
    os.chmod(parent, 0o700)
    tmp = parent / f".{path.name}.tmp.{os.getpid()}"
    try:
        if os.path.lexists(tmp):
            os.unlink(tmp)
        fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(content)
        os.replace(tmp, path)
        os.chmod(path, 0o600)
    except OSError as exc:
        if os.path.lexists(tmp):
            try:
                os.unlink(tmp)
            except OSError:
                pass
        raise BridgeError(f"failed writing token file {path}: {exc}") from exc


def _read_keys_env_value(key: str) -> str | None:
    """Look up a single credential key from the strict 0600 keys.env fallback file."""
    raw = _read_strict_0600_file(_keys_file_path())
    if not raw:
        return None
    for line in raw.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("#") or "=" not in stripped:
            continue
        k, v = stripped.split("=", 1)
        if k.strip() == key:
            val = v.strip().strip('"').strip("'")
            return val or None
    return None


def _keychain_get(account: str) -> str | None:
    """Read a secret from the host OS keychain (secret-tool on Linux, security on macOS)."""
    service = _keychain_service()
    if sys.platform == "darwin" and shutil.which("security"):
        cmd = ["security", "find-generic-password", "-s", service, "-a", account, "-w"]
    elif shutil.which("secret-tool"):
        cmd = ["secret-tool", "lookup", "service", service, "account", account]
    else:
        return None
    try:
        res = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            timeout=5.0,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if res.returncode != 0:
        return None
    val = res.stdout.strip()
    return val or None


def _keychain_set(account: str, secret: str) -> bool:
    """Store a secret in the host OS keychain without exposing it on argv where possible."""
    service = _keychain_service()
    if sys.platform == "darwin" and shutil.which("security"):
        # security add-generic-password -w takes a value; prefer stdin-safe 0600 file if unavailable.
        return False
    if shutil.which("secret-tool"):
        cmd = [
            "secret-tool",
            "store",
            "--label",
            f"gshell:{account}",
            "service",
            service,
            "account",
            account,
        ]
        try:
            res = subprocess.run(
                cmd,
                input=secret,
                capture_output=True,
                text=True,
                timeout=5.0,
                check=False,
            )
            return res.returncode == 0
        except (OSError, subprocess.SubprocessError):
            return False
    return False


def _keychain_delete(account: str) -> None:
    """Remove an account secret from the host OS keychain if present."""
    service = _keychain_service()
    if sys.platform == "darwin" and shutil.which("security"):
        cmd = ["security", "delete-generic-password", "-s", service, "-a", account]
    elif shutil.which("secret-tool"):
        cmd = ["secret-tool", "clear", "service", service, "account", account]
    else:
        return
    try:
        subprocess.run(cmd, capture_output=True, timeout=5.0, check=False)
    except (OSError, subprocess.SubprocessError):
        return


def _load_oauth_token_record(
    server_name: str, auth: dict[str, Any] | None = None
) -> dict[str, Any] | None:
    raw = _read_strict_0600_file(_token_file_path(server_name, auth))
    if not raw:
        return None
    try:
        parsed = json.loads(raw)
    except ValueError:
        return None
    return parsed if isinstance(parsed, dict) else None


def _save_oauth_token_record(
    server_name: str,
    account: str,
    record: dict[str, Any],
    auth: dict[str, Any] | None = None,
) -> str:
    """Persist an OAuth2 token record to the 0600 file (and mirror access_token to keychain)."""
    token = str(record.get("access_token", "")).strip()
    if not token:
        raise BridgeError("OAuth2 response did not contain an access_token")
    stored_in_kc = _keychain_set(account, token)
    # Keep metadata (and access_token when keychain is unavailable) in strict 0600 JSON.
    disk_record = dict(record)
    disk_record.pop("client_secret", None)
    if stored_in_kc:
        disk_record.pop("access_token", None)
        disk_record["keychain_account"] = account
    _write_strict_0600_file(
        _token_file_path(server_name, auth),
        json.dumps(disk_record, indent=2) + "\n",
    )
    return "keychain" if stored_in_kc else "oauth_file"


def _delete_oauth_token_record(
    server_name: str, account: str, auth: dict[str, Any] | None = None
) -> None:
    _keychain_delete(account)
    path = _token_file_path(server_name, auth)
    try:
        if os.path.lexists(path):
            os.unlink(path)
    except OSError as exc:
        raise BridgeError(f"failed deleting token file {path}: {exc}") from exc


def _default_oauth_account(server_name: str, auth: dict[str, Any]) -> str:
    explicit = str(auth.get("secret_key") or "").strip()
    if explicit:
        return explicit
    mode = str(auth.get("mode") or "none").strip()
    if mode == "github_oauth2":
        return "GITHUB_OAUTH_TOKEN"
    if mode == "google_oauth2":
        return GOOGLE_WORKSPACE_DEFAULT_SECRET_KEY
    safe_env = re.sub(r"[^A-Za-z0-9]", "_", server_name).upper()
    return f"OAUTH_{safe_env}_TOKEN"


def _resolve_google_client_id(auth: dict[str, Any]) -> str | None:
    for candidate in (
        os.environ.get("GSHELL_GOOGLE_OAUTH_CLIENT_ID", "").strip(),
        str(auth.get("client_id") or "").strip(),
        (_keychain_get("GOOGLE_OAUTH_CLIENT_ID") or "").strip(),
        (_read_keys_env_value("GOOGLE_OAUTH_CLIENT_ID") or "").strip(),
    ):
        if candidate:
            return candidate
    return None


def _resolve_google_client_secret() -> str | None:
    for candidate in (
        os.environ.get("GSHELL_GOOGLE_OAUTH_CLIENT_SECRET", "").strip(),
        (_keychain_get("GOOGLE_OAUTH_CLIENT_SECRET") or "").strip(),
        (_read_keys_env_value("GOOGLE_OAUTH_CLIENT_SECRET") or "").strip(),
    ):
        if candidate:
            return candidate
    return None


def _gcloud_access_token() -> tuple[str | None, str]:
    """Resolve an access token from host gcloud ADC or CLI without prompting."""
    if not shutil.which("gcloud"):
        return None, "missing"
    env = dict(os.environ)
    env["CLOUDSDK_CORE_DISABLE_PROMPTS"] = "1"
    for args, source in (
        (["gcloud", "auth", "application-default", "print-access-token"], "gcloud_adc"),
        (["gcloud", "auth", "print-access-token"], "gcloud_cli"),
    ):
        try:
            res = subprocess.run(
                args,
                capture_output=True,
                text=True,
                timeout=5.0,
                env=env,
                check=False,
            )
        except (OSError, subprocess.SubprocessError):
            continue
        if res.returncode == 0:
            tok = res.stdout.strip()
            if tok:
                return tok, source
    return None, "missing"


def _resolve_google_quota_project(
    auth: dict[str, Any], record: dict[str, Any] | None = None
) -> str | None:
    """Resolve GCP quota project ID for x-goog-user-project without leaking credentials."""
    candidates: list[str] = [
        str(auth.get("quota_project") or "").strip(),
        os.environ.get("GSHELL_GOOGLE_QUOTA_PROJECT", "").strip(),
        os.environ.get("GOOGLE_CLOUD_QUOTA_PROJECT", "").strip(),
        os.environ.get("GOOGLE_CLOUD_PROJECT", "").strip(),
        str((record or {}).get("quota_project") or "").strip(),
    ]
    for raw in candidates:
        if raw and GCP_PROJECT_RE.match(raw):
            return raw

    gcloud_cfg = os.environ.get("CLOUDSDK_CONFIG", "").strip()
    adc_base = Path(gcloud_cfg) if gcloud_cfg else _resolve_host_home() / ".config" / "gcloud"
    adc_path = adc_base / "application_default_credentials.json"
    try:
        st = os.lstat(adc_path)
        if not stat.S_ISLNK(st.st_mode) and stat.S_ISREG(st.st_mode):
            adc_doc = json.loads(adc_path.read_text(encoding="utf-8"))
            if isinstance(adc_doc, dict):
                qp = str(adc_doc.get("quota_project_id") or "").strip()
                if qp and GCP_PROJECT_RE.match(qp):
                    return qp
    except (OSError, ValueError):
        pass

    if shutil.which("gcloud"):
        env = dict(os.environ)
        env["CLOUDSDK_CORE_DISABLE_PROMPTS"] = "1"
        try:
            res = subprocess.run(
                ["gcloud", "config", "get-value", "core/project"],
                capture_output=True,
                text=True,
                timeout=3.0,
                env=env,
                check=False,
            )
            if res.returncode == 0:
                proj = res.stdout.strip()
                if proj and proj != "(unset)" and GCP_PROJECT_RE.match(proj):
                    return proj
        except (OSError, subprocess.SubprocessError):
            pass
    return None


def _dedupe_scopes(scopes: list[str]) -> list[str]:
    out: list[str] = []
    for raw in scopes:
        s = str(raw).strip()
        if s and s not in out:
            out.append(s)
    return out


def _refresh_oauth_token(
    server_name: str, auth: dict[str, Any], record: dict[str, Any]
) -> str | None:
    """Exchange a stored OAuth2 refresh_token for a new access_token when supported."""
    mode = str(auth.get("mode") or "none").strip()
    refresh_token = str(record.get("refresh_token") or "").strip()
    default_tok_url = GOOGLE_TOKEN_URL if mode == "google_oauth2" else ""
    token_url = str(auth.get("token_url") or record.get("token_url") or default_tok_url).strip()
    client_id = str(auth.get("client_id") or record.get("client_id") or "").strip()
    if mode == "google_oauth2" and not client_id:
        client_id = _resolve_google_client_id(auth) or ""
    if not refresh_token or not token_url or not client_id:
        return None
    try:
        validate_http_url_and_ssrf(token_url, allow_private=False)
    except BridgeError:
        return None
    form: dict[str, str] = {
        "grant_type": "refresh_token",
        "refresh_token": refresh_token,
        "client_id": client_id,
    }
    if mode == "google_oauth2":
        client_secret = _resolve_google_client_secret()
        if client_secret:
            form["client_secret"] = client_secret
    body = urllib.parse.urlencode(form).encode("utf-8")
    req = urllib.request.Request(
        token_url,
        data=body,
        headers={
            "Content-Type": "application/x-www-form-urlencoded",
            "Accept": "application/json",
        },
        method="POST",
    )
    try:
        with urllib.request.urlopen(req, timeout=15.0) as resp:
            payload = json.loads(resp.read().decode("utf-8"))
    except (OSError, ValueError, urllib.error.URLError, http.client.HTTPException):
        return None
    new_token = str(payload.get("access_token") or "").strip()
    if not new_token:
        return None
    updated = dict(record)
    updated["access_token"] = new_token
    if payload.get("refresh_token"):
        updated["refresh_token"] = str(payload["refresh_token"])
    if isinstance(payload.get("expires_in"), (int, float)):
        updated["expires_at"] = time.time() + float(payload["expires_in"])
    _save_oauth_token_record(
        server_name, _default_oauth_account(server_name, auth), updated, auth=auth
    )
    return new_token


def _gh_auth_token() -> str | None:
    """Resolve an active GitHub token from the host gh CLI without prompting."""
    if not shutil.which("gh"):
        return None
    env = dict(os.environ)
    env["GH_PROMPT_DISABLED"] = "1"
    try:
        res = subprocess.run(
            ["gh", "auth", "token"],
            capture_output=True,
            text=True,
            timeout=5.0,
            env=env,
            check=False,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    if res.returncode != 0:
        return None
    tok = res.stdout.strip()
    return tok or None


def resolve_auth_token(
    server_name: str,
    auth: dict[str, Any],
    *,
    force_refresh: bool = False,
    skip_tokens: set[str] | None = None,
) -> tuple[str | None, str]:
    """Resolve (token, source) strictly on the host for the configured auth mode."""
    mode = str(auth.get("mode") or "none").strip()
    skipped = skip_tokens or set()

    if mode == "none":
        return None, "none"

    account = _default_oauth_account(server_name, auth)

    if mode in {"github_oauth2", "oauth2_device", "oauth2_pkce"}:
        if mode == "github_oauth2":
            env_tok = os.environ.get("GSHELL_GITHUB_MCP_TOKEN", "").strip()
            if env_tok and env_tok not in skipped:
                return env_tok, "env:GSHELL_GITHUB_MCP_TOKEN"
        record = _load_oauth_token_record(server_name, auth)
        expires_at = record.get("expires_at") if record else None
        is_expired = isinstance(expires_at, (int, float)) and time.time() >= float(expires_at) - 30
        if record and (force_refresh or is_expired):
            refreshed = _refresh_oauth_token(server_name, auth, record)
            if refreshed and refreshed not in skipped:
                return refreshed, "oauth_refresh"
        if not force_refresh:
            kc_tok = _keychain_get(account)
            if kc_tok and kc_tok not in skipped:
                return kc_tok, "keychain"
            if record:
                file_tok = str(record.get("access_token") or "").strip()
                if file_tok and file_tok not in skipped:
                    return file_tok, "oauth_file"

        if mode == "github_oauth2":
            gh_tok = _gh_auth_token()
            if gh_tok and gh_tok not in skipped:
                return gh_tok, "gh_cli"
            kc_gh = _keychain_get("GITHUB_TOKEN")
            if kc_gh and kc_gh not in skipped:
                return kc_gh, "keychain:GITHUB_TOKEN"
            file_gh = _read_keys_env_value("GITHUB_TOKEN")
            if file_gh and file_gh not in skipped:
                return file_gh, "keys_env:GITHUB_TOKEN"
        return None, "missing"

    if mode == "google_oauth2":
        env_tok = os.environ.get("GSHELL_GOOGLE_MCP_TOKEN", "").strip()
        if env_tok and env_tok not in skipped:
            return env_tok, "env:GSHELL_GOOGLE_MCP_TOKEN"
        record = _load_oauth_token_record(server_name, auth)
        expires_at = record.get("expires_at") if record else None
        is_expired = isinstance(expires_at, (int, float)) and time.time() >= float(expires_at) - 30
        if record and (force_refresh or is_expired):
            refreshed = _refresh_oauth_token(server_name, auth, record)
            if refreshed and refreshed not in skipped:
                return refreshed, "oauth_refresh"
        if not force_refresh:
            kc_tok = _keychain_get(account)
            if kc_tok and kc_tok not in skipped:
                return kc_tok, "keychain"
            if record:
                file_tok = str(record.get("access_token") or "").strip()
                if file_tok and file_tok not in skipped:
                    return file_tok, "oauth_file"
        gc_tok, gc_src = _gcloud_access_token()
        if gc_tok and gc_tok not in skipped:
            return gc_tok, gc_src
        for key in ("GOOGLE_WORKSPACE_MCP_TOKEN", account):
            kc_tok = _keychain_get(key)
            if kc_tok and kc_tok not in skipped:
                return kc_tok, f"keychain:{key}"
            file_val = _read_keys_env_value(key)
            if file_val and file_val not in skipped:
                return file_val, f"keys_env:{key}"
        return None, "missing"

    if mode == "bearer_vault":
        secret_key = str(auth.get("secret_key") or "").strip()
        if not secret_key:
            return None, "missing"
        kc_tok = _keychain_get(secret_key)
        if kc_tok and kc_tok not in skipped:
            return kc_tok, f"keychain:{secret_key}"
        file_tok = _read_keys_env_value(secret_key)
        if file_tok and file_tok not in skipped:
            return file_tok, f"keys_env:{secret_key}"
        env_tok = os.environ.get(secret_key, "").strip()
        if env_tok and env_tok not in skipped:
            return env_tok, f"env:{secret_key}"
        return None, "missing"

    raise BridgeError(f"unsupported MCP auth mode: {mode!r}")


def _auth_header_parts(auth: dict[str, Any]) -> tuple[str, str]:
    header = str(auth.get("header") or "Authorization").strip() or "Authorization"
    prefix_raw = auth.get("prefix")
    prefix = "Bearer " if prefix_raw is None else str(prefix_raw)
    return header, prefix


def _default_github_spec() -> dict[str, Any]:
    return {
        "transport": "http",
        "url": DEFAULT_GITHUB_MCP_URL,
        "allow_private": False,
        "readonly": False,
        "headers": {},
        "auth": {"mode": "github_oauth2"},
    }


def _apply_google_env_overrides(spec: dict[str, Any]) -> dict[str, Any]:
    auth = spec.get("auth") or {}
    if not isinstance(auth, dict) or str(auth.get("mode") or "").strip() != "google_oauth2":
        return spec
    self_mode = os.environ.get("GSHELL_GOOGLE_MCP_SELF_MODE", "").strip().lower()
    if self_mode not in {"1", "true", "yes"}:
        return spec
    out = dict(spec)
    url = str(out.get("url") or "").strip()
    if url.endswith("/mcp/v1"):
        out["url"] = url[:-len("/mcp/v1")] + "/mcp/v1self"
    return out


def _apply_github_env_overrides(server_name: str, spec: dict[str, Any]) -> dict[str, Any]:
    if server_name != "github":
        return _apply_google_env_overrides(spec)
    out = dict(spec)
    headers = dict(out.get("headers") or {})
    env_url = os.environ.get("GSHELL_GITHUB_MCP_URL", "").strip()
    if env_url:
        out["url"] = env_url
    env_ro = os.environ.get("GSHELL_GITHUB_MCP_READONLY", "").strip().lower()
    if env_ro in {"1", "true", "yes"}:
        out["readonly"] = True
    elif env_ro in {"0", "false", "no"}:
        out["readonly"] = False
    env_ts = os.environ.get("GSHELL_GITHUB_MCP_TOOLSETS", "").strip()
    if env_ts:
        headers["X-MCP-Toolsets"] = env_ts
    out["headers"] = headers
    return out


def _resolve_host_home() -> Path:
    raw = os.environ.get("HOME", "").strip()
    if raw:
        return Path(raw)
    try:
        import pwd

        pw_dir = pwd.getpwuid(os.geteuid()).pw_dir
        if pw_dir:
            return Path(pw_dir)
    except (ImportError, KeyError, AttributeError):
        pass
    return Path.home()


def _expand_mcp_tilde(raw: str) -> str:
    if raw.startswith("~/"):
        return str(_resolve_host_home() / raw[2:])
    return raw


def _org_config_dir() -> Path:
    explicit = os.environ.get("GSHELL_ORG_CONFIG_DIR", "").strip()
    if explicit:
        return Path(explicit)
    return Path("/etc/gshell")


def _collect_policy_files() -> list[Path]:
    cfg = _config_dir()
    org = _org_config_dir()
    files: list[Path] = []
    base = cfg / "agent-policy.yaml"
    if base.is_file():
        files.append(base)
    org_base = org / "agent-policy.yaml"
    if org_base.is_file():
        files.append(org_base)
    for drop_dir in (org / "policy.d", cfg / "policy.d"):
        if drop_dir.is_dir():
            for child in sorted(drop_dir.iterdir(), key=lambda p: p.name):
                if child.is_file() and child.suffix in {".yaml", ".yml"}:
                    files.append(child)
    local = cfg / "agent-policy.local.yaml"
    if local.is_file():
        files.append(local)
    return files


def _load_all_policy_mcp_servers() -> dict[str, dict[str, Any]]:
    policy_files = _collect_policy_files()
    if not policy_files:
        return {}
    try:
        import yaml  # type: ignore[import-untyped]
    except ImportError:
        return {}
    merged: dict[str, dict[str, Any]] = {}
    for path in policy_files:
        try:
            doc = yaml.safe_load(path.read_text(encoding="utf-8"))
        except (OSError, yaml.YAMLError):
            continue
        if not isinstance(doc, dict):
            continue
        servers = doc.get("mcp_servers")
        if not isinstance(servers, dict):
            continue
        for srv_name, entry in servers.items():
            if not isinstance(srv_name, str):
                continue
            if entry is None:
                merged.pop(srv_name, None)
                continue
            if not isinstance(entry, dict):
                continue
            if srv_name not in merged or entry.get("replace") is True:
                merged[srv_name] = {k: v for k, v in entry.items() if k != "replace"}
            else:
                dst = merged[srv_name]
                for k, v in entry.items():
                    if k == "replace":
                        continue
                    if isinstance(v, dict) and isinstance(dst.get(k), dict):
                        sub = dict(dst[k])
                        sub.update(v)
                        dst[k] = sub
                    else:
                        dst[k] = v
    return merged


def _load_spec_from_policy(server_name: str) -> dict[str, Any] | None:
    return _load_all_policy_mcp_servers().get(server_name)


def _default_google_workspace_spec() -> dict[str, Any]:
    scopes: list[str] = []
    for srv in _load_all_policy_mcp_servers().values():
        if srv.get("enabled", True) is False:
            continue
        auth = srv.get("auth") or {}
        if (
            isinstance(auth, dict)
            and str(auth.get("mode") or "").strip() == "google_oauth2"
            and (
                str(auth.get("secret_key") or "").strip()
                in {"", GOOGLE_WORKSPACE_DEFAULT_SECRET_KEY}
            )
        ):
            scopes.extend(str(s) for s in (auth.get("scopes") or []))
    return {
        "transport": "http",
        "url": "https://gmailmcp.googleapis.com/mcp/v1",
        "allow_private": False,
        "readonly": False,
        "headers": {},
        "auth": {
            "mode": "google_oauth2",
            "secret_key": GOOGLE_WORKSPACE_DEFAULT_SECRET_KEY,
            "scopes": _dedupe_scopes(scopes) or list(GOOGLE_WORKSPACE_DEFAULT_SCOPES),
        },
    }


def resolve_server_spec(
    server_name: str,
    *,
    spec_env: str | None = None,
    spec_json: str | None = None,
) -> dict[str, Any]:
    """Resolve one server specification from env, CLI JSON, policy YAML, or built-in defaults."""
    if not is_valid_server_name(server_name):
        raise BridgeError(f"invalid MCP server name: {server_name!r}")
    raw_json = spec_json
    if not raw_json and spec_env:
        raw_json = os.environ.get(spec_env, "")
    if raw_json:
        try:
            loaded = json.loads(raw_json)
        except ValueError as exc:
            raise BridgeError(f"invalid server spec JSON: {exc}") from exc
        if not isinstance(loaded, dict):
            raise BridgeError("server spec JSON must be an object")
        return _apply_github_env_overrides(server_name, loaded)

    from_policy = _load_spec_from_policy(server_name)
    if from_policy is not None:
        return _apply_github_env_overrides(server_name, from_policy)
    if server_name == "github":
        return _apply_github_env_overrides(server_name, _default_github_spec())
    if server_name == "google-workspace":
        return _apply_google_env_overrides(_default_google_workspace_spec())
    raise BridgeError(
        f"MCP server {server_name!r} not found in {_config_dir() / 'agent-policy.yaml'}"
    )


def _jsonrpc_error(req_id: Any, code: int, message: str) -> dict[str, Any]:
    return {
        "jsonrpc": "2.0",
        "id": req_id,
        "error": {"code": code, "message": message},
    }


def _emit_json_line(obj: Any, token: str | None = None) -> None:
    line = json.dumps(obj, separators=(",", ":"))
    sys.stdout.write(scrub_secret(line, token) + "\n")
    sys.stdout.flush()


def _parse_sse_events(body: str) -> list[str]:
    """Parse text/event-stream response text into complete JSON payload strings."""
    events: list[str] = []
    data_lines: list[str] = []
    for raw_line in body.splitlines():
        line = raw_line.rstrip("\r")
        if line == "":
            if data_lines:
                events.append("\n".join(data_lines))
                data_lines = []
            continue
        if line.startswith(":"):
            continue
        if line.startswith("data:"):
            val = line[5:].removeprefix(" ")
            data_lines.append(val)
    if data_lines:
        events.append("\n".join(data_lines))
    return events


class StreamableHttpMcpRelay:
    """Bidirectional NDJSON stdio relay to one MCP Streamable HTTP endpoint."""

    def __init__(self, server_name: str, spec: dict[str, Any]) -> None:
        self.server_name = server_name
        self.url = str(spec.get("url") or "").strip()
        self.allow_private = bool(spec.get("allow_private", False))
        self.readonly = bool(spec.get("readonly", False))
        self.static_headers = {
            str(k): str(v) for k, v in (spec.get("headers") or {}).items()
        }
        self.auth = dict(spec.get("auth") or {"mode": "none"})
        self.session_id: str | None = None
        self.protocol_version: str | None = None
        self._cached_token: str | None = None
        self._auth_header_name, self._auth_prefix = _auth_header_parts(self.auth)
        self._google_quota_project: str | None = None
        if str(self.auth.get("mode") or "").strip() == "google_oauth2":
            self._google_quota_project = _resolve_google_quota_project(
                self.auth, _load_oauth_token_record(self.server_name, self.auth)
            )
        self._parsed_url = validate_http_url_and_ssrf(self.url, self.allow_private)
        self._opener = urllib.request.build_opener(
            _SafeRedirectHandler(
                self._parsed_url.hostname or "",
                self.allow_private,
                self._auth_header_name,
            )
        )

    def _missing_auth_message(self) -> str:
        mode = str(self.auth.get("mode") or "none")
        if mode == "github_oauth2":
            return (
                f"GitHub MCP ({self.server_name}) is not authenticated on the host. "
                "Run 'gh auth login --web' or 'gshell-mcp-bridge --login github' on your host."
            )
        if mode == "google_oauth2":
            return (
                f"Google Workspace MCP ({self.server_name}) is not authenticated on the host. "
                "Run 'gshell-mcp-bridge --login google-workspace' or "
                "'gcloud auth application-default login' on your host."
            )
        if mode in {"oauth2_device", "oauth2_pkce"}:
            return (
                f"MCP server {self.server_name!r} requires host OAuth2 login. "
                f"Run 'gshell-mcp-bridge --login {self.server_name}' on your host."
            )
        sk = str(self.auth.get("secret_key") or "").strip()
        return (
            f"MCP server {self.server_name!r} is missing host secret {sk!r} "
            f"(store in system keychain or 0600 {_keys_file_path()})."
        )

    def _get_token(
        self, *, force_refresh: bool = False, skip_tokens: set[str] | None = None
    ) -> str | None:
        mode = str(self.auth.get("mode") or "none")
        if mode == "none":
            return None
        if not force_refresh and self._cached_token and self._cached_token not in (skip_tokens or set()):
            return self._cached_token
        tok, _src = resolve_auth_token(
            self.server_name,
            self.auth,
            force_refresh=force_refresh,
            skip_tokens=skip_tokens,
        )
        self._cached_token = tok
        return tok

    def _build_headers(self, token: str | None) -> dict[str, str]:
        hdrs: dict[str, str] = {
            "Content-Type": "application/json",
            "Accept": "application/json, text/event-stream",
        }
        for k, v in self.static_headers.items():
            if k.lower() == "authorization":
                continue
            hdrs[k] = v
        if self.readonly:
            hdrs["X-MCP-Readonly"] = "true"
        if self.session_id:
            hdrs["Mcp-Session-Id"] = self.session_id
        if self.protocol_version:
            hdrs["MCP-Protocol-Version"] = self.protocol_version
        if (
            str(self.auth.get("mode") or "").strip() == "google_oauth2"
            and self._google_quota_project
            and not any(k.lower() == "x-goog-user-project" for k in hdrs)
        ):
            hdrs["x-goog-user-project"] = self._google_quota_project
        if token:
            hdrs[self._auth_header_name] = f"{self._auth_prefix}{token}"
        return hdrs

    def _post_once(
        self, payload_bytes: bytes, token: str | None
    ) -> tuple[int, str, str, str | None]:
        validate_http_url_and_ssrf(self.url, self.allow_private)
        req = urllib.request.Request(
            self.url,
            data=payload_bytes,
            headers=self._build_headers(token),
            method="POST",
        )
        try:
            with self._opener.open(req, timeout=HTTP_TIMEOUT_SECS) as resp:
                status = int(resp.status)
                content_type = str(resp.headers.get("Content-Type", ""))
                new_sid = resp.headers.get("Mcp-Session-Id")
                body = resp.read().decode("utf-8", errors="replace")
                return status, content_type, body, new_sid
        except urllib.error.HTTPError as exc:
            content_type = str(exc.headers.get("Content-Type", "")) if exc.headers else ""
            new_sid = exc.headers.get("Mcp-Session-Id") if exc.headers else None
            try:
                body = exc.read().decode("utf-8", errors="replace")
            except OSError:
                body = str(exc.reason)
            return int(exc.code), content_type, body, new_sid

    def handle_message(self, raw_line: str) -> None:
        line = raw_line.strip()
        if not line:
            return
        try:
            parsed_msg = json.loads(line)
        except ValueError as exc:
            _emit_json_line(_jsonrpc_error(None, -32700, f"invalid JSON: {exc}"))
            return

        is_single = isinstance(parsed_msg, dict)
        req_id = parsed_msg.get("id") if is_single else None
        is_notification = is_single and "id" not in parsed_msg
        if (
            is_single
            and parsed_msg.get("method") == "initialize"
            and isinstance(parsed_msg.get("params"), dict)
            and parsed_msg["params"].get("protocolVersion")
        ):
            self.protocol_version = str(parsed_msg["params"]["protocolVersion"])

        mode = str(self.auth.get("mode") or "none")
        token = self._get_token()
        if mode != "none" and not token:
            if not is_notification:
                _emit_json_line(_jsonrpc_error(req_id, -32001, self._missing_auth_message()))
            return

        payload_bytes = line.encode("utf-8")
        try:
            status, content_type, body, new_sid = self._post_once(payload_bytes, token)
            if status == 401 and mode != "none":
                stale = {token} if token else set()
                refreshed = self._get_token(force_refresh=True, skip_tokens=stale)
                if refreshed:
                    token = refreshed
                    status, content_type, body, new_sid = self._post_once(payload_bytes, token)
        except (BridgeError, OSError, urllib.error.URLError, http.client.HTTPException) as exc:
            if not is_notification:
                err_msg = scrub_secret(f"MCP HTTP request failed: {exc}", token)
                _emit_json_line(_jsonrpc_error(req_id, -32002, err_msg))
            return

        if new_sid:
            self.session_id = str(new_sid).strip() or self.session_id

        if status in {202, 204}:
            return
        if status == 401:
            if not is_notification:
                detail = scrub_secret(body.strip()[:300], token)
                msg = f"{self._missing_auth_message()} (HTTP 401: {detail})"
                _emit_json_line(_jsonrpc_error(req_id, -32001, msg), token)
            return
        if status >= 400:
            if not is_notification:
                detail = scrub_secret(body.strip()[:500], token)
                _emit_json_line(
                    _jsonrpc_error(req_id, -32000, f"MCP HTTP {status}: {detail}"), token
                )
            return

        ct_lower = content_type.lower()
        if "text/event-stream" in ct_lower:
            for ev_text in _parse_sse_events(body):
                ev_clean = ev_text.strip()
                if not ev_clean:
                    continue
                try:
                    ev_obj = json.loads(ev_clean)
                except ValueError:
                    continue
                _emit_json_line(ev_obj, token)
            return

        body_clean = body.strip()
        if not body_clean:
            return
        try:
            decoded = json.loads(body_clean)
        except ValueError as exc:
            if not is_notification:
                _emit_json_line(
                    _jsonrpc_error(req_id, -32000, f"invalid MCP JSON response: {exc}"), token
                )
            return
        if isinstance(decoded, list):
            for item in decoded:
                _emit_json_line(item, token)
        else:
            _emit_json_line(decoded, token)

    def close(self) -> None:
        """Send best-effort HTTP DELETE to terminate an active remote MCP session."""
        if not self.session_id:
            return
        token = self._cached_token
        try:
            validate_http_url_and_ssrf(self.url, self.allow_private)
            req = urllib.request.Request(
                self.url,
                headers=self._build_headers(token),
                method="DELETE",
            )
            with self._opener.open(req, timeout=DELETE_TIMEOUT_SECS):
                return
        except (BridgeError, OSError, urllib.error.URLError, http.client.HTTPException):
            return


def _run_sandbox_forward(server_name: str) -> int:
    """Forward raw stdio bytes to the in-guest loopback MCP gateway after MCP-SELECT."""
    if not is_valid_server_name(server_name):
        sys.stderr.write(f"gshell-mcp-bridge: invalid server name {server_name!r}\n")
        return 2
    raw_addr = os.environ.get("GSHELL_MCP_GATEWAY_LOCAL_ADDR", "").strip()
    if not raw_addr:
        sys.stderr.write(
            "gshell-mcp-bridge: GSHELL_MCP_GATEWAY_LOCAL_ADDR is unset inside sandbox\n"
        )
        return 1
    try:
        host, port = _parse_loopback_addr(raw_addr)
    except BridgeError as exc:
        sys.stderr.write(f"gshell-mcp-bridge: {exc}\n")
        return 1

    try:
        sock = socket.create_connection((host, port), timeout=10.0)
        sock.settimeout(None)
        sock.sendall(f"MCP-SELECT {server_name}\n".encode("ascii"))
        reply = bytearray()
        while len(reply) < 512:
            ch = sock.recv(1)
            if not ch:
                break
            if ch == b"\n":
                break
            reply.extend(ch)
        status_line = reply.decode("utf-8", errors="replace").strip()
        if status_line != "OK":
            sock.close()
            sys.stderr.write(
                f"gshell-mcp-bridge: gateway rejected server {server_name!r}: {status_line or 'EOF'}\n"
            )
            return 1
    except OSError as exc:
        sys.stderr.write(f"gshell-mcp-bridge: failed connecting to gateway {raw_addr}: {exc}\n")
        return 1

    def _stdin_to_sock() -> None:
        try:
            while True:
                chunk = sys.stdin.buffer.read1(8192)
                if not chunk:
                    break
                sock.sendall(chunk)
        except OSError:
            pass
        finally:
            try:
                sock.shutdown(socket.SHUT_WR)
            except OSError:
                pass

    writer_thread = threading.Thread(target=_stdin_to_sock, daemon=True)
    writer_thread.start()
    try:
        while True:
            chunk = sock.recv(8192)
            if not chunk:
                break
            sys.stdout.buffer.write(chunk)
            sys.stdout.buffer.flush()
    except OSError as exc:
        sys.stderr.write(f"gshell-mcp-bridge: gateway relay error: {exc}\n")
        return 1
    finally:
        sock.close()
        writer_thread.join(timeout=1.0)
    return 0


def _run_device_flow_login(
    server_name: str,
    auth: dict[str, Any],
    *,
    client_id: str,
    device_url: str,
    token_url: str,
    scopes: list[str],
    allow_private: bool = False,
) -> int:
    """Execute RFC 8628 OAuth2 Device Authorization Grant on the host and save the token."""
    validate_http_url_and_ssrf(device_url, allow_private=allow_private)
    validate_http_url_and_ssrf(token_url, allow_private=allow_private)

    form = {"client_id": client_id}
    if scopes:
        form["scope"] = " ".join(scopes)
    req = urllib.request.Request(
        device_url,
        data=urllib.parse.urlencode(form).encode("utf-8"),
        headers={
            "Content-Type": "application/x-www-form-urlencoded",
            "Accept": "application/json",
        },
        method="POST",
    )
    with urllib.request.urlopen(req, timeout=15.0) as resp:
        dev = json.loads(resp.read().decode("utf-8"))

    device_code = str(dev.get("device_code") or "").strip()
    user_code = str(dev.get("user_code") or "").strip()
    verify_uri = str(dev.get("verification_uri_complete") or dev.get("verification_uri") or "").strip()
    interval = max(1.0, float(dev.get("interval") or 5))
    expires_in = max(10.0, float(dev.get("expires_in") or 900))
    if not device_code or not user_code or not verify_uri:
        raise BridgeError("device authorization endpoint returned incomplete payload")

    sys.stderr.write(
        f"To authorize {server_name}, visit:\n  {verify_uri}\nEnter code: {user_code}\n"
    )
    sys.stderr.flush()

    deadline = time.monotonic() + expires_in
    while time.monotonic() < deadline:
        time.sleep(interval)
        poll_body = urllib.parse.urlencode(
            {
                "client_id": client_id,
                "device_code": device_code,
                "grant_type": "urn:ietf:params:oauth:grant-type:device_code",
            }
        ).encode("utf-8")
        poll_req = urllib.request.Request(
            token_url,
            data=poll_body,
            headers={
                "Content-Type": "application/x-www-form-urlencoded",
                "Accept": "application/json",
            },
            method="POST",
        )
        with urllib.request.urlopen(poll_req, timeout=15.0) as resp:
            tok_data = json.loads(resp.read().decode("utf-8"))
        err = tok_data.get("error")
        if err == "authorization_pending":
            continue
        if err == "slow_down":
            interval += 5.0
            continue
        if err:
            desc = str(tok_data.get("error_description") or err)
            raise BridgeError(f"OAuth2 device flow failed: {desc}")
        access_token = str(tok_data.get("access_token") or "").strip()
        if not access_token:
            raise BridgeError("OAuth2 token endpoint returned no access_token")
        record: dict[str, Any] = {
            "access_token": access_token,
            "client_id": client_id,
            "token_url": token_url,
        }
        if tok_data.get("refresh_token"):
            record["refresh_token"] = str(tok_data["refresh_token"])
        if isinstance(tok_data.get("expires_in"), (int, float)):
            record["expires_at"] = time.time() + float(tok_data["expires_in"])
        store = _save_oauth_token_record(
            server_name, _default_oauth_account(server_name, auth), record
        )
        sys.stderr.write(f"Saved OAuth2 token for {server_name} (storage={store}).\n")
        return 0
    raise BridgeError("OAuth2 device flow timed out before authorization completed")


def _run_pkce_flow_login(
    server_name: str,
    auth: dict[str, Any],
    *,
    client_id: str,
    auth_url: str,
    token_url: str,
    scopes: list[str],
    client_secret: str | None = None,
    google_offline: bool = False,
    redirect_port: int = 0,
    allow_private: bool = False,
    open_browser: bool = True,
    timeout_secs: float = 180.0,
) -> int:
    """Execute RFC 7636 OAuth2 Authorization Code + PKCE (S256) loopback login on the host."""
    validate_http_url_and_ssrf(auth_url, allow_private=allow_private)
    validate_http_url_and_ssrf(token_url, allow_private=allow_private)

    verifier = base64.urlsafe_b64encode(secrets.token_bytes(32)).rstrip(b"=").decode("ascii")
    challenge = (
        base64.urlsafe_b64encode(hashlib.sha256(verifier.encode("ascii")).digest())
        .rstrip(b"=")
        .decode("ascii")
    )
    expected_state = secrets.token_urlsafe(24)
    result: dict[str, str] = {}
    done = threading.Event()

    class _CallbackHandler(http.server.BaseHTTPRequestHandler):
        def log_message(self, fmt: str, *args: object) -> None:
            return

        def do_GET(self) -> None:
            parsed = urllib.parse.urlsplit(self.path)
            if parsed.path != "/oauth2callback":
                self.send_response(404)
                self.end_headers()
                return
            qs = urllib.parse.parse_qs(parsed.query)
            got_state = (qs.get("state") or [""])[0]
            if not got_state or not hmac.compare_digest(got_state, expected_state):
                body = (
                    b"<html><body><h1>Authorization failed</h1>"
                    b"<p>Invalid OAuth state parameter.</p></body></html>"
                )
                self.send_response(400)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            err = (qs.get("error") or [""])[0]
            if err:
                desc = (qs.get("error_description") or [err])[0]
                result["error"] = desc
                safe_desc = html.escape(desc, quote=True)
                body = (
                    "<html><body><h1>Authorization failed</h1>"
                    f"<p>{safe_desc}</p></body></html>"
                ).encode()
                self.send_response(400)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                done.set()
                return
            code = (qs.get("code") or [""])[0]
            if not code:
                body = (
                    b"<html><body><h1>Authorization failed</h1>"
                    b"<p>Missing authorization code.</p></body></html>"
                )
                self.send_response(400)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            result["code"] = code
            body = (
                b"<html><body><h1>Authorized</h1>"
                b"<p>You can close this tab and return to your terminal.</p></body></html>"
            )
            self.send_response(200)
            self.send_header("Content-Type", "text/html; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            done.set()

    httpd = http.server.HTTPServer(("127.0.0.1", redirect_port), _CallbackHandler)
    bound_port = httpd.server_address[1]
    redirect_uri = f"http://127.0.0.1:{bound_port}/oauth2callback"
    srv_thread = threading.Thread(target=httpd.serve_forever, daemon=True)
    srv_thread.start()

    try:
        query_params: dict[str, str] = {
            "client_id": client_id,
            "redirect_uri": redirect_uri,
            "response_type": "code",
            "code_challenge": challenge,
            "code_challenge_method": "S256",
            "state": expected_state,
        }
        if scopes:
            query_params["scope"] = " ".join(scopes)
        if google_offline:
            query_params["access_type"] = "offline"
            query_params["prompt"] = "consent"
            query_params["include_granted_scopes"] = "true"
        sep = "&" if "?" in auth_url else "?"
        full_auth_url = f"{auth_url}{sep}{urllib.parse.urlencode(query_params)}"

        sys.stderr.write(
            f"To authorize {server_name}, open this URL in your browser:\n  {full_auth_url}\n"
        )
        sys.stderr.flush()
        if open_browser and os.environ.get("GSHELL_NO_BROWSER", "").strip() != "1":
            try:
                webbrowser.open(full_auth_url)
            except (OSError, webbrowser.Error):
                pass

        if not done.wait(timeout=timeout_secs):
            raise BridgeError("OAuth2 PKCE login timed out waiting for loopback callback")
    finally:
        httpd.shutdown()
        httpd.server_close()
        srv_thread.join(timeout=2.0)

    if "error" in result:
        raise BridgeError(f"OAuth2 PKCE authorization denied: {result['error']}")
    code = result.get("code", "")
    if not code:
        raise BridgeError("OAuth2 PKCE callback did not yield an authorization code")

    form: dict[str, str] = {
        "grant_type": "authorization_code",
        "code": code,
        "client_id": client_id,
        "redirect_uri": redirect_uri,
        "code_verifier": verifier,
    }
    if client_secret:
        form["client_secret"] = client_secret
    tok_req = urllib.request.Request(
        token_url,
        data=urllib.parse.urlencode(form).encode("utf-8"),
        headers={
            "Content-Type": "application/x-www-form-urlencoded",
            "Accept": "application/json",
        },
        method="POST",
    )
    with urllib.request.urlopen(tok_req, timeout=15.0) as resp:
        tok_data = json.loads(resp.read().decode("utf-8"))
    if tok_data.get("error"):
        desc = str(tok_data.get("error_description") or tok_data["error"])
        raise BridgeError(f"OAuth2 token exchange failed: {desc}")
    access_token = str(tok_data.get("access_token") or "").strip()
    if not access_token:
        raise BridgeError("OAuth2 token endpoint returned no access_token")

    record: dict[str, Any] = {
        "access_token": access_token,
        "client_id": client_id,
        "token_url": token_url,
    }
    if tok_data.get("refresh_token"):
        record["refresh_token"] = str(tok_data["refresh_token"])
    if isinstance(tok_data.get("expires_in"), (int, float)):
        record["expires_at"] = time.time() + float(tok_data["expires_in"])
    quota_proj = _resolve_google_quota_project(auth) if google_offline else None
    if quota_proj:
        record["quota_project"] = quota_proj
    store = _save_oauth_token_record(
        server_name, _default_oauth_account(server_name, auth), record, auth=auth
    )
    sys.stderr.write(f"Saved OAuth2 token for {server_name} (storage={store}).\n")
    return 0


def _collect_google_login_scopes(
    auth: dict[str, Any], *, single_server_scopes: bool
) -> list[str]:
    scopes = [str(s) for s in (auth.get("scopes") or [])]
    secret_key = str(auth.get("secret_key") or "").strip()
    if not single_server_scopes and secret_key:
        for srv in _load_all_policy_mcp_servers().values():
            if srv.get("enabled", True) is False:
                continue
            other_auth = srv.get("auth") or {}
            if (
                isinstance(other_auth, dict)
                and str(other_auth.get("mode") or "").strip() == "google_oauth2"
                and str(other_auth.get("secret_key") or "").strip() == secret_key
            ):
                scopes.extend(str(s) for s in (other_auth.get("scopes") or []))
    return _dedupe_scopes(scopes) or list(GOOGLE_WORKSPACE_DEFAULT_SCOPES)


def _resolve_redirect_port(explicit_port: int | None) -> int:
    if explicit_port is not None:
        if explicit_port < 0 or explicit_port > 65535:
            raise BridgeError(f"invalid --redirect-port {explicit_port} (expected 0..65535)")
        return explicit_port
    raw_env = os.environ.get("GSHELL_OAUTH_REDIRECT_PORT", "").strip()
    if not raw_env:
        return 0
    try:
        parsed = int(raw_env)
    except ValueError as exc:
        raise BridgeError(f"invalid GSHELL_OAUTH_REDIRECT_PORT={raw_env!r}") from exc
    if parsed < 0 or parsed > 65535:
        raise BridgeError(f"GSHELL_OAUTH_REDIRECT_PORT={parsed} out of range (expected 0..65535)")
    return parsed


def _cmd_login(
    server_name: str,
    spec: dict[str, Any],
    *,
    redirect_port: int | None = None,
    single_server_scopes: bool = False,
) -> int:
    auth = dict(spec.get("auth") or {"mode": "none"})
    mode = str(auth.get("mode") or "none")
    if mode == "github_oauth2":
        client_id = str(
            os.environ.get("GSHELL_GITHUB_OAUTH_CLIENT_ID") or auth.get("client_id") or ""
        ).strip()
        if client_id:
            dev_url = str(auth.get("device_authorization_url") or GITHUB_DEVICE_CODE_URL)
            tok_url = str(auth.get("token_url") or GITHUB_TOKEN_URL)
            scopes = list(auth.get("scopes") or GITHUB_DEFAULT_SCOPES)
            return _run_device_flow_login(
                server_name,
                auth,
                client_id=client_id,
                device_url=dev_url,
                token_url=tok_url,
                scopes=scopes,
                allow_private=bool(spec.get("allow_private", False)),
            )
        if not shutil.which("gh"):
            sys.stderr.write(
                "gshell-mcp-bridge: neither GSHELL_GITHUB_OAUTH_CLIENT_ID nor 'gh' CLI found on host\n"
            )
            return 1
        res = subprocess.run(["gh", "auth", "login", "--web"], check=False)
        return int(res.returncode)

    if mode == "google_oauth2":
        scopes = _collect_google_login_scopes(auth, single_server_scopes=single_server_scopes)
        client_id = _resolve_google_client_id(auth)
        if client_id:
            auth_url = str(auth.get("authorization_url") or GOOGLE_AUTH_URL).strip()
            tok_url = str(auth.get("token_url") or GOOGLE_TOKEN_URL).strip()
            return _run_pkce_flow_login(
                server_name,
                auth,
                client_id=client_id,
                auth_url=auth_url,
                token_url=tok_url,
                scopes=scopes,
                client_secret=_resolve_google_client_secret(),
                google_offline=True,
                redirect_port=_resolve_redirect_port(redirect_port),
                allow_private=bool(spec.get("allow_private", False)),
            )
        if shutil.which("gcloud"):
            adc_scopes = _dedupe_scopes(
                ["https://www.googleapis.com/auth/cloud-platform", *scopes]
            )
            res = subprocess.run(
                [
                    "gcloud",
                    "auth",
                    "application-default",
                    "login",
                    f"--scopes={','.join(adc_scopes)}",
                ],
                check=False,
            )
            return int(res.returncode)
        sys.stderr.write(
            "gshell-mcp-bridge: configure Google OAuth2 by setting GSHELL_GOOGLE_OAUTH_CLIENT_ID "
            "(and optional GSHELL_GOOGLE_OAUTH_CLIENT_SECRET in host env or 0600 keys.env) "
            "or install 'gcloud' and run 'gcloud auth application-default login'.\n"
        )
        return 1

    if mode == "oauth2_pkce":
        client_id = str(auth.get("client_id") or "").strip()
        auth_url = str(auth.get("authorization_url") or "").strip()
        tok_url = str(auth.get("token_url") or "").strip()
        scopes = [str(s) for s in (auth.get("scopes") or [])]
        if not client_id or not auth_url or not tok_url:
            raise BridgeError("oauth2_pkce requires client_id, authorization_url, token_url")
        return _run_pkce_flow_login(
            server_name,
            auth,
            client_id=client_id,
            auth_url=auth_url,
            token_url=tok_url,
            scopes=scopes,
            redirect_port=_resolve_redirect_port(redirect_port),
            allow_private=bool(spec.get("allow_private", False)),
        )

    if mode == "oauth2_device":
        client_id = str(auth.get("client_id") or "").strip()
        dev_url = str(auth.get("device_authorization_url") or "").strip()
        tok_url = str(auth.get("token_url") or "").strip()
        scopes = [str(s) for s in (auth.get("scopes") or [])]
        if not client_id or not dev_url or not tok_url:
            raise BridgeError("oauth2_device requires client_id, device_authorization_url, token_url")
        return _run_device_flow_login(
            server_name,
            auth,
            client_id=client_id,
            device_url=dev_url,
            token_url=tok_url,
            scopes=scopes,
            allow_private=bool(spec.get("allow_private", False)),
        )

    sys.stderr.write(f"gshell-mcp-bridge: auth mode {mode!r} does not use interactive --login\n")
    return 1


def _build_stdio_env(spec: dict[str, Any]) -> dict[str, str]:
    home = _resolve_host_home()
    env: dict[str, str] = {"GSHELL_SANDBOX": "0"}
    path_parts: list[str] = []
    for candidate in (
        str(home / ".local" / "bin"),
        "/usr/local/bin",
        *(os.environ.get("PATH") or "/usr/bin:/bin").split(os.pathsep),
    ):
        if candidate and candidate not in path_parts:
            path_parts.append(candidate)
    env["PATH"] = os.pathsep.join(path_parts)
    for key in ("LANG", "LC_ALL", "TZ", "TMPDIR"):
        val = os.environ.get(key)
        if val is not None:
            env[key] = val
    for key in spec.get("env_pass_through") or []:
        if not isinstance(key, str) or not key:
            continue
        val = os.environ.get(key)
        if val is not None:
            env[key] = val
        elif key == "HOME":
            env["HOME"] = str(home)
    return env


def _run_host_stdio(server_name: str, spec: dict[str, Any]) -> int:
    raw_cmd = str(spec.get("command") or "").strip()
    if not raw_cmd:
        raise BridgeError(f"stdio MCP server {server_name!r} missing command")
    cmd = _expand_mcp_tilde(raw_cmd)
    if not Path(cmd).is_file():
        raise BridgeError(f"stdio MCP server {server_name!r} command not found: {cmd}")
    args = [
        _expand_mcp_tilde(str(a)) if str(a).startswith("~/") else str(a)
        for a in (spec.get("args") or [])
    ]
    res = subprocess.run([cmd, *args], env=_build_stdio_env(spec), check=False)
    return int(res.returncode)


def _cmd_status(server_name: str, spec: dict[str, Any], as_json: bool) -> int:
    transport = str(spec.get("transport") or "http")
    if transport == "stdio":
        raw_cmd = str(spec.get("command") or "").strip()
        cmd = _expand_mcp_tilde(raw_cmd) if raw_cmd else ""
        exists = bool(cmd and Path(cmd).is_file())
        info = {
            "server": server_name,
            "transport": "stdio",
            "command": cmd,
            "command_exists": exists,
            "auth_mode": "stdio",
            "authenticated": exists,
            "source": "stdio",
        }
        if as_json:
            sys.stdout.write(json.dumps(info) + "\n")
        else:
            state = "ok" if exists else "missing"
            sys.stdout.write(f"{server_name}: {state} (transport=stdio, command={cmd})\n")
        return 0
    auth = dict(spec.get("auth") or {"mode": "none"})
    mode = str(auth.get("mode") or "none")
    tok, source = resolve_auth_token(server_name, auth)
    authenticated = True if mode == "none" else bool(tok)
    info: dict[str, Any] = {
        "server": server_name,
        "transport": transport,
        "url": spec.get("url"),
        "auth_mode": mode,
        "authenticated": authenticated,
        "source": source,
    }
    quota_proj: str | None = None
    if mode == "google_oauth2":
        quota_proj = _resolve_google_quota_project(auth, _load_oauth_token_record(server_name, auth))
        info["quota_project"] = quota_proj
    if as_json:
        sys.stdout.write(json.dumps(info) + "\n")
    else:
        state = "authenticated" if authenticated else "not authenticated"
        extra = f", quota_project={quota_proj}" if quota_proj else ""
        sys.stdout.write(
            f"{server_name}: {state} (mode={mode}, source={source}{extra}, url={spec.get('url')})\n"
        )
    return 0


def _cmd_logout(server_name: str, spec: dict[str, Any]) -> int:
    auth = dict(spec.get("auth") or {"mode": "none"})
    _delete_oauth_token_record(server_name, _default_oauth_account(server_name, auth), auth=auth)
    sys.stderr.write(f"Removed stored OAuth2 token for {server_name}.\n")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="gshell generic HTTP/OAuth2 MCP bridge")
    parser.add_argument("--server", default=None, help="Declarative MCP server name")
    parser.add_argument("--spec-env", default=None, help="Env var holding server spec JSON")
    parser.add_argument("--spec-json", default=None, help="Inline server spec JSON")
    parser.add_argument(
        "--login", nargs="?", const="github", default=None, help="Run host OAuth2 login"
    )
    parser.add_argument(
        "--redirect-port",
        type=int,
        default=None,
        help="Optional loopback port for OAuth2 PKCE redirect URI (default: ephemeral)",
    )
    parser.add_argument(
        "--single-server-scopes",
        action="store_true",
        help="Request only the target server's scopes during Google Workspace OAuth2 login",
    )
    parser.add_argument("--logout", action="store_true", help="Remove stored host OAuth2 token")
    parser.add_argument("--status", action="store_true", help="Show host auth status (no secrets)")
    parser.add_argument("--json", action="store_true", help="Emit JSON for --status")
    args = parser.parse_args(argv)

    # Inside a gVisor sandbox, always forward to the encrypted host gateway.
    if os.environ.get("GSHELL_SANDBOX") == "1" and not (
        args.login is not None or args.logout or args.status
    ):
        return _run_sandbox_forward(args.server or "github")

    server_name = args.server or args.login or "github"
    try:
        spec = resolve_server_spec(
            server_name, spec_env=args.spec_env, spec_json=args.spec_json
        )
        if args.login is not None:
            return _cmd_login(
                server_name,
                spec,
                redirect_port=args.redirect_port,
                single_server_scopes=args.single_server_scopes,
            )
        if args.logout:
            return _cmd_logout(server_name, spec)
        if args.status:
            return _cmd_status(server_name, spec, args.json)
        if spec.get("enabled") is False:
            raise BridgeError(f"MCP server {server_name!r} is disabled in policy")
        transport = str(spec.get("transport") or "http")
        if transport == "stdio":
            return _run_host_stdio(server_name, spec)
        if transport != "http":
            raise BridgeError(f"unsupported transport {transport!r} for server {server_name!r}")
        relay = StreamableHttpMcpRelay(server_name, spec)
        try:
            for line in sys.stdin:
                relay.handle_message(line)
        finally:
            relay.close()
        return 0
    except BridgeError as exc:
        sys.stderr.write(f"gshell-mcp-bridge: {exc}\n")
        return 1
    except (OSError, urllib.error.URLError, http.client.HTTPException) as exc:
        sys.stderr.write(f"gshell-mcp-bridge: {exc}\n")
        return 1


if __name__ == "__main__":
    sys.exit(main())
