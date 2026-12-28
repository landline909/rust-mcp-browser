"""Shared helpers for the 0.7.28 desktop regression scripts.

Used by `tests/agent_window_lifecycle.py` and `tests/mcp_cold_start.py` only.
The older `tests/smoke.py` and `tests/task_semantics.py` stay self-contained.

Windows-only: uses ctypes Win32 (EnumWindows / GetWindowRect / PrintWindow /
SetCursorPos + mouse_event) to locate the Agent window, click its bottom-bar
buttons and capture evidence screenshots.
"""
import ctypes
import ctypes.wintypes as wt
import json
import os
import queue
import subprocess
import threading
import time
import urllib.error
import urllib.request

try:
    ctypes.windll.shcore.SetProcessDpiAwareness(2)
except Exception:
    pass

user32 = ctypes.windll.user32
gdi32 = ctypes.windll.gdi32


def pick(candidates, env_name):
    env = os.environ.get(env_name)
    if env:
        from pathlib import Path

        return Path(env)
    from pathlib import Path

    for c in candidates:
        if c and Path(c).is_file():
            return Path(c)
    raise SystemExit(f"binary not found for {env_name}; set {env_name} or pass it as an argument")


def kill_tree(pid):
    if not pid:
        return
    try:
        subprocess.run(
            ["taskkill", "/T", "/F", "/PID", str(pid)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=15,
        )
    except Exception:
        pass


def has_process(image_name):
    """True when a process with this image name (e.g. `rmb-shell.exe`) is running."""
    try:
        out = subprocess.run(
            ["tasklist", "/FI", f"IMAGENAME eq {image_name}", "/NH"],
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=15,
        ).stdout
    except Exception:
        return False
    return image_name.lower() in out.lower()


def ctl_request(port, method, path, timeout=10):
    """Call the shell's /control HTTP endpoint; 4xx/409 JSON bodies are parsed too."""
    req = urllib.request.Request(
        f"http://127.0.0.1:{port}{path}",
        method=method,
        data=b"" if method == "POST" else None,
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            body = r.read().decode("utf-8", "replace")
    except urllib.error.HTTPError as e:
        body = e.read().decode("utf-8", "replace")
    return json.loads(body)


def wait_until(fn, timeout, interval=0.25, desc="condition"):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            last = fn()
            if last:
                return last
        except Exception as e:  # transient connection failures while ports come up
            last = e
        time.sleep(interval)
    raise AssertionError(f"timed out waiting for {desc} (last={last!r})")


class McpStdio:
    """Minimal JSON-RPC client for `rust-mcp-browser.exe` over stdio."""

    def __init__(self, exe, env, stderr_path=None):
        self._lines = queue.Queue()
        self._next_id = 0
        self._stderr = open(stderr_path, "w", encoding="utf-8") if stderr_path else subprocess.DEVNULL
        self.proc = subprocess.Popen(
            [str(exe)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=self._stderr,
            text=True,
            encoding="utf-8",
            bufsize=1,
            env=env,
        )
        threading.Thread(target=self._pump, daemon=True).start()

    def _pump(self):
        for line in self.proc.stdout:
            if line.strip():
                self._lines.put(line)

    def _send(self, method, params=None, notify=False):
        msg = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            msg["params"] = params
        if not notify:
            self._next_id += 1
            msg["id"] = self._next_id
        self.proc.stdin.write(json.dumps(msg) + "\n")
        self.proc.stdin.flush()
        return None if notify else self._next_id

    def request(self, method, params=None, timeout=90):
        rid = self._send(method, params)
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                raw = self._lines.get(timeout=0.25)
            except queue.Empty:
                if self.proc.poll() is not None:
                    raise AssertionError(f"MCP server exited ({self.proc.returncode}) while waiting for {method}")
                continue
            data = json.loads(raw)
            if data.get("id") == rid:
                return data
        raise TimeoutError(method)

    def notify(self, method, params=None):
        self._send(method, params, notify=True)

    def initialize(self, client_name):
        res = self.request(
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": client_name, "version": "0.1.0"},
            },
        )
        assert "result" in res, res
        self.notify("notifications/initialized")
        return res["result"]

    def tool(self, name, arguments=None, timeout=120):
        """Returns {'isError': bool, 'text': str}; JSON-RPC protocol errors count as errors."""
        res = self.request("tools/call", {"name": name, "arguments": arguments or {}}, timeout)
        if "error" in res:
            return {"isError": True, "text": res["error"].get("message", json.dumps(res["error"]))}
        result = res.get("result", {})
        text = "".join(c.get("text", "") for c in result.get("content", []) if c.get("type") == "text")
        return {"isError": bool(result.get("isError")), "text": text}

    def tool_ok(self, name, arguments=None, timeout=120):
        r = self.tool(name, arguments, timeout)
        assert not r["isError"], f"{name} unexpectedly failed: {r['text'][:600]}"
        try:
            return json.loads(r["text"])
        except json.JSONDecodeError:
            return r["text"]

    def expect_tool_error(self, name, arguments, *needles, timeout=120):
        r = self.tool(name, arguments, timeout)
        assert r["isError"], f"{name} unexpectedly succeeded: {r['text'][:300]}"
        for n in needles:
            assert n in r["text"], f"{name}: expected {n!r} in error, got: {r['text'][:400]}"
        return r["text"]

    def close(self):
        try:
            self.proc.stdin.close()
        except Exception:
            pass
        kill_tree(self.proc.pid)
        try:
            self.proc.wait(timeout=5)
        except Exception:
            pass
        if self._stderr not in (None, subprocess.DEVNULL):
            try:
                self._stderr.close()
            except Exception:
                pass


# ------------------------------------------------------------------ Win32 helpers


def find_visible_window(substring):
    """First visible top-level window whose title contains `substring` -> (hwnd, title)."""
    found = []

    @ctypes.WINFUNCTYPE(wt.BOOL, ctypes.c_void_p, wt.LPARAM)
    def cb(h, _lp):
        if user32.IsWindowVisible(h):
            buf = ctypes.create_unicode_buffer(512)
            user32.GetWindowTextW(h, buf, 512)
            if substring in buf.value:
                found.append((h, buf.value))
        return True

    user32.EnumWindows(cb, 0)
    return found[0] if found else (None, None)


def window_rect(hwnd):
    rc = wt.RECT()
    user32.GetWindowRect(hwnd, ctypes.byref(rc))
    return rc


def click(x, y):
    user32.SetCursorPos(int(x), int(y))
    time.sleep(0.12)
    user32.mouse_event(2, 0, 0, 0, 0)  # LEFTDOWN
    time.sleep(0.05)
    user32.mouse_event(4, 0, 0, 0, 0)  # LEFTUP
    time.sleep(0.3)


def grab_screen(path):
    from PIL import ImageGrab

    ImageGrab.grab().save(str(path))


def grab_window(hwnd, path):
    """PrintWindow capture of a specific window (works when the desktop is occluded)."""
    from PIL import Image

    rc = window_rect(hwnd)
    w, h = rc.right - rc.left, rc.bottom - rc.top
    if w <= 0 or h <= 0:
        raise AssertionError(f"bad window rect for {hwnd}: {rc.left},{rc.top},{w}x{h}")
    hdc = user32.GetWindowDC(hwnd)
    mdc = gdi32.CreateCompatibleDC(hdc)
    bmp = gdi32.CreateCompatibleBitmap(hdc, w, h)
    gdi32.SelectObject(mdc, bmp)
    user32.PrintWindow(hwnd, mdc, 2)

    class BITMAPINFOHEADER(ctypes.Structure):
        _fields_ = [
            ("biSize", wt.DWORD),
            ("biWidth", wt.LONG),
            ("biHeight", wt.LONG),
            ("biPlanes", wt.WORD),
            ("biBitCount", wt.WORD),
            ("biCompression", wt.DWORD),
            ("biSizeImage", wt.DWORD),
            ("biXPelsPerMeter", wt.LONG),
            ("biYPelsPerMeter", wt.LONG),
            ("biClrUsed", wt.DWORD),
            ("biClrImportant", wt.DWORD),
        ]

    bi = BITMAPINFOHEADER()
    bi.biSize = ctypes.sizeof(BITMAPINFOHEADER)
    bi.biWidth = w
    bi.biHeight = -h
    bi.biPlanes = 1
    bi.biBitCount = 32
    buf = ctypes.create_string_buffer(w * h * 4)
    gdi32.GetDIBits(mdc, bmp, 0, h, buf, ctypes.byref(bi), 0)
    Image.frombuffer("RGBA", (w, h), buf, "raw", "BGRA", 0, 1).convert("RGB").save(str(path))
    gdi32.DeleteObject(bmp)
    gdi32.DeleteDC(mdc)
    user32.ReleaseDC(hwnd, hdc)


def find_child_window(hwnd, class_name):
    """First child window of `hwnd` with the given Win32 class name (e.g. `RmbControlPill`)."""
    try:
        user32.FindWindowExW.restype = ctypes.c_void_p
        user32.FindWindowExW.argtypes = [
            ctypes.c_void_p,
            ctypes.c_void_p,
            ctypes.c_wchar_p,
            ctypes.c_wchar_p,
        ]
    except Exception:
        pass
    return user32.FindWindowExW(hwnd, None, class_name, None) or None


# Agent-window task bar geometry. 0.7.34: the bar is the native `RmbControlPill` child window
# again (docked bottom-centre of the Agent window), so the button centres come from the
# debug-only `/control/dev/pill` route (pill-client px) plus the pill's screen origin — that
# follows the real layout, DPI and state. Without the route, fall back to the 0.7.33 flat-bar
# formula (primary 112x30, stop 92x30, right padding 12, gap 8, 23 DIP above the bottom),
# 0.7.36: measured from the *client* area's bottom-right corner and scaled by
# `GetDpiForWindow/96` — the old raw window-rect pixels missed the buttons at 150% DPI.
def _dpi_scale(hwnd):
    try:
        dpi = user32.GetDpiForWindow(hwnd)
    except Exception:
        dpi = 96
    return (dpi or 96) / 96.0


def _client_bottom_right(hwnd):
    """Screen coords of the client area's bottom-right corner (GetClientRect + ClientToScreen)."""
    rc = wt.RECT()
    user32.GetClientRect(hwnd, ctypes.byref(rc))
    origin = wt.POINT(0, 0)
    user32.ClientToScreen(hwnd, ctypes.byref(origin))
    return origin.x + (rc.right - rc.left), origin.y + (rc.bottom - rc.top)


def agent_button_xy(hwnd, which, solo=False, ctl_port=None):
    pill = find_child_window(hwnd, "RmbControlPill")
    if pill and ctl_port:
        try:
            body = ctl_request(ctl_port, "GET", "/control/dev/pill")
        except Exception:
            body = {}
        if body.get("ok") and which in body:
            cx, cy = body[which]
            rc = window_rect(pill)
            return rc.left + cx, rc.top + cy
    scale = _dpi_scale(hwnd)
    right, bottom = _client_bottom_right(hwnd)
    if which == "primary":
        dx = 12 + 56 if solo else 12 + 92 + 8 + 56
    else:
        dx = 12 + 46
    return right - int(round(dx * scale)), bottom - int(round(23 * scale))
