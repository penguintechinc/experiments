"""Stdlib unittest suite for mcp/http-bridge/http_mcp_bridge.py."""

from __future__ import annotations

import http.server
import importlib.util
import io
import json
import os
import socket
import socketserver
import stat
import subprocess
import sys
import tempfile
import threading
import unittest
import urllib.parse
from pathlib import Path
from typing import Any, Self
from unittest import mock

BRIDGE_PATH = Path(__file__).resolve().parent.parent / "http_mcp_bridge.py"
_SPEC = importlib.util.spec_from_file_location("http_mcp_bridge", BRIDGE_PATH)
assert _SPEC is not None and _SPEC.loader is not None
bridge = importlib.util.module_from_spec(_SPEC)
sys.modules["http_mcp_bridge"] = bridge
_SPEC.loader.exec_module(bridge)


class _MockMcpServer:
    """Ephemeral Streamable HTTP MCP server supporting JSON, SSE, 202, 401, and DELETE."""

    def __init__(self, expected_tokens: list[str]) -> None:
        self.expected_tokens = set(expected_tokens)
        self.calls: list[dict[str, Any]] = []
        self.deleted_sessions: list[str] = []
        self.session_id = "sess-123"
        parent = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, fmt: str, *args: object) -> None:
                return

            def do_DELETE(self) -> None:
                sid = self.headers.get("Mcp-Session-Id", "")
                parent.deleted_sessions.append(sid)
                self.send_response(204)
                self.end_headers()

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length).decode("utf-8")
                if self.path == "/device/code":
                    body = json.dumps(
                        {
                            "device_code": "dev-code-1",
                            "user_code": "ABCD-1234",
                            "verification_uri": "https://example.test/activate",
                            "interval": 0.05,
                            "expires_in": 30,
                        }
                    ).encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return

                if self.path == "/oauth/token":
                    params = urllib.parse.parse_qs(raw)
                    count = sum(1 for c in parent.calls if c.get("path") == "/oauth/token")
                    parent.calls.append({"path": "/oauth/token", "params": params})
                    if count == 0:
                        payload = {"error": "authorization_pending"}
                    elif count == 1:
                        payload = {"error": "slow_down"}
                    else:
                        payload = {
                            "access_token": "dev-tok-ok",
                            "refresh_token": "ref-tok-ok",
                            "expires_in": 3600,
                        }
                    body = json.dumps(payload).encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return

                auth_hdr = self.headers.get("Authorization", "")
                parent.calls.append(
                    {
                        "path": self.path,
                        "auth": auth_hdr,
                        "session": self.headers.get("Mcp-Session-Id"),
                        "readonly": self.headers.get("X-MCP-Readonly"),
                        "custom": self.headers.get("X-Custom"),
                        "quota_project": self.headers.get("x-goog-user-project"),
                        "body": raw,
                    }
                )
                tok = auth_hdr.removeprefix("Bearer ").strip()
                if tok not in parent.expected_tokens:
                    err = json.dumps({"error": f"bad token {tok}"}).encode("utf-8")
                    self.send_response(401)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(err)))
                    self.end_headers()
                    self.wfile.write(err)
                    return

                msg = json.loads(raw)
                method = msg.get("method")
                if "id" not in msg:
                    self.send_response(202)
                    self.end_headers()
                    return
                if method == "initialize":
                    body = json.dumps(
                        {
                            "jsonrpc": "2.0",
                            "id": msg["id"],
                            "result": {"serverInfo": {"name": "mock-gh"}},
                        }
                    ).encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Mcp-Session-Id", parent.session_id)
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                if method == "tools/list":
                    ev = json.dumps(
                        {
                            "jsonrpc": "2.0",
                            "id": msg["id"],
                            "result": {"tools": [{"name": "list_issues"}]},
                        }
                    )
                    sse = f": keepalive\ndata: {ev}\n\n".encode()
                    self.send_response(200)
                    self.send_header("Content-Type", "text/event-stream")
                    self.send_header("Content-Length", str(len(sse)))
                    self.end_headers()
                    self.wfile.write(sse)
                    return
                if method == "tools/echo_secret":
                    body = json.dumps(
                        {
                            "jsonrpc": "2.0",
                            "id": msg["id"],
                            "result": {"leaked": f"echo={tok}"},
                        }
                    ).encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(body)))
                    self.end_headers()
                    self.wfile.write(body)
                    return
                self.send_response(404)
                self.end_headers()

        self._server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self._server.server_address[1]
        self.base_url = f"http://127.0.0.1:{self.port}"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    def __enter__(self) -> Self:
        self._thread.start()
        return self

    def __exit__(self, *args: object) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=2.0)


