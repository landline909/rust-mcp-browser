"""End-to-end stdio smoke test for rust-mcp-browser.

Usage: python tests/smoke.py [path-to-binary]
Requires Edge/Chrome/Chromium on the machine. Runs headless by default.
"""
import json
import os
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BIN = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "target" / "debug" / "rust-mcp-browser.exe"
FIXTURE = (ROOT / "tests" / "fixture.html").as_uri()
PROFILE = Path(os.environ.get("RMB_SMOKE_PROFILE", str(ROOT / ".smoke-profile")))
SHOT = ROOT / "tests" / "out" / "smoke.png"


def main() -> int:
    env = dict(os.environ)
    env.setdefault("RMB_HEADLESS", "1")
    env["RMB_USER_DATA_DIR"] = str(PROFILE)
    stderr_log = open(ROOT / "tests" / "out" / "server-stderr.log", "w", encoding="utf-8")
    (ROOT / "tests" / "out").mkdir(parents=True, exist_ok=True)
    proc = subprocess.Popen(
        [str(BIN)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=stderr_log,
        text=True,
        encoding="utf-8",
        bufsize=1,
        env=env,
    )
    next_id = 0

    def send(method, params=None, notify=False):
        nonlocal next_id
        msg = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            msg["params"] = params
        if not notify:
            next_id += 1
            msg["id"] = next_id
        proc.stdin.write(json.dumps(msg) + "\n")
        proc.stdin.flush()
        if notify:
            return None
        while True:
            line = proc.stdout.readline()
            if not line:
                raise SystemExit("server closed stdout unexpectedly; see tests/out/server-stderr.log")
            data = json.loads(line)
            if data.get("id") == next_id:
                return data

    def call_tool(name, arguments):
        res = send("tools/call", {"name": name, "arguments": arguments})
        if "error" in res:
            raise AssertionError(f"{name} returned JSON-RPC error: {res['error']}")
        result = res["result"]
        text = "".join(c.get("text", "") for c in result.get("content", []) if c.get("type") == "text")
        if result.get("isError"):
            raise AssertionError(f"{name} tool error: {text[:600]}")
        try:
            return json.loads(text)
        except json.JSONDecodeError:
            return text

    try:
        init = send(
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "rmb-smoke", "version": "0.1.0"},
            },
        )
        assert "result" in init, init
        send("notifications/initialized", notify=True)

        tools = send("tools/list", {})["result"]["tools"]
        names = sorted(t["name"] for t in tools)
        print("tools:", names)
        expected = sorted(
            [
                "browser_task",
                "browser_open",
                "browser_snapshot",
                "browser_act",
                "browser_eval",
                "browser_screenshot",
                "browser_tabs",
                "browser_key",
                "browser_cookies",
                "browser_dialog",
                "browser_downloads",
                "browser_upload",
                "browser_network",
            ]
        )
        assert names == expected, f"tool list mismatch: {names}"

        opened = call_tool("browser_open", {"url": FIXTURE})
        print("open:", opened)
        assert opened["title"] == "RMB Fixture", opened

        snap = call_tool("browser_snapshot", {"max_elements": 50})
        print("snapshot count:", snap["count"])
        assert snap["url"].startswith("file://") and snap["count"] >= 3, snap
        els = {e.get("id"): e for e in snap["elements"] if e.get("id")}
        assert "name" in els and "go" in els, snap["elements"]
        name_ref, go_ref = els["name"]["ref"], els["go"]["ref"]

        act = call_tool(
            "browser_act",
            {
                "steps": [
                    {"op": "fill", "target": name_ref, "text": "hello-rmb"},
                    {"op": "click", "target": go_ref},
                    {"op": "wait", "ms": 100},
                ]
            },
        )
        print("act steps:", len(act["steps"]))
        assert all(s["ok"] for s in act["steps"]), act

        out = call_tool("browser_eval", {"expression": "document.getElementById('out').textContent"})
        print("eval out:", out)
        assert out == "hello-rmb", out

        shot = call_tool("browser_screenshot", {"path": str(SHOT), "full_page": False})
        print("screenshot:", shot)
        data = SHOT.read_bytes()
        assert data[:8] == b"\x89PNG\r\n\x1a\n" and shot["bytes"] == len(data), "bad png"

        scrolled = call_tool("browser_act", {"steps": [{"op": "scroll", "dy": 500}]})
        assert scrolled["steps"][0]["position"]["y"] > 0, scrolled
        print("scroll ok:", scrolled["steps"][0]["position"])

        tabs = call_tool("browser_tabs", {"op": "list"})
        print("tabs:", tabs)
        assert len(tabs["tabs"]) == 1 and tabs["tabs"][0]["active"], tabs

        new_tab = call_tool("browser_tabs", {"op": "new", "url": "about:blank"})
        assert new_tab["tab"] == 1, new_tab
        switched = call_tool("browser_tabs", {"op": "switch", "index": 0})
        assert switched["tab"] == 0, switched
        closed = call_tool("browser_tabs", {"op": "close", "index": 1})
        print("tabs closed:", closed)
        assert closed["closed"] == 1, closed

        print("SMOKE OK")
        return 0
    finally:
        try:
            proc.stdin.close()
        except Exception:
            pass
        try:
            proc.wait(timeout=20)
        except subprocess.TimeoutExpired:
            proc.kill()
        stderr_log.close()


if __name__ == "__main__":
    sys.exit(main())
