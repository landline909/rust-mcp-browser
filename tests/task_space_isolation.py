"""Task Space alignment regression for 0.7.32 (Windows desktop).

Covers the ego-aligned fixes from the 2026-12-28 ICP备案 comparison:
  A. startup migration: historical empty Spaces dropped (backup first), legacy `space-*`
     profiles moved into `spaces.bak-<ts>/`, main profile untouched
  B. a `window.open` popup from an Agent Space stays in that Agent Space (not the user's
     main Space); `session.json` never persists AI tabs into Space 1
  C. normal Spaces share one CEF profile: a cookie set in the Agent Space is visible in the
     user's own Space
  D. `browser_task action=handoff` sets `needsUser`, refuses other tools / `end` with
     `user_handoff`, and a same-title `start` resumes with the pages intact
  E. an MCP process restart adopts the shell's live task Space (no new Space, old tabs kept)

Usage:
  python tests/task_space_isolation.py [path-to-rust-mcp-browser.exe] [path-to-rmb-shell.exe]
                                       [--out DIR]

Starts its own isolated rmb-shell (temp profile, CDP 9351 / control 9352 by default,
override with RMB_TEST_CDP_PORT / RMB_TEST_CTL_PORT) so the user's instance is untouched.
Uses a local HTTP server on 127.0.0.1 and tests/fixture.html — no internet access needed.
"""
import argparse
import http.server
import json
import os
import shutil
import socket
import sys
import tempfile
import threading
import time
import urllib.parse
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from agent_harness import McpStdio, ctl_request, kill_tree, pick, wait_until  # noqa: E402

ROOT = Path(__file__).resolve().parent.parent
CDP_PORT = int(os.environ.get("RMB_TEST_CDP_PORT", "9351"))
CTL_PORT = int(os.environ.get("RMB_TEST_CTL_PORT", "9352"))
OUT = ROOT / "tests" / "out"

EVIDENCE_SPACES = [
    {"id": 1, "name": "Space 1", "color": 4279923688, "origin": "user", "ownership": "user"},
    {"id": 2, "name": "S-1 找对标 · RMB浏览器赛道", "color": 4279795768, "origin": "user", "ownership": "user"},
    {"id": 3, "name": "视频法-采集边界实测", "color": 4293096448, "origin": "user", "ownership": "user"},
    {"id": 4, "name": "Agent 任务", "color": 4286267364, "origin": "user", "ownership": "user"},
    {"id": 5, "name": "Agent 任务", "color": 4292423717, "origin": "user", "ownership": "user"},
    {"id": 6, "name": "Agent 任务", "color": 4278228616, "origin": "user", "ownership": "user"},
    {"id": 7, "name": "Agent 任务", "color": 4279923688, "origin": "user", "ownership": "user"},
    {"id": 13, "name": "Agent 任务", "color": 4293096448, "origin": "agent", "ownership": "agent"},
]

PAGE_HTML = """<!doctype html><meta charset="utf-8"><title>OPENER</title>
<script>
function popup(u) { return window.open(u, '_blank'); }
</script>
<h1>opener</h1>
"""

POPUP_HTML = """<!doctype html><meta charset="utf-8"><title>POPUP_PAGE</title><h1>popup</h1>"""

COOKIE_HTML = """<!doctype html><meta charset="utf-8"><title>COOKIE_START</title>
<script>document.title = 'COOKIE=' + document.cookie;</script><h1>cookie</h1>"""


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):  # noqa: N802
        path = urllib.parse.urlparse(self.path).path
        body = {
            "/opener": PAGE_HTML,
            "/popup": POPUP_HTML,
            "/cookie": COOKIE_HTML,
        }.get(path)
        if body is None:
            self.send_response(404)
            self.end_headers()
            return
        data = body.encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *_args):
        pass


def free_port():
    s = socket.socket()
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("127.0.0.1", 0))
    port = s.getsockname()[1]
    s.close()
    return port


def start_http_server():
    port = free_port()
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", port), Handler)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv, port


