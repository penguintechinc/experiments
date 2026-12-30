"""Stdlib unittest suite for kube/kube_proxy.py."""

from __future__ import annotations

import http.server
import importlib.util
import json
import os
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from typing import Any, Self

PROXY_PATH = Path(__file__).resolve().parent.parent / "kube_proxy.py"
_SPEC = importlib.util.spec_from_file_location("kube_proxy", PROXY_PATH)
assert _SPEC is not None and _SPEC.loader is not None
kp = importlib.util.module_from_spec(_SPEC)
sys.modules["kube_proxy"] = kp
_SPEC.loader.exec_module(kp)


class _MockK8sServer:
    """Loopback HTTP mock Kubernetes API supporting streaming and 101 upgrades."""

    def __init__(self) -> None:
        self.calls: list[dict[str, Any]] = []
        parent = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt: str, *args: object) -> None:
                return

            def _record(self, method: str) -> None:
                hdrs = {k.lower(): v for k, v in self.headers.items()}
                parent.calls.append({"method": method, "path": self.path, "headers": hdrs})

            def do_GET(self) -> None:
                self._record("GET")
                if self.headers.get("Upgrade", "").lower() == "echo":
                    resp = (
                        b"HTTP/1.1 101 Switching Protocols\r\n"
                        b"Upgrade: echo\r\n"
                        b"Connection: Upgrade\r\n\r\n"
                    )
                    self.connection.sendall(resp)
                    data = self.connection.recv(1024)
                    if data:
                        self.connection.sendall(b"ECHO:" + data)
                    self.close_connection = True
                    return
                if self.path.startswith("/api/v1/watch"):
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Transfer-Encoding", "chunked")
                    self.end_headers()
                    for chunk in (b'{"ev":1}\n', b'{"ev":2}\n'):
                        self.wfile.write(f"{len(chunk):x}\r\n".encode("ascii") + chunk + b"\r\n")
                        self.wfile.flush()
                    self.wfile.write(b"0\r\n\r\n")
                    self.wfile.flush()
                    self.close_connection = True
                    return
                body = json.dumps({"ok": True, "path": self.path}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)
                self.close_connection = True

            def do_POST(self) -> None:
                self._record("POST")
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length) if length > 0 else b""
                body = json.dumps({"posted": raw.decode("utf-8", errors="replace")}).encode()
                self.send_response(201)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)
                self.close_connection = True

            def do_DELETE(self) -> None:
                self._record("DELETE")
                body = json.dumps({"deleted": True}).encode()
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(body)
                self.close_connection = True

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self._server.server_address[1]
        self.url = f"http://127.0.0.1:{self.port}"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    def __enter__(self) -> Self:
        self._thread.start()
        return self

    def __exit__(self, *args: object) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=2.0)


def _uds_request(uds_path: Path, raw_req: bytes) -> bytes:
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
        s.settimeout(5.0)
        s.connect(str(uds_path))
        s.sendall(raw_req)
        chunks: list[bytes] = []
        while True:
            data = s.recv(4096)
            if not data:
                break
            chunks.append(data)
        return b"".join(chunks)


