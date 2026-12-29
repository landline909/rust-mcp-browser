use crate::cdp::{Attached, CdpClient, DialogState, MockRule, NetShared, PageTarget, RawTab};
use anyhow::{anyhow, Context, Result};
use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::cdp::browser_protocol::fetch::EventRequestPaused;
use chromiumoxide::cdp::browser_protocol::network::{
    EventLoadingFailed, EventRequestWillBeSent, EventResponseReceived,
};
use chromiumoxide::cdp::browser_protocol::page::{
    CaptureScreenshotFormat, EventJavascriptDialogClosed, EventJavascriptDialogOpening,
};
use chromiumoxide::keys;
use chromiumoxide::page::{Page, ScreenshotParams};
use chromiumoxide::{Command, Method};
use base64::Engine as _;
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

pub enum Action {
    Click { target: String },
    Fill { target: String, text: String },
    Upload { target: String, files: Vec<String> },
    Scroll { dx: f64, dy: f64 },
    Wait { ms: u64 },
}

// ------------------------------------------------------------ user takeover (rmb-shell)

/// Message returned to the model while the user holds manual control of the browser.
pub const USER_TAKEOVER_MSG: &str = "user_takeover: 用户已手动接管浏览器（点了窗口底部任务条的「接管」），AI 操作已暂停。请等用户在浏览器窗口点击「交还给 Agent」后再继续，不要重试本操作。";
/// Message returned to the model after the user pressed 「终止任务」 on the browser task bar.
pub const TASK_STOPPED_MSG: &str = "task_stopped: 用户已终止当前任务（点了窗口底部任务条的「终止任务」），AI 操作已停止。请停止继续操作并等待用户指示，不要重试本操作；用户点击「恢复 AI」后才可以继续调用工具。";
/// Message returned while the Agent handed a manual step to the user (handoff / 需要你处理).
pub const USER_HANDOFF_MSG: &str = "user_handoff: Agent 已把当前步骤交给你处理（需要你处理），AI 操作已暂停。请在浏览器里完成该步骤后调用 browser_task action=start 恢复（同标题会复用原任务空间），不要重试本操作。";

/// What rmb-shell's control endpoint reports back: whether the user took over or stopped the task.
#[derive(Clone, Copy, Debug, Default)]
pub struct ControlAck {
    pub taken_over: bool,
    pub stopped: bool,
    /// 0.7.32: the Agent handed a manual step to the user (`/control/task?op=handoff`).
    pub needs_user: bool,
}

fn parse_ack(v: &Value) -> ControlAck {
    ControlAck {
        taken_over: v.get("takenOver").and_then(|b| b.as_bool()).unwrap_or(false),
        stopped: v.get("stopped").and_then(|b| b.as_bool()).unwrap_or(false),
        needs_user: v.get("needsUser").and_then(|b| b.as_bool()).unwrap_or(false),
    }
}

/// Percent-encode a query value (UTF-8 bytes as %XX).
fn query_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn env_truthy(name: &str) -> bool {
    std::env::var(name)
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

/// True when the fallback Edge/Chrome launch must be headless. `RMB_HEADLESS=1` forces
/// headless; the default is a normal visible window (AI drives the browser in the open, in
/// its own new Space — 0.7.20, ego-style TaskSpace; hidden mode is gone).
fn headless_mode() -> bool {
    env_truthy("RMB_HEADLESS")
}

/// Control port of the rmb-shell this session attached to or launched (0 = none chosen yet).
static ACTIVE_CONTROL_PORT: AtomicU16 = AtomicU16::new(0);

/// Space id of the current AI task inside the attached rmb-shell (0 = not created yet).
/// Every AI tab is opened in this Space (`/control/open?space=<id>`) so it never mixes with
/// the user's own tabs, and the user can watch / take over in the normal browser window.
static AI_SPACE_ID: AtomicU64 = AtomicU64::new(0);

/// Title of the current AI task (also the Space name). Empty = use RMB_TASK_TITLE, the
/// shell's taskTitle, or the timestamped default (never "Agent 任务", 0.7.32).
static AI_TASK_TITLE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// True after `browser_task action=end` finished the current task (until the next `start`).
static AI_TASK_FINISHED: AtomicBool = AtomicBool::new(false);

/// Remember the task title announced by `browser_task start` (also names the task Space).
pub fn set_task_title(title: &str) {
    if let Ok(mut g) = AI_TASK_TITLE.lock() {
        *g = title.trim().to_string();
    }
    AI_TASK_FINISHED.store(false, AtomicOrdering::Relaxed);
}

/// UTC date/time `(year, month, day, hour, minute)` — used only for default task names
/// (no chrono dependency; the shell's own fallback uses local time).
fn utc_now_minute() -> (i32, u32, u32, u32, u32) {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    (
        year,
        m as u32,
        d as u32,
        (rem / 3600) as u32,
        ((rem % 3600) / 60) as u32,
    )
}

/// Default AI task name when nothing better is known: `AI 任务 <yyyy-MM-dd HH:mm>` (never the
/// old "Agent 任务", 0.7.32).
fn default_task_title() -> String {
    let (y, mo, d, h, mi) = utc_now_minute();
    format!("AI 任务 {:04}-{:02}-{:02} {:02}:{:02}", y, mo, d, h, mi)
}

/// Short task name derived from the first opened URL (host without `www.`, <= 24 chars).
pub fn derive_task_title_from_url(url: &str) -> String {
    let trimmed = url.trim();
    let rest = trimmed.split_once("://").map(|(_, r)| r).unwrap_or(trimmed);
    let hostport = rest.split(['/', '?', '#']).next().unwrap_or("").trim();
    let host = hostport.rsplit('@').next().unwrap_or(hostport);
    let host = host.split(':').next().unwrap_or(host);
    let host = host.trim_start_matches("www.").trim();
    if host.is_empty() || host == "about:blank" {
        return default_task_title();
    }
    host.chars().take(24).collect()
}

pub fn current_task_title() -> String {
    let t = AI_TASK_TITLE
        .lock()
        .map(|g| g.trim().to_string())
        .unwrap_or_default();
    if !t.is_empty() {
        return t;
    }
    if let Ok(v) = std::env::var("RMB_TASK_TITLE") {
        let v = v.trim().to_string();
        if !v.is_empty() {
            return v;
        }
    }
    if let Some(st) = shell_task_state() {
        let t = st.title.trim().to_string();
        if !t.is_empty() {
            return t;
        }
    }
    default_task_title()
}

/// Default title for `browser_task action=start` when the caller omits it (0.7.32):
/// `RMB_TASK_TITLE` env > shell's current taskTitle > `AI 任务 <yyyy-MM-dd HH:mm>`.
pub fn default_start_title() -> String {
    if let Ok(v) = std::env::var("RMB_TASK_TITLE") {
        let v = v.trim().to_string();
        if !v.is_empty() {
            return v;
        }
    }
    if let Some(st) = shell_task_state() {
        let t = st.title.trim().to_string();
        if !t.is_empty() {
            return t;
        }
    }
    default_task_title()
}

/// Task Space id currently cached by this MCP process (0 = none).
pub fn current_space_id() -> u64 {
    AI_SPACE_ID.load(AtomicOrdering::Relaxed)
}

/// What the shell's `GET /control/state` reports about the live AI task (0.7.32: the shell is
/// the source of truth; the MCP process only caches it).
#[derive(Clone, Debug, Default)]
pub struct ShellTaskState {
    pub space: u64,
    pub title: String,
    pub active: bool,
    pub needs_user: bool,
}

pub fn shell_task_state() -> Option<ShellTaskState> {
    let v = control_http("GET", "/control/state")?;
    let space = v
        .get("taskSpace")
        .and_then(|x| x.as_u64())
        .or_else(|| v.get("space").and_then(|x| x.as_u64()))
        .unwrap_or(0);
    let title = v
        .get("taskTitle")
        .and_then(|x| x.as_str())
        .or_else(|| v.get("task").and_then(|x| x.as_str()))
        .unwrap_or("")
        .trim()
        .to_string();
    let active = v.get("taskActive").and_then(|x| x.as_bool()).unwrap_or(false);
    let needs_user = v.get("needsUser").and_then(|x| x.as_bool()).unwrap_or(false);
    Some(ShellTaskState {
        space,
        title,
        active,
        needs_user,
    })
}

/// Adopt the shell's live task Space into this MCP session (0.7.32): after an MCP restart the
/// shell still owns the task Space and its tabs, so take it over instead of creating a new
/// one (and closing the old one).
pub fn adopt_shell_task_space() -> Option<(u64, String)> {
    let st = shell_task_state()?;
    if st.space == 0 || !(st.active || st.needs_user) {
        return None;
    }
    if control_space_tabs(st.space).is_none() {
        return None;
    }
    AI_SPACE_ID.store(st.space, AtomicOrdering::Relaxed);
    if !st.title.is_empty() {
        if let Ok(mut g) = AI_TASK_TITLE.lock() {
            *g = st.title.clone();
        }
    }
    AI_TASK_FINISHED.store(false, AtomicOrdering::Relaxed);
    eprintln!(
        "[rust-mcp-browser] adopted shell task space: id={} name={}",
        st.space, st.title
    );
    Some((st.space, st.title))
}

fn control_port() -> Option<u16> {
    match std::env::var("RMB_CONTROL_PORT") {
        Ok(v) => match v.trim().parse::<u16>() {
            Ok(0) => None,
            Ok(p) => Some(p),
            Err(_) => Some(9223),
        },
        Err(_) => {
            // Only talk to the control endpoint of the rmb-shell this session actually
            // attached to / launched; a headless Edge/Chrome fallback has none.
            let active = ACTIVE_CONTROL_PORT.load(AtomicOrdering::Relaxed);
            if active != 0 {
                Some(active)
            } else {
                None
            }
        }
    }
}

/// CDP port parsed from a `ws://host:port/devtools/...` URL.
fn ws_port(ws: &str) -> Option<u16> {
    let rest = ws.split("://").nth(1)?;
    let hostport = rest.split('/').next()?;
    let (_, p) = hostport.rsplit_once(':')?;
    p.parse().ok()
}

/// Tiny blocking HTTP round-trip to an rmb-shell control endpoint (127.0.0.1 only).
fn control_http_on(port: u16, method: &str, path: &str) -> Option<Value> {
    control_http_timeout_on(port, method, path, Duration::from_millis(500))
}

/// Like `control_http_on` but with an explicit read timeout (Space create/rename answers from
/// the UI thread, which can take a moment right after startup).
fn control_http_timeout_on(port: u16, method: &str, path: &str, read_timeout: Duration) -> Option<Value> {
    use std::io::{Read, Write};
    let addr: std::net::SocketAddr = ([127, 0, 0, 1], port).into();
    let mut stream = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(300)).ok()?;
    stream.set_read_timeout(Some(read_timeout)).ok()?;
    stream.set_write_timeout(Some(Duration::from_millis(300))).ok()?;
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).ok()?;
    let mut buf = String::new();
    stream.read_to_string(&mut buf).ok()?;
    let body = buf.split_once("\r\n\r\n")?.1;
    serde_json::from_str(body).ok()
}

/// Candidate loopback control ports of the rmb-shell this session would attach to: the
/// explicit CDP port + 1 (rmb-shell default), the probed CDP ports + 1, and the default 9223.
fn candidate_control_ports() -> Vec<u16> {
    let mut v: Vec<u16> = Vec::new();
    if let Ok(p) = std::env::var("RMB_CDP_PORT") {
        if let Ok(p) = p.trim().parse::<u16>() {
            if p > 0 {
                v.push(p.saturating_add(1));
            }
        }
    }
    if let Ok(ws) = std::env::var("RMB_CDP_WS") {
        if let Some(c) = ws_port(ws.trim()).and_then(|p| p.checked_add(1)) {
            v.push(c);
        }
    }
    for p in probe_ports() {
        if let Some(c) = p.checked_add(1) {
            v.push(c);
        }
    }
    v.push(9223);
    v.retain(|p| *p != 0);
    v.dedup();
    v
}

/// Resolve the control port of the running rmb-shell, discovering it on first use when this
/// MCP process has not attached yet. Without this a fresh process skipped the takeover /
/// stop guards on its first tool call (they run before `ensure_started`).
fn resolve_control_port() -> Option<u16> {
    if let Some(p) = control_port() {
        return Some(p);
    }
    // Explicit `RMB_CONTROL_PORT=0` disables the control endpoint — never discover around it.
    if let Ok(v) = std::env::var("RMB_CONTROL_PORT") {
        if v.trim() == "0" {
            return None;
        }
    }
    for ctl in candidate_control_ports() {
        if is_rmb_shell_control(ctl) {
            ACTIVE_CONTROL_PORT.store(ctl, AtomicOrdering::Relaxed);
            return Some(ctl);
        }
    }
    None
}

fn control_http(method: &str, path: &str) -> Option<Value> {
    control_http_on(resolve_control_port()?, method, path)
}

/// `GET /control/state` answered with rmb-shell's `{busy, takenOver, stopped, ...}` shape:
/// the fingerprint that separates our CEF shell from an arbitrary Chrome/Edge debug port.
fn is_rmb_shell_control(port: u16) -> bool {
    match control_http_on(port, "GET", "/control/state") {
        Some(v) => {
            v.get("busy").map(|x| x.is_boolean()).unwrap_or(false)
                && v.get("takenOver").map(|x| x.is_boolean()).unwrap_or(false)
                && v.get("stopped").map(|x| x.is_boolean()).unwrap_or(false)
        }
        None => false,
    }
}

/// Ask the attached rmb-shell to open `url` in a new tab in its own window (instead of
/// `Target.createTarget`, which makes CEF pop a separate default browser window). When an AI
/// task Space exists the tab opens in that Space (and that Space becomes active).
pub fn control_open_url(url: &str) -> bool {
    let mut path = format!("/control/open?url={}", query_encode(url));
    let space = AI_SPACE_ID.load(AtomicOrdering::Relaxed);
    if space != 0 {
        path.push_str(&format!("&space={space}"));
    }
    control_http("POST", &path)
        .and_then(|v| v.get("ok").and_then(|x| x.as_bool()))
        .unwrap_or(false)
}

/// Tabs the shell reports for AI task Space `space` (`GET /control/tabs?space=`). None when
/// no shell answers or the Space is unknown — callers must then claim NO outside targets,
/// because CDP `Target.getTargets` includes every user Space's page too.
fn control_space_tabs(space: u64) -> Option<Vec<Value>> {
    if space == 0 {
        return None;
    }
    let port = control_port()?;
    let v = control_http_timeout_on(
        port,
        "GET",
        &format!("/control/tabs?space={space}"),
        Duration::from_secs(2),
    )?;
    if v.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        return None;
    }
    v.get("tabs").and_then(|x| x.as_array()).cloned()
}

/// Same page URL? Trailing slash and surrounding blanks are ignored; empty never matches.
fn tab_urls_match(a: &str, b: &str) -> bool {
    let a = a.trim().trim_end_matches('/');
    let b = b.trim().trim_end_matches('/');
    !a.is_empty() && a == b
}

