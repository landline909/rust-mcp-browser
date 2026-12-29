"""Cold-start regression for 0.7.28: MCP launches the visible Agent-window shell on demand.

With no rmb-shell running, the first MCP tool call must:
  1. launch `rmb-shell.exe --show` with a free CDP/control port pair (temporary profile here),
  2. report the RMBrowser server identity (renamed from rmb-browser),
  3. open the AI task in its own visible Agent window / task Space,
  4. reuse the same shell for the rest of the task, and
  5. close the Agent window + task Space on `browser_task end` while the shell stays alive
     with the user's main window on Space 1.

Usage:
  python tests/mcp_cold_start.py [path-to-rust-mcp-browser.exe] [path-to-rmb-shell.exe]
                                 [--out DIR] [--keep-shell]

Preconditions:
  * Windows desktop test: a new visible RM 浏览器 window is cold-started for a few seconds
    and torn down in `finally`. Uses a temporary profile, a dead probe port
    (`RMB_CDP_PROBE_PORTS=9`) and a free port pair picked by the MCP server, so a user's
    own RM 浏览器 on 9222/9223 is neither attached to nor touched. It is fine to leave it
    open; only the shell process this test launched (from the MCP log line) is killed.
  * Uses the local tests/fixture.html page, no network access required.
"""
import argparse
import json
import os
import re
import shutil
import sys
import tempfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from agent_harness import (  # noqa: E402
    McpStdio,
    ctl_request,
    find_visible_window,
    has_process,
    kill_tree,
    pick,
    user32,
    wait_until,
)

ROOT = Path(__file__).resolve().parent.parent
FIXTURE = (ROOT / "tests" / "fixture.html").as_uri()
OUT = ROOT / "tests" / "out"
LAUNCH_RE = re.compile(r"starting rmb-shell \(visible\) pid (\d+) on CDP (\d+) / control (\d+)")


