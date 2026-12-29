"""Task-space semantics test for rust-mcp-browser + rmb-shell.

Covers the three ego-aligned contracts added in 0.7.21:
  A. one-line task state (`state`) in tool results (ready / user_control / stopped / finished)
  B. snapshot ref lifecycle (snapshot-scoped, stale_ref / unknown_ref, detached elements)
  C. finish({ keep }) semantics for browser_task action=end (close tabs / remove Space / keep)

Usage: python tests/task_semantics.py [path-to-rust-mcp-browser.exe] [path-to-rmb-shell.exe]

Starts its own rmb-shell on a temp profile and ports 9345/9346 so the user's browser is untouched.
"""
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CDP_PORT = int(os.environ.get("RMB_TEST_CDP_PORT", "9345"))
CTL_PORT = int(os.environ.get("RMB_TEST_CTL_PORT", "9346"))
FIXTURE = (ROOT / "tests" / "fixture.html").as_uri()


def pick(candidates, env_name):
    env = os.environ.get(env_name)
    if env:
        return Path(env)
    for c in candidates:
        if c and Path(c).is_file():
            return Path(c)
    raise SystemExit(f"binary not found for {env_name}; set {env_name} or pass it as an argument")


def main() -> int:
    mcp = pick(
        [
            sys.argv[1] if len(sys.argv) > 1 else None,
            ROOT / "target" / "x86_64-pc-windows-msvc" / "release" / "rust-mcp-browser.exe",
            ROOT / "target" / "release" / "rust-mcp-browser.exe",
            ROOT / "target" / "debug" / "rust-mcp-browser.exe",
        ],
        "RMB_TEST_MCP",
    )
    shell = pick(
        [
            sys.argv[2] if len(sys.argv) > 2 else None,
            os.environ.get("RMB_TEST_SHELL"),
            r"D:/AI/workbuddy/tools/cef-probe/target/x86_64-pc-windows-msvc/release/rmb-shell.exe",
        ],
        "RMB_TEST_SHELL",
    )
    print("mcp:", mcp)
    print("shell:", shell)
    profile = Path(tempfile.mkdtemp(prefix="rmb-sem-"))
    spaces_file = profile / "spaces.json"

    def ctl(method, path):
        req = urllib.request.Request(
            f"http://127.0.0.1:{CTL_PORT}{path}",
            method=method,
            data=b"" if method == "POST" else None,
        )
        try:
            with urllib.request.urlopen(req, timeout=10) as r:
                body = r.read().decode("utf-8", "replace")
        except urllib.error.HTTPError as e:
            # 409 refusals (e.g. space close while the task is running) still carry JSON.
            body = e.read().decode("utf-8", "replace")
        return json.loads(body)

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

    shell_env = os.environ.copy()
    shell_env["RMB_USER_DATA_DIR"] = str(profile)
    shell_env["RMB_REMOTE_DEBUG_PORT"] = str(CDP_PORT)
    shell_env["RMB_CONTROL_PORT"] = str(CTL_PORT)
    shell_env["RMB_UPDATE_URL"] = ""
    shell_proc = subprocess.Popen(
        [str(shell), "--show", "--url=about:blank"],
        env=shell_env,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    mcp_proc = None
    stderr_log = None
    try:
        deadline = time.time() + 40
        ready = False
        while time.time() < deadline:
            if shell_proc.poll() is not None:
                raise SystemExit(f"rmb-shell exited early with code {shell_proc.returncode}")
            try:
                st = ctl("GET", "/control/state")
                if isinstance(st.get("busy"), bool):
                    with urllib.request.urlopen(f"http://127.0.0.1:{CDP_PORT}/json/version", timeout=2):
                        ready = True
                        break
            except Exception:
                time.sleep(0.3)
        if not ready:
            raise SystemExit("rmb-shell did not open CDP + control ports in time")
        # Let the first tab finish its initial (new-tab) load before opening another tab:
        # opening a tab in the same instant the startup page commits intermittently trips
        # a CEF race (0xC0000005 in libcef.dll), unrelated to the semantics under test.
        settle = time.time() + 12
        while time.time() < settle:
            try:
                if any(t.get("type") == "page" for t in cdp_targets()):
                    break
            except Exception:
                pass
            time.sleep(0.2)
        time.sleep(1.0)

        env = os.environ.copy()
        env["RMB_USER_DATA_DIR"] = str(profile)
        env["RMB_CDP_PORT"] = str(CDP_PORT)
        env["RMB_CONTROL_PORT"] = str(CTL_PORT)
        env.pop("RMB_HEADLESS", None)
        (ROOT / "tests" / "out").mkdir(parents=True, exist_ok=True)
        stderr_log = open(ROOT / "tests" / "out" / "task-semantics-stderr.log", "w", encoding="utf-8")
        mcp_proc = subprocess.Popen(
            [str(mcp)],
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
            mcp_proc.stdin.write(json.dumps(msg) + "\n")
            mcp_proc.stdin.flush()
            if notify:
                return None
            while True:
                line = mcp_proc.stdout.readline()
                if not line:
                    raise SystemExit("MCP server closed stdout; see tests/out/task-semantics-stderr.log")
                data = json.loads(line)
                if data.get("id") == next_id:
                    return data

        def raw_call(name, arguments):
            res = send("tools/call", {"name": name, "arguments": arguments})
            if "error" in res:
                return {"proto_error": res["error"]}
            result = res["result"]
            text = "".join(c.get("text", "") for c in result.get("content", []) if c.get("type") == "text")
            if result.get("isError"):
                return {"tool_error": text}
            try:
                return {"ok": json.loads(text)}
            except json.JSONDecodeError:
                return {"ok": text}

        def call(name, arguments):
            r = raw_call(name, arguments)
            if "ok" not in r:
                raise AssertionError(f"{name} failed: {r}")
            return r["ok"]

        def call_err(name, arguments):
            r = raw_call(name, arguments)
            if "ok" in r:
                raise AssertionError(f"{name} unexpectedly succeeded: {r['ok']}")
            return json.dumps(r, ensure_ascii=False)

        def expect_err(name, arguments, *needles):
            text = call_err(name, arguments)
            for n in needles:
                assert n in text, f"{name}: expected {n!r} in error, got: {text[:500]}"
            return text

        init = send(
            "initialize",
            {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "rmb-semantics", "version": "0.1.0"},
            },
        )
        assert "result" in init, init
        send("notifications/initialized", notify=True)

        # ---------- D. Space isolation (user Space tabs never enter the AI tab table) ----------
        user_page = "data:text/html;charset=utf-8," + urllib.parse.quote(
            "<title>USER_SPACE1_PAGE</title><button id=u>user</button>"
        )
        ai_page = "data:text/html;charset=utf-8," + urllib.parse.quote(
            "<title>AI_TASK_PAGE</title><button id=a>ai</button>"
        )
        # Put a page into the user's own Space 1 (active Space before any AI task exists).
        open_req = urllib.request.Request(
            f"http://127.0.0.1:{CTL_PORT}/control/open?url={urllib.parse.quote(user_page, safe='')}",
            method="POST",
            data=b"",
        )
        urllib.request.urlopen(open_req, timeout=5).read()
        deadline = time.time() + 10
        while time.time() < deadline:
            if any("USER_SPACE1_PAGE" in (t.get("title") or "") for t in cdp_targets()):
                break
            time.sleep(0.2)
        assert any("USER_SPACE1_PAGE" in (t.get("title") or "") for t in cdp_targets()), cdp_targets()

        iso = call("browser_task", {"action": "start", "title": "sem-isolation"})
        sid_iso = iso["space"]["id"]
        call("browser_open", {"url": ai_page})
        tl = call("browser_tabs", {"op": "list"})
        assert len(tl["tabs"]) == 1, tl
        assert "AI_TASK_PAGE" in (tl["tabs"][0].get("title") or ""), tl
        assert all("USER_SPACE1_PAGE" not in (t.get("title") or "") for t in tl["tabs"]), tl
        # switching / closing an index that only exists in the user's Space is refused
        urls_before = sorted(t.get("url", "") for t in cdp_targets())
        expect_err("browser_tabs", {"op": "switch", "index": 1}, "out of range")
        expect_err("browser_tabs", {"op": "close", "index": 1}, "out of range")
        assert sorted(t.get("url", "") for t in cdp_targets()) == urls_before, cdp_targets()
        snap_iso = call("browser_snapshot", {})
        assert "AI_TASK_PAGE" in (snap_iso.get("title") or ""), snap_iso.get("title")
        # end keep=[0]: closed_tabs only ever names AI tabs; the user's page survives untouched
        fin_iso = call("browser_task", {"action": "end", "keep": [0]})
        assert fin_iso["kept"] == [0] and fin_iso["closed_tabs"] == [], fin_iso
        assert fin_iso["space"]["id"] == sid_iso and fin_iso["space"]["closed"] is False, fin_iso
        assert fin_iso["space"]["ownership"] == "agentDelegatedToUser", fin_iso
        assert any("USER_SPACE1_PAGE" in (t.get("title") or "") for t in cdp_targets()), cdp_targets()
        cl_iso = ctl("POST", f"/control/space?op=close&id={sid_iso}")
        assert cl_iso.get("closed") is True, cl_iso
        assert any("USER_SPACE1_PAGE" in (t.get("title") or "") for t in cdp_targets()), cdp_targets()
        print("[D] isolation ok: user tab never listed / switchable; closed_tabs clean")

        # D2: long task titles: space.name and the state line use the same 24-char clamp
        long_title = "guanjia-rmb-probe-20261227"
        st_long = call("browser_task", {"action": "start", "title": long_title})
        sid_long = st_long["space"]["id"]
        assert st_long["task"] == long_title, st_long["task"]
        assert st_long["space"]["name"] == long_title[:24], st_long["space"]
        assert st_long["state"] == f'[space {sid_long} "{long_title[:24]}" ready]', st_long["state"]
        fin_long = call("browser_task", {"action": "end"})
        assert fin_long["space"]["closed"] is True, fin_long
        print("[D] long title clamp ok:", st_long["state"])

        # ---------- A. task start + state line ----------
        start = call("browser_task", {"action": "start", "title": "sem-task-a"})
        sid_a = start["space"]["id"]
        assert start["ok"] and sid_a > 0 and start["space"]["name"] == "sem-task-a", start
        assert start["state"] == f'[space {sid_a} "sem-task-a" ready]', start["state"]
        print("[A] start state:", start["state"])

        opened = call("browser_open", {"url": FIXTURE})
        assert opened["title"] == "RMB Fixture", opened
        assert opened["state"] == f'[space {sid_a} "sem-task-a" ready; tabs 1 active 0]', opened["state"]

        snap1 = call("browser_snapshot", {"max_elements": 50})
        assert snap1["state"] == f'[space {sid_a} "sem-task-a" ready; tabs 1 active 0]', snap1["state"]
        els1 = {e.get("id"): e for e in snap1["elements"] if e.get("id")}
        name_ref, go_ref = els1["name"]["ref"], els1["go"]["ref"]
        refs1 = {e["ref"] for e in snap1["elements"]}
        print("[A] snapshot refs:", sorted(refs1))

        # ---------- B. ref lifecycle ----------
        act = call(
            "browser_act",
            {"steps": [{"op": "fill", "target": name_ref, "text": "hello-sem"}, {"op": "click", "target": go_ref}]},
        )
        assert all(s["ok"] for s in act["steps"]), act
        assert act["state"] == f'[space {sid_a} "sem-task-a" ready; tabs 1 active 0]', act["state"]
        val = call("browser_eval", {"expression": "document.getElementById('out').textContent"})
        assert val == "hello-sem", val

        # 0.7.37: refs are bound to the element — `browser_eval` no longer invalidates them,
        # so acting on go_ref from the earlier snapshot still works.
        act2 = call("browser_act", {"steps": [{"op": "click", "target": go_ref}]})
        assert all(s["ok"] for s in act2["steps"]), act2

        # a new snapshot keeps the same refs for the same elements (no renumbering)
        snap2 = call("browser_snapshot", {})
        refs2 = {e["ref"] for e in snap2["elements"]}
        assert refs2 == refs1, (sorted(refs1), sorted(refs2))
        go_ref2 = {e.get("id"): e for e in snap2["elements"] if e.get("id")}["go"]["ref"]
        assert go_ref2 == go_ref, (go_ref, go_ref2)
        call("browser_act", {"steps": [{"op": "click", "target": go_ref2}]})

        # another snapshot does not stale it either
        call("browser_snapshot", {})
        call("browser_act", {"steps": [{"op": "click", "target": go_ref2}]})

        # navigation drops the document: old refs cannot hit anything (unknown_ref / stale_ref)
        snap3 = call("browser_snapshot", {})
        old_ref = snap3["elements"][0]["ref"]
        nav = call("browser_open", {"url": "data:text/html,<title>Nav2</title><button id=x>X</button>"})
        assert nav["title"] == "Nav2", nav
        expect_err("browser_act", {"steps": [{"op": "click", "target": old_ref}]}, "unknown_ref", "browser_snapshot")

        # detached element: click a button that removes itself, then reuse its ref
        doc = "data:text/html;charset=utf-8," + urllib.parse.quote(
            "<title>Detach</title><button id=a onclick='this.remove()'>A</button>"
        )
        call("browser_open", {"url": doc})
        sd = call("browser_snapshot", {})
        a_ref = sd["elements"][0]["ref"]
        call("browser_act", {"steps": [{"op": "click", "target": a_ref}]})
        expect_err("browser_act", {"steps": [{"op": "click", "target": a_ref}]}, "stale_ref", "browser_snapshot")
        print("[B] ref lifecycle ok")

        # ---------- A2. user takeover / stop states (0.7.23: task bar stays for the task) ----------
        # While the task runs, closing its Space is refused (an AI task is still in flight).
        cl_busy = ctl("POST", f"/control/space?op=close&id={sid_a}")
        assert cl_busy.get("closed") is not True and "running" in cl_busy.get("error", ""), cl_busy

        st_run = ctl("GET", "/control/state")
        assert st_run["taskActive"] is True and st_run["task"] == "sem-task-a", st_run

        # 接管 → "你正在控制": AI calls refused, task still active (bar not dismissed)
        ctl("POST", "/control/takeover")
        st_taken = ctl("GET", "/control/state")
        assert st_taken["takenOver"] is True and st_taken["taskActive"] is True, st_taken
        expect_err("browser_snapshot", {}, "user_takeover")

        # 交还给 Agent → back to Busy on the SAME task (title kept, not cleared)
        ctl("POST", "/control/resume")
        st_back = ctl("GET", "/control/state")
        assert st_back["takenOver"] is False and st_back["stopped"] is False, st_back
        assert st_back["taskActive"] is True and st_back["task"] == "sem-task-a", st_back
        after_resume = call("browser_snapshot", {})
        assert " ready; " in after_resume["state"] or after_resume["state"].endswith(" ready]"), after_resume["state"]

        # 终止任务 = pause only: no tab / Space / page is torn down, AI calls refused
        targets_before = sorted(u.get("url", "") for u in cdp_targets())
        ctl("POST", "/control/stop")
        st_stop = ctl("GET", "/control/state")
        assert st_stop["stopped"] is True and st_stop["taskActive"] is True, st_stop
        expect_err("browser_task", {"action": "end"}, "task_stopped")
        expect_err("browser_snapshot", {}, "task_stopped")
        targets_after = sorted(u.get("url", "") for u in cdp_targets())
        assert targets_after == targets_before, (targets_before, targets_after)
        assert "sem-task-a" in saved_space_names(), saved_space_names()
        cl_stop = ctl("POST", f"/control/space?op=close&id={sid_a}")
        assert cl_stop.get("closed") is not True and "refused" in cl_stop.get("error", ""), cl_stop

        # 恢复 AI → the same task resumes (Busy), nothing was closed
        ctl("POST", "/control/resume")
        st_resumed = ctl("GET", "/control/state")
        assert st_resumed["stopped"] is False and st_resumed["taskActive"] is True, st_resumed
        assert st_resumed["task"] == "sem-task-a", st_resumed
        print("[A] takeover/stop states ok")

        # ---------- C. finish(keep) ----------
        # C1: keep one of two task tabs → other closes, Space survives for the user
        st_keep = call("browser_task", {"action": "start", "title": "sem-keep"})
        sid_keep = st_keep["space"]["id"]
        assert sid_keep != sid_a, (sid_keep, sid_a)
        call("browser_open", {"url": FIXTURE})
        call("browser_tabs", {"op": "new", "url": FIXTURE + "#second"})
        before = call("browser_snapshot", {})
        assert "tabs 2 active 1" in before["state"], before["state"]
        fin = call("browser_task", {"action": "end", "keep": [0]})
        assert fin["ok"] and fin["kept"] == [0] and fin["closed_tabs"] == [1], fin
        assert fin["space"]["id"] == sid_keep and fin["space"]["closed"] is False, fin
        assert fin["space"]["ownership"] == "agentDelegatedToUser", fin
        assert fin["state"] == f'[space none "sem-keep" finished]', fin["state"]
        assert "sem-keep" in saved_space_names(), saved_space_names()
        titles = [t.get("title") for t in cdp_targets()]
        assert "RMB Fixture" in titles, titles
        print("[C] keep=[0] ->", fin)

        # cleanup the kept Space through the shell's op=close (also covers a non-empty Space)
        cl = ctl("POST", f"/control/space?op=close&id={sid_keep}")
        assert cl.get("closed") is True, cl
        assert "sem-keep" not in saved_space_names(), saved_space_names()

        # C2: default finish closes every task tab and removes the task Space
        st_def = call("browser_task", {"action": "start", "title": "sem-finish"})
        sid_def = st_def["space"]["id"]
        call("browser_open", {"url": FIXTURE})
        fin2 = call("browser_task", {"action": "end"})
        assert fin2["space"]["id"] == sid_def and fin2["space"]["closed"] is True, fin2
        assert fin2["space"]["ownership"] == "user", fin2
        assert fin2["kept"] == [] and fin2["closed_tabs"] == [0], fin2
        assert fin2["state"] == '[space none "sem-finish" finished]', fin2["state"]
        assert "sem-finish" not in saved_space_names(), saved_space_names()
        urls = [t.get("url", "") for t in cdp_targets()]
        assert not any(u.startswith(FIXTURE) for u in urls), urls
        print("[C] default finish ->", fin2)

        # C3: invalid keep index → refused before anything closes; task still alive
        st_bad = call("browser_task", {"action": "start", "title": "sem-badkeep"})
        sid_bad = st_bad["space"]["id"]
        call("browser_open", {"url": FIXTURE})
        expect_err("browser_task", {"action": "end", "keep": [9]}, "keep index 9 out of range")
        still = call("browser_snapshot", {})
        assert f'[space {sid_bad} "sem-badkeep" ready; tabs 1 active 0]' == still["state"], still["state"]
        assert "sem-badkeep" in saved_space_names(), saved_space_names()
        fin3 = call("browser_task", {"action": "end"})
        assert fin3["space"]["closed"] is True, fin3

        # C4: a new task starts with no leftover tab handles; tabs count restarts at 1
        st_new = call("browser_task", {"action": "start", "title": "sem-newtask"})
        sid_new = st_new["space"]["id"]
        assert st_new["state"] == f'[space {sid_new} "sem-newtask" ready]', st_new["state"]
        opened2 = call("browser_open", {"url": FIXTURE})
        assert "tabs 1 active 0" in opened2["state"], opened2["state"]
        fin4 = call("browser_task", {"action": "end"})
        assert fin4["space"]["closed"] is True, fin4
        assert sid_new not in (sid_a, sid_keep, sid_def, sid_bad), (sid_a, sid_keep, sid_def, sid_bad, sid_new)
        print("[C] invalid keep + fresh task ok")

        print("TASK SEMANTICS OK")
        return 0
    finally:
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

        # Kill the whole process trees (MCP -> rmb-shell -> CEF helpers) so no shell process
        # or port outlives the test; on Windows calling terminate()/kill() on the MCP server
        # alone leaves the rmb-shell it launched running.
        if mcp_proc is not None:
            try:
                mcp_proc.stdin.close()
            except Exception:
                pass
            kill_tree(mcp_proc.pid)
            try:
                mcp_proc.wait(timeout=5)
            except Exception:
                pass
        if shell_proc is not None:
            kill_tree(shell_proc.pid)
            try:
                shell_proc.wait(timeout=5)
            except Exception:
                pass
        if stderr_log is not None:
            stderr_log.close()
        time.sleep(0.6)
        shutil.rmtree(profile, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
