#!/usr/bin/env python3
"""rmb-browser: unified CLI for scripts and agents to drive RMBrowser (rmb-shell).

Wraps rmb-shell's loopback control port (POST /control/open, /control/space) and CDP port.
Like ego-browser, the agent works in a visible window inside its own task Space: `ensure`
reuses the agent instance started by this CLI (recorded in the state file) or launches a
visible one and creates a fresh Space named after the task (default: RMB_TASK_TITLE, else AI 任务 <date time>); `open`
opens a URL as a tab in that Space. There is no hidden mode. It never auto-attaches to the
user's own 9222 instance; pass RMB_CDP_PROBE_PORTS / --cdp-port only when you mean to reuse
another rmb-shell.

Install layout (0.7.21+): the setup exe places rmb-shell.exe, rust-mcp-browser.exe and ocr/
in the same folder (%LOCALAPPDATA%\\Programs\\RMBrowser) and runs
`rmb-shell.exe --write-mcp-config` to register the `rmb-browser` connector in
`%USERPROFILE%\\.workbuddy\\mcp.json` (skipped when WorkBuddy is absent). Re-run that command
by hand if the connector is missing or files were moved; `find_exe` below prefers the
install folder over repo build outputs.

Python 3.8+, standard library only, no third-party dependencies.
"""

import argparse
import datetime
import json
import os
import signal
import socket
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

DEFAULT_CDP_PORT = 9222
DEFAULT_CONTROL_PORT = 9223
READY_TIMEOUT_S = 25.0
POLL_INTERVAL_S = 0.4
URL_SCHEMES = ("http://", "https://", "file://", "about:", "data:", "rmb://")


class CliError(Exception):
    def __init__(self, message, data=None):
        Exception.__init__(self, message)
        self.message = message
        self.data = data or {}


# ---------------------------------------------------------------- paths / state file


def _base_dir():
    if os.name == "nt":
        local = os.environ.get("LOCALAPPDATA") or os.path.expanduser("~")
        return os.path.join(local, "RMBrowser")
    return os.path.join(os.path.expanduser("~"), ".local", "share", "rmb-browser")


def agent_data_dir():
    raw = os.environ.get("RMB_AGENT_DATA_DIR", "").strip()
    if raw:
        return os.path.abspath(os.path.expanduser(raw))
    return os.path.join(_base_dir(), "agent-data")


def state_path():
    raw = os.environ.get("RMB_AGENT_DATA_DIR", "").strip()
    if raw:
        return os.path.join(os.path.abspath(os.path.expanduser(raw)), "agent-cli-state.json")
    return os.path.join(_base_dir(), "agent-cli-state.json")


def load_state():
    try:
        with open(state_path(), "r", encoding="utf-8") as f:
            obj = json.load(f)
        return obj if isinstance(obj, dict) else None
    except (OSError, ValueError):
        return None


def save_state(state):
    path = state_path()
    try:
        parent = os.path.dirname(path)
        if parent:
            os.makedirs(parent, exist_ok=True)
        tmp = "%s.tmp-%d" % (path, os.getpid())
        with open(tmp, "w", encoding="utf-8") as f:
            json.dump(state, f, ensure_ascii=False, indent=2)
            f.write("\n")
        os.replace(tmp, path)
    except OSError as e:
        raise CliError("cannot write state file %s: %s" % (path, e))


# ---------------------------------------------------------------- loopback HTTP probes


def http_json(url, method="GET", timeout=1.0):
    """Loopback JSON request that never goes through an HTTP proxy. Returns (status, body)."""
    data = b"" if method == "POST" else None
    req = urllib.request.Request(url, data=data, method=method)
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        with opener.open(req, timeout=timeout) as resp:
            raw = resp.read(65536)
            status = resp.getcode()
    except urllib.error.HTTPError as e:
        status = e.code
        try:
            raw = e.read(65536)
        except Exception:
            return status, None
    except Exception:
        return None, None
    try:
        body = json.loads(raw.decode("utf-8", "replace"))
    except ValueError:
        body = None
    return status, body


def cdp_version_ok(port):
    status, body = http_json("http://127.0.0.1:%d/json/version" % port)
    return status == 200 and isinstance(body, dict) and bool(body.get("webSocketDebuggerUrl"))