/// Create a new AI task Space (ego-style TaskSpace) in the attached rmb-shell through
/// `POST /control/space?op=new&title=...` and remember it as the destination for all following
/// tabs of this task. `title` None = the current task title / RMB_TASK_TITLE / shell taskTitle.
pub fn new_ai_space(title: Option<&str>) -> Option<(u64, String)> {
    let port = control_port()?;
    let explicit = title
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let t = explicit.clone().unwrap_or_else(current_task_title);
    // 0.7.32: the shell is the source of truth. Reuse a live task Space with the same name
    // (repeated `start` / resume after handoff) instead of creating a second one; with no
    // explicit title (first browser_open) adopt whatever task Space the shell already has.
    if let Some(st) = shell_task_state() {
        if st.space != 0
            && (st.active || st.needs_user)
            && !st.title.is_empty()
            && control_space_tabs(st.space).is_some()
        {
            let same = explicit.as_deref().map(|e| e == st.title).unwrap_or(true);
            if same {
                AI_SPACE_ID.store(st.space, AtomicOrdering::Relaxed);
                if let Ok(mut g) = AI_TASK_TITLE.lock() {
                    *g = st.title.clone();
                }
                AI_TASK_FINISHED.store(false, AtomicOrdering::Relaxed);
                eprintln!(
                    "[rust-mcp-browser] reused existing AI task space: id={} name={}",
                    st.space, st.title
                );
                return Some((st.space, st.title));
            }
        }
    }
    let path = format!("/control/space?op=new&title={}", query_encode(&t));
    let v = control_http_timeout_on(port, "POST", &path, Duration::from_secs(4))?;
    if v.get("ok").and_then(|x| x.as_bool()) != Some(true) {
        return None;
    }
    let id = v.get("id").and_then(|x| x.as_u64()).unwrap_or(0);
    if id == 0 {
        return None;
    }
    let name = v
        .get("name")
        .and_then(|x| x.as_str())
        .unwrap_or(&t)
        .to_string();
    AI_SPACE_ID.store(id, AtomicOrdering::Relaxed);
    AI_TASK_FINISHED.store(false, AtomicOrdering::Relaxed);
    eprintln!("[rust-mcp-browser] AI task space ready: id={id} name={name}");
    Some((id, name))
}

/// Tell rmb-shell the AI is driving the browser now; returns the user's takeover / stop flags.
/// None when no shell endpoint answers (launch mode, or an older shell).
pub fn control_touch(tool: &str) -> Option<ControlAck> {
    let v = control_http("POST", &format!("/control/activity?tool={tool}"))?;
    Some(parse_ack(&v))
}

/// Whether the user currently holds manual control or stopped the task (without refreshing activity).
pub fn control_state_ack() -> Option<ControlAck> {
    control_http("GET", "/control/state").map(|v| parse_ack(&v))
}

/// Announce / finish a named AI task on the shell's bottom task bar.
pub fn control_task(op: &str, title: Option<&str>) -> Option<ControlAck> {
    let mut path = format!("/control/task?op={op}");
    if let Some(t) = title {
        if !t.is_empty() {
            path.push_str(&format!("&title={}", query_encode(t)));
        }
    }
    let v = control_http("POST", &path)?;
    Some(parse_ack(&v))
}

/// Show the shell's action bubble ("正在浏览网页" / "正在输入") next to a viewport point (CSS px).
/// Best-effort: ignored when no shell endpoint answers or the user holds control.
pub fn control_pointer(x: f64, y: f64, label: &str) {
    if !x.is_finite() || !y.is_finite() {
        return;
    }
    let _ = control_http(
        "POST",
        &format!("/control/pointer?x={:.1}&y={:.1}&label={}", x, y, query_encode(label)),
    );
}

/// Refusal error for a tool call / step when the user took over or stopped the task.
pub fn control_block(step: Option<usize>) -> Option<anyhow::Error> {
    let ack = control_state_ack()?;
    let msg = if ack.stopped {
        TASK_STOPPED_MSG
    } else if ack.taken_over {
        USER_TAKEOVER_MSG
    } else if ack.needs_user {
        USER_HANDOFF_MSG
    } else {
        return None;
    };
    Some(match step {
        Some(i) => anyhow!("{msg}（已在第 {i} 步前停止）"),
        None => anyhow!("{msg}"),
    })
}

/// Ask `rmb-shell` to import bookmarks / passwords from the other browsers on this PC.
/// `what` is `all` (default), `bookmarks` or `passwords`. The shell does the work locally on
/// its UI thread and answers with `{ ok, report }`; long read timeout because the first pass
/// reads other browsers' databases and decrypts their saved passwords.
pub fn control_import(what: &str) -> Result<Value, String> {
    use std::io::{Read, Write};
    let Some(port) = control_port() else {
        return Err("RMBrowser control port is disabled (RMB_CONTROL_PORT=0)".to_string());
    };
    let addr: std::net::SocketAddr = ([127, 0, 0, 1], port).into();
    let mut stream = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(500))
        .map_err(|_| format!("RMBrowser control port 127.0.0.1:{port} is not reachable — start RMBrowser first"))?;
    stream.set_read_timeout(Some(Duration::from_secs(25))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(2))).ok();
    let req = format!(
        "POST /control/import?what={what} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).map_err(|e| format!("send import request: {e}"))?;
    let mut buf = String::new();
    stream.read_to_string(&mut buf).map_err(|e| format!("read import response: {e}"))?;
    let (head, body) = buf.split_once("\r\n\r\n").ok_or_else(|| "malformed import response".to_string())?;
    let v: Value = serde_json::from_str(body).map_err(|e| format!("bad import response json: {e}"))?;
    if head.starts_with("HTTP/1.1 200") {
        Ok(v)
    } else {
        Err(v.get("error").and_then(|e| e.as_str()).unwrap_or("import failed").to_string())
    }
}

struct State {
    /// Set when we launched our own Chromium.
    browser: Option<Browser>,
    /// Set when attached to an external browser (e.g. our CEF `rmb-shell`).
    raw: Option<Arc<CdpClient>>,
    handler_task: Option<JoinHandle<()>>,
    tabs: Vec<Tab>,
    active: usize,
    net: NetShared,
}

#[derive(Clone)]
struct OxTab {
    page: Page,
    dialogs: DialogState,
}

#[derive(Clone)]
enum Tab {
    /// Tab driven by chromiumoxide (launch mode).
    Ox(OxTab),
    /// Tab driven by the raw CDP client (attach mode).
    Raw(RawTab),
}

/// Generic CDP command for chromiumoxide's launch mode: serializes `params` verbatim and sends it
/// on the page session, mirroring `CdpClient::call_on` in attach mode.
struct RawCmd {
    method: &'static str,
    params: Value,
}

impl std::fmt::Debug for RawCmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RawCmd({})", self.method)
    }
}

impl Serialize for RawCmd {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.params.serialize(serializer)
    }
}

impl Method for RawCmd {
    fn identifier(&self) -> chromiumoxide::types::MethodId {
        std::borrow::Cow::Borrowed(self.method)
    }
}

impl Command for RawCmd {
    type Response = Value;
}

/// Wrap a chromiumoxide page with dialog + network tracking so JS dialogs, request logging and
/// Fetch mocks behave like in attach mode.
async fn ox_tab(page: Page, net: NetShared) -> Tab {
    let dialogs = DialogState::default();
    // Page/Network events only fire once the domains are enabled.
    let _ = page
        .execute(RawCmd {
            method: "Page.enable",
            params: json!({}),
        })
        .await;
    let _ = page
        .execute(RawCmd {
            method: "Network.enable",
            params: json!({}),
        })
        .await;
    if let Ok(mut opening) = page.event_listener::<EventJavascriptDialogOpening>().await {
        let d = dialogs.clone();
        tokio::spawn(async move {
            while let Some(ev) = opening.next().await {
                if let Ok(v) = serde_json::to_value(ev.as_ref()) {
                    d.on_opening(&v);
                }
            }
        });
    }
    if let Ok(mut closed) = page.event_listener::<EventJavascriptDialogClosed>().await {
        let d = dialogs.clone();
        tokio::spawn(async move {
            while let Some(ev) = closed.next().await {
                if let Ok(v) = serde_json::to_value(ev.as_ref()) {
                    d.on_closed(&v);
                }
            }
        });
    }
    // Network log events -> shared NetShared.
    if let Ok(mut evs) = page.event_listener::<EventRequestWillBeSent>().await {
        let n = net.clone();
        tokio::spawn(async move {
            while let Some(ev) = evs.next().await {
                if let Ok(v) = serde_json::to_value(ev.as_ref()) {
                    n.handle_event("Network.requestWillBeSent", &v);
                }
            }
        });
    }
    if let Ok(mut evs) = page.event_listener::<EventResponseReceived>().await {
        let n = net.clone();
        tokio::spawn(async move {
            while let Some(ev) = evs.next().await {
                if let Ok(v) = serde_json::to_value(ev.as_ref()) {
                    n.handle_event("Network.responseReceived", &v);
                }
            }
        });
    }
    if let Ok(mut evs) = page.event_listener::<EventLoadingFailed>().await {
        let n = net.clone();
        tokio::spawn(async move {
            while let Some(ev) = evs.next().await {
                if let Ok(v) = serde_json::to_value(ev.as_ref()) {
                    n.handle_event("Network.loadingFailed", &v);
                }
            }
        });
    }
    // Fetch.requestPaused -> answer from the shared policy (mock / fail / continue).
    if let Ok(mut paused) = page.event_listener::<EventRequestPaused>().await {
        let n = net.clone();
        let p = page.clone();
        tokio::spawn(async move {
            while let Some(ev) = paused.next().await {
                let Ok(v) = serde_json::to_value(ev.as_ref()) else {
                    continue;
                };
                if let Some((method, params)) = n.handle_event("Fetch.requestPaused", &v) {
                    let _ = p.execute(RawCmd { method, params }).await;
                }
            }
        });
    }
    Tab::Ox(OxTab { page, dialogs })
}