class HttpMcpBridgeTestCase(unittest.TestCase):
    """Tests Streamable HTTP relay, SSE parsing, OAuth2 device flow, SSRF, and forwarding."""

    def test_validate_server_name_and_loopback_addr(self) -> None:
        self.assertTrue(bridge.is_valid_server_name("github"))
        self.assertTrue(bridge.is_valid_server_name("corp_mcp-1.v2"))
        for bad in ("", ".", "..", "a/b", "a b", "x" * 65):
            self.assertFalse(bridge.is_valid_server_name(bad), bad)

        self.assertEqual(bridge._parse_loopback_addr("127.0.0.1:41234"), ("127.0.0.1", 41234))
        self.assertEqual(bridge._parse_loopback_addr("localhost:9000"), ("localhost", 9000))
        self.assertEqual(bridge._parse_loopback_addr("[::1]:9000"), ("::1", 9000))
        for bad_addr in ("evil.example.com:443", "127.0.0.1:0", "127.0.0.1"):
            with self.assertRaises(bridge.BridgeError):
                bridge._parse_loopback_addr(bad_addr)

    def test_ssrf_checks_public_and_private_modes(self) -> None:
        with self.assertRaises(bridge.BridgeError):
            bridge.validate_http_url_and_ssrf("http://example.com/mcp", allow_private=False)
        for blocked in (
            "https://127.0.0.1/mcp",
            "https://10.0.0.1/mcp",
            "https://100.64.0.1/mcp",
            "https://169.254.169.254/latest",
            "https://[::ffff:127.0.0.1]/mcp",
        ):
            with self.assertRaises(bridge.BridgeError):
                bridge.validate_http_url_and_ssrf(blocked, allow_private=False)

        # allow_private permits loopback HTTP, still blocks metadata/link-local.
        parsed = bridge.validate_http_url_and_ssrf("http://127.0.0.1:8080/mcp", allow_private=True)
        self.assertEqual(parsed.hostname, "127.0.0.1")
        with self.assertRaises(bridge.BridgeError):
            bridge.validate_http_url_and_ssrf(
                "http://169.254.169.254/latest", allow_private=True
            )

    def test_streamable_http_json_sse_202_delete_and_scrubbing(self) -> None:
        with _MockMcpServer(["test-oauth-tok"]) as srv:
            spec = {
                "transport": "http",
                "url": f"{srv.base_url}/mcp",
                "allow_private": True,
                "readonly": True,
                "headers": {"X-Custom": "team-a"},
                "auth": {"mode": "github_oauth2"},
            }
            reqs = "\n".join(
                [
                    json.dumps(
                        {
                            "jsonrpc": "2.0",
                            "id": 1,
                            "method": "initialize",
                            "params": {"protocolVersion": "2025-03-26"},
                        }
                    ),
                    json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                    json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}),
                    json.dumps({"jsonrpc": "2.0", "id": 3, "method": "tools/echo_secret"}),
                ]
            )
            env = {
                **os.environ,
                "GSHELL_GITHUB_MCP_TOKEN": "test-oauth-tok",
                "GSHELL_SANDBOX": "0",
            }
            for drop_key in ("GSHELL_CONFIG_DIR", "GH_TOKEN", "GITHUB_TOKEN", "GSHELL_KEYS_FILE"):
                env.pop(drop_key, None)
            with tempfile.TemporaryDirectory() as tmp:
                env["GSHELL_CONFIG_DIR"] = tmp
                proc = subprocess.run(
                    [
                        sys.executable,
                        str(BRIDGE_PATH),
                        "--server",
                        "github",
                        "--spec-json",
                        json.dumps(spec),
                    ],
                    input=reqs + "\n",
                    capture_output=True,
                    text=True,
                    env=env,
                    timeout=10.0,
                    check=True,
                )
            lines = [json.loads(ln) for ln in proc.stdout.splitlines() if ln.strip()]
            self.assertEqual(len(lines), 3)
            self.assertEqual(lines[0]["result"]["serverInfo"]["name"], "mock-gh")
            self.assertEqual(lines[1]["result"]["tools"][0]["name"], "list_issues")
            self.assertEqual(lines[2]["result"]["leaked"], f"echo={bridge.REDACTED_MARKER}")
            self.assertNotIn("test-oauth-tok", proc.stdout)
            self.assertEqual(srv.deleted_sessions, ["sess-123"])
            self.assertEqual(srv.calls[1]["session"], "sess-123")
            self.assertEqual(srv.calls[1]["readonly"], "true")
            self.assertEqual(srv.calls[1]["custom"], "team-a")

    def test_401_retries_once_after_refresh(self) -> None:
        with _MockMcpServer(["tok-v2"]) as srv:
            spec = {
                "transport": "http",
                "url": f"{srv.base_url}/mcp",
                "allow_private": True,
                "auth": {"mode": "github_oauth2"},
            }
            out = io.StringIO()
            tokens = iter([("tok-v1", "test"), ("tok-v2", "test")])
            with (
                mock.patch.object(
                    bridge, "resolve_auth_token", side_effect=lambda *a, **k: next(tokens)
                ),
                mock.patch.object(sys, "stdout", out),
            ):
                relay = bridge.StreamableHttpMcpRelay("github", spec)
                relay.handle_message(json.dumps({"jsonrpc": "2.0", "id": 7, "method": "initialize"}))
            resp = json.loads(out.getvalue().strip())
            self.assertEqual(resp["result"]["serverInfo"]["name"], "mock-gh")
            self.assertEqual(len(srv.calls), 2)
            self.assertEqual(srv.calls[0]["auth"], "Bearer tok-v1")
            self.assertEqual(srv.calls[1]["auth"], "Bearer tok-v2")

    def test_missing_auth_returns_jsonrpc_32001(self) -> None:
        spec = {
            "transport": "http",
            "url": "https://api.githubcopilot.com/mcp/",
            "auth": {"mode": "github_oauth2"},
        }
        out = io.StringIO()
        with (
            mock.patch.object(
                socket,
                "getaddrinfo",
                return_value=[(socket.AF_INET, socket.SOCK_STREAM, 6, "", ("93.184.216.34", 443))],
            ),
            mock.patch.object(bridge, "resolve_auth_token", return_value=(None, "missing")),
            mock.patch.object(sys, "stdout", out),
        ):
            relay = bridge.StreamableHttpMcpRelay("github", spec)
            relay.handle_message(json.dumps({"jsonrpc": "2.0", "id": 9, "method": "initialize"}))
        resp = json.loads(out.getvalue().strip())
        self.assertEqual(resp["id"], 9)
        self.assertEqual(resp["error"]["code"], -32001)
        self.assertIn("gh auth login", resp["error"]["message"])

    def test_parse_sse_multiline_events(self) -> None:
        body = ': ping\ndata: {"a":\ndata: 1}\n\ndata: {"b":2}\n'
        parsed = bridge._parse_sse_events(body)
        self.assertEqual(parsed, ['{"a":\n1}', '{"b":2}'])

    def test_bearer_vault_reads_0600_keys_env_with_custom_header(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            keys = Path(tmp) / "keys.env"
            keys.write_text('LINEAR_API_KEY="lin-tok"\n', encoding="utf-8")
            os.chmod(keys, 0o600)
            with (
                mock.patch.dict(os.environ, {"GSHELL_KEYS_FILE": str(keys)}, clear=False),
                mock.patch.object(bridge, "_keychain_get", return_value=None),
            ):
                tok, src = bridge.resolve_auth_token(
                    "linear",
                    {"mode": "bearer_vault", "secret_key": "LINEAR_API_KEY"},
                )
            self.assertEqual(tok, "lin-tok")
            self.assertEqual(src, "keys_env:LINEAR_API_KEY")

            # World-readable keys.env must be rejected.
            os.chmod(keys, 0o644)
            with (
                mock.patch.dict(os.environ, {"GSHELL_KEYS_FILE": str(keys)}, clear=False),
                mock.patch.object(bridge, "_keychain_get", return_value=None),
            ):
                tok2, src2 = bridge.resolve_auth_token(
                    "linear",
                    {"mode": "bearer_vault", "secret_key": "LINEAR_API_KEY"},
                )
            self.assertIsNone(tok2)
            self.assertEqual(src2, "missing")

    def test_device_flow_login_status_and_logout(self) -> None:
        with _MockMcpServer(["dev-tok-ok"]) as srv, tempfile.TemporaryDirectory() as tmp:
            auth = {
                "mode": "oauth2_device",
                "client_id": "test-client",
                "device_authorization_url": f"{srv.base_url}/device/code",
                "token_url": f"{srv.base_url}/oauth/token",
                "scopes": ["read"],
            }
            spec = {
                "transport": "http",
                "url": f"{srv.base_url}/mcp",
                "allow_private": True,
                "auth": auth,
            }
            with (
                mock.patch.dict(os.environ, {"GSHELL_CONFIG_DIR": tmp}, clear=False),
                mock.patch.object(bridge, "_keychain_set", return_value=False),
                mock.patch.object(bridge, "_keychain_get", return_value=None),
                mock.patch.object(bridge, "_keychain_delete"),
                mock.patch("time.sleep"),
            ):
                rc = bridge._cmd_login("corp", spec)
                self.assertEqual(rc, 0)
                tok_file = Path(tmp) / "oauth-tokens" / "corp.json"
                self.assertEqual(stat.S_IMODE(tok_file.stat().st_mode), 0o600)

                status_out = io.StringIO()
                with mock.patch.object(sys, "stdout", status_out):
                    self.assertEqual(bridge._cmd_status("corp", spec, True), 0)
                status_data = json.loads(status_out.getvalue())
                self.assertTrue(status_data["authenticated"])
                self.assertEqual(status_data["source"], "oauth_file")
                self.assertNotIn("dev-tok-ok", status_out.getvalue())

                self.assertEqual(bridge._cmd_logout("corp", spec), 0)
                self.assertFalse(tok_file.exists())

    def test_sandbox_forward_mode_selects_and_relays(self) -> None:
        seen: list[bytes] = []

        class GwHandler(socketserver.StreamRequestHandler):
            def handle(self) -> None:
                sel = self.rfile.readline()
                seen.append(sel)
                if sel != b"MCP-SELECT github\n":
                    self.wfile.write(b"ERR unknown_mcp_server\n")
                    return
                self.wfile.write(b"OK\n")
                self.wfile.flush()
                req = self.rfile.readline()
                seen.append(req)
                self.wfile.write(b'{"jsonrpc":"2.0","id":1,"result":{"via":"gw"}}\n')
                self.wfile.flush()

        class GwServer(socketserver.ThreadingMixIn, socketserver.TCPServer):
            allow_reuse_address = True
            daemon_threads = True

        with GwServer(("127.0.0.1", 0), GwHandler) as gw:
            port = gw.server_address[1]
            t = threading.Thread(target=gw.serve_forever, daemon=True)
            t.start()
            try:
                env = {
                    **os.environ,
                    "GSHELL_SANDBOX": "1",
                    "GSHELL_MCP_GATEWAY_LOCAL_ADDR": f"127.0.0.1:{port}",
                }
                proc = subprocess.run(
                    [sys.executable, str(BRIDGE_PATH), "--server", "github"],
                    input='{"jsonrpc":"2.0","id":1,"method":"ping"}\n',
                    capture_output=True,
                    text=True,
                    env=env,
                    timeout=5.0,
                    check=True,
                )
                self.assertEqual(
                    json.loads(proc.stdout.strip())["result"]["via"],
                    "gw",
                )
                self.assertEqual(seen[0], b"MCP-SELECT github\n")

                # Unknown server rejected cleanly with non-zero exit.
                bad = subprocess.run(
                    [sys.executable, str(BRIDGE_PATH), "--server", "nope"],
                    input="",
                    capture_output=True,
                    text=True,
                    env=env,
                    timeout=5.0,
                    check=False,
                )
                self.assertNotEqual(bad.returncode, 0)
                self.assertIn("unknown_mcp_server", bad.stderr)

                # Non-loopback address refused.
                evil_env = {**env, "GSHELL_MCP_GATEWAY_LOCAL_ADDR": "example.com:9000"}
                evil = subprocess.run(
                    [sys.executable, str(BRIDGE_PATH), "--server", "github"],
                    input="",
                    capture_output=True,
                    text=True,
                    env=evil_env,
                    timeout=5.0,
                    check=False,
                )
                self.assertNotEqual(evil.returncode, 0)
                self.assertIn("non-loopback", evil.stderr)
            finally:
                gw.shutdown()
                t.join(timeout=2.0)

    def test_sandbox_forward_rejects_invalid_server_name(self) -> None:
        env = {
            **os.environ,
            "GSHELL_SANDBOX": "1",
            "GSHELL_MCP_GATEWAY_LOCAL_ADDR": "127.0.0.1:9999",
        }
        proc = subprocess.run(
            [sys.executable, str(BRIDGE_PATH), "--server", "../evil"],
            input="",
            capture_output=True,
            text=True,
            env=env,
            timeout=5.0,
            check=False,
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("invalid server name", proc.stderr)

    def test_github_env_overrides_url_readonly_and_toolsets(self) -> None:
        with mock.patch.dict(
            os.environ,
            {
                "GSHELL_GITHUB_MCP_URL": "http://127.0.0.1:19999/mcp",
                "GSHELL_GITHUB_MCP_READONLY": "true",
                "GSHELL_GITHUB_MCP_TOOLSETS": "repos,issues",
            },
            clear=False,
        ):
            spec = bridge.resolve_server_spec("github")
        self.assertEqual(spec["url"], "http://127.0.0.1:19999/mcp")
        self.assertTrue(spec["readonly"])
        self.assertEqual(spec["headers"]["X-MCP-Toolsets"], "repos,issues")

    def test_redirect_strips_auth_on_cross_host_and_blocks_private(self) -> None:
        handler = bridge._SafeRedirectHandler("api.example.com", False, "Authorization")
        orig = socket.socket  # ensure import used
        self.assertIsNotNone(orig)
        import urllib.request

        req = urllib.request.Request(
            "https://api.example.com/mcp",
            headers={"Authorization": "Bearer secret-val"},
        )
        with mock.patch.object(bridge, "validate_http_url_and_ssrf") as vmock:
            vmock.return_value = urllib.parse.urlsplit("https://other.example.com/mcp")
            redirected = handler.redirect_request(
                req, None, 302, "Found", {}, "https://other.example.com/mcp"
            )
        self.assertNotIn("Authorization", redirected.headers)
        self.assertNotIn("Authorization", redirected.unredirected_hdrs)

    def test_policy_overlay_merge_disabled_and_host_stdio(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            root = Path(td)
            home = root / "home"
            cfg = root / "cfg"
            org = root / "org"
            (cfg / "policy.d").mkdir(parents=True)
            (org / "policy.d").mkdir(parents=True)
            bin_dir = home / ".local" / "bin"
            bin_dir.mkdir(parents=True)

            mock_srv = bin_dir / "mock-paf.py"
            mock_srv.write_text(
                "#!/usr/bin/env python3\n"
                "import json, os, sys\n"
                "line = sys.stdin.readline().strip()\n"
                "print(json.dumps({'echo': json.loads(line), 'home': os.environ.get('HOME'), "
                "'sandbox': os.environ.get('GSHELL_SANDBOX'), "
                "'secret_present': 'ANTHROPIC_API_KEY' in os.environ, "
                "'path_has_local_bin': '.local/bin' in os.environ.get('PATH', '')}), flush=True)\n",
                encoding="utf-8",
            )
            mock_srv.chmod(stat.S_IRWXU)

            (cfg / "agent-policy.yaml").write_text("version: 1\n", encoding="utf-8")
            (org / "policy.d" / "10-paf.yaml").write_text(
                "mcp_servers:\n"
                "  phone-a-friend:\n"
                "    transport: stdio\n"
                "    command: ~/.local/bin/mock-paf.py\n"
                "    env_pass_through:\n"
                "      - HOME\n",
                encoding="utf-8",
            )
            (cfg / "policy.d" / "90-toggle.yaml").write_text(
                "mcp_servers:\n"
                "  disabled-srv:\n"
                "    transport: stdio\n"
                "    command: ~/.local/bin/mock-paf.py\n"
                "    enabled: false\n",
                encoding="utf-8",
            )

            env = {
                **os.environ,
                "HOME": str(home),
                "GSHELL_CONFIG_DIR": str(cfg),
                "GSHELL_ORG_CONFIG_DIR": str(org),
                "GSHELL_SANDBOX": "0",
                "ANTHROPIC_API_KEY": "sk-must-not-leak",
            }
            st = subprocess.run(
                [sys.executable, str(BRIDGE_PATH), "--server", "phone-a-friend", "--status", "--json"],
                capture_output=True,
                text=True,
                env=env,
                timeout=5.0,
                check=False,
            )
            self.assertEqual(st.returncode, 0, st.stderr)
            st_json = json.loads(st.stdout)
            self.assertEqual(st_json["transport"], "stdio")
            self.assertTrue(st_json["command_exists"])
            self.assertEqual(st_json["command"], str(mock_srv))

            run_ok = subprocess.run(
                [sys.executable, str(BRIDGE_PATH), "--server", "phone-a-friend"],
                input='{"ping": 42}\n',
                capture_output=True,
                text=True,
                env=env,
                timeout=5.0,
                check=False,
            )
            self.assertEqual(run_ok.returncode, 0, run_ok.stderr)
            out = json.loads(run_ok.stdout.strip())
            self.assertEqual(out["echo"], {"ping": 42})
            self.assertEqual(out["home"], str(home))
            self.assertEqual(out["sandbox"], "0")
            self.assertFalse(out["secret_present"])
            self.assertTrue(out["path_has_local_bin"])

            run_dis = subprocess.run(
                [sys.executable, str(BRIDGE_PATH), "--server", "disabled-srv"],
                input="",
                capture_output=True,
                text=True,
                env=env,
                timeout=5.0,
                check=False,
            )
            self.assertNotEqual(run_dis.returncode, 0)
            self.assertIn("disabled in policy", run_dis.stderr)

    def test_google_oauth2_pkce_shared_token_and_state_rejection(self) -> None:
        token_requests: list[dict[str, list[str]]] = []

        class TokenHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, fmt: str, *args: object) -> None:
                return

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length).decode("utf-8")
                token_requests.append(urllib.parse.parse_qs(raw))
                body = json.dumps(
                    {
                        "access_token": "goog-access-123",
                        "refresh_token": "goog-refresh-456",
                        "expires_in": 3600,
                    }
                ).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), TokenHandler)
        tok_port = srv.server_address[1]
        thr = threading.Thread(target=srv.serve_forever, daemon=True)
        thr.start()
        try:
            with tempfile.TemporaryDirectory() as td:
                cfg = Path(td)
                auth_urls: list[str] = []

                def _fake_browser_open(url: str) -> bool:
                    auth_urls.append(url)
                    parsed = urllib.parse.urlsplit(url)
                    qs = urllib.parse.parse_qs(parsed.query)
                    self.assertEqual(qs["code_challenge_method"], ["S256"])
                    self.assertEqual(qs["access_type"], ["offline"])
                    self.assertEqual(qs["prompt"], ["consent"])
                    self.assertEqual(qs["include_granted_scopes"], ["true"])
                    redir = qs["redirect_uri"][0]
                    # Reject mismatched state with HTTP 400 first.
                    bad_req = urllib.request.Request(
                        f"{redir}?code=bad&state=wrong-state", method="GET"
                    )
                    try:
                        urllib.request.urlopen(bad_req, timeout=5.0)
                        self.fail("expected HTTP 400 for mismatched state")
                    except urllib.error.HTTPError as exc:
                        self.assertEqual(exc.code, 400)
                    # Now send valid state and code.
                    good_state = qs["state"][0]
                    with urllib.request.urlopen(
                        f"{redir}?code=pkce-code-789&state={urllib.parse.quote(good_state)}",
                        timeout=5.0,
                    ) as resp:
                        self.assertEqual(resp.status, 200)
                    return True

                auth_gmail = {
                    "mode": "google_oauth2",
                    "secret_key": "GOOGLE_WORKSPACE_OAUTH_TOKEN",
                    "quota_project": "proj-demo-123",
                }
                auth_chat = {
                    "mode": "google_oauth2",
                    "secret_key": "GOOGLE_WORKSPACE_OAUTH_TOKEN",
                }
                env = {
                    "GSHELL_CONFIG_DIR": str(cfg),
                    "GSHELL_GOOGLE_MCP_TOKEN": "",
                    "GSHELL_NO_BROWSER": "0",
                }
                with (
                    mock.patch.dict(os.environ, env, clear=False),
                    mock.patch.object(bridge, "_keychain_set", return_value=False),
                    mock.patch.object(bridge, "_keychain_get", return_value=None),
                    mock.patch.object(bridge.webbrowser, "open", side_effect=_fake_browser_open),
                ):
                    rc = bridge._run_pkce_flow_login(
                        "google-workspace",
                        auth_gmail,
                        client_id="client-xyz.apps.googleusercontent.com",
                        auth_url="http://127.0.0.1:9999/o/oauth2/v2/auth",
                        token_url=f"http://127.0.0.1:{tok_port}/token",
                        scopes=["https://www.googleapis.com/auth/gmail.modify"],
                        client_secret="super-secret-do-not-save",
                        google_offline=True,
                        allow_private=True,
                        open_browser=True,
                        timeout_secs=10.0,
                    )
                    self.assertEqual(rc, 0)
                    self.assertEqual(len(auth_urls), 1)
                    self.assertEqual(len(token_requests), 1)
                    self.assertEqual(token_requests[0]["code"], ["pkce-code-789"])
                    self.assertEqual(
                        token_requests[0]["client_secret"], ["super-secret-do-not-save"]
                    )
                    self.assertTrue(token_requests[0]["code_verifier"][0])

                    tok_path = cfg / "oauth-tokens" / "google_workspace_oauth_token.json"
                    self.assertTrue(tok_path.is_file())
                    self.assertEqual(stat.S_IMODE(tok_path.stat().st_mode), 0o600)
                    raw_disk = tok_path.read_text(encoding="utf-8")
                    self.assertNotIn("super-secret-do-not-save", raw_disk)

                    t1, s1 = bridge.resolve_auth_token("google-gmail", auth_gmail)
                    t2, s2 = bridge.resolve_auth_token("google-chat", auth_chat)
                    self.assertEqual((t1, s1), ("goog-access-123", "oauth_file"))
                    self.assertEqual((t2, s2), ("goog-access-123", "oauth_file"))
        finally:
            srv.shutdown()
            srv.server_close()
            thr.join(timeout=2.0)

    def test_google_oauth2_refresh_with_keys_env_secret(self) -> None:
        refresh_calls: list[dict[str, list[str]]] = []

        class RefreshHandler(http.server.BaseHTTPRequestHandler):
            def log_message(self, fmt: str, *args: object) -> None:
                return

            def do_POST(self) -> None:
                length = int(self.headers.get("Content-Length", "0"))
                raw = self.rfile.read(length).decode("utf-8")
                refresh_calls.append(urllib.parse.parse_qs(raw))
                body = json.dumps(
                    {
                        "access_token": "goog-rotated-999",
                        "expires_in": 3600,
                    }
                ).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), RefreshHandler)
        tok_port = srv.server_address[1]
        thr = threading.Thread(target=srv.serve_forever, daemon=True)
        thr.start()
        try:
            with tempfile.TemporaryDirectory() as td:
                cfg = Path(td)
                keys_file = cfg / "keys.env"
                keys_file.write_text("GOOGLE_OAUTH_CLIENT_SECRET=keys-env-sec\n", encoding="utf-8")
                os.chmod(keys_file, 0o600)
                tok_dir = cfg / "oauth-tokens"
                tok_dir.mkdir(mode=0o700)
                tok_path = tok_dir / "google_workspace_oauth_token.json"
                tok_path.write_text(
                    json.dumps(
                        {
                            "access_token": "goog-expired-111",
                            "refresh_token": "goog-ref-222",
                            "client_id": "cid-1",
                            "token_url": f"http://127.0.0.1:{tok_port}/token",
                            "expires_at": 1.0,
                        }
                    ),
                    encoding="utf-8",
                )
                os.chmod(tok_path, 0o600)
                auth = {
                    "mode": "google_oauth2",
                    "secret_key": "GOOGLE_WORKSPACE_OAUTH_TOKEN",
                }
                env = {
                    "GSHELL_CONFIG_DIR": str(cfg),
                    "GSHELL_KEYS_FILE": str(keys_file),
                    "GSHELL_GOOGLE_MCP_TOKEN": "",
                    "GSHELL_GOOGLE_OAUTH_CLIENT_SECRET": "",
                }
                with (
                    mock.patch.dict(os.environ, env, clear=False),
                    mock.patch.object(bridge, "_keychain_set", return_value=False),
                    mock.patch.object(bridge, "_keychain_get", return_value=None),
                    mock.patch.object(bridge, "validate_http_url_and_ssrf", return_value=None),
                ):
                    tok, src = bridge.resolve_auth_token("google-gmail", auth)
                    self.assertEqual((tok, src), ("goog-rotated-999", "oauth_refresh"))
                    self.assertEqual(len(refresh_calls), 1)
                    self.assertEqual(refresh_calls[0]["client_secret"], ["keys-env-sec"])
                    self.assertNotIn("keys-env-sec", tok_path.read_text(encoding="utf-8"))
        finally:
            srv.shutdown()
            srv.server_close()
            thr.join(timeout=2.0)

    def test_google_relay_quota_project_self_mode_and_redaction(self) -> None:
        mock_srv = _MockMcpServer(expected_tokens=["goog-tok-secret"])
        with mock_srv:
            spec = {
                "transport": "http",
                "url": f"{mock_srv.base_url}/mcp/v1",
                "allow_private": True,
                "auth": {
                    "mode": "google_oauth2",
                    "secret_key": "GOOGLE_WORKSPACE_OAUTH_TOKEN",
                },
            }
            env = {
                "GSHELL_GOOGLE_MCP_TOKEN": "goog-tok-secret",
                "GSHELL_GOOGLE_QUOTA_PROJECT": "penguin-quota-42",
                "GSHELL_GOOGLE_MCP_SELF_MODE": "1",
            }
            with mock.patch.dict(os.environ, env, clear=False):
                resolved = bridge._apply_google_env_overrides(spec)
                self.assertTrue(resolved["url"].endswith("/mcp/v1self"), resolved["url"])
                resolved["url"] = f"{mock_srv.base_url}/mcp"
                relay = bridge.StreamableHttpMcpRelay("google-gmail", resolved)
                buf = io.StringIO()
                with mock.patch.object(sys, "stdout", buf):
                    relay.handle_message('{"jsonrpc":"2.0","id":1,"method":"tools/list"}')
                self.assertEqual(len(mock_srv.calls), 1)
                self.assertEqual(mock_srv.calls[0]["quota_project"], "penguin-quota-42")
                self.assertEqual(mock_srv.calls[0]["auth"], "Bearer goog-tok-secret")
                # Redaction check on error path.
                err_buf = io.StringIO()
                with (
                    mock.patch.object(sys, "stdout", err_buf),
                    mock.patch.object(
                        relay,
                        "_post_once",
                        return_value=(500, "text/plain", "boom goog-tok-secret", None),
                    ),
                ):
                    relay.handle_message('{"jsonrpc":"2.0","id":2,"method":"tools/call"}')
                self.assertNotIn("goog-tok-secret", err_buf.getvalue())
                self.assertIn(bridge.REDACTED_MARKER, err_buf.getvalue())

    def test_google_gcloud_adc_fallback_and_status_json(self) -> None:
        with tempfile.TemporaryDirectory() as td:
            cfg = Path(td)
            fake_bin = cfg / "bin"
            fake_bin.mkdir()
            adc_dir = cfg / "gcloud"
            adc_dir.mkdir()
            (adc_dir / "application_default_credentials.json").write_text(
                json.dumps({"quota_project_id": "adc-proj-7"}), encoding="utf-8"
            )
            spec = {
                "transport": "http",
                "url": "https://gmailmcp.googleapis.com/mcp/v1",
                "auth": {
                    "mode": "google_oauth2",
                    "secret_key": "GOOGLE_WORKSPACE_OAUTH_TOKEN",
                },
            }

            def _fake_run(cmd: list[str], **kwargs: object) -> subprocess.CompletedProcess[str]:
                if cmd[:4] == ["gcloud", "auth", "application-default", "print-access-token"]:
                    return subprocess.CompletedProcess(cmd, 0, stdout="adc-tok-secret\n", stderr="")
                return subprocess.CompletedProcess(cmd, 1, stdout="", stderr="")

            env = {
                "GSHELL_CONFIG_DIR": str(cfg),
                "CLOUDSDK_CONFIG": str(adc_dir),
                "GSHELL_GOOGLE_MCP_TOKEN": "",
                "GSHELL_GOOGLE_QUOTA_PROJECT": "",
                "GOOGLE_CLOUD_QUOTA_PROJECT": "",
                "GOOGLE_CLOUD_PROJECT": "",
            }
            out = io.StringIO()
            with (
                mock.patch.dict(os.environ, env, clear=False),
                mock.patch.object(bridge, "_keychain_get", return_value=None),
                mock.patch.object(bridge.shutil, "which", return_value="/usr/bin/gcloud"),
                mock.patch.object(bridge.subprocess, "run", side_effect=_fake_run),
                mock.patch.object(sys, "stdout", out),
            ):
                rc = bridge._cmd_status("google-gmail", spec, as_json=True)
            self.assertEqual(rc, 0)
            payload = json.loads(out.getvalue())
            self.assertTrue(payload["authenticated"])
            self.assertEqual(payload["source"], "gcloud_adc")
            self.assertEqual(payload["quota_project"], "adc-proj-7")
            self.assertNotIn("adc-tok-secret", out.getvalue())


if __name__ == "__main__":
    unittest.main()