def visible_windows_of_pid(pid):
    """Visible top-level windows owned by `pid` -> [(hwnd, title, (w, h))]."""
    import ctypes
    import ctypes.wintypes as wt

    found = []

    @ctypes.WINFUNCTYPE(wt.BOOL, ctypes.c_void_p, wt.LPARAM)
    def cb(h, _lp):
        if not user32.IsWindowVisible(h):
            return True
        owner = wt.DWORD()
        user32.GetWindowThreadProcessId(h, ctypes.byref(owner))
        if owner.value != pid:
            return True
        buf = ctypes.create_unicode_buffer(512)
        user32.GetWindowTextW(h, buf, 512)
        rc = wt.RECT()
        user32.GetWindowRect(h, ctypes.byref(rc))
        found.append((h, buf.value, (rc.right - rc.left, rc.bottom - rc.top)))
        return True

    user32.EnumWindows(cb, 0)
    return found


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("mcp", nargs="?", help="rust-mcp-browser.exe (or RMB_TEST_MCP)")
    ap.add_argument("shell", nargs="?", help="rmb-shell.exe (or RMB_TEST_SHELL / RMB_SHELL_PATH)")
    ap.add_argument("--out", default=str(OUT), help="log directory")
    ap.add_argument("--keep-shell", action="store_true", help="leave the cold-started shell running (debug)")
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
            os.environ.get("RMB_SHELL_PATH"),
            ROOT / "target" / "x86_64-pc-windows-msvc" / "release" / "rmb-shell.exe",
            mcp_exe.parent / "rmb-shell.exe",
            Path(r"D:/AI/workbuddy/tools/cef-probe/target/x86_64-pc-windows-msvc/release/rmb-shell.exe"),
        ],
        "RMB_TEST_SHELL",
    )
    out_dir = Path(args.out)
    out_dir.mkdir(parents=True, exist_ok=True)

    if has_process("rmb-shell.exe"):
        print("[note] another rmb-shell.exe is running (user's RM 浏览器); cold start is still forced")
        print("       via RMB_CDP_PROBE_PORTS=9 + temp profile and will not attach to it")
    print("mcp:", mcp_exe)
    print("shell:", shell_exe)

    profile = Path(tempfile.mkdtemp(prefix="rmb-cold-"))
    title = f"cold-start-{os.getpid()}"
    stderr_log = out_dir / "mcp-cold-start-mcp.log"
    mcp = None
    shell_pid = 0
    ctl_port = 0

    try:
        env = os.environ.copy()
        env["RMB_USER_DATA_DIR"] = str(profile)
        env["RMB_SHELL_PATH"] = str(shell_exe)
        env["RMB_DEBUG_UI"] = "1"  # inherited by the shell the MCP launches -> /control/dev/ui works
        env["RMB_CDP_PROBE_PORTS"] = "9"  # never probe the user's 9222 while testing cold start
        for k in ("RMB_CDP_PORT", "RMB_CDP_WS", "RMB_CONTROL_PORT", "RMB_HEADLESS"):
            env.pop(k, None)
        mcp = McpStdio(mcp_exe, env, stderr_path=stderr_log)

        info = mcp.initialize("cold-start")
        server = info["serverInfo"]
        assert server.get("name") == "RMBrowser", server
        print(f"[mcp] initialize -> {server}")

        # First tool call triggers the cold launch of rmb-shell.
        t0 = time.time()
        started = mcp.tool("browser_task", {"action": "start", "title": title}, timeout=120)
        elapsed = round(time.time() - t0, 1)
        assert not started["isError"], f"start failed: {started['text'][:500]}"
        st_json = json.loads(started["text"])
        assert st_json.get("ok"), st_json
        task_space_id = st_json["space"]["id"]

        def read_launch():
            txt = stderr_log.read_text(encoding="utf-8", errors="replace") if stderr_log.exists() else ""
            if "auto-attach rmb-shell" in txt:
                raise AssertionError("MCP auto-attached to an existing shell instead of cold-starting")
            m = LAUNCH_RE.search(txt)
            return (int(m.group(1)), int(m.group(2)), int(m.group(3))) if m else None

        shell_pid, cdp_port, ctl_port = wait_until(read_launch, 15, desc="rmb-shell launch line in MCP log")
        log_text = stderr_log.read_text(encoding="utf-8", errors="replace")
        assert "falling back to a headless browser" not in log_text, "MCP fell back to headless Edge/Chrome"
        assert "rmb-shell not found" not in log_text, "MCP could not find rmb-shell even with RMB_SHELL_PATH"
        print(f"[cold] MCP launched rmb-shell pid={shell_pid} cdp={cdp_port} control={ctl_port} in {elapsed}s")

        def state():
            return ctl_request(ctl_port, "GET", "/control/state")

        def devui():
            return ctl_request(ctl_port, "GET", "/control/dev/ui")

        s0 = state()
        assert s0["taskActive"] is True and s0["space"] == task_space_id, s0
        wait_until(lambda: any(w[2][0] >= 600 and w[2][1] >= 400 for w in visible_windows_of_pid(shell_pid)),
                   15, desc="visible main window of the cold-started shell")
        # 0.7.37: the Agent window starts hidden (silent background task); the user opens it
        # from the Space list (`/control/space?op=use`).
        assert find_visible_window(title)[0] is None, "Agent window must start hidden (silent background)"
        used = ctl_request(ctl_port, "POST", f"/control/space?op=use&id={task_space_id}")
        assert used.get("ok"), used
        hwnd, wtitle = wait_until(
            lambda: find_visible_window(title)[0] and find_visible_window(title), 15, desc="visible Agent window"
        )
        ui0 = devui()
        assert ui0.get("ok") and ui0["space"]["id"] == 1 and ui0["space"]["name"] == "Space 1", ui0
        print(f"[cold] visible shell window + Agent window {wtitle!r}; main {ui0['space']}")

        opened = mcp.tool_ok("browser_open", {"url": FIXTURE})
        assert opened.get("title") == "RMB Fixture", opened
        snap = mcp.tool_ok("browser_snapshot", {"max_elements": 12})
        assert "RMB Fixture" in json.dumps(snap, ensure_ascii=False), snap
        assert state()["space"] == task_space_id, state()
        assert devui()["space"]["id"] == 1, devui()
        print("[cold] open + snapshot ok in the cold-started shell's Agent window")

        fin = mcp.tool_ok("browser_task", {"action": "end"})
        assert fin.get("ok") and fin["space"]["closed"] is True, fin
        wait_until(lambda: find_visible_window(title)[0] is None, 12, desc="Agent window closed")
        wait_until(lambda: (lambda s: s["taskActive"] is False and s["space"] == 0)(state()), 8, desc="state cleared")
        ui1 = devui()
        assert ui1["space"]["id"] == 1 and ui1["space"]["name"] == "Space 1", ui1
        assert any(w[2][0] >= 600 and w[2][1] >= 400 for w in visible_windows_of_pid(shell_pid)), (
            "the cold-started shell died with the task (should stay as the user's main window)"
        )
        print(f"[cold] end -> state={state()}; Agent window gone; shell pid {shell_pid} still up on Space 1")
        print(f"COLD START OK (launch {elapsed}s, shell pid {shell_pid}, cdp {cdp_port}, control {ctl_port})")
        return 0
    finally:
        if mcp is not None:
            mcp.close()
        if shell_pid and not args.keep_shell:
            kill_tree(shell_pid)
        time.sleep(0.5)
        shutil.rmtree(profile, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
