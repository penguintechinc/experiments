#!/usr/bin/env python3
"""Live host test for the installed safe-fetch MCP: plain route and Firecrawl route.

Talks to the MCP over stdio exactly as an agent does. The Firecrawl route runs
only when GSHELL_SAFE_FETCH_FIRECRAWL_URL is set (see `make firecrawl`);
otherwise the test confirms that rendering stays hidden and refused.
Needs internet access. Run it on the host, not inside a gshell sandbox.
"""

from __future__ import annotations

import http.client
import json
import os
import subprocess
import sys
import urllib.error
import urllib.request
from typing import Any

PLAIN_URL = "https://example.com/"
PLAIN_TEXT = "Example Domain"
JS_URL = "https://quotes.toscrape.com/js/"
JS_TEXT = "Albert Einstein"  # Added to the page by JavaScript only.
PRIVATE_URLS = ("http://127.0.0.1/", "http://10.0.0.1/", "http://169.254.169.254/")
FIRECRAWL_ENV = ("GSHELL_SAFE_FETCH_FIRECRAWL_URL", "SAFE_FETCH_FIRECRAWL_URL")
KEY_ENV = ("GSHELL_SAFE_FETCH_FIRECRAWL_API_KEY", "SAFE_FETCH_FIRECRAWL_API_KEY")


class Mcp:
    """Minimal stdio JSON-RPC client for the MCP server."""

    def __init__(self, command: list[str]) -> None:
        """Start the MCP server process."""
        self._proc = subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True
        )
        self._next_id = 0

    def request(self, method: str, params: dict[str, Any] | None = None) -> Any:
        """Send one request and return its result."""
        assert self._proc.stdin is not None and self._proc.stdout is not None
        self._next_id += 1
        message = {
            "jsonrpc": "2.0",
            "id": self._next_id,
            "method": method,
            "params": params or {},
        }
        self._proc.stdin.write(json.dumps(message) + "\n")
        self._proc.stdin.flush()
        line = self._proc.stdout.readline()
        if not line:
            raise RuntimeError("MCP server exited")
        return json.loads(line)["result"]

    def call(self, tool: str, **arguments: Any) -> tuple[bool, str]:
        """Call a tool and return (succeeded, text)."""
        result = self.request("tools/call", {"name": tool, "arguments": arguments})
        return not result["isError"], result["content"][0]["text"]

    def close(self) -> None:
        """Stop the server process."""
        assert self._proc.stdin is not None
        self._proc.stdin.close()
        self._proc.wait(timeout=10)


class Report:
    """Prints one line per check and counts failures."""

    def __init__(self) -> None:
        """Start with no failures."""
        self.failures = 0

    def check(self, route: str, name: str, passed: bool, detail: str = "") -> None:
        """Record one check, showing detail only on failure."""
        print(f"[{'PASS' if passed else 'FAIL'}] {route}: {name}")
        if not passed:
            self.failures += 1
            print(f"       {detail[:300]}")


def env_first(names: tuple[str, ...]) -> str:
    """Return the first non-empty environment variable."""
    return next((os.environ[n] for n in names if os.environ.get(n)), "")


def scrape_directly(base: str, url: str) -> tuple[bool, str]:
    """Ask Firecrawl for url without safe_fetch in front, to test the proxy alone.

    Returns (reached, detail). Reached means the target answered with content.
    """
    headers = {"Content-Type": "application/json"}
    if key := env_first(KEY_ENV):
        headers["Authorization"] = f"Bearer {key}"
    body = json.dumps(
        {"url": url, "formats": ["rawHtml"], "maxAge": 0, "timeout": 20000}
    )
    request = urllib.request.Request(
        base.rstrip("/") + "/v2/scrape", data=body.encode(), headers=headers
    )
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(request, timeout=30) as response:
            data = json.load(response).get("data") or {}
    except urllib.error.HTTPError as exc:
        return False, f"HTTP {exc.code}"
    except (OSError, http.client.HTTPException, ValueError) as exc:
        return False, f"no usable answer ({type(exc).__name__})"
    status = (data.get("metadata") or {}).get("statusCode")
    return isinstance(status, int) and status < 400, f"target status {status}"


def main() -> int:
    """Run every check and return the process exit code."""
    mcp = Mcp(sys.argv[1:] or ["gshell-safe-fetch-mcp"])
    report = Report()
    firecrawl = env_first(FIRECRAWL_ENV)

    tools = {t["name"]: t for t in mcp.request("tools/list")["tools"]}
    offers_render = "render" in tools["safe_fetch"]["inputSchema"]["properties"]
    ok, text = mcp.call("safe_fetch", url=PLAIN_URL)
    report.check("plain", "fetches a public page", ok and PLAIN_TEXT in text, text)
    report.check("plain", "does not use Firecrawl", '"rendered"' not in text, text)
    ok, text = mcp.call("safe_fetch", url=JS_URL)
    report.check(
        "plain", "sees no JavaScript content", ok and JS_TEXT not in text, text
    )
    for url in PRIVATE_URLS:
        ok, text = mcp.call("safe_fetch", url=url)
        report.check("plain", f"blocks {url}", not ok and "non-public" in text, text)

    if not firecrawl:
        report.check("render", "hidden when not opted in", not offers_render)
        ok, text = mcp.call("safe_fetch", url=PLAIN_URL, render=True)
        report.check("render", "refused when not opted in", not ok, text)
        print("Firecrawl route NOT TESTED: GSHELL_SAFE_FETCH_FIRECRAWL_URL is not set")
    else:
        report.check("render", "offered when opted in", offers_render)
        ok, text = mcp.call("safe_fetch", url=JS_URL, render=True)
        report.check(
            "render", "returns JavaScript content", ok and JS_TEXT in text, text
        )
        for url in PRIVATE_URLS:
            ok, text = mcp.call("safe_fetch", url=url, render=True)
            report.check(
                "render", f"blocks {url}", not ok and "non-public" in text, text
            )
        # Only meaningful once a public page has rendered, or an outage would look like a block.
        reached, detail = scrape_directly(firecrawl, PLAIN_URL)
        report.check("proxy", "lets Firecrawl reach a public page", reached, detail)
        for url in (*PRIVATE_URLS, "http://redis:6379/", "http://playwright-service/"):
            reached, detail = scrape_directly(firecrawl, url)
            report.check(
                "proxy", f"stops Firecrawl reaching {url}", not reached, detail
            )
        # Firecrawl must still be alive, or the blocks above prove nothing.
        reached, detail = scrape_directly(firecrawl, PLAIN_URL)
        report.check("proxy", "Firecrawl still works after the checks", reached, detail)
    mcp.close()
    print(f"{report.failures} failure(s)")
    return 1 if report.failures else 0


if __name__ == "__main__":
    sys.exit(main())
