#!/usr/bin/env python3
"""Host-side Kubernetes API proxy with policy-driven per-context access control.

Listens on a host-only 0600 Unix domain socket (never mounted inside sandboxes),
validates peer UID on Linux, evaluates exact/glob context rules (`read_write`,
`read_only`, `deny`) with live stat-cached policy.json and KUBECONFIG reloading,
handles host-side TLS/token/basic/mTLS/exec authentication without exposing
cluster credentials to sandboxes, supports chunked streaming and HTTP 101
upgrades on `read_write` contexts, and emits non-secret JSON audit events to stderr.
"""

from __future__ import annotations

import argparse
import base64
import datetime
import ipaddress
import json
import os
import select
import signal
import socket
import ssl
import stat
import struct
import subprocess
import sys
import tempfile
import threading
import time
import urllib.parse
from pathlib import Path
from typing import Any

MAX_HEADER_BYTES = 64 * 1024
MAX_HEADERS = 100
STREAM_CHUNK = 16 * 1024
CONNECT_TIMEOUT_SECS = 15.0
EXEC_TIMEOUT_SECS = 15.0
REDACTED_MARKER = "[REDACTED_KUBE_SECRET]"

MODE_READ_WRITE = "read_write"
MODE_READ_ONLY = "read_only"
MODE_DENY = "deny"
MODE_SEVERITY = {
    MODE_READ_WRITE: 1,
    MODE_READ_ONLY: 2,
    MODE_DENY: 3,
}

READ_ONLY_ALLOWED_METHODS = {"GET", "HEAD", "OPTIONS"}
READ_ONLY_BLOCKED_SUFFIXES = (
    "/exec",
    "/attach",
    "/portforward",
    "/proxy",
    "/eviction",
    "/ephemeralcontainers",
    "/binding",
    "/approval",
    "/token",
    "/scale",
)
STRIP_CLIENT_HEADERS = {
    "authorization",
    "proxy-authorization",
    "impersonate-user",
    "impersonate-group",
    "impersonate-uid",
}
ALLOWED_EXEC_ENV_KEYS = (
    "PATH",
    "HOME",
    "USER",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "KUBECONFIG",
    "CLOUDSDK_CONFIG",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "AWS_PROFILE",
    "AWS_DEFAULT_REGION",
    "AWS_REGION",
    "AWS_SHARED_CREDENTIALS_FILE",
    "AWS_CONFIG_FILE",
    "DIGITALOCEAN_ACCESS_TOKEN",
    "AZURE_CONFIG_DIR",
    "LANG",
    "LC_ALL",
    "TZ",
    "TMPDIR",
)


class ProxyProtocolError(ValueError):
    """Raised when an incoming HTTP/1.1 request is malformed or disallowed."""


class UpstreamPolicyError(RuntimeError):
    """Raised when an upstream cluster endpoint violates SSRF or TLS policy."""


def _scrub(text: str, secrets_to_hide: list[str]) -> str:
    out = text
    for sec in secrets_to_hide:
        if sec:
            out = out.replace(sec, REDACTED_MARKER)
    return out


def _audit(
    *,
    allowed: bool,
    context: str,
    access: str,
    method: str,
    path: str,
    reason: str,
) -> None:
    record = {
        "event": "kube_proxy",
        "allowed": allowed,
        "context": context,
        "access": access,
        "method": method,
        "path": path,
        "reason": reason,
    }
    sys.stderr.write(json.dumps(record, separators=(",", ":")) + "\n")
    sys.stderr.flush()


def kube_glob_match_ci(pattern: str, text: str) -> bool:
    """Iterative ASCII case-insensitive `*`/`?` glob matcher with O(N*M) bounds."""
    p = pattern.lower()
    t = text.lower()
    pi = 0
    ti = 0
    star_pi = -1
    star_ti = 0
    while ti < len(t):
        if pi < len(p) and (p[pi] == "?" or p[pi] == t[ti]):
            pi += 1
            ti += 1
        elif pi < len(p) and p[pi] == "*":
            star_pi = pi
            star_ti = ti
            pi += 1
        elif star_pi != -1:
            pi = star_pi + 1
            star_ti += 1
            ti = star_ti
        else:
            return False
    while pi < len(p) and p[pi] == "*":
        pi += 1
    return pi == len(p)


def _normalize_mode(raw: Any) -> str:
    if isinstance(raw, str):
        low = raw.strip().lower()
        if low in MODE_SEVERITY:
            return low
    return MODE_DENY