def control_state(port):
    """rmb-shell's control fingerprint: {busy, takenOver, stopped} booleans."""
    status, body = http_json("http://127.0.0.1:%d/control/state" % port)
    if status != 200 or not isinstance(body, dict):
        return None
    for key in ("busy", "takenOver", "stopped"):
        if not isinstance(body.get(key), bool):
            return None
    return body


def probe_rmb_port(cdp_port):
    """Return the control port when `cdp_port` is an rmb-shell, else None.

    The control port must be the paired `cdp_port + 1` (the CLI / MCP server always launch
    rmb-shell on a consecutive port pair). Do not fall back to the default 9223 for other
    CDP ports: a foreign Chrome on 9384 plus a user rmb-shell on 9223 would otherwise look
    like one rmb-shell, and `open` would send the URL to the user's visible window.
    """
    if cdp_port <= 0 or cdp_port >= 65535:
        return None
    if not cdp_version_ok(cdp_port):
        return None
    ctl = cdp_port + 1
    if control_state(ctl) is not None:
        return ctl
    return None


def probe_ports():
    raw = os.environ.get("RMB_CDP_PROBE_PORTS", "").strip()
    ports = []
    if raw:
        for part in raw.split(","):
            try:
                p = int(part.strip())
            except ValueError:
                continue
            if 1 <= p <= 65535 and p not in ports:
                ports.append(p)
    if not ports:
        # No explicit probe list: never probe 9222 by default — that is the user's own
        # browser and attaching to it would open tabs in their visible window. `discover`
        # still checks the port recorded in this CLI's state file.
        return []
    return ports


def discover(state):
    ports = list(probe_ports())
    if isinstance(state, dict):
        rec = state.get("cdp_port")
        if isinstance(rec, int) and 1024 <= rec <= 65535 and rec not in ports:
            ports.append(rec)
    for cdp in ports:
        ctl = probe_rmb_port(cdp)
        if ctl is None:
            continue
        info = {
            "running": True,
            "cdp_port": cdp,
            "control_port": ctl,
            "pid": None,
            "exe": None,
        }
        if isinstance(state, dict) and state.get("cdp_port") == cdp:
            pid = state.get("pid")
            if isinstance(pid, int) and pid_alive(pid):
                info["pid"] = pid
                if isinstance(state.get("exe"), str):
                    info["exe"] = state["exe"]
        return info
    return {
        "running": False,
        "cdp_port": None,
        "control_port": None,
        "pid": None,
        "exe": None,
    }


# ---------------------------------------------------------------- process helpers


def pid_alive(pid):
    if not isinstance(pid, int) or pid <= 0:
        return False
    if os.name == "nt":
        import ctypes

        PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
        STILL_ACTIVE = 259
        kernel32 = ctypes.windll.kernel32
        handle = kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
        if not handle:
            return False
        try:
            code = ctypes.c_ulong()
            if kernel32.GetExitCodeProcess(handle, ctypes.byref(code)):
                return code.value == STILL_ACTIVE
            return False
        finally:
            kernel32.CloseHandle(handle)
    try:
        os.kill(pid, 0)
    except OSError:
        return False
    return True


def shell_binary_name():
    return "rmb-shell.exe" if os.name == "nt" else "rmb-shell"


def find_exe(explicit):
    """Locate rmb-shell: --exe -> RMB_SHELL_EXE -> RMB_SHELL_PATH -> install dir -> repo."""
    tried = []

    def check(path, source):
        path = os.path.abspath(os.path.expanduser(path))
        tried.append({"source": source, "path": path})
        return path if os.path.isfile(path) else None

    if explicit:
        found = check(explicit, "--exe")
        if found is None:
            raise CliError(
                "rmb-shell not found at --exe path: %s" % os.path.abspath(os.path.expanduser(explicit)),
                {"tried": tried},
            )
        return found, tried

    for var in ("RMB_SHELL_EXE", "RMB_SHELL_PATH"):
        raw = os.environ.get(var, "").strip()
        if raw:
            found = check(raw, var)
            if found:
                return found, tried

    name = shell_binary_name()
    if os.name == "nt":
        local = os.environ.get("LOCALAPPDATA", "")
        if local:
            found = check(os.path.join(local, "Programs", "RMBrowser", name), "LOCALAPPDATA")
            if found:
                return found, tried
        for var in ("ProgramFiles", "ProgramFiles(x86)"):
            pf = os.environ.get(var, "")
            if pf:
                found = check(os.path.join(pf, "RMBrowser", name), var)
                if found:
                    return found, tried

    here = os.path.dirname(os.path.abspath(__file__))
    repo_root = os.path.dirname(here)
    candidates = [
        (os.path.join(here, name), "script dir"),
        (os.path.join(repo_root, name), "repo root"),
        (os.path.join(repo_root, "shell", "target", "release", name), "repo build"),
        (os.path.join(repo_root, "shell", "target", "debug", name), "repo build"),
        (
            os.path.join(
                repo_root, "shell", "target", "x86_64-pc-windows-msvc", "release", name
            ),
            "repo build",
        ),
        (os.path.join(repo_root, "target", "release", name), "repo build"),
        (os.path.join(repo_root, "target", "debug", name), "repo build"),
    ]
    for path, source in candidates:
        found = check(path, source)
        if found:
            return found, tried

    lines = ["rmb-shell executable not found (use --exe, RMB_SHELL_EXE or RMB_SHELL_PATH):"]
    for item in tried:
        lines.append("  [%s] %s" % (item["source"], item["path"]))
    raise CliError("\n".join(lines), {"tried": tried})