def _wait_for_uds(uds_path: Path, timeout: float = 5.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if uds_path.exists():
            return
        time.sleep(0.05)
    raise AssertionError(f"timed out waiting for UDS {uds_path}")


class KubeProxyTestCase(unittest.TestCase):
    """Tests policy enforcement, streaming, 101 upgrades, exec auth, and live reload."""

    def test_evaluate_context_precedence(self) -> None:
        pol = {
            "enabled": True,
            "default_access": "deny",
            "contexts": {
                "dal2alpha": "read_write",
                "*alpha*": "read_write",
                "*prod*": "deny",
                "*gamma*": "read_only",
                "exact-prod": "read_only",
            },
        }
        self.assertEqual(kp.evaluate_context_access(pol, "dal2alpha"), "read_write")
        self.assertEqual(kp.evaluate_context_access(pol, "MY-PROD-ALPHA"), "deny")
        self.assertEqual(kp.evaluate_context_access(pol, "exact-prod"), "read_only")
        self.assertEqual(kp.evaluate_context_access(pol, "ric1gamma"), "read_only")
        self.assertEqual(kp.evaluate_context_access(pol, "other"), "deny")
        self.assertEqual(kp.evaluate_context_access({"enabled": False}, "dal2alpha"), "deny")

    def test_proxy_end_to_end_access_upgrade_exec_reload_and_hardening(self) -> None:
        with _MockK8sServer() as srv, tempfile.TemporaryDirectory() as td:
            root = Path(td)
            internal = root / "internal"
            internal.mkdir(mode=0o700)
            uds = internal / "worker.sock"
            policy_path = internal / "policy.json"
            kubeconfig = root / "kubeconfig.json"
            exec_count_file = root / "exec-count.txt"
            exec_script = root / "fake-cred.py"
            exec_script.write_text(
                "#!/usr/bin/env python3\n"
                "import json, sys\n"
                f"p = {str(exec_count_file)!r}\n"
                "n = int(open(p).read()) if __import__('os').path.exists(p) else 0\n"
                "open(p, 'w').write(str(n + 1))\n"
                "print(json.dumps({'apiVersion':'client.authentication.k8s.io/v1',"
                "'kind':'ExecCredential','status':{'token':'exec-tok-secret'}}))\n",
                encoding="utf-8",
            )
            exec_script.chmod(stat.S_IRWXU)

            policy_doc = {
                "enabled": True,
                "default_access": "deny",
                "deny_secrets_on_readonly": True,
                "contexts": {
                    "dal2alpha": "read_write",
                    "ric1gamma": "read_only",
                    "prod-main": "deny",
                },
            }
            policy_path.write_text(json.dumps(policy_doc), encoding="utf-8")

            kube_doc = {
                "apiVersion": "v1",
                "kind": "Config",
                "current-context": "dal2alpha",
                "clusters": [
                    {"name": "c-alpha", "cluster": {"server": srv.url}},
                    {"name": "c-gamma", "cluster": {"server": srv.url}},
                    {"name": "c-prod", "cluster": {"server": srv.url}},
                    {"name": "c-meta", "cluster": {"server": "http://169.254.169.254:80"}},
                ],
                "users": [
                    {"name": "u-exec", "user": {"exec": {"command": str(exec_script)}}},
                    {"name": "u-tok", "user": {"token": "static-tok-secret"}},
                ],
                "contexts": [
                    {"name": "dal2alpha", "context": {"cluster": "c-alpha", "user": "u-exec"}},
                    {"name": "ric1gamma", "context": {"cluster": "c-gamma", "user": "u-tok"}},
                    {"name": "prod-main", "context": {"cluster": "c-prod", "user": "u-tok"}},
                ],
            }
            kubeconfig.write_text(json.dumps(kube_doc), encoding="utf-8")

            proc = subprocess.Popen(
                [
                    sys.executable,
                    str(PROXY_PATH),
                    "--listen-uds",
                    str(uds),
                    "--policy-file",
                    str(policy_path),
                    "--kubeconfig",
                    str(kubeconfig),
                ],
                stderr=subprocess.PIPE,
                stdout=subprocess.PIPE,
                text=True,
            )
            try:
                _wait_for_uds(uds)

                # 1. read_write GET strips spoofed Authorization/Impersonate-* and injects exec token.
                r1 = _uds_request(
                    uds,
                    b"GET /ctx/dal2alpha/api/v1/pods HTTP/1.1\r\n"
                    b"Host: 127.0.0.1\r\n"
                    b"Authorization: Bearer spoofed\r\n"
                    b"Impersonate-User: admin\r\n"
                    b"Impersonate-Extra-Role: super\r\n\r\n",
                )
                self.assertIn(b"200 OK", r1)
                hdrs = srv.calls[-1]["headers"]
                self.assertEqual(hdrs.get("authorization"), "Bearer exec-tok-secret")
                self.assertNotIn("impersonate-user", hdrs)
                self.assertNotIn("impersonate-extra-role", hdrs)

                # 2. Second request reuses cached exec token.
                r2 = _uds_request(
                    uds,
                    b"POST /ctx/dal2alpha/api/v1/pods HTTP/1.1\r\n"
                    b"Host: 127.0.0.1\r\nContent-Length: 5\r\n\r\nhello",
                )
                self.assertIn(b"201 Created", r2)
                self.assertIn(b'"posted": "hello"', r2)
                self.assertEqual(exec_count_file.read_text(encoding="utf-8"), "1")

                # 3. Chunked watch streaming.
                r_watch = _uds_request(
                    uds,
                    b"GET /ctx/dal2alpha/api/v1/watch HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
                )
                self.assertIn(b'{"ev":1}', r_watch)
                self.assertIn(b'{"ev":2}', r_watch)

                # 4. HTTP 101 Switching Protocols bidirectional relay on read_write.
                with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as s:
                    s.settimeout(5.0)
                    s.connect(str(uds))
                    s.sendall(
                        b"GET /ctx/dal2alpha/api/v1/pods/p/exec HTTP/1.1\r\n"
                        b"Host: 127.0.0.1\r\nConnection: Upgrade\r\nUpgrade: echo\r\n\r\n"
                    )
                    head = s.recv(4096)
                    self.assertIn(b"101 Switching Protocols", head)
                    s.sendall(b"ping-101")
                    echoed = s.recv(4096)
                    self.assertEqual(echoed, b"ECHO:ping-101")

                # 5. read_only allows GET pods, blocks POST, DELETE, Upgrade, /exec, /proxy, /secrets.
                r_ro_ok = _uds_request(
                    uds,
                    b"GET /ctx/ric1gamma/api/v1/pods HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
                )
                self.assertIn(b"200 OK", r_ro_ok)
                for req, reason_tag in (
                    (b"POST /ctx/ric1gamma/api/v1/pods HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n", b"readonly_method_denied"),
                    (b"DELETE /ctx/ric1gamma/api/v1/pods/a HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n", b"readonly_method_denied"),
                    (b"GET /ctx/ric1gamma/api/v1/pods/a/exec HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: Upgrade\r\nUpgrade: SPDY/3.1\r\n\r\n", b"readonly_upgrade_denied"),
                    (b"GET /ctx/ric1gamma/api/v1/pods/a/exec HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n", b"readonly_subresource_denied"),
                    (b"GET /ctx/ric1gamma/api/v1/services/s/proxy/foo HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n", b"readonly_subresource_denied"),
                    (b"GET /ctx/ric1gamma/api/v1/namespaces/ns/secrets HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n", b"readonly_secrets_denied"),
                ):
                    resp = _uds_request(uds, req)
                    self.assertIn(b"403 Forbidden", resp)
                    self.assertIn(b'"kind": "Status"', resp)
                    self.assertIn(reason_tag, resp)

                # 6. deny context, traversal, and conflicting framing rejected.
                r_deny = _uds_request(
                    uds,
                    b"GET /ctx/prod-main/api/v1/pods HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
                )
                self.assertIn(b"403 Forbidden", r_deny)
                r_trav = _uds_request(
                    uds,
                    b"GET /ctx/dal2alpha/api/v1/%2e%2e/secrets HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
                )
                self.assertIn(b"400 Bad Request", r_trav)
                r_smuggle = _uds_request(
                    uds,
                    b"POST /ctx/dal2alpha/api/v1/pods HTTP/1.1\r\n"
                    b"Host: 127.0.0.1\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n",
                )
                self.assertIn(b"400 Bad Request", r_smuggle)

                # 7. Live policy.json reload switches ric1gamma from read_only -> deny without restart.
                policy_doc["contexts"]["ric1gamma"] = "deny"
                policy_tmp = internal / "policy.json.tmp"
                policy_tmp.write_text(json.dumps(policy_doc), encoding="utf-8")
                os.replace(policy_tmp, policy_path)
                # Ensure mtime changes on coarse filesystems.
                os.utime(policy_path, (time.time() + 2, time.time() + 2))
                r_reloaded = _uds_request(
                    uds,
                    b"GET /ctx/ric1gamma/api/v1/pods HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
                )
                self.assertIn(b"403 Forbidden", r_reloaded)
                self.assertIn(b"denied by policy", r_reloaded)
            finally:
                proc.terminate()
                _stdout, stderr = proc.communicate(timeout=5)
            # Audit log must never contain raw tokens.
            self.assertNotIn("exec-tok-secret", stderr)
            self.assertNotIn("static-tok-secret", stderr)
            self.assertIn('"event":"kube_proxy"', stderr)

    def test_scrub_redacts_secrets_and_blocks_metadata_ip(self) -> None:
        self.assertEqual(kp._scrub("oops secret123", ["secret123"]), f"oops {kp.REDACTED_MARKER}")
        with self.assertRaises(kp.UpstreamPolicyError):
            kp._validate_and_resolve_upstream("http://169.254.169.254:80")


if __name__ == "__main__":
    unittest.main()