def evaluate_context_access(policy: dict[str, Any], context_name: str) -> str:
    """Evaluate exact > most-restrictive-glob > default_access matching Rust policy logic."""
    if not policy.get("enabled", False) or not context_name:
        return MODE_DENY
    contexts = policy.get("contexts")
    if isinstance(contexts, dict):
        # Exact match (keys without wildcard characters) takes top precedence.
        if context_name in contexts and "*" not in context_name and "?" not in context_name:
            return _normalize_mode(contexts[context_name])
        best: str | None = None
        for pat, mode_raw in contexts.items():
            if not isinstance(pat, str) or ("*" not in pat and "?" not in pat):
                continue
            if kube_glob_match_ci(pat, context_name):
                mode = _normalize_mode(mode_raw)
                if best is None or MODE_SEVERITY[mode] > MODE_SEVERITY[best]:
                    best = mode
        if best is not None:
            return best
    return _normalize_mode(policy.get("default_access", MODE_DENY))


def _load_yaml_or_json(path: Path) -> dict[str, Any] | None:
    try:
        raw = path.read_text(encoding="utf-8")
    except OSError:
        return None
    if not raw.strip():
        return None
    try:
        parsed = json.loads(raw)
        return parsed if isinstance(parsed, dict) else None
    except ValueError:
        pass
    try:
        import yaml  # type: ignore[import-untyped]
    except ImportError:
        return None
    try:
        parsed = yaml.safe_load(raw)
    except yaml.YAMLError:
        return None
    return parsed if isinstance(parsed, dict) else None


def _resolve_kubeconfig_paths(explicit: str | None) -> list[Path]:
    raw = explicit if explicit is not None else os.environ.get("KUBECONFIG", "")
    if raw.strip():
        parts = [p for p in raw.split(os.pathsep) if p.strip()]
        return [Path(os.path.expanduser(p)) for p in parts]
    return [Path.home() / ".kube" / "config"]


def _parse_iso_expiry(raw: str | None) -> float | None:
    if not raw:
        return None
    text = raw.strip()
    if text.endswith("Z"):
        text = text[:-1] + "+00:00"
    try:
        dt = datetime.datetime.fromisoformat(text)
    except ValueError:
        return None
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=datetime.timezone.utc)
    return dt.timestamp()


def _check_upstream_ip_allowed(ip_obj: ipaddress.IPv4Address | ipaddress.IPv6Address) -> None:
    """Block link-local/metadata, multicast, and unspecified IPs; permit loopback and RFC1918."""
    if isinstance(ip_obj, ipaddress.IPv6Address) and ip_obj.ipv4_mapped is not None:
        ip_obj = ip_obj.ipv4_mapped
    if ip_obj.is_link_local or ip_obj.is_multicast or ip_obj.is_unspecified:
        raise UpstreamPolicyError(f"blocked forbidden upstream IP {ip_obj}")


def _validate_and_resolve_upstream(
    server_url: str,
) -> tuple[urllib.parse.SplitResult, str, int, list[tuple[Any, Any]]]:
    parsed = urllib.parse.urlsplit(server_url)
    scheme = parsed.scheme.lower()
    if scheme not in {"https", "http"}:
        raise UpstreamPolicyError(f"unsupported cluster server scheme: {scheme!r}")
    if parsed.username is not None or parsed.password is not None:
        raise UpstreamPolicyError("cluster server URL must not contain userinfo")
    host = parsed.hostname
    if not host:
        raise UpstreamPolicyError("cluster server URL missing hostname")
    try:
        port = parsed.port or (443 if scheme == "https" else 80)
    except ValueError as exc:
        raise UpstreamPolicyError(f"invalid cluster server port: {exc}") from exc
    if port < 1 or port > 65535:
        raise UpstreamPolicyError(f"cluster server port out of range: {port}")

    try:
        lit = ipaddress.ip_address(host)
    except ValueError:
        lit = None

    if lit is not None:
        _check_upstream_ip_allowed(lit)
        af = socket.AF_INET6 if isinstance(lit, ipaddress.IPv6Address) else socket.AF_INET
        return parsed, host, port, [(af, (str(lit), port))]

    try:
        infos = socket.getaddrinfo(host, port, type=socket.SOCK_STREAM)
    except OSError as exc:
        raise UpstreamPolicyError(f"DNS resolution failed for {host}: {exc}") from exc
    if not infos:
        raise UpstreamPolicyError(f"DNS returned no addresses for {host}")
    targets: list[tuple[Any, Any]] = []
    for info in infos:
        raw_ip = str(info[4][0]).split("%", 1)[0]
        ip_obj = ipaddress.ip_address(raw_ip)
        _check_upstream_ip_allowed(ip_obj)
        targets.append((info[0], info[4]))
    # Prefer IPv4 addresses first to avoid unreachable IPv6 timeouts on dual-stack hosts.
    targets.sort(key=lambda t: 0 if t[0] == socket.AF_INET else 1)
    return parsed, host, port, targets


def _resolve_relative(base_dir: Path, raw_path: str) -> Path:
    p = Path(os.path.expanduser(raw_path))
    return p if p.is_absolute() else base_dir / p