def port_pair_free(cdp_port):
    if cdp_port <= 0 or cdp_port + 1 > 65535:
        return False
    sockets = []
    try:
        for p in (cdp_port, cdp_port + 1):
            sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            sockets.append(sock)
            try:
                sock.bind(("127.0.0.1", p))
            except OSError:
                return False
        return True
    finally:
        for sock in sockets:
            try:
                sock.close()
            except OSError:
                pass


def pick_free_pair(start):
    # Same strategy as the MCP server's pick_shell_ports(): walk CDP ports (control = CDP+1).
    p = max(1024, int(start))
    for _ in range(300):
        if p > 65000:
            break
        if port_pair_free(p):
            return p
        p += 2
    return None


def launch_shell(exe, cdp_port, control_port, data_dir):
    env = os.environ.copy()
    env["RMB_USER_DATA_DIR"] = data_dir
    env["RMB_REMOTE_DEBUG_PORT"] = str(cdp_port)
    env["RMB_CONTROL_PORT"] = str(control_port)
    # Always a normal visible window (no hidden mode); drop inherited overrides.
    env.pop("RMB_HIDDEN", None)
    env["RMB_SHOW_WINDOW"] = "1"

    args = [exe, "--show", "--url=about:blank"]

    kwargs = {
        "stdin": subprocess.DEVNULL,
        "stdout": subprocess.DEVNULL,
        "stderr": subprocess.DEVNULL,
        "env": env,
    }
    if os.name == "nt":
        flags = 0
        flags |= getattr(subprocess, "CREATE_NO_WINDOW", 0)
        flags |= getattr(subprocess, "CREATE_NEW_PROCESS_GROUP", 0)
        kwargs["creationflags"] = flags
    else:
        kwargs["start_new_session"] = True
    try:
        return subprocess.Popen(args, **kwargs)
    except OSError as e:
        raise CliError("failed to launch %s: %s" % (exe, e))


def wait_ready(proc, cdp_port, control_port):
    deadline = time.time() + READY_TIMEOUT_S
    while time.time() < deadline:
        code = proc.poll()
        if code is not None:
            return False, "rmb-shell exited early (exit code %s) before opening CDP port %d" % (
                code,
                cdp_port,
            )
        if cdp_version_ok(cdp_port) and control_state(control_port) is not None:
            return True, ""
        time.sleep(POLL_INTERVAL_S)
    return False, "rmb-shell did not open CDP port %d / control port %d within %ds" % (
        cdp_port,
        control_port,
        int(READY_TIMEOUT_S),
    )


# ---------------------------------------------------------------- commands


def create_task_space(control_port, title=None):
    """Create a fresh Space for this AI task (ego-style TaskSpace) and make it active."""
    name = (title or os.environ.get("RMB_TASK_TITLE", "")).strip()
    q = urllib.parse.quote(name, safe="")
    status, body = http_json(
        "http://127.0.0.1:%d/control/space?op=new&title=%s" % (control_port, q),
        method="POST",
        timeout=6.0,
    )
    if status != 200 or not isinstance(body, dict) or body.get("ok") is not True:
        raise CliError(
            "POST http://127.0.0.1:%d/control/space failed (status=%s, body=%s)"
            % (control_port, status, body)
        )
    return {"id": body.get("id"), "name": body.get("name", name)}