impl Tab {
    async fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        match self {
            Tab::Ox(o) => {
                let resp = o
                    .page
                    .execute(RawCmd { method, params })
                    .await
                    .with_context(|| format!("CDP {method}"))?;
                Ok(resp.result)
            }
            Tab::Raw(t) => t.call(method, params).await,
        }
    }

    fn dialog_state(&self) -> DialogState {
        match self {
            Tab::Ox(o) => o.dialogs.clone(),
            Tab::Raw(t) => t.dialogs(),
        }
    }

    fn open_dialog(&self) -> Option<Value> {
        self.dialog_state().open_dialog()
    }

    async fn url(&self) -> String {
        match self {
            Tab::Ox(o) => o.page.url().await.ok().flatten().unwrap_or_default(),
            Tab::Raw(t) => t.url().await,
        }
    }

    async fn title(&self) -> String {
        match self {
            Tab::Ox(o) => page_title(&o.page).await,
            Tab::Raw(t) => t.title().await,
        }
    }

    async fn goto(&self, url: &str) -> Result<()> {
        match self {
            Tab::Ox(o) => o
                .page
                .goto(url)
                .await
                .with_context(|| format!("navigate to {url}"))
                .map(|_| ()),
            Tab::Raw(t) => t
                .goto(url)
                .await
                .with_context(|| format!("navigate to {url}")),
        }
    }

    async fn eval(&self, js: &str) -> Result<Value> {
        match self {
            Tab::Ox(o) => eval_value(&o.page, js).await,
            Tab::Raw(t) => t.eval(js).await,
        }
    }

    async fn click(&self, x: f64, y: f64) -> Result<()> {
        let _ = self
            .call(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": x, "y": y }),
            )
            .await?;
        // A click that opens alert/confirm/prompt blocks the renderer before the event ack is
        // sent back, so the CDP request for mousePressed/mouseReleased would hang for the full
        // 20s timeout. Treat "still pending while a dialog is open" as a successful click.
        for kind in ["mousePressed", "mouseReleased"] {
            let params = json!({
                "type": kind,
                "x": x,
                "y": y,
                "button": "left",
                "clickCount": 1,
            });
            let fut = self.call("Input.dispatchMouseEvent", params);
            match tokio::time::timeout(Duration::from_millis(1_200), fut).await {
                Ok(r) => {
                    r?;
                }
                Err(_) => {
                    if self.open_dialog().is_none() {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                    if self.open_dialog().is_none() {
                        return Err(anyhow!("mouse {kind} at ({x}, {y}): timed out"));
                    }
                    if kind == "mouseReleased" {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    async fn screenshot_png(&self, full_page: bool) -> Result<Vec<u8>> {
        match self {
            Tab::Ox(o) => {
                let params = ScreenshotParams::builder()
                    .format(CaptureScreenshotFormat::Png)
                    .full_page(full_page)
                    .build();
                o.page.screenshot(params).await.context("take screenshot")
            }
            Tab::Raw(t) => t.screenshot(full_page).await.context("take screenshot"),
        }
    }

    async fn bring_to_front(&self) {
        match self {
            Tab::Ox(o) => {
                o.page.bring_to_front().await.ok();
            }
            Tab::Raw(t) => t.bring_to_front().await,
        }
    }

    async fn close(&self) -> Result<()> {
        match self {
            Tab::Ox(o) => {
                o.page.clone().close().await.ok();
                Ok(())
            }
            Tab::Raw(t) => t.close().await,
        }
    }
}

/// Create a tab on an attached rmb-shell. `Target.createTarget` on CEF opens a separate
/// default browser window, so prefer the shell's own control endpoint (a real tab in its
/// window) and learn the new target id by diffing `Target.getTargets`. Falls back to
/// `Target.createTarget` for non-shell CDP endpoints.
async fn create_attached_tab(client: &Arc<CdpClient>, url: &str) -> Result<RawTab> {
    // First AI tab of this task: give it its own new Space in the shell (visible, named after
    // the task) so AI pages never land in a Space the user was viewing. Best-effort: an older
    // shell without /control/space simply falls back to the active Space.
    if control_port().is_some() {
        let cur = AI_SPACE_ID.load(AtomicOrdering::Relaxed);
        // Reuse the task Space only while the shell still knows it (it may have been closed
        // from the overview, or the shell restarted); otherwise adopt the shell's live task
        // Space, and only then start a fresh one named after the first URL (0.7.32).
        let mut still_there = cur != 0 && control_space_tabs(cur).is_some();
        if !still_there {
            AI_SPACE_ID.store(0, AtomicOrdering::Relaxed);
            still_there = adopt_shell_task_space().is_some();
        }
        if !still_there {
            let derived = derive_task_title_from_url(url);
            let _ = new_ai_space(Some(&derived));
        }
    }
    let before: Vec<String> = client.page_targets().await.unwrap_or_default();
    if control_open_url(url) {
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut last_err: Option<anyhow::Error> = None;
        while Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(70)).await;
            let Ok(targets) = client.page_target_infos().await else {
                continue;
            };
            // Only targets that appeared after our open request are candidates; the shell's
            // own tab list for this task Space must name one of them by URL (unique match),
            // so a user tab opened at the same moment can never be claimed as the AI's tab.
            let fresh: Vec<&PageTarget> = targets
                .iter()
                .filter(|t| !before.contains(&t.target_id))
                .collect();
            if fresh.is_empty() {
                continue;
            }
            let space = AI_SPACE_ID.load(AtomicOrdering::Relaxed);
            let Some(shell_tabs) = control_space_tabs(space) else {
                continue;
            };
            for t in &fresh {
                let owned = shell_tabs.iter().any(|s| {
                    tab_urls_match(
                        t.url.as_str(),
                        s.get("url").and_then(|x| x.as_str()).unwrap_or(""),
                    )
                });
                if !owned {
                    continue;
                }
                let same = fresh
                    .iter()
                    .filter(|o| tab_urls_match(&o.url, &t.url))
                    .count();
                if same != 1 {
                    continue;
                }
                match Attached::new(client.clone()).attach(&t.target_id).await {
                    Ok(tab) => return Ok(tab),
                    Err(e) => last_err = Some(e),
                }
            }
        }
        return Err(anyhow!(
            "rmb-shell opened a tab but its CDP target never became attachable{}",
            last_err.map(|e| format!(": {e:#}")).unwrap_or_default()
        ));
    }
    Attached::new(client.clone()).create_tab(url).await
}

async fn open_tab(st: &State, url: &str) -> Result<Tab> {
    let tab = if let Some(b) = &st.browser {
        let page = b.new_page(url).await.context("open new tab")?;
        ox_tab(page, st.net.clone()).await
    } else if let Some(c) = &st.raw {
        Tab::Raw(
            create_attached_tab(c, url)
                .await
                .context("open new tab")?,
        )
    } else {
        return Err(anyhow!("browser state missing"));
    };
    // A new tab gets the current network policy (blocking / headers / mocks / offline).
    apply_net_to_tab(&tab, &st.net).await;
    Ok(tab)
}

/// Push the shared network policy to one tab session: request logging, blocked URL patterns,
/// extra request headers and Fetch interception (when mocks or offline mode need it).
async fn apply_net_to_tab(tab: &Tab, net: &NetShared) {
    let _ = tab.call("Network.enable", json!({})).await;
    let _ = tab
        .call("Network.setBlockedURLs", json!({ "urls": net.blocked() }))
        .await;
    let headers: serde_json::Map<String, Value> = net
        .headers()
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect();
    let _ = tab
        .call("Network.setExtraHTTPHeaders", json!({ "headers": headers }))
        .await;
    if net.needs_fetch() {
        let _ = tab
            .call(
                "Fetch.enable",
                json!({ "patterns": [{ "urlPattern": "*", "requestStage": "Request" }] }),
            )
            .await
            .map_err(|e| eprintln!("[rust-mcp-browser] Fetch.enable failed: {e:#}"));
    } else {
        let _ = tab.call("Fetch.disable", json!({})).await;
    }
}

#[derive(Clone)]
pub struct BrowserSession {
    state: Arc<Mutex<Option<State>>>,
    profile_dir: PathBuf,
    /// Files already returned by `browser_downloads op=wait`, keyed by path -> (bytes, mtime ms).
    seen_downloads: Arc<std::sync::Mutex<HashMap<PathBuf, (u64, u64)>>>,
    /// 0.7.37: wall-clock start of this MCP session. `browser_downloads list` on the default
    /// folder only shows files that appeared since then, so the user's own Downloads no
    /// longer floods the AI's list.
    session_start_ms: u64,
    /// Network policy + request log shared by launch and attach modes.
    net: NetShared,
}

const SNAPSHOT_JS: &str = r#"(() => {
  const MAX = __MAX__;
  // 0.7.37: a ref is bound to the element, not to one snapshot. The same element keeps the
  // same ref across snapshots and across `browser_eval` calls, so a plan can fill a form
  // step by step (snapshot -> act -> snapshot -> act ...) without renumbering. A ref only
  // goes stale when its element leaves the document (or the page navigates).
  const els = globalThis.__rmbEls instanceof Map ? globalThis.__rmbEls : new Map();
  const refOf = globalThis.__rmbRefOf instanceof WeakMap ? globalThis.__rmbRefOf : new WeakMap();
  globalThis.__rmbEls = els;
  globalThis.__rmbRefOf = refOf;
  for (const [k, v] of Array.from(els)) {
    if (!v || !v.isConnected) els.delete(k);
  }
  let seq = typeof globalThis.__rmbRefSeq === 'number' ? globalThis.__rmbRefSeq : 0;
  const clean = (s) => String(s == null ? '' : s).replace(/\s+/g, ' ').trim();
  const selector = 'a[href],button,input,select,textarea,[role="button"],[role="link"],[role="textbox"],[role="checkbox"],[role="combobox"],[role="tab"],[contenteditable="true"],[onclick]';
  const nodes = Array.from(document.querySelectorAll(selector));
  const items = [];
  let total = 0;
  for (const el of nodes) {
    const tag = el.tagName.toLowerCase();
    const type = (el.getAttribute('type') || '').toLowerCase();
    if (tag === 'input' && type === 'hidden') continue;
    const r = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    if (r.width <= 0 || r.height <= 0 || cs.visibility === 'hidden' || cs.display === 'none') continue;
    total++;
    if (items.length >= MAX) continue;
    let label = '';
    if (tag === 'input' || tag === 'textarea') {
      if (type === 'submit' || type === 'button' || type === 'reset') label = el.value || '';
      else label = el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('name') || '';
    } else if (tag === 'select') {
      label = el.getAttribute('aria-label') || el.getAttribute('name') || '';
    } else {
      label = el.getAttribute('aria-label') || el.innerText || el.textContent || '';
    }
    label = clean(label).slice(0, 80);
    // Semantic role + accessible name so agents can tell two same-text buttons apart and
    // aria-label-only icon buttons stay addressable.
    let role = '';
    const explicitRole = (el.getAttribute('role') || '').trim().split(/\s+/)[0];
    if (explicitRole) role = explicitRole;
    else if (tag === 'a' && el.hasAttribute('href')) role = 'link';
    else if (tag === 'button') role = 'button';
    else if (tag === 'textarea') role = 'textbox';
    else if (tag === 'select') role = 'combobox';
    else if (tag === 'input') {
      if (type === 'submit' || type === 'button' || type === 'reset' || type === 'image') role = 'button';
      else if (type === 'checkbox') role = 'checkbox';
      else if (type === 'radio') role = 'radio';
      else if (type === 'file') role = 'file';
      else if (type === 'search') role = 'searchbox';
      else role = 'textbox';
    } else if (el.isContentEditable) role = 'textbox';
    const ariaName = clean(el.getAttribute('aria-label') || el.getAttribute('title') || '');
    let name = '';
    if (tag === 'input' || tag === 'textarea') {
      name = ariaName || clean(el.getAttribute('placeholder') || el.getAttribute('name') || '') || (type === 'submit' || type === 'button' || type === 'reset' ? clean(el.value || '') : '');
    } else {
      name = ariaName || label;
    }
    name = clean(name).slice(0, 80);
    let ref = refOf.get(el);
    if (!ref) { ref = 'e' + (++seq); refOf.set(el, ref); }
    els.set(ref, el);
    const item = { ref: ref, tag: tag };
    if (role) item.role = role;
    if (name) item.name = name;
    if (type) item.type = type;
    if (label) item.text = label;
    if (el.id) item.id = el.id;
    if (tag === 'a' && el.getAttribute('href')) item.href = el.getAttribute('href').slice(0, 160);
    if ((tag === 'input' || tag === 'textarea') && el.value) item.value = clean(el.value).slice(0, 80);
    items.push(item);
  }
  globalThis.__rmbRefSeq = seq;
  const fullText = clean(document.body ? document.body.innerText : '');
  const text = fullText.slice(0, 2000);
  return { title: document.title, url: location.href, count: items.length, elements_total: total,
           elements: items, text: text, text_len_total: fullText.length,
           text_truncated: fullText.length > 2000,
           refs_note: 'ref 与元素绑定：同一元素跨快照 / browser_eval 保持同一编号；元素脱离文档或页面跳转后作废（stale_ref）' };
})()"#;

const CLICK_JS: &str = r#"(() => {
  const t = __TARGET__;
  let el = null;
  if (/^e\d+$/.test(t)) {
    if (globalThis.__rmbEls instanceof Map && globalThis.__rmbEls.has(t)) {
      el = globalThis.__rmbEls.get(t);
      if (!el || !el.isConnected) return { ok: false, error: 'stale_ref: ' + t + ' 元素已脱离文档（页面已变化），请重新 browser_snapshot' };
    } else {
      return { ok: false, error: 'unknown_ref: ' + t + '（请重新 browser_snapshot）' };
    }
  } else {
    el = document.querySelector(t);
    if (!el) return { ok: false, error: 'element not found: ' + t };
  }
  el.scrollIntoView({ block: 'center', inline: 'center' });
  const r = el.getBoundingClientRect();
  if (r.width <= 0 || r.height <= 0) return { ok: false, error: 'element is not visible: ' + t };
  return { ok: true, x: r.left + r.width / 2, y: r.top + r.height / 2 };
})()"#;

const FILL_JS: &str = r#"(() => {
  const t = __TARGET__;
  const text = __TEXT__;
  let el = null;
  if (/^e\d+$/.test(t)) {
    if (globalThis.__rmbEls instanceof Map && globalThis.__rmbEls.has(t)) {
      el = globalThis.__rmbEls.get(t);
      if (!el || !el.isConnected) return { ok: false, error: 'stale_ref: ' + t + ' 元素已脱离文档（页面已变化），请重新 browser_snapshot' };
    } else {
      return { ok: false, error: 'unknown_ref: ' + t + '（请重新 browser_snapshot）' };
    }
  } else {
    el = document.querySelector(t);
    if (!el) return { ok: false, error: 'element not found: ' + t };
  }
  el.scrollIntoView({ block: 'center', inline: 'center' });
  el.focus();
  const rect = el.getBoundingClientRect();
  const cx = rect.left + rect.width / 2, cy = rect.top + rect.height / 2;
  const tag = el.tagName.toLowerCase();
  if (tag === 'input' || tag === 'textarea') {
    const proto = tag === 'textarea' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
    if (!setter) return { ok: false, error: 'cannot set value on ' + tag };
    setter.call(el, text);
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return { ok: true, value: el.value, x: cx, y: cy };
  }
  if (el.isContentEditable) {
    el.innerText = text;
    el.dispatchEvent(new Event('input', { bubbles: true }));
    return { ok: true, x: cx, y: cy };
  }
  return { ok: false, error: 'element is not fillable: ' + tag };
})()"#;

const UPLOAD_CHECK_JS: &str = r#"(() => {
  const t = __TARGET__;
  let el = null;
  if (/^e\d+$/.test(t)) {
    if (globalThis.__rmbEls instanceof Map && globalThis.__rmbEls.has(t)) {
      el = globalThis.__rmbEls.get(t);
      if (!el || !el.isConnected) return { ok: false, error: 'stale_ref: ' + t + ' 元素已脱离文档（页面已变化），请重新 browser_snapshot' };
    } else {
      return { ok: false, error: 'unknown_ref: ' + t + '（请重新 browser_snapshot）' };
    }
  } else {
    el = document.querySelector(t);
    if (!el) return { ok: false, error: 'element not found: ' + t };
  }
  const tag = el.tagName.toLowerCase();
  if (tag !== 'input' || el.type !== 'file') return { ok: false, error: 'target is not a file input (found ' + tag + (el.type ? ' type=' + el.type : '') + ')' };
  if (el.disabled) return { ok: false, error: 'file input is disabled: ' + t };
  return { ok: true, multiple: !!el.multiple, accept: el.accept || '', id: el.id || '', name: el.name || '' };
})()"#;

const UPLOAD_HANDLE_JS: &str = r#"(() => {
  const t = __TARGET__;
  let el = null;
  if (/^e\d+$/.test(t)) {
    if (globalThis.__rmbEls instanceof Map && globalThis.__rmbEls.has(t)) {
      el = globalThis.__rmbEls.get(t);
      if (!el || !el.isConnected) return null;
    } else {
      return null;
    }
  } else {
    el = document.querySelector(t);
  }
  return el || null;
})()"#;

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub fn default_profile_dir() -> PathBuf {
    if let Ok(p) = std::env::var("RMB_USER_DATA_DIR") {
        let p = p.trim();
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if cfg!(target_os = "windows") {
        if let Ok(l) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(l).join("rust-mcp-browser").join("profile");
        }
    }
    if cfg!(target_os = "macos") {
        if let Ok(h) = std::env::var("HOME") {
            return PathBuf::from(h)
                .join("Library/Application Support/rust-mcp-browser/profile");
        }
    }
    if let Ok(x) = std::env::var("XDG_DATA_HOME") {
        if !x.trim().is_empty() {
            return PathBuf::from(x).join("rust-mcp-browser/profile");
        }
    }
    if let Ok(h) = std::env::var("HOME") {
        return PathBuf::from(h).join(".local/share/rust-mcp-browser/profile");
    }
    std::env::temp_dir().join("rust-mcp-browser").join("profile")
}


/// If `RMB_CDP_WS` (full browser websocket URL) or `RMB_CDP_PORT` is set, attach to an already
/// running Chromium/CEF browser instead of launching a new one. This is how the MCP server drives
/// our own `rmb-shell` (CEF) window.
async fn attach_target() -> Result<Option<String>> {
    if let Ok(ws) = std::env::var("RMB_CDP_WS") {
        let ws = ws.trim();
        if !ws.is_empty() {
            return Ok(Some(ws.to_string()));
        }
    }
    if let Ok(port) = std::env::var("RMB_CDP_PORT") {
        let port = port.trim();
        if !port.is_empty() {
            let port: u16 = port
                .parse()
                .with_context(|| format!("invalid RMB_CDP_PORT: {port}"))?;
            return Ok(Some(resolve_browser_ws(port).await?));
        }
    }
    Ok(None)
}

async fn resolve_browser_ws(port: u16) -> Result<String> {
    fetch_version_ws(port, Duration::from_secs(5), Duration::from_secs(3)).await
}

/// Fetch `/json/version` from a CDP port with caller-chosen timeouts (short for probing).
async fn fetch_version_ws(port: u16, connect_timeout: Duration, read_timeout: Duration) -> Result<String> {
    let addr = format!("127.0.0.1:{port}");
    let mut stream = tokio::time::timeout(connect_timeout, tokio::net::TcpStream::connect(&addr))
        .await
        .map_err(|_| anyhow!("timed out connecting to CDP port {port}"))?
        .with_context(|| format!("connect to CDP port {port} (is rmb-shell running?)"))?;
    let req = format!(
        "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await?;
    let mut buf = Vec::new();
    // Some embedded Chromium builds keep the HTTP connection open; do not wait forever.
    let _ = tokio::time::timeout(read_timeout, stream.read_to_end(&mut buf)).await;
    let text = String::from_utf8_lossy(&buf);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .unwrap_or(text.as_ref());
    let v: Value = serde_json::from_str(body.trim())
        .with_context(|| format!("unexpected /json/version response on port {port}"))?;
    v.get("webSocketDebuggerUrl")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow!("no webSocketDebuggerUrl from CDP port {port}"))
}

/// CDP ports to probe for an already running rmb-shell. Default 9222; an explicit list can be
/// passed via `RMB_CDP_PROBE_PORTS=9222,9300` (also the starting point for a quiet launch).
fn probe_ports() -> Vec<u16> {
    if let Ok(v) = std::env::var("RMB_CDP_PROBE_PORTS") {
        let list: Vec<u16> = v
            .split(',')
            .filter_map(|s| s.trim().parse::<u16>().ok())
            .filter(|p| *p != 0)
            .collect();
        if !list.is_empty() {
            return list;
        }
    }
    vec![9222]
}

