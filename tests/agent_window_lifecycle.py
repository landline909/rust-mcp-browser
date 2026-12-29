"""Agent-window lifecycle regression for the 0.7.28 dedicated Agent task window.

Covers the ego-aligned contract added in 0.7.28, driven the way a real user drives it:
  A. one AI task lives in its own Agent window + its own task Space; the main window's
     active Space and the user's page stay untouched (no switch, no covering, no focus steal)
  B. the task bar (0.7.34: the native pill child window `RmbControlPill`) is persistent
     while the task exists and walks the states by clicking its real buttons:
     busy -> 接管 (user_takeover) -> 交还给 Agent -> 终止任务 -> 恢复 AI
     (task_stopped) -> 恢复 AI -> busy
  C. browser_task end closes the Agent window, drops the task Space, clears /control/state
     (`space:0`, `taskActive:false`) and still leaves the user's main window untouched

Usage:
  python tests/agent_window_lifecycle.py [path-to-rust-mcp-browser.exe] [path-to-rmb-shell.exe]
                                         [--no-shots] [--out DIR]

Notes:
  * Starts its own isolated rmb-shell (temp profile, CDP 9347 / control 9348 by default,
    override with RMB_TEST_CDP_PORT / RMB_TEST_CTL_PORT), so the user's instance on
    9222/9223 is never touched.
  * Desktop test: it moves the real mouse cursor to click the Agent window's bottom-bar
    buttons and saves screenshots (tests/out/agent-lifecycle-*.png). Do not run it
    unattended on a machine someone is using; pass --no-shots to skip screenshots only.
  * Uses the local tests/fixture.html page, no network access required.
"""
import argparse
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
    agent_button_xy,
    click,
    ctl_request,
    find_visible_window,
    grab_screen,
    grab_window,
    kill_tree,
    pick,
    user32,
    wait_until,
    window_rect,
)

ROOT = Path(__file__).resolve().parent.parent
CDP_PORT = int(os.environ.get("RMB_TEST_CDP_PORT", "9347"))
CTL_PORT = int(os.environ.get("RMB_TEST_CTL_PORT", "9348"))
FIXTURE = (ROOT / "tests" / "fixture.html").as_uri()
OUT = ROOT / "tests" / "out"
TITLE = f"agent-life-{os.getpid()}"
USER_PAGE_TITLE = f"USER_MAIN_PAGE_{os.getpid()}"