def do_ensure(exe_arg, cdp_port_arg, title=None):
    state = load_state()
    if cdp_port_arg is not None:
        if not (1024 <= cdp_port_arg <= 65534):
            raise CliError(
                "--cdp-port must be between 1024 and 65534 (control port is cdp+1)",
                {"cdp_port": cdp_port_arg},
            )
        ctl = probe_rmb_port(cdp_port_arg)
        if ctl is not None:
            pid = None
            exe = None
            if isinstance(state, dict) and state.get("cdp_port") == cdp_port_arg:
                spid = state.get("pid")
                if isinstance(spid, int) and pid_alive(spid):
                    pid = spid
                    if isinstance(state.get("exe"), str):
                        exe = state["exe"]
            space = state.get("space") if isinstance(state, dict) else None
            return {
                "ok": True,
                "started": False,
                "reused": True,
                "cdp_port": cdp_port_arg,
                "control_port": ctl,
                "pid": pid,
                "hidden": False,
                "space": space if isinstance(space, dict) else None,
                "exe": exe,
                "user_data_dir": None,
            }
        if not port_pair_free(cdp_port_arg):
            raise CliError(
                "port pair %d/%d is in use and does not look like rmb-shell; pick another --cdp-port"
                % (cdp_port_arg, cdp_port_arg + 1),
                {"cdp_port": cdp_port_arg},
            )
        cdp = cdp_port_arg
    else:
        found = discover(state)
        if found["running"]:
            data_dir = None
            space = None
            if isinstance(state, dict) and state.get("cdp_port") == found["cdp_port"]:
                if isinstance(state.get("user_data_dir"), str):
                    data_dir = state["user_data_dir"]
                if isinstance(state.get("space"), dict):
                    space = state["space"]
            return {
                "ok": True,
                "started": False,
                "reused": True,
                "cdp_port": found["cdp_port"],
                "control_port": found["control_port"],
                "pid": found["pid"],
                "hidden": False,
                "space": space,
                "exe": found["exe"],
                "user_data_dir": data_dir,
            }
        probe_list = probe_ports()
        start = probe_list[0] if probe_list else DEFAULT_CDP_PORT
        cdp = pick_free_pair(start)
        if cdp is None:
            raise CliError("no free localhost port pair (CDP / CDP+1) starting at %d" % start)

    exe, _tried = find_exe(exe_arg)
    data_dir = agent_data_dir()
    try:
        os.makedirs(data_dir, exist_ok=True)
    except OSError as e:
        raise CliError("cannot create agent data dir %s: %s" % (data_dir, e))

    ctl = cdp + 1
    proc = launch_shell(exe, cdp, ctl, data_dir)
    ok, err = wait_ready(proc, cdp, ctl)
    if not ok:
        try:
            if proc.poll() is None:
                proc.kill()
        except OSError:
            pass
        raise CliError("%s (pid %s, exe %s)" % (err, proc.pid, exe))
    space = create_task_space(ctl, title)

    save_state(
        {
            "pid": proc.pid,
            "cdp_port": cdp,
            "control_port": ctl,
            "user_data_dir": data_dir,
            "hidden": False,
            "space": space,
            "exe": exe,
            "started_at": datetime.datetime.now().astimezone().isoformat(timespec="seconds"),
        }
    )
    return {
        "ok": True,
        "started": True,
        "reused": False,
        "cdp_port": cdp,
        "control_port": ctl,
        "pid": proc.pid,
        "hidden": False,
        "space": space,
        "exe": exe,
        "user_data_dir": data_dir,
    }


def normalize_url(raw):
    s = (raw or "").strip()
    if not s:
        raise CliError("url is empty")
    lower = s.lower()
    for prefix in URL_SCHEMES:
        if lower.startswith(prefix):
            return s
    if "://" in s:
        scheme = s.split("://", 1)[0].lower()
        raise CliError(
            "unsupported URL scheme: %s (use http/https/file/about/data/rmb)" % scheme
        )
    return "https://" + s