/// Probe one CDP port and only accept it when the matching control endpoint answers like
/// rmb-shell (so a random Chrome/Edge DevTools port is never mistaken for our shell).
async fn probe_rmb_shell(port: u16) -> Option<(String, u16)> {
    let ws = fetch_version_ws(port, Duration::from_millis(400), Duration::from_millis(800))
        .await
        .ok()?;
    let mut control_candidates = Vec::new();
    if let Some(next) = port.checked_add(1) {
        if next != 0 {
            control_candidates.push(next);
        }
    }
    if port != 9222 {
        control_candidates.push(9223);
    }
    for ctl in control_candidates {
        if is_rmb_shell_control(ctl) {
            return Some((ws, ctl));
        }
    }
    None
}

struct KeySpec {
    key: String,
    code: String,
    vk: i64,
    text: Option<String>,
    modifiers: i64,
}

fn lookup_key(name: &str) -> Option<&'static keys::KeyDefinition> {
    if let Some(d) = keys::get_key_definition(name) {
        return Some(d);
    }
    let alias = match name.to_ascii_lowercase().as_str() {
        "esc" => Some("Escape"),
        "return" => Some("Enter"),
        "del" => Some("Delete"),
        "ins" => Some("Insert"),
        "up" => Some("ArrowUp"),
        "down" => Some("ArrowDown"),
        "left" => Some("ArrowLeft"),
        "right" => Some("ArrowRight"),
        "space" | "spacebar" => Some(" "),
        "pgup" | "pageup" | "page_up" => Some("PageUp"),
        "pgdn" | "pagedown" | "page_down" => Some("PageDown"),
        "plus" => Some("+"),
        "minus" => Some("-"),
        "comma" => Some(","),
        "period" | "dot" => Some("."),
        "slash" => Some("/"),
        "backslash" => Some("\\"),
        "semicolon" => Some(";"),
        "quote" | "apostrophe" => Some("'"),
        "backquote" | "backtick" => Some("`"),
        "leftbracket" | "bracketleft" | "openbracket" => Some("["),
        "rightbracket" | "bracketright" | "closebracket" => Some("]"),
        "ctrl" => Some("Control"),
        "cmd" | "command" | "win" | "windows" | "super" => Some("Meta"),
        "option" | "opt" => Some("Alt"),
        _ => None,
    };
    if let Some(a) = alias {
        if let Some(d) = keys::get_key_definition(a) {
            return Some(d);
        }
    }
    keys::USKEYBOARD_LAYOUT
        .iter()
        .find(|d| d.key.eq_ignore_ascii_case(name) || d.code.eq_ignore_ascii_case(name))
}

/// Parse a key name or combo such as `Enter`, `Control+A`, `Ctrl+Shift+R`.
fn build_key(spec: &str) -> Result<KeySpec> {
    let mut modifiers = 0i64;
    let mut rest = spec.trim();
    if rest.is_empty() {
        return Err(anyhow!("key is empty"));
    }
    loop {
        let lower = rest.to_ascii_lowercase();
        let mut found = None;
        for (prefix, bit) in [
            ("control+", 2),
            ("ctrl+", 2),
            ("shift+", 8),
            ("alt+", 1),
            ("option+", 1),
            ("meta+", 4),
            ("cmd+", 4),
            ("command+", 4),
            ("win+", 4),
        ] {
            if lower.starts_with(prefix) {
                found = Some((prefix.len(), bit));
                break;
            }
        }
        match found {
            Some((len, bit)) => {
                modifiers |= bit;
                rest = &rest[len..];
                if rest.is_empty() {
                    return Err(anyhow!("missing key after modifier in '{spec}'"));
                }
            }
            None => break,
        }
    }
    let (mut key, code, vk, base_text) = match lookup_key(rest) {
        Some(d) => (
            d.key.to_string(),
            d.code.to_string(),
            d.key_code,
            d.text.map(|t| t.to_string()),
        ),
        None => {
            let chars: Vec<char> = rest.chars().collect();
            if chars.len() == 1 {
                let ch = chars[0];
                let vk = if ch.is_ascii_alphanumeric() {
                    ch.to_ascii_uppercase() as i64
                } else {
                    0
                };
                (ch.to_string(), String::new(), vk, Some(ch.to_string()))
            } else {
                return Err(anyhow!("unknown key '{rest}'"));
            }
        }
    };
    // Shift + letter yields the uppercase key/text.
    if modifiers & 8 != 0 && key.len() == 1 {
        let upper = key.to_ascii_uppercase();
        if upper != key && upper.chars().all(|c| c.is_ascii_alphabetic()) {
            key = upper;
        }
    }
    let mut text = if key.chars().count() == 1 {
        Some(key.clone())
    } else {
        base_text
    };
    // Shortcut combos (Ctrl/Alt/Meta) do not insert text.
    if modifiers & (1 | 2 | 4) != 0 {
        text = None;
    }
    Ok(KeySpec {
        key,
        code,
        vk,
        text,
        modifiers,
    })
}

fn key_event_params(ev: &KeySpec, kind: &str) -> Value {
    let mut m = json!({
        "type": kind,
        "modifiers": ev.modifiers,
        "key": ev.key,
        "code": ev.code,
        "windowsVirtualKeyCode": ev.vk,
        "nativeVirtualKeyCode": ev.vk,
    });
    if kind != "keyUp" {
        if let Some(t) = &ev.text {
            m["text"] = json!(t);
            m["unmodifiedText"] = json!(t);
        }
    }
    m
}

async fn press_spec(tab: &Tab, spec: &KeySpec) -> Result<()> {
    let down = if spec.text.is_some() {
        "keyDown"
    } else {
        "rawKeyDown"
    };
    tab.call("Input.dispatchKeyEvent", key_event_params(spec, down))
        .await?;
    tab.call("Input.dispatchKeyEvent", key_event_params(spec, "keyUp"))
        .await?;
    Ok(())
}

fn dialog_open_error(d: &Value) -> anyhow::Error {
    let kind = d.get("type").and_then(|x| x.as_str()).unwrap_or("dialog");
    let msg = d.get("message").and_then(|x| x.as_str()).unwrap_or("");
    anyhow!(
        "a JavaScript {kind} dialog is open ({msg:?}); handle it with browser_dialog (op=accept|dismiss|info)"
    )
}

/// Chromium on Windows only accepts native `\` separators in paths sent over CDP
/// (e.g. `Browser.setDownloadBehavior.downloadPath`); forward slashes are silently ignored.
fn cdp_path(p: &Path) -> String {
    let s = p.to_string_lossy().to_string();
    if cfg!(target_os = "windows") {
        s.replace('/', "\\")
    } else {
        s
    }
}

/// Where `rmb-shell` and the MCP `browser_downloads` tool both look for downloaded files.
/// Override with `RMB_DOWNLOAD_DIR`.
pub fn default_download_dir() -> PathBuf {
    if let Ok(d) = std::env::var("RMB_DOWNLOAD_DIR") {
        let d = d.trim();
        if !d.is_empty() {
            let d = if cfg!(target_os = "windows") {
                d.replace('/', "\\")
            } else {
                d.to_string()
            };
            return PathBuf::from(d);
        }
    }
    if cfg!(target_os = "windows") {
        if let Ok(p) = std::env::var("USERPROFILE") {
            let p = p.trim();
            if !p.is_empty() {
                return PathBuf::from(p).join("Downloads");
            }
        }
    } else if let Ok(h) = std::env::var("HOME") {
        let h = h.trim();
        if !h.is_empty() {
            return PathBuf::from(h).join("Downloads");
        }
    }
    std::env::temp_dir().join("rmb-downloads")
}

/// 0.7.37: true for the browser's own error page URLs (unreachable host / connection refused).
fn is_browser_error_url(u: &str) -> bool {
    let l = u.trim().to_ascii_lowercase();
    l.starts_with("chrome-error://")
        || l.starts_with("edge-error://")
        || l.starts_with("about:neterror")
        || l.starts_with("chrome://network-error")
}

fn is_partial_name(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.ends_with(".crdownload")
        || l.ends_with(".part")
        || l.ends_with(".tmp")
        || l.ends_with(".download")
}

fn modified_ms(meta: &std::fs::Metadata) -> u64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn download_entry(path: &Path, meta: &std::fs::Metadata) -> Value {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    json!({
        "name": name,
        "path": path.display().to_string(),
        "bytes": meta.len(),
        "modified_ms": modified_ms(meta),
        "partial": is_partial_name(&name),
    })
}

fn scan_downloads(dir: &Path) -> Vec<(PathBuf, std::fs::Metadata)> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if let Ok(meta) = entry.metadata() {
            if meta.is_file() {
                out.push((path, meta));
            }
        }
    }
    out
}

fn normalize_cookie(c: &Value) -> Value {
    let expires = c.get("expires").and_then(|x| x.as_f64());
    let session = expires.map(|e| e < 0.0).unwrap_or(true);
    let mut out = json!({
        "name": c.get("name").cloned().unwrap_or(Value::Null),
        "value": c.get("value").cloned().unwrap_or(Value::Null),
        "domain": c.get("domain").cloned().unwrap_or(Value::Null),
        "path": c.get("path").cloned().unwrap_or(Value::Null),
        "expires": expires.map(Value::from).unwrap_or_else(|| json!(-1.0)),
        "session": session,
        "httpOnly": c.get("httpOnly").and_then(|x| x.as_bool()).unwrap_or(false),
        "secure": c.get("secure").and_then(|x| x.as_bool()).unwrap_or(false),
    });
    if let Some(ss) = c.get("sameSite").and_then(|x| x.as_str()) {
        if !ss.is_empty() {
            out["sameSite"] = json!(ss);
        }
    }
    out
}

pub struct CookieSpec {
    pub name: String,
    pub value: String,
    pub url: Option<String>,
    pub domain: Option<String>,
    pub path: Option<String>,
    pub secure: Option<bool>,
    pub http_only: Option<bool>,
    pub same_site: Option<String>,
    pub expires: Option<f64>,
}

pub enum CookieOp {
    List {
        url: Option<String>,
    },
    Set(CookieSpec),
    Delete {
        name: String,
        url: Option<String>,
        domain: Option<String>,
        path: Option<String>,
    },
    Clear,
}

fn find_browser() -> Result<PathBuf> {
    if let Ok(p) = std::env::var("RMB_BROWSER_PATH") {
        let raw = p.trim();
        if !raw.is_empty() {
            let p = PathBuf::from(raw);
            if p.is_file() {
                return Ok(p);
            }
            eprintln!(
                "[rust-mcp-browser] warn: RMB_BROWSER_PATH does not point to a file: {}; looking for a system browser instead",
                p.display()
            );
        }
    }
    let candidates: Vec<PathBuf> = if cfg!(target_os = "windows") {
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into());
        let pf86 =
            std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| "C:\\Program Files (x86)".into());
        let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
        vec![
            PathBuf::from(&pf86).join("Microsoft\\Edge\\Application\\msedge.exe"),
            PathBuf::from(&pf).join("Microsoft\\Edge\\Application\\msedge.exe"),
            PathBuf::from(&pf).join("Google\\Chrome\\Application\\chrome.exe"),
            PathBuf::from(&pf86).join("Google\\Chrome\\Application\\chrome.exe"),
            PathBuf::from(&local).join("Google\\Chrome\\Application\\chrome.exe"),
            PathBuf::from(&local).join("Chromium\\Application\\chrome.exe"),
        ]
    } else if cfg!(target_os = "macos") {
        vec![
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
            PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
        ]
    } else {
        let mut found = Vec::new();
        if let Some(path) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path) {
                for name in [
                    "google-chrome",
                    "google-chrome-stable",
                    "chromium",
                    "chromium-browser",
                    "microsoft-edge",
                ] {
                    let candidate = dir.join(name);
                    if candidate.is_file() {
                        found.push(candidate);
                    }
                }
            }
        }
        found
    };
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| {
            anyhow!("no Chromium-based browser found; set RMB_BROWSER_PATH to chrome/msedge/chromium")
        })
}

fn is_rmb_shell_name(p: &Path) -> bool {
    p.file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("rmb-shell"))
        .unwrap_or(false)
}

/// Locate `rmb-shell.exe`: explicit `RMB_SHELL_PATH`, `RMB_BROWSER_PATH` when it names
/// rmb-shell, the installed sibling (same folder as this MCP exe), then Cargo/dev build
/// outputs and the installed RMBrowser. The sibling wins whenever it exists so an
/// installed pair is never hijacked by a newer/older build elsewhere (0.7.21); fallback
/// candidates still pick the newest file.
fn find_rmb_shell() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok();
    let shell_env = std::env::var("RMB_SHELL_PATH").ok();
    let browser_env = std::env::var("RMB_BROWSER_PATH").ok();
    resolve_rmb_shell(exe.as_deref(), shell_env.as_deref(), browser_env.as_deref())
}

fn resolve_rmb_shell(
    mcp_exe: Option<&Path>,
    shell_env: Option<&str>,
    browser_env: Option<&str>,
) -> Option<PathBuf> {
    if let Some(p) = shell_env.map(str::trim).filter(|s| !s.is_empty()) {
        let pb = PathBuf::from(p);
        if pb.is_file() {
            return Some(pb);
        }
        eprintln!(
            "[rust-mcp-browser] warn: RMB_SHELL_PATH does not point to a file: {}",
            pb.display()
        );
    }
    if let Some(p) = browser_env.map(str::trim).filter(|s| !s.is_empty()) {
        let pb = PathBuf::from(p);
        if pb.is_file() && is_rmb_shell_name(&pb) {
            return Some(pb);
        }
        // Explicit RMB_BROWSER_PATH that is not a usable rmb-shell (another browser, or a
        // missing path): skip shell auto-discovery so the caller uses that browser or falls
        // back to a headless system Chromium as instructed.
        return None;
    }
    // Installed layout (0.7.21): rust-mcp-browser.exe and rmb-shell.exe are copied into
    // the same folder by the setup exe. Use that sibling directly instead of racing it
    // against dev-build candidates by file mtime.
    if let Some(dir) = mcp_exe.and_then(|p| p.parent()) {
        let sibling = dir.join("rmb-shell.exe");
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(target_os = "windows") {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            candidates.push(
                PathBuf::from(&local)
                    .join("Programs")
                    .join("RMBrowser")
                    .join("rmb-shell.exe"),
            );
        }
        for var in ["ProgramFiles", "ProgramFiles(x86)"] {
            if let Ok(pf) = std::env::var(var) {
                candidates.push(PathBuf::from(&pf).join("RMBrowser").join("rmb-shell.exe"));
            }
        }
    }
    if let Some(exe) = mcp_exe {
        let mut dir = exe.parent().map(|p| p.to_path_buf());
        for _ in 0..5 {
            let Some(d) = dir else { break };
            candidates.push(d.join("rmb-shell.exe"));
            for rel in [
                "shell/target/x86_64-pc-windows-msvc/release/rmb-shell.exe",
                "shell/target/release/rmb-shell.exe",
                "target/x86_64-pc-windows-msvc/release/rmb-shell.exe",
            ] {
                candidates.push(d.join(rel));
            }
            if let Some(parent) = d.parent() {
                candidates.push(
                    parent
                        .join("tools")
                        .join("cef-probe")
                        .join("target")
                        .join("x86_64-pc-windows-msvc")
                        .join("release")
                        .join("rmb-shell.exe"),
                );
            }
            dir = d.parent().map(|p| p.to_path_buf());
        }
    }
    candidates
        .into_iter()
        .filter(|p| p.is_file())
        .max_by_key(|p| {
            std::fs::metadata(p)
                .ok()
                .and_then(|m| m.modified().ok())
                .unwrap_or(UNIX_EPOCH)
        })
}

