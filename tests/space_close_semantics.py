"""0.7.44 Space-window close-semantics regression.

Verifies the "× never destroys a Space by accident" contract on a real isolated shell,
driving the same native close paths a user does (`PostMessageW(hwnd, WM_CLOSE, 0, 0)`
to the Agent task window / main window / torn-off tab window):

  A1  Agent window × -> hidden (window + page preserved), main back on the overview,
      task state / Space / tabs untouched; clicking the card shows the same window with
      the same page state (input value, performance.timeOrigin, running counter).
  A2  Busy / handoff: × never ends the task (no task_stopped, no task bar cleared), MCP
      can still evaluate on the hidden page; handoff badge state survives hide + reopen.
  D1  Overview card small × while the AI is working -> refused with a notice; Space and
      hidden Agent window stay alive.
  A3  Stopped + overview card small × -> Space really removed, hidden Agent window
      destroyed (programmatic close still works).
      Last remaining Space cannot be closed (notice "至少保留一个空间").
  F1  `browser_task end` still closes the task Space + Agent window and clears state.
  E1  Torn-off tab window × still just closes that window/tab (main alive).
  B1  Main window × in a Space view -> back to the overview, process alive, tabs kept;
      overview card click returns to the Space.
  B2  Main window × on the overview -> browser really quits (process exits, hidden Agent
      window goes with it).

Usage:
  python tests/space_close_semantics.py [mcp.exe] [rmb-shell.exe]
"""
import argparse
import ctypes
import ctypes.wintypes as wt
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.parse
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from agent_harness import (  # noqa: E402
    McpStdio,
    ctl_request,
    kill_tree,
    pick,
    user32,
    wait_until,
)

ROOT = Path(__file__).resolve().parent.parent
CDP_PORT = int(os.environ.get("RMB_TEST_CDP_PORT", "9357"))
CTL_PORT = int(os.environ.get("RMB_TEST_CTL_PORT", "9358"))
OUT = ROOT / "tests" / "out"
TITLE = f"space-close-{os.getpid()}"
TITLE2 = f"space-close-end-{os.getpid()}"
TITLE3 = f"space-close-quit-{os.getpid()}"
USER_TITLE = f"USER_MAIN_{os.getpid()}"
USER_TITLE2 = f"USER_SECOND_{os.getpid()}"
AGENT_TITLE = f"AGENT_PAGE_{os.getpid()}"

WM_CLOSE = 0x0010

user32.PostMessageW.argtypes = [wt.HWND, ctypes.c_uint, wt.WPARAM, wt.LPARAM]
user32.PostMessageW.restype = wt.BOOL
user32.IsWindow.argtypes = [wt.HWND]
user32.IsWindow.restype = wt.BOOL
user32.IsWindowVisible.argtypes = [wt.HWND]
user32.IsWindowVisible.restype = wt.BOOL


def port_in_use(port):
    import socket

    s = socket.socket()
    s.settimeout(0.3)
    try:
        return s.connect_ex(("127.0.0.1", port)) == 0
    finally:
        s.close()


def data_url(title, extra=""):
    html = (
        f"<title>{title}</title>"
        "<input id=i>"
        "<script>window.__n=0;setInterval(()=>window.__n++,50);window.__origin=performance.timeOrigin;</script>"
        + extra
    )
    return "data:text/html;charset=utf-8," + urllib.parse.quote(html)


def post_wm_close(hwnd):
    assert hwnd, "WM_CLOSE target hwnd is 0"
    ok = user32.PostMessageW(wt.HWND(hwnd), WM_CLOSE, 0, 0)
    assert ok, f"PostMessageW(WM_CLOSE) failed hwnd={hwnd}"


