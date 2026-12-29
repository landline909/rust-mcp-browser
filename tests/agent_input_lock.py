"""Human / AI mutual exclusion regression for 0.7.33 (Windows desktop).

Covers the task book §5 scenarios for the Agent task window input lock:
  A. setup: an AI task opens its own Agent window with a local counter page (a full-page
     button + an input + a keydown counter in `document.title`); the shield is armed with
     the page content rect (top chrome excluded; 0.7.34: no bottom bar any more, the native
     pill task bar floats over the page) and owned by that window
  B. while the AI owns input (mode 1 Busy) a real mouse click on the Agent page button is
     swallowed (counter unchanged) and the shell logs `[rmb-shield] blocked at`
  C. clicking the bottom-bar 「接管」 unlocks (mode 3) → the same click now counts +1;
     「交还给 Agent」 re-locks → clicks are swallowed again
  D. keyboard lock: while locked, keys aimed at the Agent page (even with the input
     focused) never reach the page; after 「接管」 the same keys type into the input
  E. `browser_task action=handoff` (mode 5 「需要你处理」) leaves the page clickable (+1);
     clicking 「接管」 enters 「你正在控制」 (`takenOver=true, needsUser=false`), the AI's
     `browser_task start` is refused `user_takeover`; 「交还给 Agent」 hands back and the
     same-title `start` succeeds
  F. the user's main window is never locked: clicking its own page button while the AI owns
     the Agent window works
  G. the shield rect follows the Agent window when it moves (poller refresh)

Usage:
  python tests/agent_input_lock.py [path-to-rust-mcp-browser.exe] [path-to-rmb-shell.exe]
                                   [--out DIR]

Starts its own isolated rmb-shell (temp profile, CDP 9353 / control 9354 by default,
override with RMB_TEST_CDP_PORT / RMB_TEST_CTL_PORT) so the user's instance is untouched.
Desktop test: it moves the real mouse / sends real key events (SetCursorPos + mouse_event /
keybd_event), so do not run it unattended on a machine someone is using.
Uses a local HTTP server on 127.0.0.1 — no internet access needed.
"""
import argparse
import http.server
import json
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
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
    kill_tree,
    pick,
    user32,
    wait_until,
    window_rect,
)

ROOT = Path(__file__).resolve().parent.parent
CDP_PORT = int(os.environ.get("RMB_TEST_CDP_PORT", "9353"))
CTL_PORT = int(os.environ.get("RMB_TEST_CTL_PORT", "9354"))
OUT = ROOT / "tests" / "out"
TITLE = f"input-lock-{os.getpid()}"
# 0.7.36: the main window's title IS the active tab's title (`handle_title_change` ->
# `window.set_title(full)`), with no " - RMBrowser" suffix (that suffix is only used for
# torn-off windows and the Ctrl+N popup). Matching the page title finds the main window.
MAIN_TITLE_HINT = "LOCK:main"

# One page for both windows: a full-page button (increments N), an input on top (V = value)
# and a keydown counter (K). Everything is mirrored into document.title so the test can read
# the page state over the plain CDP HTTP target list — `browser_eval` is refused while the
# user holds control, and the title stays readable in every state.
LOCK_HTML = """<!doctype html><meta charset="utf-8"><title>LOCK</title>
<style>
html,body{margin:0;height:100%;font-family:sans-serif}
#hit{position:absolute;left:0;top:0;width:100%;height:100%;border:0;font-size:32px;cursor:pointer}
#inp{position:absolute;left:24px;top:24px;width:280px;height:44px;font-size:22px;z-index:5}
#cnt{position:absolute;left:24px;top:84px;font-size:24px;z-index:5;pointer-events:none}
</style>
<input id="inp" autocomplete="off" oninput="sync()">
<div id="cnt">N=0</div>
<button id="hit" onclick="window.__n=(window.__n||0)+1;sync()"></button>
<script>
var tag = new URLSearchParams(location.search).get('tag') || 'x';
window.__n = 0;
window.__k = 0;
function sync() {
  document.getElementById('cnt').textContent = 'N=' + window.__n;
  document.title = 'LOCK:' + tag + ' N=' + window.__n + ' K=' + window.__k
    + ' V=' + document.getElementById('inp').value;
}
document.addEventListener('keydown', function () { window.__k += 1; sync(); });
sync();
</script>
"""

STATE_RE = re.compile(r"^LOCK:(\w+) N=(\d+) K=(\d+) V=(.*)$")