def cmd_status(args):
    info = discover(load_state())
    if args.json:
        print(
            json.dumps(
                {
                    "running": info["running"],
                    "cdp_port": info["cdp_port"],
                    "control_port": info["control_port"],
                    "exe": info["exe"],
                    "pid": info["pid"],
                },
                ensure_ascii=False,
            )
        )
    elif info["running"]:
        print("running: yes")
        print("cdp: http://127.0.0.1:%d" % info["cdp_port"])
        print("control: http://127.0.0.1:%d" % info["control_port"])
        print("pid: %s" % (info["pid"] if info["pid"] is not None else "-"))
        print("exe: %s" % (info["exe"] if info["exe"] else "-"))
    else:
        print("running: no")
        ports = probe_ports()
        if ports:
            print("probed cdp ports: %s" % ", ".join(str(p) for p in ports))
        else:
            print("probed cdp ports: (none; set RMB_CDP_PROBE_PORTS to probe external instances)")
    return 0


def cmd_ensure(args):
    res = do_ensure(args.exe, args.cdp_port, getattr(args, "title", None))
    if args.json:
        print(json.dumps(res, ensure_ascii=False))
    else:
        mode = "started" if res["started"] else "reused existing"
        print("rmb-shell %s (visible)" % mode)
        print("cdp: http://127.0.0.1:%d" % res["cdp_port"])
        print("control: http://127.0.0.1:%d" % res["control_port"])
        print("pid: %s" % (res["pid"] if res["pid"] is not None else "-"))
        print("exe: %s" % (res["exe"] if res["exe"] else "-"))
        if res.get("space"):
            print("task space: %s (id %s)" % (res["space"].get("name"), res["space"].get("id")))
        if res.get("user_data_dir"):
            print("user-data: %s" % res["user_data_dir"])
    return 0


def cmd_open(args):
    url = normalize_url(args.url)
    ens = do_ensure(args.exe, None, getattr(args, "title", None))
    ctl = ens["control_port"]
    query = urllib.parse.quote(url, safe="")
    space_q = ""
    if isinstance(ens.get("space"), dict) and ens["space"].get("id"):
        space_q = "&space=%s" % ens["space"]["id"]
    status, body = http_json(
        "http://127.0.0.1:%d/control/open?url=%s%s" % (ctl, query, space_q),
        method="POST",
        timeout=3.0,
    )
    ok = status == 200 and isinstance(body, dict) and body.get("ok") is True
    if not ok:
        raise CliError(
            "POST http://127.0.0.1:%d/control/open failed (status=%s, body=%s)"
            % (ctl, status, body),
            {"cdp_port": ens["cdp_port"], "control_port": ctl},
        )
    result = {
        "ok": True,
        "url": url,
        "cdp_port": ens["cdp_port"],
        "control_port": ctl,
        "pid": ens["pid"],
        "started": ens["started"],
        "hidden": False,
        "space": ens.get("space"),
        # rmb-shell's control API opens a new tab in its own window; there is no new-window
        # endpoint (a separate window would pop a CEF default window).
        "new_window": False,
    }
    if args.json:
        print(json.dumps(result, ensure_ascii=False))
    else:
        print("opened: %s" % url)
        print(
            "via control http://127.0.0.1:%d (cdp http://127.0.0.1:%d)"
            % (ctl, ens["cdp_port"])
        )
        if args.new_window:
            print(
                "note: opened as a new tab in the managed rmb-shell window "
                "(no new-window endpoint in the shell control API)"
            )
    return 0