def port_in_use(port):
    import socket

    s = socket.socket()
    s.settimeout(0.3)
    try:
        return s.connect_ex(("127.0.0.1", port)) == 0
    finally:
        s.close()


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("mcp", nargs="?", help="rust-mcp-browser.exe (or RMB_TEST_MCP)")
    ap.add_argument("shell", nargs="?", help="rmb-shell.exe (or RMB_TEST_SHELL)")
    ap.add_argument("--out", default=str(OUT), help="screenshot / log directory")
    ap.add_argument("--no-shots", action="store_true", help="skip screenshots")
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
    shots = []

    def shot(name, hwnd=None):
        if args.no_shots:
            return
        p = out_dir / name
        try:
            if hwnd:
                grab_window(hwnd, p)
            else:
                grab_screen(p)
            shots.append(str(p))
        except Exception as e:
            print(f"  (screenshot {name} skipped: {e})")

    print("mcp:", mcp_exe)
    print("shell:", shell_exe)
    for p in (CDP_PORT, CTL_PORT):
        if port_in_use(p):
            raise SystemExit(f"port {p} is already in use; set RMB_TEST_CDP_PORT / RMB_TEST_CTL_PORT")

    profile = Path(tempfile.mkdtemp(prefix="rmb-agent-life-"))
    spaces_file = profile / "spaces.json"
    shell_proc = None
    shell_log = None
    mcp = None

    def state():
        return ctl_request(CTL_PORT, "GET", "/control/state")

    def devui():
        return ctl_request(CTL_PORT, "GET", "/control/dev/ui")

    def cdp_targets():
        with urllib.request.urlopen(f"http://127.0.0.1:{CDP_PORT}/json/list", timeout=5) as r:
            return json.loads(r.read().decode("utf-8", "replace"))

    def saved_space_names():
        if not spaces_file.exists():
            return []
        try:
            return [s.get("name") for s in json.loads(spaces_file.read_text(encoding="utf-8"))]
        except Exception:
            return []

    def press_and_wait(which, solo, pred, desc):
        """Click a real bottom-bar button (physical mouse) until `pred()` turns true."""
        last_err = None
        for attempt in range(2):
            hwnd, _ = find_visible_window(TITLE)
            assert hwnd, f"Agent window {TITLE!r} is not visible (clicking {desc})"
            x, y = agent_button_xy(hwnd, which, solo, ctl_port=CTL_PORT)
            click(x, y)
            try:
                wait_until(pred, 3.0, desc=desc)
                return
            except AssertionError as e:
                last_err = e
                if attempt == 0:
                    # First click may only activate the window; activate explicitly and retry.
                    user32.SetForegroundWindow(hwnd)
                    time.sleep(0.4)
        shot(f"agent-lifecycle-failed-{desc.split()[0]}.png")
        raise AssertionError(f"button click did not reach {desc}: {last_err}; state={state()}")

    try:
        # ---- isolated rmb-shell (visible, debug UI enabled for /control/dev/ui) ----
        shell_env = os.environ.copy()
        shell_env["RMB_USER_DATA_DIR"] = str(profile)
        shell_env["RMB_REMOTE_DEBUG_PORT"] = str(CDP_PORT)
        shell_env["RMB_CONTROL_PORT"] = str(CTL_PORT)
        shell_env["RMB_UPDATE_URL"] = ""
        shell_env["RMB_DEBUG_UI"] = "1"
        shell_log = open(out_dir / "agent-lifecycle-shell.log", "w", encoding="utf-8")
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
        # Let the first tab settle before opening more tabs (same precaution as task_semantics).
        wait_until(lambda: any(t.get("type") == "page" for t in cdp_targets()), 12, desc="first page target")
        time.sleep(1.0)

        # ---- user's main window: Space 1 with its own page ----
        ui0 = devui()
        assert ui0.get("ok") and ui0.get("space"), ui0
        main_space_id = ui0["space"]["id"]
        main_space_name = ui0["space"]["name"]
        assert main_space_name == "Space 1", ui0
        print(f"[main] startup space: id={main_space_id} name={main_space_name!r}")

        user_page = "data:text/html;charset=utf-8," + urllib.parse.quote(
            f"<title>{USER_PAGE_TITLE}</title><button id=u>user</button>"
        )
        ctl_request(CTL_PORT, "POST", f"/control/open?url={urllib.parse.quote(user_page, safe='')}")
        wait_until(lambda: any(USER_PAGE_TITLE in (t.get("title") or "") for t in cdp_targets()), 10, desc="user page target")
        ui1 = devui()
        assert ui1["space"]["id"] == main_space_id, ui1
        assert "USER_MAIN_PAGE" in ui1.get("address", "") or urllib.parse.quote("USER_MAIN_PAGE") in ui1.get("address", ""), ui1
        user_address = ui1["address"]
        print(f"[main] user page open, address kept: {user_address[:70]}...")

        # ---- MCP server attached to this isolated shell ----
        mcp_env = os.environ.copy()
        mcp_env["RMB_USER_DATA_DIR"] = str(profile)
        mcp_env["RMB_CDP_PORT"] = str(CDP_PORT)
        mcp_env["RMB_CONTROL_PORT"] = str(CTL_PORT)
        mcp_env.pop("RMB_HEADLESS", None)
        mcp = McpStdio(mcp_exe, mcp_env, stderr_path=out_dir / "agent-lifecycle-mcp.log")
        info = mcp.initialize("agent-window-lifecycle")
        assert info["serverInfo"]["name"] == "RMBrowser", info
        print(f"[mcp] initialize -> {info['serverInfo']}")

        # ---- A. task starts in its own Agent window / task Space ----
        st = mcp.tool_ok("browser_task", {"action": "start", "title": TITLE})
        assert st.get("ok") and st["space"]["id"] > 0, st
        task_space_id = st["space"]["id"]
        assert task_space_id != main_space_id, (task_space_id, main_space_id)
        # 0.7.37: the Agent window starts hidden — silent background task, never a pop-up.
        # The user opens it from the Space list / overview (`/control/space?op=use`), and it
        # becomes a normal visible window again.
        assert find_visible_window(TITLE)[0] is None, "Agent window must start hidden (silent background)"
        used = ctl_request(CTL_PORT, "POST", f"/control/space?op=use&id={task_space_id}")
        assert used.get("ok"), used
        hwnd, wtitle = wait_until(
            lambda: find_visible_window(TITLE)[0] and find_visible_window(TITLE), 12, desc="Agent window visible"
        )
        rc = window_rect(hwnd)
        vx, vy = user32.GetSystemMetrics(76), user32.GetSystemMetrics(77)
        vw, vh = user32.GetSystemMetrics(78), user32.GetSystemMetrics(79)
        assert rc.left >= vx and rc.top >= vy and rc.right <= vx + vw and rc.bottom <= vy + vh, (
            f"Agent window not on screen: {rc.left},{rc.top},{rc.right},{rc.bottom} in {vx},{vy},{vw}x{vh}"
        )
        assert rc.right - rc.left > 300 and rc.bottom - rc.top > 200, (rc.left, rc.top, rc.right, rc.bottom)
        time.sleep(0.6)

        s1 = state()
        assert s1["taskActive"] is True, s1
        assert s1["space"] == task_space_id, s1
        assert s1["takenOver"] is False and s1["stopped"] is False, s1
        # main window untouched: same active Space, same address, user page still alive
        ui2 = devui()
        assert ui2["space"]["id"] == main_space_id and ui2["space"]["name"] == main_space_name, ui2
        assert ui2["address"] == user_address, (ui2["address"], user_address)
        assert any(USER_PAGE_TITLE in (t.get("title") or "") for t in cdp_targets()), cdp_targets()
        print(f"[A] Agent window visible {wtitle!r} rect={rc.left},{rc.top},{rc.right},{rc.bottom}; state={s1}")

        opened = mcp.tool_ok("browser_open", {"url": FIXTURE})
        assert opened.get("title") == "RMB Fixture", opened
        snap = mcp.tool_ok("browser_snapshot", {"max_elements": 12})
        assert "RMB Fixture" in json.dumps(snap, ensure_ascii=False), snap
        ui3 = devui()
        assert ui3["space"]["id"] == main_space_id, ui3
        assert ui3["address"] == user_address, (ui3["address"], user_address)
        shot("agent-lifecycle-busy.png", hwnd=hwnd)
        print("[A] AI page opened in its own Space; main Space/address unchanged")

        # ---- B. busy -> 接管 (user_takeover) ----
        press_and_wait("primary", False, lambda: state()["takenOver"] is True, "takeover")
        s2 = state()
        assert s2["taskActive"] is True and s2["space"] == task_space_id, s2
        mcp.expect_tool_error("browser_snapshot", {"max_elements": 5}, "user_takeover")
        shot("agent-lifecycle-taken.png", hwnd=hwnd)
        print(f"[B] 接管 -> {s2}; AI calls refused with user_takeover")

        # ---- B. 交还给 Agent -> busy again ----
        def handed_back():
            s = state()
            return not s["takenOver"] and not s["stopped"]

        press_and_wait("primary", False, handed_back, "handback")
        s3 = state()
        assert s3["taskActive"] is True and s3["space"] == task_space_id, s3
        mcp.tool_ok("browser_snapshot", {"max_elements": 5})
        print(f"[B] 交还给 Agent -> {s3}; AI calls resume")

        # ---- B. 终止任务 -> task_stopped (no tabs/Space torn down) ----
        targets_before = sorted(t.get("url", "") for t in cdp_targets())
        press_and_wait("stop", False, lambda: state()["stopped"] is True, "stop")
        s4 = state()
        assert s4["taskActive"] is True and s4["takenOver"] is False and s4["space"] == task_space_id, s4
        mcp.expect_tool_error("browser_snapshot", {"max_elements": 5}, "task_stopped")
        targets_after = sorted(t.get("url", "") for t in cdp_targets())
        assert targets_after == targets_before, (targets_before, targets_after)
        shot("agent-lifecycle-stopped.png", hwnd=hwnd)
        print(f"[B] 终止任务 -> {s4}; AI calls refused with task_stopped")

        # ---- B. 恢复 AI -> busy again ----
        press_and_wait("primary", True, lambda: state()["stopped"] is False, "resume")
        s5 = state()
        assert s5["taskActive"] is True and s5["takenOver"] is False and s5["space"] == task_space_id, s5
        mcp.tool_ok("browser_snapshot", {"max_elements": 5})
        print(f"[B] 恢复 AI -> {s5}; AI calls resume")

        # ---- C. browser_task end closes the Agent window / task Space ----
        fin = mcp.tool_ok("browser_task", {"action": "end"})
        assert fin.get("ok") and fin["space"]["closed"] is True, fin
        wait_until(lambda: find_visible_window(TITLE)[0] is None, 12, desc="Agent window closed")
        wait_until(lambda: (lambda s: s["taskActive"] is False and s["space"] == 0)(state()), 8, desc="state cleared")
        s6 = state()
        time.sleep(0.6)
        ui4 = devui()
        assert ui4["space"]["id"] == main_space_id and ui4["space"]["name"] == main_space_name, ui4
        assert ui4["address"] == user_address, (ui4["address"], user_address)
        assert any(USER_PAGE_TITLE in (t.get("title") or "") for t in cdp_targets()), cdp_targets()
        assert TITLE not in saved_space_names(), saved_space_names()
        shot("agent-lifecycle-ended.png")
        print(f"[C] end -> state={s6}; Agent window gone; task Space dropped; main still space {main_space_id}")

        print("AGENT WINDOW LIFECYCLE OK")
        if shots:
            print("shots:", ", ".join(shots))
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
        time.sleep(0.6)
        shutil.rmtree(profile, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