/// True when both `cdp` and `cdp + 1` (CDP + control, the rmb-shell convention) can be bound
/// on 127.0.0.1 right now.
fn shell_port_pair_free(cdp: u16) -> bool {
    let Some(ctl) = cdp.checked_add(1) else {
        return false;
    };
    let a = std::net::TcpListener::bind(("127.0.0.1", cdp));
    let b = std::net::TcpListener::bind(("127.0.0.1", ctl));
    matches!((a, b), (Ok(_), Ok(_)))
}

fn pick_shell_ports() -> Option<(u16, u16)> {
    let start = probe_ports().into_iter().next().unwrap_or(9222).max(1024);
    let mut p = start;
    for _ in 0..300 {
        if shell_port_pair_free(p) {
            return Some((p, p + 1));
        }
        if p >= 65000 {
            break;
        }
        p += 2;
    }
    None
}

fn normalize_url(input: &str) -> Result<String> {
    let s = input.trim();
    if s.is_empty() {
        return Err(anyhow!("url is empty"));
    }
    if let Some((scheme, _)) = s.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if matches!(scheme.as_str(), "http" | "https" | "file") {
            return Ok(s.to_string());
        }
        return Err(anyhow!("unsupported URL scheme: {scheme} (use http/https/file/about/data)"));
    }
    let lower = s.to_ascii_lowercase();
    for prefix in ["about:", "data:", "file:"] {
        if lower.starts_with(prefix) {
            return Ok(s.to_string());
        }
    }
    Ok(format!("https://{s}"))
}

async fn eval_value(page: &Page, js: &str) -> Result<Value> {
    let res = page
        .evaluate(js)
        .await
        .context("page.evaluate failed (is the page loaded and scriptable?)")?;
    Ok(res.value().cloned().unwrap_or(Value::Null))
}

async fn page_title(page: &Page) -> String {
    page.evaluate("document.title")
        .await
        .ok()
        .and_then(|r| r.value().and_then(|v| v.as_str()).map(|s| s.to_string()))
        .unwrap_or_default()
}

/// Attach local files to a `<input type=file>` via CDP `DOM.setFileInputFiles` (fires the native
/// `input` / `change` events just like a user picking files). `target` is a snapshot ref or CSS
/// selector.
async fn upload_files(tab: &Tab, target: &str, files: &[String]) -> Result<Value> {
    if files.is_empty() {
        return Err(anyhow!("upload requires at least one file path"));
    }
    let mut abs: Vec<String> = Vec::new();
    for f in files {
        let raw = f.trim();
        if raw.is_empty() {
            return Err(anyhow!("upload: empty file path"));
        }
        let p = PathBuf::from(raw);
        let p = if p.is_absolute() {
            p
        } else {
            std::env::current_dir()
                .map_err(|e| anyhow!("upload: cannot resolve relative path {raw}: {e}"))?
                .join(p)
        };
        if !p.is_file() {
            return Err(anyhow!("upload: file not found: {raw} ({})", p.display()));
        }
        abs.push(cdp_path(&p));
    }
    let target_json = serde_json::to_string(target)?;
    let check = UPLOAD_CHECK_JS.replace("__TARGET__", &target_json);
    let v = tab.eval(&check).await?;
    if v.get("ok").and_then(|b| b.as_bool()) != Some(true) {
        return Err(anyhow!(
            "upload: {}",
            v.get("error")
                .and_then(|e| e.as_str())
                .unwrap_or("target check failed")
        ));
    }
    let multiple = v.get("multiple").and_then(|b| b.as_bool()).unwrap_or(false);
    if !multiple && abs.len() > 1 {
        return Err(anyhow!(
            "upload: target file input does not accept multiple files ({target}); pass a single path"
        ));
    }
    let handle_js = UPLOAD_HANDLE_JS.replace("__TARGET__", &target_json);
    let ev = tab
        .call(
            "Runtime.evaluate",
            json!({ "expression": handle_js, "returnByValue": false, "awaitPromise": false }),
        )
        .await
        .with_context(|| format!("upload: resolve element {target}"))?;
    if let Some(exc) = ev.get("exceptionDetails") {
        return Err(anyhow!("upload: JS error while resolving {target}: {exc}"));
    }
    let object_id = ev
        .get("result")
        .and_then(|r| r.get("objectId"))
        .and_then(|s| s.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow!("upload: element not found: {target}"))?;
    let _ = tokio::time::timeout(
        Duration::from_millis(800),
        tab.call("DOM.enable", json!({})),
    )
    .await;
    tab.call(
        "DOM.setFileInputFiles",
        json!({ "files": abs, "objectId": object_id }),
    )
    .await
    .with_context(|| format!("DOM.setFileInputFiles for {target}"))?;
    Ok(json!({
        "ok": true,
        "target": target,
        "count": abs.len(),
        "files": abs,
        "multiple": multiple,
    }))
}

/// Parameters for `browser_network` (kept as a plain struct so `main.rs` stays thin).
pub struct NetCmd {
    pub op: String,
    pub urls: Option<Vec<String>>,
    pub headers: Option<Vec<(String, String)>>,
    pub pattern: Option<String>,
    pub status: Option<u16>,
    pub body: Option<String>,
    pub content_type: Option<String>,
    pub response_headers: Option<Vec<(String, String)>>,
    pub filter: Option<String>,
    pub limit: Option<usize>,
}

/// Insert or replace a header (case-insensitive on the name) preserving order.
fn push_header(headers: &mut Vec<(String, String)>, name: &str, value: &str) {
    if let Some(pos) = headers.iter().position(|(k, _)| k.eq_ignore_ascii_case(name)) {
        headers[pos] = (name.to_string(), value.to_string());
    } else {
        headers.push((name.to_string(), value.to_string()));
    }
}

impl BrowserSession {
    pub fn new(profile_dir: PathBuf) -> Self {
        Self {
            state: Arc::new(Mutex::new(None)),
            profile_dir,
            seen_downloads: Arc::new(std::sync::Mutex::new(HashMap::new())),
            session_start_ms: unix_millis() as u64,
            net: NetShared::new(),
        }
    }

    /// Connect to an existing CDP endpoint (rmb-shell or fallback browser). For a generic
    /// browser attach every existing page target; for an rmb-shell (`shell == true`) start
    /// with no tabs instead: the user's tabs belong to the user, and every AI tab opens in the
    /// task's own new Space on demand (first browser_open).
    async fn attach_ws(&self, ws: String, shell: bool) -> Result<State> {
        let client = CdpClient::connect_with_net(&ws, self.net.clone())
            .await
            .with_context(|| format!("attach to browser CDP at {ws}"))?;
        eprintln!("[rust-mcp-browser] connected via CDP: {ws}");
        let att = Attached::new(client.clone());
        let mut tabs = Vec::new();
        if !shell {
            let target_ids = client.page_targets().await.context("list page targets")?;
            for tid in &target_ids {
                match att.attach(tid).await {
                    Ok(t) => tabs.push(Tab::Raw(t)),
                    Err(e) => eprintln!("[rust-mcp-browser] skip target {tid}: {e:#}"),
                }
            }
            if tabs.is_empty() {
                tabs.push(Tab::Raw(
                    create_attached_tab(&client, "about:blank")
                        .await
                        .context("open first tab")?,
                ));
            }
        }
        eprintln!(
            "[rust-mcp-browser] attached to {ws} with {} tab(s){}",
            tabs.len(),
            if shell { " (rmb-shell: AI tabs go to a new task Space)" } else { "" }
        );
        Ok(State {
            browser: None,
            raw: Some(client),
            handler_task: None,
            tabs,
            active: 0,
            net: self.net.clone(),
        })
    }