def spaces_on_disk(profile):
    p = Path(profile) / "spaces.json"
    if not p.exists():
        return []
    try:
        return json.loads(p.read_text(encoding="utf-8"))
    except Exception:
        return []


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("mcp", nargs="?", help="rust-mcp-browser.exe (or RMB_TEST_MCP)")
    ap.add_argument("shell", nargs="?", help="rmb-shell.exe (or RMB_TEST_SHELL)")
    ap.add_argument("--out", default=str(OUT), help="log directory")
    args = ap.parse_args()
    mcp = pick(
        [
            args.mcp,
            ROOT / "target" / "x86_64-pc-windows-msvc" / "release" / "rust-mcp-browser.exe",
            ROOT / "target" / "release" / "rust-mcp-browser.exe",
            ROOT / "target" / "debug" / "rust-mcp-browser.exe",
        ],
        "RMB_TEST_MCP",
    )
    shell = pick(
        [
            args.shell,
            os.environ.get("RMB_TEST_SHELL"),
            r"D:/AI/workbuddy/tools/cef-probe/target/x86_64-pc-windows-msvc/release/rmb-shell.exe",
        ],
        "RMB_TEST_SHELL",
    )
    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    print("mcp:", mcp)
    print("shell:", shell)

    profile = Path(tempfile.mkdtemp(prefix="rmb-isolation-"))
    fixture_url = (ROOT / "tests" / "fixture.html").as_uri()
    # Seed the 2026-12-28 real-profile shape: 8 saved Spaces, 6 empty, legacy space-* dirs.
    (profile / "spaces.json").write_text(json.dumps(EVIDENCE_SPACES, ensure_ascii=False), encoding="utf-8")
    (profile / "session.json").write_text(
        json.dumps(
            {
                "active_space": 1,
                "spaces": [
                    {"id": 1, "tabs": [{"url": fixture_url, "title": "RMB Fixture"}], "active": 0},
                    {"id": 2, "tabs": [], "active": 0},
                    {"id": 3, "tabs": [], "active": 0},
                    {"id": 4, "tabs": [], "active": 0},
                    {"id": 5, "tabs": [], "active": 0},
                    {"id": 6, "tabs": [], "active": 0},
                    {"id": 7, "tabs": [], "active": 0},
                    {"id": 13, "tabs": [], "active": 0},
                ],
            },
            ensure_ascii=False,
        ),
        encoding="utf-8",
    )
    (profile / "Default").mkdir()
    # 0.7.36: a hand-made `Default/Cookies` file is deleted by Chromium itself on startup (it
    # treats it as a corrupt DB), which says nothing about the Space migration — use marker
    # files to prove the main profile was not moved away.
    (profile / "Default" / "rmb-main-profile-marker.txt").write_text("main-profile-marker", encoding="utf-8")
    (profile / "rmb-main-profile-marker.txt").write_text("main-profile-marker", encoding="utf-8")
    for legacy in ("space-1", "space-2"):
        (profile / legacy).mkdir()
        (profile / legacy / "Preferences").write_text("{}", encoding="utf-8")
    (profile / "spaces" / "space-3").mkdir(parents=True)
    (profile / "spaces" / "space-3" / "Cache").write_bytes(b"x" * 1024)

    srv, http_port = start_http_server()
    shell_env = os.environ.copy()
    shell_env["RMB_USER_DATA_DIR"] = str(profile)
    shell_env["RMB_REMOTE_DEBUG_PORT"] = str(CDP_PORT)
    shell_env["RMB_CONTROL_PORT"] = str(CTL_PORT)
    shell_env["RMB_UPDATE_URL"] = ""
    shell_env["RMB_CDP_PROBE_PORTS"] = "9"
    shell_proc = None
    mcp_procs = []
    try:
        import subprocess

        shell_proc = subprocess.Popen(
            [str(shell), "--show", "--url=about:blank"],
            env=shell_env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
        wait_until(
            lambda: isinstance(ctl_request(CTL_PORT, "GET", "/control/state").get("busy"), bool)
            and urllib.request.urlopen(f"http://127.0.0.1:{CDP_PORT}/json/version", timeout=2).status == 200,
            40,
            desc="rmb-shell CDP + control ports",
        )
        # Let the startup tab finish loading before driving it.
        time.sleep(1.5)

        # ---------- A. startup migration ----------
        ids = [s.get("id") for s in spaces_on_disk(profile)]
        assert ids == [1, 13], f"filtered spaces.json should keep Space 1 + agent 13, got {ids}"
        backups = list(profile.glob("spaces.json.bak-*"))
        assert backups, "spaces.json backup missing"
        moved = list(profile.glob("spaces.bak-*"))
        assert moved, "legacy space dirs were not moved into spaces.bak-*"
        bak = moved[0]
        assert (bak / "space-1" / "Preferences").exists(), list(bak.iterdir())
        assert (bak / "space-2" / "Preferences").exists()
        assert (bak / "spaces" / "space-3" / "Cache").exists()
        assert not (profile / "space-1").exists()
        assert not (profile / "spaces").exists()
        assert (profile / "Default").is_dir(), "main profile Default/ was moved away"
        assert (profile / "Default" / "rmb-main-profile-marker.txt").read_text(encoding="utf-8") == "main-profile-marker"
        assert (profile / "rmb-main-profile-marker.txt").read_text(encoding="utf-8") == "main-profile-marker"
        st1 = ctl_request(CTL_PORT, "GET", "/control/tabs?space=1")
        assert st1.get("ok") is True, st1
        # 0.7.36: ctl_request returns the parsed body for 4xx too (no HTTPError raised), so
        # the dropped agent Space is asserted on the body itself.
        gone = ctl_request(CTL_PORT, "GET", "/control/tabs?space=13")
        assert gone.get("ok") is False and "not found" in (gone.get("error") or ""), gone
        print("[A] migration ok: empty Spaces dropped, legacy dirs moved, backup written")

        def start_mcp(tag):
            env = os.environ.copy()
            env["RMB_USER_DATA_DIR"] = str(profile)
            env["RMB_CDP_PORT"] = str(CDP_PORT)
            env["RMB_CONTROL_PORT"] = str(CTL_PORT)
            env["RMB_CDP_PROBE_PORTS"] = "9"
            env["RMB_UPDATE_URL"] = ""
            env.pop("RMB_HEADLESS", None)
            log = out_dir / f"task-space-isolation-{tag}-stderr.log"
            client = McpStdio(mcp, env, stderr_path=str(log))
            client.initialize(f"rmb-isolation-{tag}")
            mcp_procs.append(client)
            return client

        mcp_client = start_mcp("a")

        # ---------- B. popup stays in the opener's Agent Space ----------
        task_title = f"iso-{os.getpid()}"
        started = mcp_client.tool_ok("browser_task", {"action": "start", "title": task_title})
        sid = started["space"]["id"]
        assert sid > 0, started
        opener = f"http://127.0.0.1:{http_port}/opener"
        popup_url = f"http://127.0.0.1:{http_port}/popup"
        mcp_client.tool_ok("browser_open", {"url": opener})
        mcp_client.tool_ok(
            "browser_eval",
            # Return a string: the Window object of `window.open` trips
            # "Object reference chain is too long" in the CDP result serialiser.
            {"expression": f"(() => {{ window.open('{popup_url}', '_blank'); return 'opened'; }})()"},
        )
        tabs = wait_until(
            # Wait for the popup tab to be registered *and* have loaded its title: the tab can
            # appear as "New Tab" with an empty url for a moment before the popup's document
            # commits (observed flake on a slow cold start).
            lambda: (lambda r: r if len(r.get("tabs", [])) >= 2
                     and any("POPUP" in (t.get("title") or "") for t in r.get("tabs", [])) else None)(
                ctl_request(CTL_PORT, "GET", f"/control/tabs?space={sid}")
            ),
            15,
            desc="popup registered in the Agent Space",
        )
        assert any("POPUP" in (t.get("title") or "") for t in tabs["tabs"]), tabs
        main_tabs = ctl_request(CTL_PORT, "GET", "/control/tabs?space=1")
        assert all("popup" not in (t.get("url") or "") for t in main_tabs.get("tabs", [])), main_tabs
        assert main_tabs.get("space") == 1, main_tabs
        sess = json.loads((profile / "session.json").read_text(encoding="utf-8"))
        ai_sess = next((s for s in sess.get("spaces", []) if s.get("id") == sid), None)
        assert ai_sess is None or not ai_sess.get("tabs"), f"AI tabs must not persist: {ai_sess}"
        space1_sess = next((s for s in sess.get("spaces", []) if s.get("id") == 1), {})
        assert all("popup" not in (t.get("url") or "") for t in space1_sess.get("tabs", [])), space1_sess
        listed = mcp_client.tool_ok("browser_tabs", {"op": "list"})
        assert len(listed.get("tabs", [])) == 2, listed
        print("[B] popup stays in Agent Space; main Space 1 untouched")

        # ---------- C. cookie shared across Spaces ----------
        mcp_client.tool_ok("browser_open", {"url": opener})
        mcp_client.tool_ok("browser_eval", {"expression": "document.cookie='rmbshare=1; path=/'"})
        cookie_url = f"http://127.0.0.1:{http_port}/cookie"
        req = urllib.request.Request(
            f"http://127.0.0.1:{CTL_PORT}/control/open?url={urllib.parse.quote(cookie_url, safe='')}&space=1",
            method="POST",
            data=b"",
        )
        urllib.request.urlopen(req, timeout=5).read()
        wait_until(
            lambda: any(
                "COOKIE=rmbshare=1" in (t.get("title") or "")
                for t in ctl_request(CTL_PORT, "GET", "/control/tabs?space=1").get("tabs", [])
            ),
            15,
            desc="cookie visible in the user's Space 1",
        )
        print("[C] cookie set in Agent Space is visible in Space 1")

        # ---------- D. handoff / needsUser / resume ----------
        h = mcp_client.tool_ok("browser_task", {"action": "handoff"})
        assert h.get("needsUser") is True and h.get("action") == "handoff", h
        state = ctl_request(CTL_PORT, "GET", "/control/state")
        assert state.get("needsUser") is True, state
        assert state.get("taskActive") is True, state
        err = mcp_client.tool("browser_snapshot", {})
        assert err["isError"] and "user_handoff" in err["text"], err
        err_end = mcp_client.tool("browser_task", {"action": "end"})
        assert err_end["isError"] and "user_handoff" in err_end["text"], err_end
        resumed = mcp_client.tool_ok("browser_task", {"action": "start", "title": task_title})
        assert resumed["space"]["id"] == sid, f"same-title start must reuse the Space: {resumed}"
        state = ctl_request(CTL_PORT, "GET", "/control/state")
        assert state.get("needsUser") is False, state
        listed = mcp_client.tool_ok("browser_tabs", {"op": "list"})
        assert len(listed.get("tabs", [])) == 2, listed
        print("[D] handoff/needsUser/resume ok, pages intact")

        # ---------- E. MCP restart adopts the live task Space ----------
        mcp_client.close()
        mcp_procs.remove(mcp_client)
        state_before = ctl_request(CTL_PORT, "GET", "/control/state")
        assert state_before.get("taskSpace") == sid, state_before
        mcp_client = start_mcp("b")
        listed = mcp_client.tool_ok("browser_tabs", {"op": "list"})
        assert len(listed.get("tabs", [])) == 2, listed
        state_after = ctl_request(CTL_PORT, "GET", "/control/state")
        assert state_after.get("taskSpace") == sid, state_after
        names = [s.get("name") for s in spaces_on_disk(profile) if s.get("name") == task_title]
        assert len(names) == 1, f"restart must not create a second task Space: {names}"
        snap = mcp_client.tool_ok("browser_snapshot", {})
        assert "space " + str(sid) in snap.get("state", ""), snap.get("state")
        print("[E] MCP restart adopts the existing task Space")

        print("TASK SPACE ISOLATION OK")
        return 0
    finally:
        for c in mcp_procs:
            try:
                c.close()
            except Exception:
                pass
        if shell_proc is not None:
            kill_tree(shell_proc.pid)
        srv.shutdown()
        shutil.rmtree(profile, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