class Handler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):  # noqa: N802
        path = urllib.parse.urlparse(self.path).path
        if path != "/lock":
            self.send_response(404)
            self.end_headers()
            return
        data = LOCK_HTML.encode("utf-8")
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


def port_in_use(port):
    s = socket.socket()
    s.settimeout(0.3)
    try:
        return s.connect_ex(("127.0.0.1", port)) == 0
    finally:
        s.close()


def type_text(text):
    """Type ASCII letters/digits into the foreground window with real key events."""
    for ch in text:
        scan = user32.VkKeyScanW(ord(ch))
        if scan == -1:
            raise AssertionError(f"cannot type {ch!r} with VkKeyScanW")
        vk = scan & 0xFF
        shift = (scan >> 8) & 0xFF
        if shift & 1:
            user32.keybd_event(0x10, 0, 0, 0)  # SHIFT down
        user32.keybd_event(vk, 0, 0, 0)
        time.sleep(0.04)
        user32.keybd_event(vk, 0, 2, 0)  # KEYEVENTF_KEYUP
        if shift & 1:
            user32.keybd_event(0x10, 0, 2, 0)
        time.sleep(0.06)


def main() -> int:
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

    srv, http_port = start_http_server()
    agent_url = f"http://127.0.0.1:{http_port}/lock?tag=agent"
    main_url = f"http://127.0.0.1:{http_port}/lock?tag=main"
    profile = Path(tempfile.mkdtemp(prefix="rmb-input-lock-"))
    shell_log_path = out_dir / "agent-input-lock-shell.log"
    shell_proc = None
    shell_log = None
    mcp = None

    def state():
        return ctl_request(CTL_PORT, "GET", "/control/state")

    def dev_shield():
        return ctl_request(CTL_PORT, "GET", "/control/dev/shield")

    def armed():
        try:
            return dev_shield()
        except Exception:
            return {"armed": False}

    def devui():
        return ctl_request(CTL_PORT, "GET", "/control/dev/ui")

    def cdp_targets():
        with urllib.request.urlopen(f"http://127.0.0.1:{CDP_PORT}/json/list", timeout=5) as r:
            return json.loads(r.read().decode("utf-8", "replace"))

    def page_state(tag):
        """(N, K, V) parsed from the page title, or None while the page is not there yet."""
        for t in cdp_targets():
            if f"tag={tag}" not in (t.get("url") or ""):
                continue
            m = STATE_RE.match((t.get("title") or "").strip())
            if m and m.group(1) == tag:
                return int(m.group(2)), int(m.group(3)), m.group(4)
        return None

    def wait_page(tag, n=None, k=None, v=None, timeout=15, desc=""):
        def ok():
            st = page_state(tag)
            if st is None:
                return None
            pn, pk, pv = st
            if n is not None and pn != n:
                return None
            if k is not None and pk != k:
                return None
            if v is not None and pv != v:
                return None
            return st

        return wait_until(ok, timeout, desc=desc or f"page {tag} state")

    def log_text():
        try:
            return shell_log_path.read_text(encoding="utf-8", errors="replace")
        except Exception:
            return ""

    def scale_of(hwnd):
        try:
            dpi = user32.GetDpiForWindow(hwnd)
        except Exception:
            dpi = 96
        return (dpi or 96) / 96.0

    def agent_hwnd():
        hwnd, _ = find_visible_window(TITLE)
        return hwnd

    def focus_window(hwnd):
        user32.ShowWindow(hwnd, 5)  # SW_SHOW
        user32.SetForegroundWindow(hwnd)
        time.sleep(0.35)

    def press_primary(pred, desc):
        """Click the real bottom-bar primary button until `pred()` turns true."""
        last_err = None
        for attempt in range(3):
            hwnd = agent_hwnd()
            assert hwnd, f"Agent window {TITLE!r} not visible ({desc})"
            focus_window(hwnd)
            x, y = agent_button_xy(hwnd, "primary", False, ctl_port=CTL_PORT)
            click(x, y)
            try:
                wait_until(pred, 3.0, desc=desc)
                return
            except AssertionError as e:
                last_err = e
                if attempt == 0:
                    time.sleep(0.4)
        raise AssertionError(f"bottom-bar primary click did not reach {desc}: {last_err}; state={state()}")

    # Page-content geometry of the Agent window, captured from the armed shield rect (the
    # rect is the content view's physical screen bounds: below the chrome, above the bar).
    content = {"rect": None}

    def capture_content():
        a = armed()
        if a.get("armed") and content["rect"] is None:
            content["rect"] = tuple(a["rect"])
        return content["rect"]

    def click_agent_page():
        hwnd = agent_hwnd()
        focus_window(hwnd)
        rect = capture_content()
        assert rect, "shield rect (Agent page content) was never captured"
        click(rect[0] + int(rect[2] * 0.65), rect[1] + int(rect[3] * 0.5))

    def click_agent_input():
        hwnd = agent_hwnd()
        focus_window(hwnd)
        rect = capture_content()
        assert rect, "shield rect (Agent page content) was never captured"
        s = scale_of(hwnd)
        # The input sits at page (24, 24) DIP, 280x44 -> click its middle.
        click(rect[0] + int(164 * s), rect[1] + int(46 * s))

    def click_agent_tab_chip():
        """Click the Agent window's tab chip: focuses the page view without touching the page
        (the shield must leave the top chrome clickable)."""
        hwnd = agent_hwnd()
        focus_window(hwnd)
        rc = window_rect(hwnd)
        s = scale_of(hwnd)
        click(rc.left + int(100 * s), rc.top + int(19 * s))

    try:
        # ---- isolated rmb-shell (visible, debug UI for /control/dev/*) ----
        shell_env = os.environ.copy()
        shell_env["RMB_USER_DATA_DIR"] = str(profile)
        shell_env["RMB_REMOTE_DEBUG_PORT"] = str(CDP_PORT)
        shell_env["RMB_CONTROL_PORT"] = str(CTL_PORT)
        shell_env["RMB_UPDATE_URL"] = ""
        shell_env["RMB_DEBUG_UI"] = "1"
        shell_log = open(shell_log_path, "w", encoding="utf-8")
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
        wait_until(lambda: any(t.get("type") == "page" for t in cdp_targets()), 12, desc="first page target")
        time.sleep(1.0)
        ui0 = devui()
        assert ui0.get("ok") and ui0.get("space"), ui0
        main_space_id = ui0["space"]["id"]

        # ---- MCP server attached to this isolated shell ----
        mcp_env = os.environ.copy()
        mcp_env["RMB_USER_DATA_DIR"] = str(profile)
        mcp_env["RMB_CDP_PORT"] = str(CDP_PORT)
        mcp_env["RMB_CONTROL_PORT"] = str(CTL_PORT)
        mcp_env.pop("RMB_HEADLESS", None)
        mcp = McpStdio(mcp_exe, mcp_env, stderr_path=out_dir / "agent-input-lock-mcp.log")
        mcp.initialize("agent-input-lock")

        # ---- A. setup: Agent task window + page, shield armed on its content rect ----
        st = mcp.tool_ok("browser_task", {"action": "start", "title": TITLE})
        assert st.get("ok") and st["space"]["id"] > 0, st
        task_space_id = st["space"]["id"]
        assert task_space_id != main_space_id, (task_space_id, main_space_id)
        mcp.tool_ok("browser_open", {"url": agent_url})
        # 0.7.37: the Agent window starts hidden (silent background task). Open it the way a
        # user does from the Space list before driving the on-screen mouse/keyboard checks.
        assert find_visible_window(TITLE)[0] is None, "Agent window must start hidden (silent background)"
        used = ctl_request(CTL_PORT, "POST", f"/control/space?op=use&id={task_space_id}")
        assert used.get("ok"), used
        hwnd = wait_until(lambda: agent_hwnd() or None, 15, desc="Agent window visible")
        wait_page("agent", n=0, k=0, v="", desc="agent page loaded")
        rc = window_rect(hwnd)
        wait_until(lambda: armed().get("armed") is True, 8, desc="input shield armed")
        sh = dev_shield()
        rx, ry, rw, rh = sh["rect"]
        assert sh["owner"] == hwnd, (sh, hwnd)
        # The rect is the page content only: inside the window, below the top chrome. 0.7.34
        # dropped the CEF bottom bar (the native pill task bar floats over the page), so the
        # page content now runs down to the client bottom.
        assert rc.left <= rx and rc.top < ry, (rc.left, rc.top, sh)
        assert rx + rw <= rc.right + 2 and ry + rh <= rc.bottom, (sh, rc.bottom)
        assert ry + rh >= rc.bottom - 40, (sh, rc.bottom)
        assert ry >= rc.top + 40, (sh, rc.top)
        assert rw > 300 and rh > 200, sh
        content["rect"] = (rx, ry, rw, rh)
        print(f"[A] shield armed rect={sh['rect']} owner={sh['owner']} window={rc.left},{rc.top},{rc.right},{rc.bottom}")

        # main window page (for F): open in the user's own Space
        req = urllib.request.Request(
            f"http://127.0.0.1:{CTL_PORT}/control/open?url={urllib.parse.quote(main_url, safe='')}&space={main_space_id}",
            method="POST",
            data=b"",
        )
        urllib.request.urlopen(req, timeout=5).read()
        wait_page("main", n=0, k=0, v="", desc="main page loaded")
        print("[A] main window page loaded in Space", main_space_id)

        # ---- B. locked click on the Agent page is swallowed ----
        click_agent_page()
        time.sleep(0.6)
        assert page_state("agent")[:1] == (0,), f"locked click changed the page: {page_state('agent')}"
        wait_until(lambda: "[rmb-shield] blocked at" in log_text(), 4, desc="[rmb-shield] blocked log")
        assert "[rmb-shield] arm" in log_text(), "missing [rmb-shield] arm log"
        print("[B] locked click swallowed; [rmb-shield] blocked at logged")

        # ---- C. 接管 unlocks, 交还给 Agent re-locks ----
        press_primary(lambda: state()["takenOver"] is True, "takeover")
        s1 = state()
        assert s1["takenOver"] is True and s1["needsUser"] is False and s1["taskActive"] is True, s1
        wait_until(lambda: armed().get("armed") is False, 5, desc="shield disarmed after takeover")
        click_agent_page()
        wait_page("agent", n=1, desc="page click counts after takeover")
        press_primary(lambda: state()["takenOver"] is False, "handback")
        wait_until(lambda: armed().get("armed") is True, 5, desc="shield re-armed after handback")
        click_agent_page()
        time.sleep(0.6)
        assert page_state("agent")[0] == 1, f"click after handback should be swallowed: {page_state('agent')}"
        print("[C] 接管 -> click +1; 交还给 Agent -> click swallowed again")

        # ---- D. keyboard lock on the Agent page ----
        # Locked: the page view has focus (tab chip click), keys must not reach the page.
        click_agent_tab_chip()
        # `browser_eval` is still allowed while the AI is Busy (mode 1): prove the page really
        # holds keyboard focus so the negative check below is not vacuous.
        assert mcp.tool_ok("browser_eval", {"expression": "document.hasFocus()"}) is True
        type_text("abc")
        time.sleep(0.5)
        st_a = page_state("agent")
        assert st_a[1] == 0 and st_a[2] == "", f"locked typing reached the page: {st_a}"
        # 接管 -> typing works and fills the input.
        press_primary(lambda: state()["takenOver"] is True, "takeover for typing")
        wait_until(lambda: armed().get("armed") is False, 5, desc="shield disarmed")
        click_agent_input()
        time.sleep(0.25)
        type_text("abc")
        wait_page("agent", k=3, v="abc", desc="typing works after takeover")
        # 交还给 Agent -> the input keeps focus but keys are swallowed again.
        press_primary(lambda: state()["takenOver"] is False, "handback for typing")
        wait_until(lambda: armed().get("armed") is True, 5, desc="shield re-armed")
        click_agent_tab_chip()
        time.sleep(0.25)
        assert mcp.tool_ok("browser_eval", {"expression": "document.hasFocus()"}) is True
        type_text("xyz")
        time.sleep(0.5)
        st_b = page_state("agent")
        assert st_b[1] == 3 and st_b[2] == "abc", f"locked typing leaked into the page: {st_b}"
        print("[D] keyboard lock ok: locked keys dropped, unlocked typing fills the input, re-locked keys dropped")

        # ---- D2. the Agent window's address bar keeps its keys while the page is locked ----
        # (0.7.36 IME fix: the WH_KEYBOARD_LL shield swallows page-targeted keys before the
        # IME can commit them, but must let the chrome through — address bar typing / IME
        # keeps working while the page is locked.)
        hwnd = agent_hwnd()
        rc = window_rect(hwnd)
        s = scale_of(hwnd)
        address_bar = None
        for (xd, yd) in [(300, 72), (300, 66), (300, 78), (400, 72), (240, 72), (500, 72)]:
            focus_window(hwnd)
            click(rc.left + int(xd * s), rc.top + int(yd * s))
            time.sleep(0.4)
            type_text("a")
            time.sleep(0.35)
            if "[rmb-shield] key passed to chrome focus vk=0x41" in log_text():
                address_bar = (xd, yd)
                break
        assert address_bar, "address bar keys were swallowed (or the address bar was not found)"
        click_agent_tab_chip()
        time.sleep(0.3)
        print("[D2] address bar keeps keys while the page is locked at", address_bar)

        # ---- E. handoff (mode 5): page clickable, 接管 is a real takeover ----
        h = mcp.tool_ok("browser_task", {"action": "handoff"})
        assert h.get("needsUser") is True, h
        s2 = state()
        assert s2["needsUser"] is True and s2["takenOver"] is False and s2["taskActive"] is True, s2
        wait_until(lambda: armed().get("armed") is False, 5, desc="shield disarmed in handoff")
        n_before = page_state("agent")[0]
        click_agent_page()
        wait_page("agent", n=n_before + 1, desc="handoff page clickable")
        press_primary(
            lambda: (lambda s: s["takenOver"] is True and s["needsUser"] is False)(state()),
            "takeover from needsUser",
        )
        s3 = state()
        assert s3["takenOver"] is True and s3["needsUser"] is False, s3
        mcp.expect_tool_error("browser_task", {"action": "start", "title": TITLE}, "user_takeover")
        mcp.expect_tool_error("browser_snapshot", {}, "user_takeover")
        press_primary(lambda: state()["takenOver"] is False, "handback after handoff")
        wait_until(lambda: armed().get("armed") is True, 5, desc="shield re-armed")
        resumed = mcp.tool_ok("browser_task", {"action": "start", "title": TITLE})
        assert resumed["space"]["id"] == task_space_id, resumed
        s4 = state()
        assert s4["takenOver"] is False and s4["needsUser"] is False and s4["taskActive"] is True, s4
        print(f"[E] handoff clickable; 接管 -> takenOver=True needsUser=False; start refused user_takeover; 交还 -> start ok ({s4})")

        # ---- F. the user's main window is never locked ----
        main_hwnd, main_title = wait_until(
            lambda: find_visible_window(MAIN_TITLE_HINT)[0] and find_visible_window(MAIN_TITLE_HINT),
            8,
            desc="main window visible",
        )
        focus_window(main_hwnd)
        mrc = window_rect(main_hwnd)
        mw, mh = mrc.right - mrc.left, mrc.bottom - mrc.top
        click(mrc.left + int(mw * 0.5), mrc.top + int(mh * 0.55))
        wait_page("main", n=1, desc="main window click counts while AI controls the Agent window")
        assert page_state("agent")[0] == n_before + 1, page_state("agent")
        print(f"[F] main window not locked (title={main_title[:40]!r}); its page click counted")

        # ---- G. shield rect follows the Agent window ----
        before = dev_shield()["rect"]
        ah = agent_hwnd()
        arc = window_rect(ah)
        dx, dy = 40, 30
        user32.SetWindowPos(ah, 0, arc.left + dx, arc.top + dy, 0, 0, 0x0001 | 0x0004 | 0x0010)
        # SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE
        def moved():
            a = dev_shield()
            if not a.get("armed"):
                return None
            r = a["rect"]
            return a if abs(r[0] - (before[0] + dx)) <= 6 and abs(r[1] - (before[1] + dy)) <= 6 else None

        wait_until(moved, 4, desc="shield rect follows the moved Agent window")
        after = dev_shield()["rect"]
        assert after[2] == before[2] and after[3] == before[3], (before, after)
        print(f"[G] shield rect followed the move: {before} -> {after}")

        # ---- Z. end the task: shield disarms, Agent window closes ----
        fin = mcp.tool_ok("browser_task", {"action": "end"})
        assert fin.get("ok") and fin["space"]["closed"] is True, fin
        wait_until(lambda: armed().get("armed") is False, 5, desc="shield disarmed after end")
        wait_until(lambda: agent_hwnd() is None, 12, desc="Agent window closed")
        print("[Z] task ended: shield disarmed, Agent window closed")

        print("AGENT INPUT LOCK OK")
        return 0
    finally:
        if mcp is not None:
            try:
                mcp.close()
            except Exception:
                pass
        if shell_proc is not None:
            kill_tree(shell_proc.pid)
        try:
            if shell_proc is not None:
                shell_proc.wait(timeout=5)
        except Exception:
            pass
        try:
            if shell_log is not None:
                shell_log.close()
        except Exception:
            pass
        srv.shutdown()
        time.sleep(0.5)
        shutil.rmtree(profile, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