def cmd_stop(args):
    state = load_state()
    if not isinstance(state, dict) or not isinstance(state.get("pid"), int):
        raise CliError(
            "refusing to stop: no agent CLI state file with a pid at %s "
            "(this CLI only stops an rmb-shell it started)" % state_path()
        )
    pid = state["pid"]
    cdp = state.get("cdp_port")
    ctl = state.get("control_port")
    if not (isinstance(cdp, int) and isinstance(ctl, int)):
        raise CliError("refusing to stop: state file %s has no valid ports" % state_path())
    if not pid_alive(pid):
        raise CliError(
            "refusing to stop: recorded pid %d is not running (stale state file %s)"
            % (pid, state_path())
        )
    if not cdp_version_ok(cdp) or control_state(ctl) is None:
        raise CliError(
            "refusing to stop: CDP %d / control %d from the state file do not look like "
            "the managed rmb-shell" % (cdp, ctl)
        )

    if os.name == "nt":
        try:
            subprocess.call(
                ["taskkill", "/PID", str(pid), "/T", "/F"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
        except OSError as e:
            raise CliError("failed to stop pid %d with taskkill: %s" % (pid, e))
    else:
        try:
            os.kill(pid, signal.SIGTERM)
        except OSError as e:
            raise CliError("failed to stop pid %d: %s" % (pid, e))

    deadline = time.time() + 5.0
    while time.time() < deadline and pid_alive(pid):
        time.sleep(0.2)
    if pid_alive(pid):
        raise CliError("pid %d is still alive after the stop request" % pid)

    try:
        os.remove(state_path())
    except OSError:
        pass
    result = {"ok": True, "stopped_pid": pid, "cdp_port": cdp, "control_port": ctl}
    if args.json:
        print(json.dumps(result, ensure_ascii=False))
    else:
        print("stopped: pid %d (cdp %d / control %d)" % (pid, cdp, ctl))
    return 0


# ---------------------------------------------------------------- CLI


def build_parser():
    parser = argparse.ArgumentParser(
        prog="rmb-browser.py",
        description=(
            "Unified CLI for agents/scripts to drive RMBrowser (rmb-shell) in a visible "
            "window, ego-style: `ensure` reuses the agent instance recorded in its state file "
            "(or a port given via RMB_CDP_PROBE_PORTS / --cdp-port) or starts a visible one "
            "and creates a task Space (default name from RMB_TASK_TITLE or AI 任务 <date time>, override with --title or "
            "RMB_TASK_TITLE); `open` opens a URL as a tab inside that Space over the loopback "
            "control port. There is no hidden mode. It never auto-attaches to the user's own "
            "9222 instance."
        ),
        epilog=(
            "environment: RMB_CDP_PROBE_PORTS (optional extra CDP ports to reuse, e.g. 9345; "
            "the default 9222 user instance is not probed), RMB_SHELL_EXE / RMB_SHELL_PATH, "
            "RMB_AGENT_DATA_DIR (default %LOCALAPPDATA%\\RMBrowser\\agent-data on Windows, "
            "~/.local/share/rmb-browser/agent-data elsewhere), RMB_TASK_TITLE (task Space name). "
            "Connector setup: install dir (or this CLI's install dir lookup) holds "
            "rmb-shell.exe + rust-mcp-browser.exe; run `rmb-shell.exe --write-mcp-config` to "
            "merge the rmb-browser entry into %USERPROFILE%\\.workbuddy\\mcp.json."
        ),
    )
    sub = parser.add_subparsers(dest="command")

    p_status = sub.add_parser("status", help="report the agent-managed rmb-shell instance")
    p_status.add_argument("--json", action="store_true", help="print JSON")
    p_status.set_defaults(func=cmd_status)

    p_ensure = sub.add_parser(
        "ensure",
        help="reuse the agent instance or start a visible one (creates a task Space)",
    )
    p_ensure.add_argument("--title", help="task Space name when launching (default RMB_TASK_TITLE / AI 任务 <date time>)")
    p_ensure.add_argument("--exe", metavar="PATH", help="path to rmb-shell(.exe)")
    p_ensure.add_argument(
        "--cdp-port", type=int, metavar="N", help="use CDP port N (control port is N+1)"
    )
    p_ensure.add_argument("--json", action="store_true", help="print JSON")
    p_ensure.set_defaults(func=cmd_ensure)

    p_open = sub.add_parser("open", help="ensure an instance and open URL in its task Space")
    p_open.add_argument("url", help="URL to open (missing scheme defaults to https://)")
    p_open.add_argument("--title", help="task Space name when launching (default RMB_TASK_TITLE / AI 任务 <date time>)")
    p_open.add_argument(
        "--new-window",
        action="store_true",
        help="accepted for compatibility; opens a new tab in the managed window",
    )
    p_open.add_argument("--exe", metavar="PATH", help="path to rmb-shell(.exe)")
    p_open.add_argument("--json", action="store_true", help="print JSON")
    p_open.set_defaults(func=cmd_open)

    p_stop = sub.add_parser("stop", help="stop the rmb-shell started by this CLI")
    p_stop.add_argument("--json", action="store_true", help="print JSON")
    p_stop.set_defaults(func=cmd_stop)

    return parser


def main(argv=None):
    parser = build_parser()
    args = parser.parse_args(argv)
    if not getattr(args, "func", None):
        parser.print_help()
        return 2
    try:
        return args.func(args)
    except CliError as e:
        if getattr(args, "json", False):
            payload = {"ok": False, "error": e.message}
            payload.update(e.data)
            print(json.dumps(payload, ensure_ascii=False))
        sys.stderr.write("rmb-browser: error: %s\n" % e.message)
        return 1


if __name__ == "__main__":
    sys.exit(main())