    /// Start our own rmb-shell on a free localhost port pair (CDP / control) as a normal
    /// visible window (`--show`): no hidden mode — the AI works in a new Space the user can
    /// see and take over (0.7.20, ego-style TaskSpace).
    async fn launch_rmb_shell(&self, exe: &Path) -> Result<(String, u16)> {
        let (cdp, ctl) = pick_shell_ports()
            .ok_or_else(|| anyhow!("no free localhost port pair for rmb-shell"))?;
        let mut cmd = std::process::Command::new(exe);
        cmd.arg("--show");
        cmd.arg("--url=about:blank");
        // CEF's windowed browser misbehaves when the profile path uses `/` separators
        // (hidden-mode CDP screenshots hang); pass a native-separator path on Windows.
        let profile_env = {
            let s = self.profile_dir.to_string_lossy();
            #[cfg(windows)]
            {
                s.replace('/', "\\")
            }
            #[cfg(not(windows))]
            {
                s.to_string()
            }
        };
        for k in [
            "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY",
            "http_proxy", "https_proxy", "all_proxy", "no_proxy",
        ] {
            cmd.env_remove(k);
        }
        cmd.env("RMB_USER_DATA_DIR", &profile_env);
        cmd.env("RMB_REMOTE_DEBUG_PORT", cdp.to_string());
        cmd.env("RMB_CONTROL_PORT", ctl.to_string());
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB:
            // the browser must outlive the AI tool's process tree — when the MCP server (or
            // its host) is killed on a task abort, a child inside its Job object dies with
            // it (the "browser flashed and vanished" report). If the host's Job forbids
            // breakaway the spawn fails, so fall back to the plain flag.
            cmd.creation_flags(0x0800_0000 | 0x0100_0000 | 0x0000_0200);
        }
        #[cfg(windows)]
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(_) => {
                use std::os::windows::process::CommandExt;
                let mut plain = std::process::Command::new(exe);
                plain.arg("--show").arg("--url=about:blank");
                for k in [
                    "HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY",
                    "http_proxy", "https_proxy", "all_proxy", "no_proxy",
                ] {
                    plain.env_remove(k);
                }
                plain.env("RMB_USER_DATA_DIR", &profile_env);
                plain.env("RMB_REMOTE_DEBUG_PORT", cdp.to_string());
                plain.env("RMB_CONTROL_PORT", ctl.to_string());
                plain
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null());
                plain.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
                plain
                    .spawn()
                    .with_context(|| format!("spawn rmb-shell {}", exe.display()))?
            }
        };
        #[cfg(not(windows))]
        let mut child = cmd
            .spawn()
            .with_context(|| format!("spawn rmb-shell {}", exe.display()))?;
        eprintln!(
            "[rust-mcp-browser] starting rmb-shell (visible) pid {} on CDP {cdp} / control {ctl}: {}",
            child.id(),
            exe.display()
        );
        let deadline = Instant::now() + Duration::from_secs(25);
        loop {
            if Instant::now() >= deadline {
                let _ = child.kill();
                return Err(anyhow!("rmb-shell did not open CDP port {cdp} within 25s"));
            }
            if let Ok(Some(status)) = child.try_wait() {
                return Err(anyhow!(
                    "rmb-shell exited early ({status}) before opening CDP port {cdp}"
                ));
            }
            if let Ok(Ok(ws)) = tokio::time::timeout(
                Duration::from_millis(700),
                fetch_version_ws(cdp, Duration::from_millis(200), Duration::from_millis(400)),
            )
            .await
            {
                if is_rmb_shell_control(ctl) {
                    eprintln!("[rust-mcp-browser] rmb-shell ready (pid {})", child.id());
                    return Ok((ws, ctl));
                }
            }
            tokio::time::sleep(Duration::from_millis(120)).await;
        }
    }

    pub(crate) async fn ensure_started(&self) -> Result<()> {
        let mut guard = self.state.lock().await;
        if let Some(st) = guard.as_ref() {
            // A live attached/launched session stays as is. A raw attach whose CDP socket died
            // (rmb-shell restarted, was upgraded or closed) must be dropped and re-attached:
            // previously the stale State kept answering every call with "CDP writer stopped"
            // until the MCP process itself was killed.
            let alive = match &st.raw {
                Some(raw) => raw.is_alive().await,
                None => true,
            };
            if alive {
                return Ok(());
            }
            eprintln!("[rust-mcp-browser] CDP connection lost; re-attaching after rmb-shell restart");
            *guard = None;
            AI_SPACE_ID.store(0, AtomicOrdering::Relaxed);
            AI_TASK_FINISHED.store(false, AtomicOrdering::Relaxed);
        }
        let profile = &self.profile_dir;
        std::fs::create_dir_all(profile)
            .with_context(|| format!("create profile dir {}", profile.display()))?;

        // 1) Explicit RMB_CDP_WS / RMB_CDP_PORT keeps its old priority.
        if let Some(ws) = attach_target().await? {
            // If that CDP port is an rmb-shell (control at port+1 answers with its shape),
            // remember the control endpoint so AI tabs open in the shell's own new task Space.
            let shell_ctl = ws_port(&ws)
                .and_then(|p| p.checked_add(1))
                .filter(|ctl| is_rmb_shell_control(*ctl));
            if let Some(ctl) = shell_ctl {
                ACTIVE_CONTROL_PORT.store(ctl, AtomicOrdering::Relaxed);
            }
            *guard = Some(self.attach_ws(ws, shell_ctl.is_some()).await?);
            if shell_ctl.is_some() {
                let _ = adopt_shell_task_space();
            }
            return Ok(());
        }

        // 2) Reuse an rmb-shell that is already running (the user's visible main instance, or
        //    one another MCP session started). Verified via its control endpoint. The AI does
        //    not touch the user's tabs: it creates its own Space for the task.
        for port in probe_ports() {
            if let Some((ws, ctl)) = probe_rmb_shell(port).await {
                ACTIVE_CONTROL_PORT.store(ctl, AtomicOrdering::Relaxed);
                eprintln!(
                    "[rust-mcp-browser] auto-attach rmb-shell on CDP port {port} (control {ctl})"
                );
                *guard = Some(self.attach_ws(ws, true).await?);
                let _ = adopt_shell_task_space();
                return Ok(());
            }
        }

        // 3) None running: start rmb-shell as a normal visible window (no hidden mode).
        if let Some(exe) = find_rmb_shell() {
            match self.launch_rmb_shell(&exe).await {
                Ok((ws, ctl)) => {
                    ACTIVE_CONTROL_PORT.store(ctl, AtomicOrdering::Relaxed);
                    *guard = Some(self.attach_ws(ws, true).await?);
                    let _ = adopt_shell_task_space();
                    return Ok(());
                }
                Err(e) => eprintln!(
                    "[rust-mcp-browser] warn: could not start rmb-shell {}: {e:#}; falling back to a headless browser",
                    exe.display()
                ),
            }
        } else {
            eprintln!("[rust-mcp-browser] rmb-shell not found; falling back to a headless browser");
        }

        // 4) Fallback: Edge/Chrome/Chromium, headless unless RMB_SHOW_WINDOW=1.
        let exe = find_browser()?;
        let mut builder = BrowserConfig::builder()
            .chrome_executable(&exe)
            .user_data_dir(profile)
            .window_size(1280, 900)
            .arg("--no-default-browser-check");
        if !headless_mode() {
            builder = builder.with_head();
        }
        let config = builder
            .build()
            .map_err(|e| anyhow!("invalid browser config: {e}"))?;
        let (browser, mut handler) = Browser::launch(config)
            .await
            .with_context(|| format!("launch browser {}", exe.display()))?;
        let handler_task = tokio::spawn(async move {
            while let Some(item) = handler.next().await {
                if item.is_err() {
                    break;
                }
            }
        });
        // Make launch-mode downloads land in the same folder `browser_downloads` inspects.
        // Chromium on Windows rejects forward-slash `downloadPath` values by silently saving
        // nothing, so force native separators before handing the path to CDP.
        // Fall back to Page.setDownloadBehavior on the first page for older Chromium builds.
        let dl_dir = default_download_dir();
        let _ = std::fs::create_dir_all(&dl_dir);
        let dl_path = cdp_path(&dl_dir);
        match browser
            .execute(RawCmd {
                method: "Browser.setDownloadBehavior",
                params: json!({ "behavior": "allow", "downloadPath": dl_path, "eventsEnabled": true }),
            })
            .await
        {
            Ok(_) => eprintln!("[rust-mcp-browser] downloads -> {dl_path}"),
            Err(e) => {
                eprintln!("[rust-mcp-browser] Browser.setDownloadBehavior failed: {e:#}");
                if let Some(first) = browser.pages().await.ok().and_then(|p| p.into_iter().next()) {
                    match first
                        .execute(RawCmd {
                            method: "Page.setDownloadBehavior",
                            params: json!({ "behavior": "allow", "downloadPath": dl_path }),
                        })
                        .await
                    {
                        Ok(_) => eprintln!("[rust-mcp-browser] downloads -> {dl_path} (page)"),
                        Err(e) => eprintln!("[rust-mcp-browser] Page.setDownloadBehavior failed: {e:#}"),
                    }
                }
            }
        }
        let mut tabs: Vec<Tab> = Vec::new();
        for page in browser.pages().await.unwrap_or_default() {
            tabs.push(ox_tab(page, self.net.clone()).await);
        }
        if tabs.is_empty() {
            let page = browser.new_page("about:blank").await.context("open first tab")?;
            tabs.push(ox_tab(page, self.net.clone()).await);
        }
        eprintln!(
            "[rust-mcp-browser] launched {} with {} tab(s), profile {}",
            exe.display(),
            tabs.len(),
            profile.display()
        );
        *guard = Some(State {
            browser: Some(browser),
            raw: None,
            handler_task: Some(handler_task),
            tabs,
            active: 0,
            net: self.net.clone(),
        });
        Ok(())
    }

    async fn active_tab(&self) -> Result<Tab> {
        self.ensure_started().await?;
        let guard = self.state.lock().await;
        let st = guard.as_ref().ok_or_else(|| anyhow!("browser state missing"))?;
        st.tabs
            .get(st.active)
            .cloned()
            .ok_or_else(|| anyhow!("no active tab yet — call browser_open first"))
    }

    /// One-line task status appended to tool results (mirrors ego's last output line):
    /// `[space 7 "任务名" ready; tabs 2 active 0]`. States: ready | user_control | stopped | finished.
    pub async fn state_line(&self) -> String {
        let finished = AI_TASK_FINISHED.load(AtomicOrdering::Relaxed);
        let space = AI_SPACE_ID.load(AtomicOrdering::Relaxed);
        let ack = control_state_ack();
        let word = if finished {
            "finished"
        } else if ack.map(|a| a.stopped).unwrap_or(false) {
            "stopped"
        } else if ack.map(|a| a.taken_over).unwrap_or(false) {
            "user_control"
        } else {
            "ready"
        };
        // Same 24-char clamp the shell applies to the Space name (`clamp_space_name`), so
        // the state line and `space.name` never disagree for long task titles.
        let title: String = current_task_title()
            .chars()
            .map(|c| if c == '"' || c == '\n' || c == '\r' { ' ' } else { c })
            .take(24)
            .collect();
        let (count, active) = {
            let g = self.state.lock().await;
            match g.as_ref() {
                Some(st) => (st.tabs.len(), if st.tabs.is_empty() { None } else { Some(st.active) }),
                None => (0, None),
            }
        };
        let mut line = if space != 0 && !finished {
            format!("[space {space} \"{title}\" {word}")
        } else {
            format!("[space none \"{title}\" {word}")
        };
        if let Some(active) = active {
            line.push_str(&format!("; tabs {count} active {active}"));
        }
        line.push(']');
        line
    }

    /// A fresh task Space starts with no AI tabs: forget the previous task's tab handles (the
    /// tabs themselves stay open in their own Space; the AI just no longer owns them).
    pub async fn reset_for_new_task(&self) {
        let mut g = self.state.lock().await;
        if let Some(st) = g.as_mut() {
            st.tabs.clear();
            st.active = 0;
        }
    }

    /// Finish the current AI task (ego-style `finish({keep})`): close the task's own tabs and
    /// remove the task Space unless `keep` lists tab indexes (0-based, as in browser_tabs) to
    /// leave open for the user. Only tabs this task opened are considered — tabs in the user's
    /// other Spaces are never touched.
    pub async fn finish_task(&self, keep: Option<&[usize]>) -> Result<Value> {
        // 0.7.32: never tear down the task Space while the user is handling a manual step.
        if let Some(ack) = control_state_ack() {
            if ack.needs_user {
                return Err(anyhow!(USER_HANDOFF_MSG));
            }
        }
        let space = AI_SPACE_ID.load(AtomicOrdering::Relaxed);
        let title = current_task_title();
        let tabs: Vec<Tab> = {
            let g = self.state.lock().await;
            g.as_ref().map(|st| st.tabs.clone()).unwrap_or_default()
        };
        let mut keep_idx: Vec<usize> = keep.unwrap_or(&[]).to_vec();
        keep_idx.sort_unstable();
        keep_idx.dedup();
        if let Some(bad) = keep_idx.iter().find(|&&i| i >= tabs.len()) {
            return Err(anyhow!(
                "keep index {bad} out of range (task has {} tab(s): 0..{})",
                tabs.len(),
                tabs.len().saturating_sub(1)
            ));
        }
        let closed_idx: Vec<usize> = (0..tabs.len()).filter(|i| !keep_idx.contains(i)).collect();
        // Tell the shell the task is over FIRST: `/control/task?op=end` clears the task lease
        // and flips the bar to "任务已完成"; only then does the shell accept
        // `/control/space?op=close` (it refuses to tear down a Space while a task is still
        // running or while the user holds control / stopped the task).
        if let Some(port) = control_port() {
            let _ = control_http_timeout_on(
                port,
                "POST",
                "/control/task?op=end",
                Duration::from_millis(800),
            );
        }
        let mut space_closed = false;
        if space != 0 && keep_idx.is_empty() {
            // Whole task Space goes away: the shell closes its tabs and drops it from the strip.
            if let Some(port) = control_port() {
                let path = format!("/control/space?op=close&id={space}");
                if let Some(v) = control_http_timeout_on(port, "POST", &path, Duration::from_secs(6)) {
                    space_closed = v.get("closed").and_then(|x| x.as_bool()).unwrap_or(false)
                        || v.get("ok").and_then(|x| x.as_bool()).unwrap_or(false);
                }
            }
            if !space_closed {
                // Older shell without op=close: best-effort close of this task's tabs.
                if let Some(port) = control_port() {
                    let _ = control_http_timeout_on(
                        port,
                        "POST",
                        &format!("/control/space?op=use&id={space}"),
                        Duration::from_millis(800),
                    );
                }
                for t in &tabs {
                    let _ = t.close().await;
                }
            }
        } else if !closed_idx.is_empty() {
            // Partial keep (or launch mode): make the task Space active so closed tabs are
            // removed from the right Space, then close the non-kept ones one by one.
            if space != 0 {
                let _ = control_http("POST", &format!("/control/space?op=use&id={space}"));
            }
            for &i in &closed_idx {
                if let Some(t) = tabs.get(i) {
                    let _ = t.close().await;
                }
            }
        }
        // Space kept for the user (finish({keep: [...]}) with a task Space): hand ownership
        // over in the shell so the overview marks it 「AI 留下」 and spaces.json persists it.
        if space != 0 && !space_closed {
            if let Some(port) = control_port() {
                let _ = control_http_timeout_on(
                    port,
                    "POST",
                    &format!("/control/space?op=keep&id={space}"),
                    Duration::from_millis(800),
                );
            }
        }
        {
            let mut g = self.state.lock().await;
            if let Some(st) = g.as_mut() {
                st.tabs.clear();
                st.active = 0;
            }
        }
        AI_SPACE_ID.store(0, AtomicOrdering::Relaxed);
        AI_TASK_FINISHED.store(true, AtomicOrdering::Relaxed);
        Ok(json!({
            "ok": true,
            "action": "end",
            "task": title,
            "space": {
                "id": if space == 0 { Value::Null } else { json!(space) },
                "closed": space_closed,
                "ownership": if space != 0 && !space_closed {
                    "agentDelegatedToUser"
                } else {
                    "user"
                },
            },
            "kept": keep_idx,
            "closed_tabs": closed_idx,
        }))
    }

    pub async fn open(&self, url: &str, new_tab: bool, wait_ms: Option<u64>) -> Result<Value> {
        let url = normalize_url(url)?;
        self.ensure_started().await?;
        let mut guard = self.state.lock().await;
        let st = guard.as_mut().ok_or_else(|| anyhow!("browser state missing"))?;
        let fresh = new_tab || st.tabs.is_empty();
        if fresh {
            // Open the real URL straight away (one shell command, one new tab): the old
            // create-about:blank-then-goto two-step left a blank `New Tab` when the attach
            // raced the pending navigation and could grab the wrong target.
            let tab = open_tab(st, url.as_str())
                .await
                .with_context(|| format!("open tab {url}"))?;
            st.tabs.push(tab);
            st.active = st.tabs.len() - 1;
        } else {
            let tab = st.tabs[st.active].clone();
            tab.goto(url.as_str())
                .await
                .with_context(|| format!("navigate to {url}"))?;
        }
        let idx = st.active;
        let tab = st.tabs[idx].clone();
        tokio::time::sleep(Duration::from_millis(wait_ms.unwrap_or(400).min(30_000))).await;
        if let Some(d) = tab.open_dialog() {
            return Ok(json!({ "tab": idx, "url": Value::Null, "title": Value::Null, "dialog": d }));
        }
        let url_now = tab.url().await;
        let title = tab.title().await;
        // 0.7.37: an unreachable address used to come back as a "successful" open whose url is
        // `chrome-error://chromewebdata/` and whose title is just the host name. Report it as
        // an error so the caller knows the page never loaded.
        if is_browser_error_url(&url_now) {
            return Err(anyhow!(
                "failed to open {url}: the page could not be loaded (browser error page)"
            ));
        }
        Ok(json!({ "tab": idx, "url": url_now, "title": title }))
    }

    pub async fn snapshot(&self, max_elements: usize) -> Result<Value> {
        let tab = self.active_tab().await?;
        if let Some(d) = tab.open_dialog() {
            return Err(dialog_open_error(&d));
        }
        let js = SNAPSHOT_JS.replace("__MAX__", &max_elements.clamp(1, 300).to_string());
        tab.eval(&js).await
    }

    pub async fn eval(&self, expression: &str) -> Result<Value> {
        let tab = self.active_tab().await?;
        if let Some(d) = tab.open_dialog() {
            return Err(dialog_open_error(&d));
        }
        let v = tab.eval(expression).await?;
        // 0.7.37: refs stay valid across `browser_eval` — they are bound to the element and
        // validated with `isConnected` when an action uses them, so a follow-up act on a ref
        // from the last snapshot no longer fails with stale_ref just because eval ran.
        Ok(v)
    }

    pub async fn screenshot(&self, path: Option<&str>, full_page: bool) -> Result<Value> {
        let tab = self.active_tab().await?;
        let bytes = tab.screenshot_png(full_page).await?;
        let path_buf = match path {
            Some(p) if !p.trim().is_empty() => PathBuf::from(p.trim()),
            _ => std::env::temp_dir().join(format!("rmb-screenshot-{}.png", unix_millis())),
        };
        if let Some(parent) = path_buf.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).ok();
            }
        }
        std::fs::write(&path_buf, &bytes)
            .with_context(|| format!("write screenshot {}", path_buf.display()))?;
        Ok(json!({
            "path": path_buf.display().to_string(),
            "bytes": bytes.len(),
            "full_page": full_page
        }))
    }

    /// Offline OCR ("取字"): recognize text in a local image, base64 image bytes, or a
    /// fresh screenshot of the active tab (viewport by default, whole page with full_page).
    pub async fn ocr(
        &self,
        image: Option<&str>,
        image_base64: Option<&str>,
        full_page: bool,
        include_boxes: bool,
    ) -> Result<Value> {
        let image = image.map(str::trim).filter(|s| !s.is_empty());
        let image_base64 = image_base64.map(str::trim).filter(|s| !s.is_empty());
        let (bytes, source) = if let Some(path) = image {
            if image_base64.is_some() {
                return Err(anyhow!("pass either image or image_base64, not both"));
            }
            let pb = PathBuf::from(path);
            let b = std::fs::read(&pb).with_context(|| format!("read image {}", pb.display()))?;
            (b, format!("file:{}", pb.display()))
        } else if let Some(raw) = image_base64 {
            // Accept a data: URL prefix (`data:image/png;base64,...`) as a convenience.
            let payload = if raw.starts_with("data:") {
                raw.split_once(',').map(|(_, rest)| rest).unwrap_or(raw)
            } else {
                raw
            };
            let cleaned: String = payload.chars().filter(|c| !c.is_whitespace()).collect();
            let b = base64::engine::general_purpose::STANDARD
                .decode(cleaned)
                .context("image_base64 is not valid base64")?;
            (b, "base64".to_string())
        } else {
            let tab = self.active_tab().await?;
            if let Some(d) = tab.open_dialog() {
                return Err(dialog_open_error(&d));
            }
            let b = tab.screenshot_png(full_page).await?;
            (
                b,
                if full_page { "full_page".to_string() } else { "viewport".to_string() },
            )
        };
        let v = tokio::task::spawn_blocking(move || {
            crate::ocr::recognize(&bytes, Duration::from_secs(45))
        })
        .await
        .context("OCR task panicked")??;
        let mut out = json!({
            "ok": true,
            "source": source,
            "engine": v.get("engine").cloned().unwrap_or(Value::Null),
            "count": v.get("count").cloned().unwrap_or(Value::Null),
            "text": v.get("text").cloned().unwrap_or(Value::Null),
        });
        if include_boxes {
            out["lines"] = v.get("lines").cloned().unwrap_or(Value::Null);
        }
        Ok(out)
    }

    pub async fn act(&self, actions: &[Action]) -> Result<Value> {
        let tab = self.active_tab().await?;
        if let Some(d) = tab.open_dialog() {
            return Err(dialog_open_error(&d));
        }
        let mut done = Vec::new();
        for (i, action) in actions.iter().enumerate() {
            if let Some(err) = control_block(Some(i)) {
                return Err(err);
            }
            match action {
                Action::Wait { ms } => {
                    tokio::time::sleep(Duration::from_millis((*ms).min(60_000))).await;
                    done.push(json!({ "step": i, "op": "wait", "ok": true }));
                }
                Action::Scroll { dx, dy } => {
                    let js = format!(
                        "(() => {{ window.scrollBy({dx}, {dy}); return {{ x: window.scrollX, y: window.scrollY }}; }})()"
                    );
                    let v = tab.eval(&js).await?;
                    done.push(json!({ "step": i, "op": "scroll", "ok": true, "position": v }));
                }
                Action::Click { target } => {
                    let js = CLICK_JS.replace("__TARGET__", &serde_json::to_string(target)?);
                    let v = tab.eval(&js).await?;
                    if v.get("ok").and_then(|b| b.as_bool()) != Some(true) {
                        return Err(anyhow!("step {i} click failed: {v}"));
                    }
                    let x = v
                        .get("x")
                        .and_then(|n| n.as_f64())
                        .ok_or_else(|| anyhow!("step {i}: click point missing x"))?;
                    let y = v
                        .get("y")
                        .and_then(|n| n.as_f64())
                        .ok_or_else(|| anyhow!("step {i}: click point missing y"))?;
                    control_pointer(x, y, "正在浏览网页");
                    tab.click(x, y)
                        .await
                        .with_context(|| format!("step {i} mouse click at ({x}, {y})"))?;
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    done.push(json!({ "step": i, "op": "click", "ok": true, "target": target }));
                    // A click may open alert/confirm/prompt, which freezes Runtime.evaluate.
                    if let Some(d) = tab.open_dialog() {
                        return Ok(json!({
                            "steps": done,
                            "url": Value::Null,
                            "title": Value::Null,
                            "dialog": d,
                        }));
                    }
                }
                Action::Fill { target, text } => {
                    let js = FILL_JS
                        .replace("__TARGET__", &serde_json::to_string(target)?)
                        .replace("__TEXT__", &serde_json::to_string(text)?);
                    let v = tab.eval(&js).await?;
                    if v.get("ok").and_then(|b| b.as_bool()) != Some(true) {
                        return Err(anyhow!("step {i} fill failed: {v}"));
                    }
                    if let (Some(x), Some(y)) = (
                        v.get("x").and_then(|n| n.as_f64()),
                        v.get("y").and_then(|n| n.as_f64()),
                    ) {
                        control_pointer(x, y, "正在输入");
                    }
                    done.push(json!({ "step": i, "op": "fill", "ok": true, "target": target }));
                }
                Action::Upload { target, files } => {
                    let v = upload_files(&tab, target, files)
                        .await
                        .with_context(|| format!("step {i} upload"))?;
                    done.push(json!({
                        "step": i,
                        "op": "upload",
                        "ok": true,
                        "target": target,
                        "count": v.get("count").cloned().unwrap_or(json!(0)),
                    }));
                }
            }
        }
        if let Some(d) = tab.open_dialog() {
            return Ok(json!({
                "steps": done,
                "url": Value::Null,
                "title": Value::Null,
                "dialog": d,
            }));
        }
        // 0.7.37: read url + title in one evaluation (two separate evals raced a navigation in
        // flight: title came from the new page while url was still the old one) and, while the
        // page is still loading after a click/key that triggered navigation, give it a moment
        // to settle before reporting.
        let mut url_now = tab.url().await;
        let mut title = tab.title().await;
        for _ in 0..8 {
            let Ok(v) = tab
                .eval("({ u: location.href, t: document.title, r: document.readyState })")
                .await
            else {
                break;
            };
            if let Some(u) = v.get("u").and_then(|x| x.as_str()) {
                url_now = u.to_string();
            }
            if let Some(t) = v.get("t").and_then(|x| x.as_str()) {
                title = t.to_string();
            }
            if v.get("r").and_then(|x| x.as_str()) != Some("loading") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        Ok(json!({ "steps": done, "url": url_now, "title": title }))
    }

    pub async fn tabs(&self, op: &str, index: Option<usize>, url: Option<&str>) -> Result<Value> {
        self.ensure_started().await?;
        let mut guard = self.state.lock().await;
        let st = guard.as_mut().ok_or_else(|| anyhow!("browser state missing"))?;
        match op {
            "list" => {
                // Attach mode: the shell owns the tab list. CDP's `Target.getTargets` lists
                // every page target in the whole browser (no Space concept), so a raw diff
                // would also swallow the user's tabs from other Spaces (P0 leak). Claim an
                // unknown page target ONLY when the shell's `/control/tabs?space=<AI Space>`
                // names it by URL and exactly one unknown target matches that URL.
                if let Some(client) = st.raw.clone() {
                    if let Ok(targets) = client.page_target_infos().await {
                        let known: Vec<String> = st
                            .tabs
                            .iter()
                            .filter_map(|t| match t {
                                Tab::Raw(r) => Some(r.target_id.clone()),
                                _ => None,
                            })
                            .collect();
                        let unknown: Vec<&PageTarget> = targets
                            .iter()
                            .filter(|t| !known.contains(&t.target_id))
                            .collect();
                        if !unknown.is_empty() {
                            let space = AI_SPACE_ID.load(AtomicOrdering::Relaxed);
                            if let Some(shell_tabs) = control_space_tabs(space) {
                                let mut claimed: Vec<String> = Vec::new();
                                for st_tab in &shell_tabs {
                                    let surl = st_tab
                                        .get("url")
                                        .and_then(|x| x.as_str())
                                        .unwrap_or("");
                                    let matches: Vec<&&PageTarget> = unknown
                                        .iter()
                                        .filter(|t| tab_urls_match(&t.url, surl))
                                        .collect();
                                    if matches.len() != 1 {
                                        continue;
                                    }
                                    let tid = matches[0].target_id.clone();
                                    if claimed.contains(&tid) || known.contains(&tid) {
                                        continue;
                                    }
                                    let att = Attached::new(client.clone());
                                    if let Ok(rt) = att.attach(&tid).await {
                                        claimed.push(tid);
                                        let tab = Tab::Raw(rt);
                                        apply_net_to_tab(&tab, &st.net).await;
                                        st.tabs.push(tab);
                                    }
                                }
                            }
                        }
                        let ids: Vec<String> =
                            targets.iter().map(|t| t.target_id.clone()).collect();
                        let mut i = 0;
                        while i < st.tabs.len() {
                            let gone = match &st.tabs[i] {
                                Tab::Raw(r) => !ids.contains(&r.target_id),
                                _ => false,
                            };
                            if gone && st.tabs.len() > 1 {
                                st.tabs.remove(i);
                                if st.active >= st.tabs.len() {
                                    st.active = st.tabs.len() - 1;
                                } else if i < st.active {
                                    st.active -= 1;
                                }
                            } else {
                                i += 1;
                            }
                        }
                    }
                }
                let mut out = Vec::new();
                for (i, tab) in st.tabs.iter().enumerate() {
                    let mut item = json!({
                        "index": i,
                        "active": i == st.active,
                    });
                    if let Some(d) = tab.open_dialog() {
                        item["url"] = Value::Null;
                        item["title"] = Value::Null;
                        item["dialog_open"] = json!(true);
                        item["dialog"] = d;
                    } else {
                        item["url"] = json!(tab.url().await);
                        item["title"] = json!(tab.title().await);
                    }
                    out.push(item);
                }
                Ok(json!({ "tabs": out }))
            }
            "new" => {
                let tab = open_tab(st, "about:blank").await?;
                let new_idx = st.tabs.len();
                st.tabs.push(tab);
                st.active = new_idx;
                if let Some(u) = url {
                    let u = normalize_url(u)?;
                    let tab = st.tabs[new_idx].clone();
                    tab.goto(u.as_str())
                        .await
                        .with_context(|| format!("navigate to {u}"))?;
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
                Ok(json!({ "tab": new_idx }))
            }
            "switch" => {
                let i = index.ok_or_else(|| anyhow!("index is required for switch"))?;
                if i >= st.tabs.len() {
                    return Err(anyhow!("tab index {i} out of range (0..{})", st.tabs.len()));
                }
                st.active = i;
                let tab = st.tabs[i].clone();
                drop(guard);
                // Windows are always visible now; switching a tab brings it to front.
                tab.bring_to_front().await;
                if let Some(d) = tab.open_dialog() {
                    return Ok(json!({ "tab": i, "url": Value::Null, "title": Value::Null, "dialog": d }));
                }
                let url_now = tab.url().await;
                let title = tab.title().await;
                Ok(json!({ "tab": i, "url": url_now, "title": title }))
            }
            "close" => {
                let i = index.unwrap_or(st.active);
                // Range first: an explicit index past the AI's own tabs (e.g. a tab index
                // that only exists in the user's Space) is always "out of range", never a
                // request to close the last remaining tab.
                if i >= st.tabs.len() {
                    return Err(anyhow!("tab index {i} out of range (0..{})", st.tabs.len()));
                }
                if st.tabs.len() <= 1 {
                    return Err(anyhow!("refusing to close the last tab"));
                }
                let tab = st.tabs[i].clone();
                drop(guard);
                tab.close()
                    .await
                    .with_context(|| format!("close tab {i}"))?;
                let mut guard = self.state.lock().await;
                let st = guard.as_mut().ok_or_else(|| anyhow!("browser state missing"))?;
                let pos = match &tab {
                    Tab::Raw(rt) => st
                        .tabs
                        .iter()
                        .position(|t| matches!(t, Tab::Raw(x) if x.target_id == rt.target_id)),
                    _ => Some(i),
                };
                match pos {
                    Some(pos) if pos < st.tabs.len() => {
                        st.tabs.remove(pos);
                        if st.active >= st.tabs.len() {
                            st.active = st.tabs.len() - 1;
                        } else if pos < st.active {
                            st.active -= 1;
                        }
                    }
                    _ => {}
                }
                Ok(json!({ "closed": i, "active": st.active }))
            }
            other => Err(anyhow!(
                "unknown tabs op: {other} (expected list|new|switch|close)"
            )),
        }
    }

    pub async fn key(
        &self,
        key: Option<&str>,
        text: Option<&str>,
        repeat: Option<u32>,
        delay_ms: Option<u64>,
    ) -> Result<Value> {
        let tab = self.active_tab().await?;
        if let Some(d) = tab.open_dialog() {
            return Err(dialog_open_error(&d));
        }
        let delay = Duration::from_millis(delay_ms.unwrap_or(0).min(2_000));
        let mut pressed = 0u32;
        if let Some(k) = key.map(str::trim).filter(|s| !s.is_empty()) {
            let spec = build_key(k)?;
            let n = repeat.unwrap_or(1).clamp(1, 50);
            for i in 0..n {
                if i > 0 && !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
                press_spec(&tab, &spec).await?;
                pressed += 1;
            }
        }
        let mut typed = 0usize;
        if let Some(t) = text {
            let char_delay = if delay_ms.is_some() {
                delay
            } else {
                Duration::from_millis(8)
            };
            let mut first = true;
            for ch in t.chars() {
                if !first && !char_delay.is_zero() {
                    tokio::time::sleep(char_delay).await;
                }
                first = false;
                if ch == '\n' {
                    press_spec(&tab, &build_key("Enter")?).await?;
                } else if ch == '\t' {
                    press_spec(&tab, &build_key("Tab")?).await?;
                } else if ch.is_ascii() {
                    press_spec(&tab, &build_key(&ch.to_string())?).await?;
                } else {
                    tab.call("Input.insertText", json!({ "text": ch.to_string() }))
                        .await?;
                }
                typed += 1;
            }
        }
        if pressed == 0 && typed == 0 {
            return Err(anyhow!("browser_key needs a non-empty key or text"));
        }
        tokio::time::sleep(Duration::from_millis(120)).await;
        Ok(json!({
            "ok": true,
            "pressed": pressed,
            "typed": typed,
            "dialog": tab.open_dialog(),
        }))
    }

    pub async fn cookies(&self, op: CookieOp) -> Result<Value> {
        let tab = self.active_tab().await?;
        match op {
            CookieOp::List { url } => {
                let res = match &url {
                    Some(u) => tab.call("Network.getCookies", json!({ "urls": [u] })).await,
                    None => tab.call("Network.getAllCookies", json!({})).await,
                };
                let res = match res {
                    Ok(v) => v,
                    Err(e) => {
                        // Some embedders do not expose Network.getAllCookies; try the
                        // browser-scoped Storage domain instead.
                        if url.is_none() {
                            if let Tab::Raw(t) = &tab {
                                t.call_browser("Storage.getCookies", json!({})).await?
                            } else {
                                return Err(e);
                            }
                        } else {
                            return Err(e);
                        }
                    }
                };
                let cookies = res
                    .get("cookies")
                    .and_then(|x| x.as_array())
                    .cloned()
                    .unwrap_or_default();
                let out: Vec<Value> = cookies.iter().map(normalize_cookie).collect();
                Ok(json!({ "count": out.len(), "cookies": out }))
            }
            CookieOp::Set(c) => {
                if let Some(d) = tab.open_dialog() {
                    return Err(dialog_open_error(&d));
                }
                let mut url_final = c.url;
                if url_final.is_none() && c.domain.is_none() {
                    let current = tab.url().await;
                    if current.starts_with("http://") || current.starts_with("https://") {
                        url_final = Some(current);
                    }
                }
                if url_final.is_none() && c.domain.is_none() {
                    return Err(anyhow!(
                        "cookies set requires url or domain (active tab is not http/https)"
                    ));
                }
                let mut p = json!({ "name": &c.name, "value": &c.value });
                if let Some(u) = url_final {
                    p["url"] = json!(u);
                }
                if let Some(d) = c.domain {
                    p["domain"] = json!(d);
                }
                if let Some(pt) = c.path {
                    p["path"] = json!(pt);
                }
                if let Some(b) = c.secure {
                    p["secure"] = json!(b);
                }
                if let Some(b) = c.http_only {
                    p["httpOnly"] = json!(b);
                }
                if let Some(e) = c.expires {
                    p["expires"] = json!(e);
                }
                if let Some(ss) = c.same_site {
                    let canon = match ss.trim().to_ascii_lowercase().as_str() {
                        "strict" => "Strict",
                        "lax" => "Lax",
                        "none" => "None",
                        other => {
                            return Err(anyhow!(
                                "invalid same_site '{other}' (expected Strict|Lax|None)"
                            ))
                        }
                    };
                    p["sameSite"] = json!(canon);
                }
                let res = tab.call("Network.setCookie", p).await?;
                let ok = res.get("success").and_then(|x| x.as_bool()).unwrap_or(false);
                if !ok {
                    return Err(anyhow!(
                        "browser refused cookie '{}' (check url/domain/path/sameSite rules)",
                        c.name
                    ));
                }
                Ok(json!({ "ok": true, "name": c.name }))
            }
            CookieOp::Delete {
                name,
                url,
                domain,
                path,
            } => {
                if let Some(d) = tab.open_dialog() {
                    return Err(dialog_open_error(&d));
                }
                let mut url_final = url;
                if url_final.is_none() && domain.is_none() {
                    let current = tab.url().await;
                    if current.starts_with("http://") || current.starts_with("https://") {
                        url_final = Some(current);
                    }
                }
                if url_final.is_none() && domain.is_none() {
                    return Err(anyhow!(
                        "cookies delete requires url or domain (active tab is not http/https)"
                    ));
                }
                let mut p = json!({ "name": &name });
                if let Some(u) = url_final {
                    p["url"] = json!(u);
                }
                if let Some(d) = domain {
                    p["domain"] = json!(d);
                }
                if let Some(pt) = path {
                    p["path"] = json!(pt);
                }
                tab.call("Network.deleteCookies", p).await?;
                Ok(json!({ "ok": true, "deleted": name }))
            }
            CookieOp::Clear => {
                tab.call("Network.clearBrowserCookies", json!({})).await?;
                Ok(json!({ "ok": true, "cleared": true }))
            }
        }
    }

    pub async fn dialog(
        &self,
        op: &str,
        prompt_text: Option<&str>,
        wait_ms: Option<u64>,
    ) -> Result<Value> {
        let tab = self.active_tab().await?;
        let state = tab.dialog_state();
        match op {
            "info" => {
                let deadline =
                    Instant::now() + Duration::from_millis(wait_ms.unwrap_or(0).min(30_000));
                loop {
                    let snap = state.snapshot();
                    if snap.get("open").and_then(|x| x.as_bool()) == Some(true)
                        || Instant::now() >= deadline
                    {
                        return Ok(snap);
                    }
                    tokio::time::sleep(Duration::from_millis(75)).await;
                }
            }
            "accept" | "dismiss" => {
                let accept = op == "accept";
                let mut params = json!({ "accept": accept });
                if accept {
                    if let Some(t) = prompt_text {
                        params["promptText"] = json!(t);
                    }
                }
                tab.call("Page.handleJavaScriptDialog", params)
                    .await
                    .with_context(|| format!("browser_dialog {op} failed (no dialog open?)"))?;
                for _ in 0..10 {
                    if state.open_dialog().is_none() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                let mut snap = state.snapshot();
                snap["ok"] = json!(true);
                snap["action"] = json!(op);
                Ok(snap)
            }
            other => Err(anyhow!(
                "unknown dialog op: {other} (expected info|accept|dismiss)"
            )),
        }
    }

    pub async fn downloads(
        &self,
        op: &str,
        filename: Option<&str>,
        timeout_ms: Option<u64>,
        dir: Option<&str>,
    ) -> Result<Value> {
        let dir_buf = match dir.map(str::trim).filter(|s| !s.is_empty()) {
            Some(d) => PathBuf::from(d),
            None => default_download_dir(),
        };
        // 0.7.37: without an explicit `dir`, the default folder is the user's real Downloads —
        // list only files that appeared during this session (or that `wait` already returned)
        // instead of dumping every file the user ever downloaded.
        let session_scoped = dir.map(str::trim).filter(|s| !s.is_empty()).is_none();
        let since = self.session_start_ms.saturating_sub(1_500);
        let in_scope = |p: &Path, m: &std::fs::Metadata| -> bool {
            if !session_scoped {
                return true;
            }
            if modified_ms(m) >= since {
                return true;
            }
            self.seen_downloads
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(p)
        };
        match op {
            "list" => {
                let mut items: Vec<(PathBuf, std::fs::Metadata)> =
                    scan_downloads(&dir_buf).into_iter().filter(|(p, m)| in_scope(p, m)).collect();
                items.sort_by_key(|(_, m)| std::cmp::Reverse(modified_ms(m)));
                let files: Vec<Value> = items.iter().map(|(p, m)| download_entry(p, m)).collect();
                Ok(json!({
                    "dir": dir_buf.display().to_string(),
                    "count": files.len(),
                    "files": files,
                    "scope": if session_scoped { "session" } else { "dir" },
                    "session_since_ms": if session_scoped { json!(self.session_start_ms) } else { Value::Null },
                }))
            }
            "wait" => {
                let timeout = Duration::from_millis(timeout_ms.unwrap_or(15_000).min(120_000));
                let filter = filename
                    .map(|f| f.trim().to_ascii_lowercase())
                    .filter(|f| !f.is_empty());
                let start = Instant::now();
                let mut baseline: HashMap<PathBuf, u64> = HashMap::new();
                for (p, m) in scan_downloads(&dir_buf) {
                    baseline.insert(p, m.len());
                }
                // path -> (size, instant this size was first observed)
                let mut stable: HashMap<PathBuf, (u64, Instant)> = HashMap::new();
                loop {
                    let now = Instant::now();
                    let mut files = Vec::new();
                    for (path, meta) in scan_downloads(&dir_buf) {
                        let name = path
                            .file_name()
                            .map(|s| s.to_string_lossy().to_string())
                            .unwrap_or_default();
                        let entry = download_entry(&path, &meta);
                        if !entry["partial"].as_bool().unwrap_or(false) {
                            let size = meta.len();
                            let mtime = modified_ms(&meta);
                            let stamp = (size, mtime);
                            let matches = filter
                                .as_ref()
                                .map_or(true, |f| name.to_ascii_lowercase().contains(f));
                            if matches && size > 0 {
                                let changed =
                                    baseline.get(&path).map_or(true, |old| *old != size);
                                let fresh = mtime + 15_000 >= unix_millis() as u64;
                                let already_seen = self
                                    .seen_downloads
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .get(&path)
                                    .copied()
                                    == Some(stamp);
                                let st = stable.entry(path.clone()).or_insert((size, now));
                                if st.0 != size {
                                    *st = (size, now);
                                }
                                if !already_seen
                                    && (changed || fresh)
                                    && now.duration_since(st.1) >= Duration::from_millis(250)
                                {
                                    self.seen_downloads
                                        .lock()
                                        .unwrap_or_else(|e| e.into_inner())
                                        .insert(path.clone(), stamp);
                                    let mut found = entry;
                                    found["waited_ms"] = json!(start.elapsed().as_millis() as u64);
                                    return Ok(json!({
                                        "found": true,
                                        "file": found,
                                        "dir": dir_buf.display().to_string(),
                                    }));
                                }
                            }
                        }
                        files.push(entry);
                    }
                    if start.elapsed() >= timeout {
                        files.retain(|f| {
                            if !session_scoped {
                                return true;
                            }
                            let p = PathBuf::from(f.get("path").and_then(|x| x.as_str()).unwrap_or(""));
                            f.get("modified_ms").and_then(|x| x.as_u64()).unwrap_or(0) >= since
                                || self
                                    .seen_downloads
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .contains_key(&p)
                        });
                        files.sort_by(|a, b| {
                            b["modified_ms"]
                                .as_u64()
                                .cmp(&a["modified_ms"].as_u64())
                        });
                        return Ok(json!({
                            "found": false,
                            "timed_out": true,
                            "dir": dir_buf.display().to_string(),
                            "waited_ms": start.elapsed().as_millis() as u64,
                            "files": files,
                        }));
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
            other => Err(anyhow!(
                "unknown downloads op: {other} (expected list|wait)"
            )),
        }
    }

    pub async fn upload(&self, target: &str, files: &[String]) -> Result<Value> {
        let tab = self.active_tab().await?;
        if let Some(d) = tab.open_dialog() {
            return Err(dialog_open_error(&d));
        }
        upload_files(&tab, target, files).await
    }

    /// Push the current network policy to every known tab.
    async fn reapply_net(&self) -> usize {
        let _ = self.ensure_started().await;
        let tabs: Vec<Tab> = {
            let guard = self.state.lock().await;
            guard
                .as_ref()
                .map(|st| st.tabs.clone())
                .unwrap_or_default()
        };
        for tab in &tabs {
            apply_net_to_tab(tab, &self.net).await;
        }
        tabs.len()
    }

    pub async fn network(&self, cmd: NetCmd) -> Result<Value> {
        self.ensure_started().await?;
        match cmd.op.as_str() {
            "block" => {
                let urls: Vec<String> = cmd
                    .urls
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                if urls.is_empty() {
                    return Err(anyhow!(
                        "network block requires urls: a non-empty list of URL patterns (* and ? wildcards allowed)"
                    ));
                }
                let blocked = self.net.add_blocked(&urls);
                self.reapply_net().await;
                Ok(json!({ "ok": true, "op": "block", "blocked": blocked }))
            }
            "unblock" => {
                let removed = self.net.remove_blocked(cmd.urls.as_deref().unwrap_or(&[]));
                let blocked = self.net.blocked();
                self.reapply_net().await;
                Ok(json!({ "ok": true, "op": "unblock", "removed": removed, "blocked": blocked }))
            }
            "headers" => {
                let headers = cmd.headers.unwrap_or_default();
                if headers.is_empty() {
                    return Err(anyhow!("network headers requires a non-empty headers object"));
                }
                self.net.set_headers(headers.clone());
                self.reapply_net().await;
                let map: serde_json::Map<String, Value> = headers
                    .into_iter()
                    .map(|(k, v)| (k, json!(v)))
                    .collect();
                Ok(json!({ "ok": true, "op": "headers", "headers": map }))
            }
            "clear_headers" => {
                self.net.clear_headers();
                self.reapply_net().await;
                Ok(json!({ "ok": true, "op": "clear_headers" }))
            }
            "offline" | "online" => {
                let off = cmd.op == "offline";
                self.net.set_offline(off);
                self.reapply_net().await;
                Ok(json!({ "ok": true, "op": cmd.op, "offline": off }))
            }
            "mock" => {
                let pattern = cmd
                    .pattern
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| anyhow!("network mock requires pattern"))?;
                let status = cmd.status.unwrap_or(200);
                if !(100..=599).contains(&status) {
                    return Err(anyhow!("network mock status must be in 100..599"));
                }
                let body = cmd.body.unwrap_or_default();
                let content_type = cmd
                    .content_type
                    .unwrap_or_else(|| "application/json".to_string());
                let mut headers: Vec<(String, String)> = Vec::new();
                push_header(&mut headers, "Access-Control-Allow-Origin", "*");
                push_header(
                    &mut headers,
                    "Access-Control-Allow-Methods",
                    "GET,POST,PUT,PATCH,DELETE,OPTIONS,HEAD",
                );
                push_header(&mut headers, "Access-Control-Allow-Headers", "*");
                push_header(&mut headers, "Content-Type", &content_type);
                if let Some(extra) = cmd.response_headers {
                    for (k, v) in extra {
                        push_header(&mut headers, &k, &v);
                    }
                }
                let body_bytes = body.len();
                let rule = MockRule {
                    pattern: pattern.clone(),
                    status,
                    headers,
                    body_b64: base64::engine::general_purpose::STANDARD.encode(body.as_bytes()),
                    body_bytes,
                };
                self.net.put_mock(rule);
                self.reapply_net().await;
                Ok(json!({
                    "ok": true,
                    "op": "mock",
                    "pattern": pattern,
                    "status": status,
                    "body_bytes": body_bytes,
                    "content_type": content_type,
                    "mocks": self.net.mocks().len(),
                }))
            }
            "unmock" => {
                let removed = self.net.remove_mock(cmd.pattern.as_deref());
                self.reapply_net().await;
                Ok(json!({
                    "ok": true,
                    "op": "unmock",
                    "removed": removed,
                    "mocks": self.net.mocks().len(),
                }))
            }
            "log" => {
                self.reapply_net().await;
                let entries = self.net.log(cmd.filter.as_deref(), cmd.limit.unwrap_or(50));
                Ok(json!({
                    "count": entries.len(),
                    "filter": cmd.filter,
                    "entries": entries,
                }))
            }
            "clear_log" => {
                self.net.clear_log();
                Ok(json!({ "ok": true, "op": "clear_log" }))
            }
            "reset" => {
                self.net.reset();
                self.reapply_net().await;
                Ok(json!({ "ok": true, "op": "reset", "state": self.net.state_snapshot() }))
            }
            "info" => Ok(self.net.state_snapshot()),
            other => Err(anyhow!(
                "unknown network op: {other} (expected block|unblock|headers|clear_headers|offline|online|mock|unmock|log|clear_log|reset|info)"
            )),
        }
    }

    pub async fn shutdown(&self) {
        let mut guard = self.state.lock().await;
        if let Some(mut st) = guard.take() {
            if let Some(t) = st.handler_task.take() {
                t.abort();
            }
            // Only shut down a browser we launched ourselves; an attached browser
            // (e.g. rmb-shell) belongs to the user.
            if let Some(mut b) = st.browser.take() {
                let _ = b.close().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{Duration, SystemTime};

    struct TempTree {
        path: PathBuf,
    }

    impl TempTree {
        fn new(tag: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "rmb-findshell-{tag}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn touch(path: &Path, mtime: SystemTime) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let f = fs::File::create(path).unwrap();
        f.set_modified(mtime).unwrap();
    }

    #[test]
    fn sibling_shell_next_to_mcp_exe_wins_over_newer_candidates() {
        let tree = TempTree::new("sibling");
        let install = tree.path.join("install");
        let mcp = install.join("rust-mcp-browser.exe");
        let sibling = install.join("rmb-shell.exe");
        touch(&mcp, UNIX_EPOCH + Duration::from_secs(1_000));
        touch(&sibling, UNIX_EPOCH + Duration::from_secs(1_000));
        // A would-be fallback candidate with a far newer mtime must not win.
        let newer = tree
            .path
            .join("target")
            .join("x86_64-pc-windows-msvc")
            .join("release")
            .join("rmb-shell.exe");
        touch(&newer, UNIX_EPOCH + Duration::from_secs(10_000_000_000));
        assert_eq!(
            resolve_rmb_shell(Some(&mcp), None, None),
            Some(sibling),
            "installed sibling must win over newer dev-build candidates"
        );
    }

    #[test]
    fn falls_back_to_existing_candidates_when_no_sibling() {
        let tree = TempTree::new("fallback");
        let install = tree.path.join("install");
        let mcp = install.join("rust-mcp-browser.exe");
        touch(&mcp, UNIX_EPOCH + Duration::from_secs(1_000));
        // Ancestor candidate: <tree>/rmb-shell.exe
        let fallback = tree.path.join("rmb-shell.exe");
        touch(&fallback, UNIX_EPOCH + Duration::from_secs(10_000_000_000));
        assert_eq!(
            resolve_rmb_shell(Some(&mcp), None, None),
            Some(fallback.clone())
        );
    }

    #[test]
    fn explicit_env_overrides_sibling_and_non_shell_browser_env_skips_discovery() {
        let tree = TempTree::new("env");
        let install = tree.path.join("install");
        let mcp = install.join("rust-mcp-browser.exe");
        let sibling = install.join("rmb-shell.exe");
        touch(&mcp, UNIX_EPOCH + Duration::from_secs(1_000));
        touch(&sibling, UNIX_EPOCH + Duration::from_secs(1_000));

        let explicit = tree.path.join("custom").join("rmb-shell.exe");
        touch(&explicit, UNIX_EPOCH + Duration::from_secs(2_000));
        assert_eq!(
            resolve_rmb_shell(Some(&mcp), explicit.to_str(), None),
            Some(explicit.clone())
        );

        let named = tree.path.join("other").join("rmb-shell.exe");
        touch(&named, UNIX_EPOCH + Duration::from_secs(2_000));
        assert_eq!(
            resolve_rmb_shell(Some(&mcp), None, named.to_str()),
            Some(named)
        );

        let chrome = tree.path.join("chrome.exe");
        touch(&chrome, UNIX_EPOCH + Duration::from_secs(2_000));
        assert_eq!(resolve_rmb_shell(Some(&mcp), None, chrome.to_str()), None);
    }
}