class _ExecCredCache:
    """In-memory host-side cache for kubeconfig `exec:` credential plugin results."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._entries: dict[str, tuple[float, dict[str, Any]]] = {}

    def get_or_exec(self, cache_key: str, exec_cfg: dict[str, Any], base_dir: Path) -> dict[str, Any]:
        now = time.time()
        with self._lock:
            cached = self._entries.get(cache_key)
            if cached and now < cached[0]:
                return cached[1]
        status = self._invoke_exec_plugin(exec_cfg, base_dir)
        exp = _parse_iso_expiry(status.get("expirationTimestamp"))
        valid_until = (exp - 30.0) if exp is not None else (time.time() + 60.0)
        with self._lock:
            self._entries[cache_key] = (valid_until, status)
        return status

    def _invoke_exec_plugin(self, exec_cfg: dict[str, Any], base_dir: Path) -> dict[str, Any]:
        command = str(exec_cfg.get("command") or "").strip()
        if not command:
            raise UpstreamPolicyError("kubeconfig exec credential plugin missing command")
        cmd_path = (
            str(_resolve_relative(base_dir, command))
            if (os.sep in command or command.startswith("."))
            else command
        )
        args = [str(a) for a in (exec_cfg.get("args") or [])]
        env: dict[str, str] = {}
        for key in ALLOWED_EXEC_ENV_KEYS:
            val = os.environ.get(key)
            if val is not None:
                env[key] = val
        for entry in exec_cfg.get("env") or []:
            if isinstance(entry, dict) and entry.get("name") and entry.get("value") is not None:
                env[str(entry["name"])] = str(entry["value"])
        try:
            res = subprocess.run(
                [cmd_path, *args],
                capture_output=True,
                text=True,
                timeout=EXEC_TIMEOUT_SECS,
                env=env,
                check=False,
            )
        except (OSError, subprocess.SubprocessError) as exc:
            raise UpstreamPolicyError(f"exec credential plugin failed: {exc}") from exc
        if res.returncode != 0:
            raise UpstreamPolicyError(
                f"exec credential plugin exited with status {res.returncode}"
            )
        try:
            payload = json.loads(res.stdout)
        except ValueError as exc:
            raise UpstreamPolicyError(f"exec credential plugin emitted invalid JSON: {exc}") from exc
        status = payload.get("status") if isinstance(payload, dict) else None
        if not isinstance(status, dict):
            raise UpstreamPolicyError("exec credential plugin response missing status object")
        return status


class _RuntimeState:
    """Stat-cached policy.json and merged host kubeconfig state."""

    def __init__(self, policy_path: Path, kubeconfig_explicit: str | None) -> None:
        self._policy_path = policy_path
        self._kubeconfig_explicit = kubeconfig_explicit
        self._lock = threading.Lock()
        self._policy_stamp: tuple[int, int] | None = None
        self._policy: dict[str, Any] = {"enabled": False, "default_access": MODE_DENY, "contexts": {}}
        self._kube_stamp: list[tuple[str, int, int]] | None = None
        self._clusters: dict[str, tuple[dict[str, Any], Path]] = {}
        self._contexts: dict[str, dict[str, Any]] = {}
        self._users: dict[str, tuple[dict[str, Any], Path]] = {}
        self.exec_cache = _ExecCredCache()

    def get_policy(self) -> dict[str, Any]:
        with self._lock:
            try:
                st = os.stat(self._policy_path)
                stamp = (st.st_mtime_ns, st.st_size)
            except OSError:
                self._policy_stamp = None
                self._policy = {"enabled": False, "default_access": MODE_DENY, "contexts": {}}
                return self._policy
            if stamp != self._policy_stamp:
                loaded = _load_yaml_or_json(self._policy_path)
                if loaded is None:
                    self._policy = {"enabled": False, "default_access": MODE_DENY, "contexts": {}}
                else:
                    self._policy = loaded
                self._policy_stamp = stamp
            return self._policy

    def lookup_context(
        self, context_name: str
    ) -> tuple[dict[str, Any], Path, dict[str, Any], Path] | None:
        self._maybe_reload_kubeconfig()
        with self._lock:
            ctx = self._contexts.get(context_name)
            if not ctx:
                return None
            cluster_name = str(ctx.get("cluster") or "")
            user_name = str(ctx.get("user") or "")
            cluster_entry = self._clusters.get(cluster_name)
            if not cluster_entry:
                return None
            user_entry = self._users.get(user_name) or ({}, Path("."))
            return cluster_entry[0], cluster_entry[1], user_entry[0], user_entry[1]

    def _maybe_reload_kubeconfig(self) -> None:
        paths = _resolve_kubeconfig_paths(self._kubeconfig_explicit)
        cur_stamp: list[tuple[str, int, int]] = []
        for p in paths:
            try:
                st = os.stat(p)
                cur_stamp.append((str(p), st.st_mtime_ns, st.st_size))
            except OSError:
                cur_stamp.append((str(p), -1, -1))
        with self._lock:
            if cur_stamp == self._kube_stamp:
                return
            clusters: dict[str, tuple[dict[str, Any], Path]] = {}
            contexts: dict[str, dict[str, Any]] = {}
            users: dict[str, tuple[dict[str, Any], Path]] = {}
            for p in paths:
                if not p.is_file():
                    continue
                doc = _load_yaml_or_json(p)
                if not doc:
                    continue
                base_dir = p.parent
                for item in doc.get("clusters") or []:
                    if isinstance(item, dict) and isinstance(item.get("name"), str):
                        c_data = item.get("cluster")
                        if item["name"] not in clusters and isinstance(c_data, dict):
                            clusters[item["name"]] = (c_data, base_dir)
                for item in doc.get("contexts") or []:
                    if isinstance(item, dict) and isinstance(item.get("name"), str):
                        cx_data = item.get("context")
                        if item["name"] not in contexts and isinstance(cx_data, dict):
                            contexts[item["name"]] = cx_data
                for item in doc.get("users") or []:
                    if isinstance(item, dict) and isinstance(item.get("name"), str):
                        u_data = item.get("user")
                        if item["name"] not in users and isinstance(u_data, dict):
                            users[item["name"]] = (u_data, base_dir)
            self._clusters = clusters
            self._contexts = contexts
            self._users = users
            self._kube_stamp = cur_stamp


def _write_k8s_status(conn: socket.socket, code: int, reason_text: str, message: str) -> None:
    payload = json.dumps(
        {
            "kind": "Status",
            "apiVersion": "v1",
            "metadata": {},
            "status": "Failure",
            "message": message,
            "reason": reason_text,
            "code": code,
        }
    ).encode()
    http_reason = {
        400: "Bad Request",
        403: "Forbidden",
        404: "Not Found",
        502: "Bad Gateway",
    }.get(code, "Error")
    head = (
        f"HTTP/1.1 {code} {http_reason}\r\n"
        "Content-Type: application/json\r\n"
        f"Content-Length: {len(payload)}\r\n"
        "Connection: close\r\n\r\n"
    ).encode("ascii")
    try:
        conn.sendall(head + payload)
    except OSError:
        return


def _read_http_head(conn: socket.socket) -> tuple[bytes, bytes]:
    buf = bytearray()
    while True:
        idx = buf.find(b"\r\n\r\n")
        if idx != -1:
            return bytes(buf[:idx]), bytes(buf[idx + 4 :])
        if len(buf) >= MAX_HEADER_BYTES:
            raise ProxyProtocolError("request header block too large")
        chunk = conn.recv(4096)
        if not chunk:
            raise ProxyProtocolError("eof before request headers complete")
        buf.extend(chunk)


def _parse_request_head(
    raw_head: bytes,
) -> tuple[str, str, str, list[tuple[str, str]], int | None, bool]:
    try:
        text = raw_head.decode("latin-1")
    except UnicodeDecodeError as exc:
        raise ProxyProtocolError(f"invalid header encoding: {exc}") from exc
    lines = text.split("\r\n")
    if not lines:
        raise ProxyProtocolError("empty request")
    parts = lines[0].split(" ")
    if len(parts) != 3:
        raise ProxyProtocolError("malformed HTTP request line")
    method, target, version = parts
    if not method or not target or not version.startswith("HTTP/1."):
        raise ProxyProtocolError("unsupported HTTP request line")
    if any(ord(c) < 0x20 or ord(c) == 0x7F for c in method + target):
        raise ProxyProtocolError("control bytes in request line")
    if len(lines) - 1 > MAX_HEADERS:
        raise ProxyProtocolError("too many request headers")

    headers: list[tuple[str, str]] = []
    content_lengths: list[int] = []
    has_transfer_encoding = False
    for line in lines[1:]:
        if ":" not in line:
            raise ProxyProtocolError("malformed header line")
        name, val = line.split(":", 1)
        name = name.strip()
        val = val.strip()
        if not name or any(ch in name for ch in " \t\r\n"):
            raise ProxyProtocolError("invalid header name")
        low = name.lower()
        if low == "content-length":
            try:
                cl = int(val)
            except ValueError as exc:
                raise ProxyProtocolError("invalid Content-Length") from exc
            if cl < 0:
                raise ProxyProtocolError("negative Content-Length")
            content_lengths.append(cl)
        elif low == "transfer-encoding":
            has_transfer_encoding = True
        headers.append((name, val))

    if has_transfer_encoding and content_lengths:
        raise ProxyProtocolError("conflicting Transfer-Encoding and Content-Length")
    if len(set(content_lengths)) > 1:
        raise ProxyProtocolError("conflicting duplicate Content-Length headers")
    content_length = content_lengths[0] if content_lengths else None
    return method.upper(), target, version, headers, content_length, has_transfer_encoding


def _has_traversal_segment(path: str) -> bool:
    for candidate in (path, urllib.parse.unquote(path)):
        if "\x00" in candidate or "\r" in candidate or "\n" in candidate:
            return True
        for seg in candidate.split("/"):
            if seg == "..":
                return True
    return False


def _split_ctx_target(target: str) -> tuple[str, str, str]:
    parsed = urllib.parse.urlsplit(target)
    raw_path = parsed.path or "/"
    if not raw_path.startswith("/ctx/"):
        raise ProxyProtocolError("request path must begin with /ctx/<context>")
    after_prefix = raw_path[len("/ctx/") :]
    if "/" in after_prefix:
        enc_ctx, rest = after_prefix.split("/", 1)
        rest_path = "/" + rest
    else:
        enc_ctx = after_prefix
        rest_path = "/"
    context = urllib.parse.unquote(enc_ctx)
    if not context or "\x00" in context or "\r" in context or "\n" in context:
        raise ProxyProtocolError("invalid context identifier in request path")
    if _has_traversal_segment(rest_path):
        raise ProxyProtocolError("path traversal segment rejected")
    return context, rest_path, parsed.query


def _check_readonly_request(
    method: str,
    headers: list[tuple[str, str]],
    rest_path: str,
    deny_secrets: bool,
) -> str | None:
    if method not in READ_ONLY_ALLOWED_METHODS:
        return "readonly_method_denied"
    for name, val in headers:
        low = name.lower()
        if low == "upgrade":
            return "readonly_upgrade_denied"
        if low == "connection" and "upgrade" in [tok.strip().lower() for tok in val.split(",")]:
            return "readonly_upgrade_denied"
    norm_path = urllib.parse.unquote(rest_path).rstrip("/").lower()
    if "/proxy/" in (norm_path + "/"):
        return "readonly_subresource_denied"
    for suffix in READ_ONLY_BLOCKED_SUFFIXES:
        if norm_path.endswith(suffix):
            return "readonly_subresource_denied"
    if deny_secrets:
        segments = [seg for seg in norm_path.split("/") if seg]
        if "secrets" in segments:
            return "readonly_secrets_denied"
    return None


def _is_upgrade_requested(headers: list[tuple[str, str]]) -> bool:
    for name, val in headers:
        low = name.lower()
        if low == "upgrade" and val.strip():
            return True
    return False


def _write_temp_0600(data: bytes) -> str:
    fd, tmp_path = tempfile.mkstemp(prefix="gshell-kube-pem-")
    try:
        os.chmod(tmp_path, 0o600)
        with os.fdopen(fd, "wb") as fh:
            fh.write(data)
    except Exception:
        try:
            os.unlink(tmp_path)
        except OSError:
            pass
        raise
    return tmp_path


def _decode_b64_or_read(
    mapping: dict[str, Any],
    base_dir: Path,
    data_key: str,
    file_key: str,
) -> bytes | None:
    raw_b64 = mapping.get(data_key)
    if isinstance(raw_b64, str) and raw_b64.strip():
        return base64.b64decode(raw_b64.strip())
    raw_file = mapping.get(file_key)
    if isinstance(raw_file, str) and raw_file.strip():
        p = _resolve_relative(base_dir, raw_file.strip())
        if p.is_file():
            return p.read_bytes()
    return None


def _prepare_tls_and_auth(
    context_name: str,
    cluster: dict[str, Any],
    cluster_dir: Path,
    user: dict[str, Any],
    user_dir: Path,
    exec_cache: _ExecCredCache,
) -> tuple[ssl.SSLContext | None, str | None, list[str]]:
    secrets_to_hide: list[str] = []
    auth_header: str | None = None
    cert_bytes = _decode_b64_or_read(
        user, user_dir, "client-certificate-data", "client-certificate"
    )
    key_bytes = _decode_b64_or_read(user, user_dir, "client-key-data", "client-key")

    tok = user.get("token")
    if isinstance(tok, str) and tok.strip():
        t = tok.strip()
        secrets_to_hide.append(t)
        auth_header = f"Bearer {t}"
    elif isinstance(user.get("tokenFile"), str) and user["tokenFile"].strip():
        tf = _resolve_relative(user_dir, user["tokenFile"].strip())
        if tf.is_file():
            t = tf.read_text(encoding="utf-8").strip()
            if t:
                secrets_to_hide.append(t)
                auth_header = f"Bearer {t}"
    elif isinstance(user.get("username"), str) and isinstance(user.get("password"), str):
        pw = user["password"]
        secrets_to_hide.append(pw)
        raw_pair = f"{user['username']}:{pw}".encode()
        auth_header = "Basic " + base64.b64encode(raw_pair).decode("ascii")
    elif isinstance(user.get("exec"), dict):
        exec_cfg = user["exec"]
        cache_key = f"{context_name}:{json.dumps(exec_cfg, sort_keys=True)}"
        status = exec_cache.get_or_exec(cache_key, exec_cfg, user_dir)
        etok = status.get("token")
        if isinstance(etok, str) and etok.strip():
            t = etok.strip()
            secrets_to_hide.append(t)
            auth_header = f"Bearer {t}"
        ecert = status.get("clientCertificateData")
        ekey = status.get("clientKeyData")
        if isinstance(ecert, str) and ecert.strip() and isinstance(ekey, str) and ekey.strip():
            cert_bytes = ecert.encode("utf-8")
            key_bytes = ekey.encode("utf-8")

    server_url = str(cluster.get("server") or "").strip()
    if not server_url.lower().startswith("https://"):
        return None, auth_header, secrets_to_hide

    insecure = bool(cluster.get("insecure-skip-tls-verify", False))
    ca_bytes = _decode_b64_or_read(
        cluster, cluster_dir, "certificate-authority-data", "certificate-authority"
    )
    if insecure:
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        ctx.check_hostname = False
        ctx.verify_mode = ssl.CERT_NONE
    elif ca_bytes is not None:
        ctx = ssl.create_default_context(cadata=ca_bytes.decode("utf-8"))
    else:
        ctx = ssl.create_default_context()
    ctx.minimum_version = ssl.TLSVersion.TLSv1_2

    if cert_bytes is not None and key_bytes is not None:
        cert_tmp = _write_temp_0600(cert_bytes)
        key_tmp = _write_temp_0600(key_bytes)
        try:
            ctx.load_cert_chain(certfile=cert_tmp, keyfile=key_tmp)
        finally:
            for tmp in (cert_tmp, key_tmp):
                try:
                    os.unlink(tmp)
                except OSError:
                    pass
    return ctx, auth_header, secrets_to_hide


def _forward_request_body(
    client_sock: socket.socket,
    upstream_sock: socket.socket,
    initial_body: bytes,
    content_length: int | None,
    chunked: bool,
) -> None:
    if chunked:
        buf = bytearray(initial_body)
        while True:
            idx = buf.find(b"\r\n")
            if idx == -1:
                more = client_sock.recv(STREAM_CHUNK)
                if not more:
                    break
                buf.extend(more)
                continue
            size_line = bytes(buf[:idx])
            size_token = size_line.split(b";", 1)[0].strip()
            chunk_size = int(size_token, 16)
            needed = idx + 2 + chunk_size + 2
            while len(buf) < needed:
                more = client_sock.recv(STREAM_CHUNK)
                if not more:
                    raise ProxyProtocolError("truncated chunked request body")
                buf.extend(more)
            upstream_sock.sendall(bytes(buf[:needed]))
            del buf[:needed]
            if chunk_size == 0:
                break
        return

    if content_length is not None and content_length > 0:
        sent = 0
        if initial_body:
            take = min(len(initial_body), content_length)
            upstream_sock.sendall(initial_body[:take])
            sent += take
        while sent < content_length:
            more = client_sock.recv(min(STREAM_CHUNK, content_length - sent))
            if not more:
                raise ProxyProtocolError("truncated request body")
            upstream_sock.sendall(more)
            sent += len(more)


def _read_upstream_head(upstream_sock: socket.socket) -> tuple[bytes, bytes]:
    buf = bytearray()
    while True:
        idx = buf.find(b"\r\n\r\n")
        if idx != -1:
            return bytes(buf[:idx]), bytes(buf[idx + 4 :])
        if len(buf) >= MAX_HEADER_BYTES:
            raise UpstreamPolicyError("upstream response headers too large")
        chunk = upstream_sock.recv(4096)
        if not chunk:
            raise UpstreamPolicyError("upstream closed connection before headers")
        buf.extend(chunk)


def _relay_duplex(client_sock: socket.socket, upstream_sock: socket.socket) -> None:
    """Bidirectional raw byte relay for HTTP 101 upgrades (`exec`/`port-forward`/`attach`)."""
    sockets = [client_sock, upstream_sock]
    while True:
        readable, _, errored = select.select(sockets, [], sockets, 60.0)
        if errored:
            break
        if not readable:
            continue
        for src in readable:
            dst = upstream_sock if src is client_sock else client_sock
            try:
                data = src.recv(STREAM_CHUNK)
            except OSError:
                return
            if not data:
                try:
                    dst.shutdown(socket.SHUT_WR)
                except OSError:
                    pass
                return
            try:
                dst.sendall(data)
            except OSError:
                return


def _stream_upstream_response(
    client_sock: socket.socket,
    upstream_sock: socket.socket,
    initial_body: bytes,
    raw_head: bytes,
) -> None:
    lines = raw_head.decode("latin-1").split("\r\n")
    status_parts = lines[0].split(" ", 2)
    status_code = int(status_parts[1]) if len(status_parts) >= 2 and status_parts[1].isdigit() else 502
    client_sock.sendall(raw_head + b"\r\n\r\n")
    if initial_body:
        client_sock.sendall(initial_body)
    if status_code == 101:
        _relay_duplex(client_sock, upstream_sock)
        return
    if status_code in {204, 304} or (100 <= status_code < 200):
        return
    while True:
        try:
            data = upstream_sock.recv(STREAM_CHUNK)
        except OSError:
            break
        if not data:
            break
        try:
            client_sock.sendall(data)
        except OSError:
            break


def _handle_connection(conn: socket.socket, state: _RuntimeState) -> None:
    context = ""
    access = MODE_DENY
    method = ""
    audit_path = ""
    secrets_to_hide: list[str] = []
    upstream_sock: socket.socket | None = None
    try:
        conn.settimeout(30.0)
        raw_head, leftover = _read_http_head(conn)
        method, target, version, headers, content_length, chunked = _parse_request_head(raw_head)
        context, rest_path, query = _split_ctx_target(target)
        audit_path = rest_path

        policy = state.get_policy()
        access = evaluate_context_access(policy, context)
        if access == MODE_DENY:
            _audit(
                allowed=False,
                context=context,
                access=access,
                method=method,
                path=audit_path,
                reason="context_denied",
            )
            _write_k8s_status(
                conn,
                403,
                "Forbidden",
                f"gshell kube-proxy: context '{context}' is denied by policy",
            )
            return

        if access == MODE_READ_ONLY:
            ro_reason = _check_readonly_request(
                method,
                headers,
                rest_path,
                bool(policy.get("deny_secrets_on_readonly", False)),
            )
            if ro_reason is not None:
                _audit(
                    allowed=False,
                    context=context,
                    access=access,
                    method=method,
                    path=audit_path,
                    reason=ro_reason,
                )
                _write_k8s_status(
                    conn,
                    403,
                    "Forbidden",
                    f"gshell kube-proxy: context '{context}' is read_only ({ro_reason})",
                )
                return

        entry = state.lookup_context(context)
        if entry is None:
            _audit(
                allowed=False,
                context=context,
                access=access,
                method=method,
                path=audit_path,
                reason="context_not_found",
            )
            _write_k8s_status(
                conn,
                404,
                "NotFound",
                f"gshell kube-proxy: context '{context}' not found in host kubeconfig",
            )
            return

        cluster, cluster_dir, user, user_dir = entry
        server_url = str(cluster.get("server") or "").strip()
        parsed_srv, srv_host, srv_port, targets = _validate_and_resolve_upstream(server_url)
        ssl_ctx, auth_header, secrets_to_hide = _prepare_tls_and_auth(
            context, cluster, cluster_dir, user, user_dir, state.exec_cache
        )

        raw_sock: socket.socket | None = None
        last_exc: Exception | None = None
        for af, sa in targets:
            cand: socket.socket | None = None
            try:
                cand = socket.socket(af, socket.SOCK_STREAM)
                cand.settimeout(CONNECT_TIMEOUT_SECS)
                cand.connect(sa)
                raw_sock = cand
                break
            except OSError as exc:
                last_exc = exc
                if cand is not None:
                    cand.close()
        if raw_sock is None:
            raise UpstreamPolicyError(f"failed connecting to cluster API {srv_host}:{srv_port}: {last_exc}")

        if ssl_ctx is not None:
            upstream_sock = ssl_ctx.wrap_socket(raw_sock, server_hostname=srv_host)
        else:
            upstream_sock = raw_sock

        base_path = parsed_srv.path.rstrip("/")
        upstream_path = f"{base_path}{rest_path}" if base_path else rest_path
        if query:
            upstream_path = f"{upstream_path}?{query}"

        upgrade_req = _is_upgrade_requested(headers)
        default_port = 443 if parsed_srv.scheme.lower() == "https" else 80
        host_hdr = srv_host if srv_port == default_port else f"{srv_host}:{srv_port}"
        if ":" in srv_host and not srv_host.startswith("["):
            host_hdr = f"[{srv_host}]" if srv_port == default_port else f"[{srv_host}]:{srv_port}"

        out_headers: list[tuple[str, str]] = [("Host", host_hdr)]
        for name, val in headers:
            low = name.lower()
            if (
                low in STRIP_CLIENT_HEADERS
                or low.startswith("impersonate-extra-")
                or low == "host"
            ):
                continue
            if low == "connection" and not upgrade_req:
                continue
            out_headers.append((name, val))
        if not upgrade_req:
            out_headers.append(("Connection", "close"))
        if auth_header:
            out_headers.append(("Authorization", auth_header))

        req_lines = [f"{method} {upstream_path} {version}"]
        for name, val in out_headers:
            req_lines.append(f"{name}: {val}")
        upstream_sock.sendall(("\r\n".join(req_lines) + "\r\n\r\n").encode("latin-1"))

        _forward_request_body(conn, upstream_sock, leftover, content_length, chunked)
        # Allow long-lived watch / logs -f / exec streams once headers are sent.
        upstream_sock.settimeout(None)
        conn.settimeout(None)
        resp_head, resp_leftover = _read_upstream_head(upstream_sock)

        _audit(
            allowed=True,
            context=context,
            access=access,
            method=method,
            path=audit_path,
            reason="allowed",
        )
        _stream_upstream_response(conn, upstream_sock, resp_leftover, resp_head)
    except ProxyProtocolError as exc:
        _audit(
            allowed=False,
            context=context,
            access=access,
            method=method,
            path=audit_path,
            reason="bad_request",
        )
        _write_k8s_status(conn, 400, "BadRequest", _scrub(str(exc), secrets_to_hide))
    except UpstreamPolicyError as exc:
        msg = _scrub(str(exc), secrets_to_hide)
        _audit(
            allowed=False,
            context=context,
            access=access,
            method=method,
            path=audit_path,
            reason="upstream_error",
        )
        _write_k8s_status(conn, 502, "BadGateway", f"gshell kube-proxy: {msg}")
    except (OSError, ssl.SSLError, ValueError) as exc:
        msg = _scrub(str(exc), secrets_to_hide)
        _audit(
            allowed=False,
            context=context,
            access=access,
            method=method,
            path=audit_path,
            reason="proxy_error",
        )
        _write_k8s_status(conn, 502, "BadGateway", f"gshell kube-proxy: {msg}")
    finally:
        if upstream_sock is not None:
            try:
                upstream_sock.close()
            except OSError:
                pass
        try:
            conn.close()
        except OSError:
            pass


def _verify_peer_same_uid(conn: socket.socket) -> bool:
    if not hasattr(socket, "SO_PEERCRED"):
        return True
    try:
        cred = conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i"))
        _pid, uid, _gid = struct.unpack("3i", cred)
        return uid == os.getuid()
    except OSError:
        return False


def _prepare_listen_socket(uds_path: Path) -> socket.socket:
    parent = uds_path.parent
    parent.mkdir(parents=True, exist_ok=True)
    os.chmod(parent, 0o700)
    st = os.lstat(parent)
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISDIR(st.st_mode) or st.st_uid != os.getuid():
        raise RuntimeError(f"insecure socket directory {parent}")
    if os.path.lexists(uds_path):
        os.unlink(uds_path)
    srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    srv.bind(str(uds_path))
    os.chmod(uds_path, 0o600)
    srv.listen(64)
    srv.settimeout(0.5)
    return srv


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="gshell host-side Kubernetes API proxy")
    parser.add_argument("--listen-uds", required=True, help="Host-only 0600 UDS listen path")
    parser.add_argument("--policy-file", required=True, help="Path to dynamic policy.json")
    parser.add_argument("--kubeconfig", default=None, help="Optional colon-separated KUBECONFIG")
    parser.add_argument("--max-concurrent", type=int, default=32, help="Max concurrent requests")
    args = parser.parse_args(argv)

    uds_path = Path(args.listen_uds)
    policy_path = Path(args.policy_file)
    max_conc = max(1, int(args.max_concurrent))
    sem = threading.BoundedSemaphore(max_conc)
    stop_event = threading.Event()

    def _on_signal(_signum: int, _frame: object) -> None:
        stop_event.set()

    signal.signal(signal.SIGINT, _on_signal)
    signal.signal(signal.SIGTERM, _on_signal)

    state = _RuntimeState(policy_path, args.kubeconfig)
    srv = _prepare_listen_socket(uds_path)
    try:
        while not stop_event.is_set():
            try:
                conn, _addr = srv.accept()
            except TimeoutError:
                continue
            except OSError:
                break
            if not _verify_peer_same_uid(conn):
                conn.close()
                continue
            if not sem.acquire(blocking=False):
                _write_k8s_status(conn, 502, "BadGateway", "gshell kube-proxy: max concurrency reached")
                conn.close()
                continue

            def _worker(c: socket.socket) -> None:
                try:
                    _handle_connection(c, state)
                finally:
                    sem.release()

            t = threading.Thread(target=_worker, args=(conn,), daemon=True)
            t.start()
    finally:
        srv.close()
        try:
            if os.path.lexists(uds_path):
                os.unlink(uds_path)
        except OSError:
            pass
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