def is_window(hwnd):
    return bool(hwnd) and bool(user32.IsWindow(wt.HWND(hwnd)))


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("mcp", nargs="?", help="rust-mcp-browser.exe (or RMB_TEST_MCP)")
    ap.add_argument("shell", nargs="?", help="rmb-shell.exe (or RMB_TEST_SHELL)")
    ap.add_argument("--out", default=str(OUT), help="log directory")
    args = ap.parse_args()

    mcp_exe = pick(
        [
            args.mcp,
            ROOT / "target" / "x86_64-pc-windows-msvc" / "release" / "rust-mcp-browser.exe",
            ROOT / "target" / "release" / "rust-mcp-browser.exe",
            ROOT / "target" / "debug" / "rust-mcp-browser.exe",
        ],
        "RMB_TEST_MCP",
    )
    shell_exe = pick(
        [
            args.shell,
            os.environ.get("RMB_TEST_SHELL"),
            ROOT / "target" / "x86_64-pc-windows-msvc" / "release" / "rmb-shell.exe",
            Path(r"D:/AI/workbuddy/tools/cef-probe/target/x86_64-pc-windows-msvc/release/rmb-shell.exe"),
        ],
        "RMB_TEST_SHELL",
    )
    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)
    print("mcp:", mcp_exe)
    print("shell:", shell_exe)
    for p in (CDP_PORT, CTL_PORT):
        if port_in_use(p):
            raise SystemExit(f"port {p} is already in use; set RMB_TEST_CDP_PORT / RMB_TEST_CTL_PORT")

    profile = Path(tempfile.mkdtemp(prefix="rmb-space-close-"))
    shell_proc = None
    shell_log = None
    mcp = None

    def state():
        return ctl_request(CTL_PORT, "GET", "/control/state")

    def devui():
        return ctl_request(CTL_PORT, "GET", "/control/dev/ui")

    def spaces():
        r = ctl_request(CTL_PORT, "GET", "/control/spaces")
        assert r.get("ok"), r
        return r

    def find_space(space_id):
        for s in spaces()["spaces"]:
            if s["id"] == space_id:
                return s
        return None

    def agent_entry(space_id):
        for w in devui()["windows"]["agents"]:
            if w["space"] == space_id:
                return w
        return None

    def ctl_post(path):
        return ctl_request(CTL_PORT, "POST", path)

    def eval_js(expr):
        return mcp.tool_ok("browser_eval", {"expression": expr})

    def overview_link(route):
        ctl_post("/control/dev/overview?op=link&arg=" + urllib.parse.quote(route, safe="/"))

    def wait_agent(space_id, visible, timeout=12, desc="agent window state"):
        return wait_until(
            lambda: (lambda e: e if e and e["visible"] is visible and not e["closed"] else None)(
                agent_entry(space_id)
            ),
            timeout,
            desc=desc,
        )

    try:
        shell_env = os.environ.copy()
        shell_env["RMB_USER_DATA_DIR"] = str(profile)
        shell_env["RMB_REMOTE_DEBUG_PORT"] = str(CDP_PORT)
        shell_env["RMB_CONTROL_PORT"] = str(CTL_PORT)
        shell_env["RMB_UPDATE_URL"] = ""
        shell_env["RMB_DEBUG_UI"] = "1"
        shell_log = open(out_dir / "space-close-shell.log", "w", encoding="utf-8")
        shell_proc = subprocess.Popen(
            [str(shell_exe), "--show", "--url=about:blank"],
            env=shell_env,
            stdout=subprocess.DEVNULL,
            stderr=shell_log,
        )

        def shell_ready():
            st = state()
            if not isinstance(st.get("busy"), bool):
                return False
            with urllib.request.urlopen(f"http://127.0.0.1:{CDP_PORT}/json/version", timeout=2):
                pass
            return True

        wait_until(shell_ready, 40, desc="rmb-shell CDP + control ports")
        time.sleep(1.0)
        u0 = devui()
        assert u0.get("ok") and u0["windows"]["main"]["hwnd"], u0
        main_hwnd = u0["windows"]["main"]["hwnd"]
        main_space = find_space(u0["space"]["id"])
        assert main_space and main_space["origin"] == "user", main_space
        main_space_id = main_space["id"]
        print(f"[setup] main hwnd={main_hwnd} space={main_space_id} overview={u0['overviewOpen']}")
        assert u0["overviewOpen"] is False, u0

        # Two user tabs in Space 1 (needed later for the tear-off check).
        ctl_post("/control/open?url=" + urllib.parse.quote(data_url(USER_TITLE), safe=""))
        wait_until(
            lambda: "USER_MAIN" in (devui().get("address") or ""), 10, desc="user tab 1"
        )
        # Let the first data-URL page finish loading/compositing before opening the next tab
        # (opening two tabs within the same load turn can race inside CEF and crash the shell).
        time.sleep(1.5)
        ctl_post("/control/open?url=" + urllib.parse.quote(data_url(USER_TITLE2), safe=""))
        wait_until(
            lambda: "USER_SECOND" in (devui().get("address") or ""), 10, desc="user tab 2"
        )
        time.sleep(1.0)
        user_tabs = find_space(main_space_id)["tabs"]
        assert user_tabs >= 2, user_tabs

        # MCP server attached to this isolated shell.
        mcp_env = os.environ.copy()
        mcp_env["RMB_USER_DATA_DIR"] = str(profile)
        mcp_env["RMB_CDP_PORT"] = str(CDP_PORT)
        mcp_env["RMB_CONTROL_PORT"] = str(CTL_PORT)
        mcp_env.pop("RMB_HEADLESS", None)
        mcp = McpStdio(mcp_exe, mcp_env, stderr_path=out_dir / "space-close-mcp.log")
        info = mcp.initialize("space-close-semantics")
        assert info["serverInfo"]["name"] == "RMBrowser", info

        # Start the AI task (0.7.37: hidden by default) and open a stateful page in it.
        st = mcp.tool_ok("browser_task", {"action": "start", "title": TITLE})
        assert st.get("ok") and st["space"]["id"] > 0, st
        task_space = st["space"]["id"]
        assert task_space != main_space_id
        mcp.tool_ok("browser_open", {"url": data_url(AGENT_TITLE)})
        assert eval_js("document.getElementById('i').value='hello-0.7.44'; document.getElementById('i').value") == "hello-0.7.44"
        origin0 = eval_js("window.__origin")
        used = ctl_post(f"/control/space?op=use&id={task_space}")
        assert used.get("ok"), used
        a_hwnd = wait_agent(task_space, True, desc="agent visible after op=use")["hwnd"]
        assert is_window(a_hwnd)
        task_idx = find_space(task_space)["index"]
        print(f"[setup] AI task space={task_space} idx={task_idx} hwnd={a_hwnd}")

        # ---------------- A1: Agent window × hides + back to overview ----------------
        c0 = eval_js("window.__n")
        post_wm_close(a_hwnd)
        wait_agent(task_space, False, desc="agent hidden after WM_CLOSE")
        wait_until(lambda: devui()["overviewOpen"] is True, 8, desc="overview opened by Agent ×")
        assert is_window(a_hwnd), "Agent window must not be destroyed by a user close"
        s = state()
        assert s["taskActive"] is True and s["space"] == task_space, s
        assert s["stopped"] is False and s["takenOver"] is False, s
        ai_space = find_space(task_space)
        assert ai_space and ai_space["tabs"] >= 1 and ai_space["agentWindow"] == a_hwnd, ai_space
        assert ai_space["agentWindowVisible"] is False, ai_space
        d = devui()
        assert d["windows"]["main"]["visible"] is True, d["windows"]["main"]
        # Page + AI task still alive while hidden.
        c1 = eval_js("window.__n")
        assert c1 >= c0, (c0, c1)
        assert eval_js("document.getElementById('i').value") == "hello-0.7.44"
        print(f"[A1] hidden hwnd={a_hwnd}; overview open; taskActive={s['taskActive']} space={s['space']}; counter {c0}->{c1}")

        # Click the card -> the SAME Agent window comes back with the same page state.
        overview_link(f"space/{task_idx}")
        wait_agent(task_space, True, desc="agent visible after card click")
        wait_until(lambda: devui()["overviewOpen"] is False, 8, desc="overview closed by card")
        assert agent_entry(task_space)["hwnd"] == a_hwnd, "card must show the same Agent window"
        assert eval_js("document.getElementById('i').value") == "hello-0.7.44"
        assert eval_js("window.__origin") == origin0, "page was reloaded (performance.timeOrigin changed)"
        c2 = eval_js("window.__n")
        assert c2 >= c1, (c1, c2)
        print(f"[A1] card reopened same hwnd; input kept; origin kept; counter {c1}->{c2}")

        # ---------------- A2: busy + handoff ----------------
        # Busy: touch the page, close the window again -> no task_stopped, MCP still works.
        assert isinstance(eval_js("document.getElementById('i').value"), str)
        post_wm_close(a_hwnd)
        wait_agent(task_space, False, desc="agent hidden while busy")
        wait_until(lambda: devui()["overviewOpen"] is True, 8, desc="overview open while busy")
        s = state()
        assert s["taskActive"] is True and s["stopped"] is False and s["space"] == task_space, s
        assert eval_js("document.getElementById('i').value") == "hello-0.7.44"
        overview_link(f"space/{task_idx}")
        wait_agent(task_space, True, desc="agent visible again (busy)")
        wait_until(lambda: devui()["overviewOpen"] is False, 8, desc="overview closed (busy)")

        # Handoff: needsUser badge survives a user close + reopen.
        h = mcp.tool_ok("browser_task", {"action": "handoff"})
        assert h.get("needsUser") is True, h
        wait_until(lambda: state()["needsUser"] is True, 8, desc="needsUser set")
        post_wm_close(a_hwnd)
        wait_agent(task_space, False, desc="agent hidden while handoff")
        wait_until(lambda: devui()["overviewOpen"] is True, 8, desc="overview open while handoff")
        s = state()
        assert s["needsUser"] is True and s["taskActive"] is True and s["stopped"] is False, s
        ai_space = find_space(task_space)
        assert ai_space and ai_space["agentWindow"] == a_hwnd, ai_space
        overview_link(f"space/{task_idx}")
        wait_agent(task_space, True, desc="agent visible again (handoff)")
        wait_until(lambda: devui()["overviewOpen"] is False, 8, desc="overview closed (handoff)")
        assert state()["needsUser"] is True
        print("[A2] busy + handoff: × hides only; task state / badge kept; MCP still works")

        # Hide again -> overview open, handoff task active (for D1 guard).
        post_wm_close(a_hwnd)
        wait_agent(task_space, False, desc="agent hidden before D1")
        wait_until(lambda: devui()["overviewOpen"] is True, 8, desc="overview open before D1")

        # ---------------- D1: card small × refused while AI active ----------------
        overview_link(f"close/{task_idx}")
        wait_until(
            lambda: "AI 正在操作" in (devui().get("overviewNotice") or ""),
            8,
            desc="overview notice for refused close",
        )
        assert find_space(task_space) is not None, "AI Space must survive a refused close"
        assert is_window(a_hwnd) and agent_entry(task_space)["visible"] is False
        print("[D1] overview card × refused while AI active:", devui()["overviewNotice"])

        # ---------------- A3: stop + card small × really destroys hidden window ----------------
        ctl_post("/control/stop")
        wait_until(lambda: state()["stopped"] is True, 8, desc="task stopped")
        overview_link(f"close/{task_idx}")
        wait_until(lambda: find_space(task_space) is None, 12, desc="AI Space removed")
        wait_until(lambda: agent_entry(task_space) is None, 12, desc="hidden Agent window destroyed")
        wait_until(lambda: not is_window(a_hwnd), 8, desc="Agent HWND gone")
        s = state()
        assert s["space"] == 0, s
        assert find_space(main_space_id) is not None, "main Space must survive"
        print("[A3] stopped + card × -> Space removed, hidden Agent window destroyed, state space=0")

        # Last remaining Space cannot be closed.
        user_idx = find_space(main_space_id)["index"]
        overview_link(f"close/{user_idx}")
        wait_until(
            lambda: "至少保留一个空间" in (devui().get("overviewNotice") or ""),
            8,
            desc="last-space close refused",
        )
        assert find_space(main_space_id) is not None
        print("[A3] last Space close refused:", devui()["overviewNotice"])

        # ---------------- F1: browser_task end still tears down the task Space ----------------
        ctl_post("/control/resume")
        wait_until(lambda: state()["stopped"] is False, 8, desc="task resumed")
        st2 = mcp.tool_ok("browser_task", {"action": "start", "title": TITLE2})
        assert st2.get("ok") and st2["space"]["id"] > 0 and st2["space"]["id"] != task_space, st2
        task2 = st2["space"]["id"]
        mcp.tool_ok("browser_open", {"url": data_url(AGENT_TITLE + "_2")})
        h2 = wait_agent(task2, False, timeout=10, desc="second task window created hidden")["hwnd"]
        assert is_window(h2)
        fin = mcp.tool_ok("browser_task", {"action": "end"})
        assert fin.get("ok") and fin["space"]["closed"] is True, fin
        wait_until(lambda: find_space(task2) is None, 12, desc="ended task Space removed")
        wait_until(lambda: agent_entry(task2) is None, 12, desc="ended Agent window destroyed")
        wait_until(lambda: not is_window(h2), 8, desc="ended Agent HWND gone")
        s = state()
        assert s["taskActive"] is False and s["space"] == 0, s
        print("[F1] browser_task end -> task Space + hidden Agent window closed, state cleared")

        # ---------------- E1: tear-off window × closes only that window/tab ----------------
        # Back to the user's Space first (overview card click route).
        overview_link(f"space/{user_idx}")
        wait_until(lambda: devui()["overviewOpen"] is False, 8, desc="back to user Space")
        tabs_before = find_space(main_space_id)["tabs"]
        ctl_post("/control/dev/open?what=detach")
        det = wait_until(
            lambda: (
                lambda ds: ds[0] if ds and ds[0]["visible"] and not ds[0]["closed"] else None
            )(devui()["windows"]["detached"]),
            10,
            desc="tear-off window visible",
        )
        det_hwnd = det["hwnd"]
        wait_until(lambda: find_space(main_space_id)["tabs"] == tabs_before - 1, 8, desc="tab detached")
        post_wm_close(det_hwnd)
        wait_until(lambda: len(devui()["windows"]["detached"]) == 0, 10, desc="tear-off window closed")
        wait_until(lambda: not is_window(det_hwnd), 8, desc="tear-off HWND gone")
        assert shell_proc.poll() is None, "main browser must stay alive after tear-off close"
        assert find_space(main_space_id)["tabs"] == tabs_before - 1
        print(f"[E1] tear-off hwnd={det_hwnd} closed; main alive; tabs {tabs_before}->{tabs_before - 1}")

        # ---------------- B1: main × in a Space view -> overview, not quit ----------------
        assert devui()["overviewOpen"] is False
        tabs_now = find_space(main_space_id)["tabs"]
        post_wm_close(main_hwnd)
        wait_until(lambda: devui()["overviewOpen"] is True, 8, desc="main × opened overview")
        time.sleep(0.8)
        assert shell_proc.poll() is None, "main × in a Space view must not quit"
        assert devui()["windows"]["main"]["visible"] is True
        assert find_space(main_space_id)["tabs"] == tabs_now, "tabs must survive main × -> overview"
        overview_link(f"space/{user_idx}")
        wait_until(lambda: devui()["overviewOpen"] is False, 8, desc="card click returns to Space")
        assert find_space(main_space_id)["tabs"] == tabs_now
        assert shell_proc.poll() is None
        print(f"[B1] main × -> overview (process alive, {tabs_now} tabs kept); card returned to Space")

        # ---------------- B2: main × on the overview -> real quit (hidden Agent too) ----------------
        st3 = mcp.tool_ok("browser_task", {"action": "start", "title": TITLE3})
        assert st3.get("ok") and st3["space"]["id"] > 0, st3
        task3 = st3["space"]["id"]
        mcp.tool_ok("browser_open", {"url": data_url(AGENT_TITLE + "_3")})
        h3 = wait_agent(task3, False, timeout=10, desc="third task hidden Agent window")["hwnd"]
        assert is_window(h3)
        ctl_post("/control/dev/overview?op=open")
        wait_until(lambda: devui()["overviewOpen"] is True, 8, desc="overview opened before quit")
        post_wm_close(main_hwnd)
        wait_until(lambda: shell_proc.poll() is not None, 15, desc="main × on overview quits process")
        try:
            shell_proc.wait(timeout=5)
        except Exception:
            pass
        time.sleep(0.6)
        assert not is_window(h3), "hidden Agent window must go away with the process"
        print(f"[B2] main × on overview -> process exited rc={shell_proc.returncode}; hidden Agent hwnd gone")

        print("SPACE CLOSE SEMANTICS OK")
        return 0
    finally:
        if mcp is not None:
            mcp.close()
        kill_tree(shell_proc.pid if shell_proc is not None else None)
        try:
            if shell_proc is not None:
                shell_proc.wait(timeout=5)
        except Exception:
            pass
        try:
            shell_log.close()
        except Exception:
            pass
        time.sleep(0.5)
        shutil.rmtree(profile, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
