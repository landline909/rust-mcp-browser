//! RMB Shell — a minimal native browser window built on Chromium Embedded Framework (CEF).
//!
//! This is the P1 milestone of rust-mcp-browser: a self-hosted browser shell written in Rust
//! that exposes a DevTools (CDP) endpoint so the MCP server can drive it.
//!
//! Usage:
//!   rmb-shell [--url=https://example.com]
//!
//! Environment:
//!   RMB_REMOTE_DEBUG_PORT  CDP port (default 9222)
//!   RMB_USER_DATA_DIR      cache/profile directory (default: <exe dir>/rmb-shell-data)

mod bookmarks;
mod vault;

use cef::*;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

fn debug_ui() -> bool {
    std::env::var_os("RMB_DEBUG_UI").is_some()
}

macro_rules! dbg_ui {
    ($($arg:tt)*) => {
        if debug_ui() {
            eprintln!($($arg)*);
        }
    };
}

const DEFAULT_URL: &str = "https://example.com/";
const DEFAULT_DEBUG_PORT: i32 = 9222;

const COLOR_TOOLBAR: u32 = 0xFF_F1F3_F4;
const COLOR_TAB_BAR: u32 = 0xFF_DADCE0;
const COLOR_SPACE_BAR: u32 = 0xFF_C4C7CC;
const COLOR_SPACE_CHIP_ACTIVE: u32 = 0xFF_202124;
const COLOR_SPACE_CHIP_INACTIVE: u32 = 0xFF_5F6368;
const COLOR_TAB_ACTIVE: u32 = 0xFFFF_FFFF;
const COLOR_TAB_INACTIVE: u32 = 0xFF_E8EAED;
const COLOR_TEXT_ACTIVE: u32 = 0xFF_202124;
const COLOR_TEXT_INACTIVE: u32 = 0xFF_5F6368;
const COLOR_BOOKMARKS_BAR: u32 = 0xFF_F8F9FA;
const COLOR_STAR_ON: u32 = 0xFF_E37400;
const COLOR_BOOKMARK_CHIP: u32 = 0xFF_E8F0FE;

// Window accelerator command ids (main window only).
const CMD_NEW_TAB: i32 = 1001;
const CMD_CLOSE_TAB: i32 = 1002;
const CMD_NEXT_TAB: i32 = 1003;
const CMD_PREV_TAB: i32 = 1004;
const CMD_FOCUS_ADDRESS: i32 = 1005;
const CMD_RELOAD: i32 = 1006;
const CMD_NEW_SPACE: i32 = 1007;
const CMD_BOOKMARK: i32 = 1008;
const CMD_SPACE_BASE: i32 = 1100; // Ctrl+1..9 -> CMD_SPACE_BASE + digit

struct TabEntry {
    id: u64,
    browser_view: BrowserView,
    browser_id: Option<i32>,
    tab_panel: Panel,
    title_button: LabelButton,
    close_button: LabelButton,
    title: String,
    url: String,
}

/// Handles used by the toolbar/tab callbacks (all UI-thread only).
/// A Space is an isolated workspace: its own tab list and its own CEF request context
/// (separate cookie jar / storage / cache under `<profile>/spaces/space-<id>`).
struct SpaceState {
    id: u64,
    chip: LabelButton,
    tabs: Vec<TabEntry>,
    active_id: Option<u64>,
    context: Option<RequestContext>,
}

struct UiHandles {
    space_bar: Panel,
    tab_bar: Panel,
    content: Panel,
    content_layout: BoxLayout,
    address: Textfield,
    star_button: LabelButton,
    key_button: LabelButton,
    bookmarks_bar: Panel,
    bookmarks: Vec<bookmarks::Bookmark>,
    plus_button: LabelButton,
    space_plus_button: LabelButton,
    spaces: Vec<SpaceState>,
    active_space: usize,
    /// Tab whose BrowserView is currently attached to `content` (may belong to a hidden space
    /// or be None while switching).
    shown_tab: Option<u64>,
    next_tab_id: u64,
    next_space_id: u64,
    profile_dir: PathBuf,
}

impl UiHandles {
    fn active_space_ref(&self) -> Option<&SpaceState> {
        self.spaces.get(self.active_space)
    }

    fn active_space_mut(&mut self) -> Option<&mut SpaceState> {
        let i = self.active_space;
        self.spaces.get_mut(i)
    }

    fn space_index_of(&self, id: u64) -> Option<usize> {
        self.spaces.iter().position(|s| s.id == id)
    }

    fn tab_index_of(&self, id: u64) -> Option<usize> {
        self.active_space_ref()?.tabs.iter().position(|t| t.id == id)
    }

    fn active_tab(&self) -> Option<&TabEntry> {
        let s = self.active_space_ref()?;
        let id = s.active_id?;
        s.tabs.iter().find(|t| t.id == id)
    }

    fn active_browser(&self) -> Option<Browser> {
        self.active_tab().and_then(|t| t.browser_view.browser())
    }

    /// Find a tab by browser identity across every space, returning (space index, tab index).
    fn locate(&self, browser_id: i32, browser_view: Option<&BrowserView>) -> Option<(usize, usize)> {
        for (si, s) in self.spaces.iter().enumerate() {
            if let Some(ti) = s.tabs.iter().position(|t| t.browser_id == Some(browser_id)) {
                return Some((si, ti));
            }
        }
        let bv = browser_view?;
        for (si, s) in self.spaces.iter().enumerate() {
            let hit = s.tabs.iter().position(|t| {
                let a = View::from(&t.browser_view);
                let mut b = View::from(bv);
                a.is_same(Some(&mut b)) != 0
            });
            if let Some(ti) = hit {
                return Some((si, ti));
            }
        }
        None
    }

    fn any_window(&self) -> Option<Window> {
        self.spaces
            .iter()
            .flat_map(|s| s.tabs.iter())
            .find_map(|t| t.browser_view.window())
    }
}

thread_local! {
    static UI: RefCell<Option<UiHandles>> = const { RefCell::new(None) };
    static LAST_SUBMIT: RefCell<Option<(String, std::time::Instant)>> = const { RefCell::new(None) };
    static CONTROL_UI: RefCell<Option<ControlUi>> = const { RefCell::new(None) };
    /// Keeps bookmark folder menus alive while CEF shows them asynchronously.
    static MENU_KEEP: RefCell<Vec<MenuModel>> = const { RefCell::new(Vec::new()) };
    /// Folder dropdown buttons of the bookmarks bar (used by the debug-only menu trigger).
    static FOLDER_MENU_BUTTONS: RefCell<Vec<MenuButton>> = const { RefCell::new(Vec::new()) };
}

// ---------------------------------------------------------------- AI control / user takeover
//
// The MCP server talks to the shell over a tiny HTTP endpoint on 127.0.0.1
// (RMB_CONTROL_PORT, default 9223; set 0 to disable):
//   POST /control/activity?tool=<name>  the AI is driving the browser right now
//   GET  /control/state                 { busy, takenOver, tool }
//   POST /control/takeover              user takes manual control (AI calls are refused)
//   POST /control/resume                user hands control back to the AI
//
// While the AI is active the main window shows a bottom-right pill with a "接手"
// button; once the user clicks it the pill flips to "你已接手 · AI 已暂停 / 交还 AI"
// and stays visible until the user hands control back.

const DEFAULT_CONTROL_PORT: u16 = 9223;
const CONTROL_BUSY_MS: u64 = 10_000;
const COLOR_CONTROL_PILL: u32 = 0xFF_202124;
const COLOR_CONTROL_TEXT: u32 = 0xFF_FFFF_FF;
const COLOR_CONTROL_ACTION: u32 = 0xFF_8AB4F8;

struct ControlState {
    /// `control_now_ms()` timestamp of the last AI activity (None = never / cleared).
    last_activity_ms: Option<u64>,
    taken_over: bool,
    tool: String,
}

struct ControlUi {
    panel: Panel,
    overlay: OverlayController,
    status: LabelButton,
    action: LabelButton,
    visible: bool,
    taken_over: bool,
}

fn control_now_ms() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn control_state() -> &'static Mutex<ControlState> {
    static STATE: OnceLock<Mutex<ControlState>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(ControlState {
            last_activity_ms: None,
            taken_over: false,
            tool: String::new(),
        })
    })
}

/// (busy, taken_over): busy means the AI touched the browser within the lease window.
fn control_snapshot() -> (bool, bool) {
    let st = control_state().lock().unwrap();
    let busy = st
        .last_activity_ms
        .map(|t| control_now_ms().saturating_sub(t) < CONTROL_BUSY_MS)
        .unwrap_or(false);
    (busy, st.taken_over)
}

fn control_state_json() -> String {
    let st = control_state().lock().unwrap();
    let busy = st
        .last_activity_ms
        .map(|t| control_now_ms().saturating_sub(t) < CONTROL_BUSY_MS)
        .unwrap_or(false);
    serde_json::json!({ "busy": busy, "takenOver": st.taken_over, "tool": st.tool }).to_string()
}

fn query_param(query: &str, name: &str) -> Option<String> {
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == name {
                return Some(v.to_string());
            }
        }
    }
    None
}

fn handle_control_http(stream: &mut TcpStream) -> std::io::Result<()> {
    let mut buf = [0u8; 2048];
    let n = stream.read(&mut buf)?;
    let text = String::from_utf8_lossy(&buf[..n]);
    let first = text.lines().next().unwrap_or("");
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    let (route, query) = path.split_once('?').unwrap_or((path, ""));
    let (status, body) = match (method, route) {
        ("GET", "/control/state") => ("200 OK", control_state_json()),
        ("POST", "/control/activity") => {
            {
                let mut st = control_state().lock().unwrap();
                st.last_activity_ms = Some(control_now_ms());
                if let Some(tool) = query_param(query, "tool") {
                    st.tool = tool;
                }
            }
            ("200 OK", control_state_json())
        }
        ("POST", "/control/takeover") => {
            control_state().lock().unwrap().taken_over = true;
            ("200 OK", control_state_json())
        }
        ("POST", "/control/resume") => {
            {
                let mut st = control_state().lock().unwrap();
                st.taken_over = false;
                // Returning control resets the lease so the pill disappears right away.
                st.last_activity_ms = None;
            }
            ("200 OK", control_state_json())
        }
        // Debug-only: trigger the N-th bookmark folder dropdown as if it were clicked.
        ("POST", "/control/dev/menu") if debug_ui() => {
            let idx: usize = query_param(query, "index")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let mut task = RmbDevMenuTask::new(idx as i32);
            post_task(ThreadId::UI, Some(&mut task));
            ("200 OK", "{\"ok\":true}".to_string())
        }
        _ => ("404 Not Found", "{\"error\":\"not found\"}".to_string()),
    };
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes())
}

fn start_control_server(port: u16) {
    let listener = match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("rmb-shell: control endpoint 127.0.0.1:{port} unavailable: {e}");
            return;
        }
    };
    eprintln!("rmb-shell: control endpoint http://127.0.0.1:{port}");
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
            let _ = s.set_write_timeout(Some(Duration::from_millis(500)));
            let _ = handle_control_http(&mut s);
        }
    });
}

wrap_task! {
    struct RmbDevMenuTask {
        index: i32,
    }
    impl Task {
        fn execute(&self) {
            FOLDER_MENU_BUTTONS.with(|cell| {
                let buttons = cell.borrow();
                match buttons.get(self.index as usize) {
                    Some(button) => {
                        dbg_ui!("[rmb-bm] dev trigger folder menu index={}", self.index);
                        button.trigger_menu();
                    }
                    None => dbg_ui!(
                        "[rmb-bm] dev trigger failed index={} count={}",
                        self.index,
                        buttons.len()
                    ),
                }
            });
        }
    }
}

wrap_button_delegate! {
    struct RmbControlStatusLabel {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 150, height: 30 }
        }
    }
    impl ButtonDelegate {}
}

wrap_button_delegate! {
    struct RmbControlActionButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 62, height: 30 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            toggle_manual_takeover();
        }
    }
}

/// Click on the pill: flip between "AI is in control" and "user took over".
fn toggle_manual_takeover() {
    {
        let mut st = control_state().lock().unwrap();
        st.taken_over = !st.taken_over;
        if !st.taken_over {
            st.last_activity_ms = None;
        }
    }
    apply_control_ui();
}

/// Create the pill and dock it bottom-right over the page content. UI thread only.
fn init_control_ui(window: &mut Window) -> Option<()> {
    let mut status_delegate = RmbControlStatusLabel::new();
    let status = label_button_create(
        Some(&mut status_delegate),
        Some(&CefString::from("AI 正在控制浏览器")),
    )?;
    let mut action_delegate = RmbControlActionButton::new();
    let action = label_button_create(
        Some(&mut action_delegate),
        Some(&CefString::from("接手")),
    )?;
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        status.set_text_color(state, COLOR_CONTROL_TEXT);
        action.set_text_color(state, COLOR_CONTROL_ACTION);
    }
    action.set_text_color(ButtonState::HOVERED, COLOR_CONTROL_TEXT);
    action.set_tooltip_text(Some(&CefString::from(
        "接手后 AI 的浏览器操作会被暂停，再点一次「交还 AI」恢复",
    )));

    let panel = panel_create(None)?;
    panel.set_background_color(COLOR_CONTROL_PILL);
    let _layout = panel.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 2,
        inside_border_horizontal_spacing: 12,
        inside_border_vertical_spacing: 4,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut sv = View::from(&status);
    panel.add_child_view(Some(&mut sv));
    let mut av = View::from(&action);
    panel.add_child_view(Some(&mut av));

    let mut panel_view = View::from(&panel);
    let overlay = window.add_overlay_view(Some(&mut panel_view), DockingMode::BOTTOM_RIGHT, 1)?;
    overlay.set_insets(Some(&Insets {
        top: 0,
        left: 0,
        bottom: 16,
        right: 16,
    }));
    overlay.size_to_preferred_size();
    overlay.set_visible(0);
    CONTROL_UI.with(|cell| {
        *cell.borrow_mut() = Some(ControlUi {
            panel,
            overlay,
            status,
            action,
            visible: false,
            taken_over: false,
        });
    });
    Some(())
}

/// Sync the pill with the control state. UI thread only.
fn apply_control_ui() {
    let (busy, taken_over) = control_snapshot();
    CONTROL_UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else { return };
        let visible = busy || taken_over;
        if ui.visible != visible {
            ui.overlay.set_visible(if visible { 1 } else { 0 });
            ui.visible = visible;
            // Background set before the view is attached does not stick; re-apply once shown.
            ui.panel.set_background_color(COLOR_CONTROL_PILL);
        }
        if ui.taken_over != taken_over {
            ui.taken_over = taken_over;
            if taken_over {
                ui.status.set_text(Some(&CefString::from("你已接手 · AI 已暂停")));
                ui.action.set_text(Some(&CefString::from("交还 AI")));
            } else {
                ui.status.set_text(Some(&CefString::from("AI 正在控制浏览器")));
                ui.action.set_text(Some(&CefString::from("接手")));
            }
        }
    });
}

wrap_task! {
    struct RmbControlRefreshTask {}
    impl Task {
        fn execute(&self) {
            apply_control_ui();
        }
    }
}

/// Poll the control state off the UI thread; post a task only when busy/taken changes.
/// (A lease has to expire on its own after the last AI call, so this cannot be push-only.)
fn start_control_poller() {
    std::thread::spawn(move || {
        let mut last: Option<(bool, bool)> = None;
        loop {
            std::thread::sleep(Duration::from_millis(200));
            let cur = control_snapshot();
            if last != Some(cur) {
                last = Some(cur);
                let mut task = RmbControlRefreshTask::new();
                post_task(ThreadId::UI, Some(&mut task));
            }
        }
    });
}

fn main_browser() -> Option<Browser> {
    UI.with(|ui| ui.borrow().as_ref().and_then(|h| h.active_browser()))
}


fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{:02X}", b)),
        }
    }
    out
}

/// Turn whatever the user typed in the address bar into a URL.
fn normalize_address(raw: &str) -> String {
    let s = raw.trim();
    if s.is_empty() {
        return "about:blank".to_string();
    }
    let lower = s.to_ascii_lowercase();
    for prefix in [
        "http://",
        "https://",
        "file://",
        "about:",
        "chrome://",
        "edge://",
        "data:",
        "view-source:",
    ] {
        if lower.starts_with(prefix) {
            return s.to_string();
        }
    }
    let has_space = s.chars().any(|c| c.is_whitespace());
    let looks_like_host = !has_space
        && (s.contains('.') || lower.starts_with("localhost") || (s.contains(':') && !s.starts_with(':')));
    if looks_like_host {
        format!("https://{s}")
    } else {
        format!("https://www.bing.com/search?q={}", percent_encode(s))
    }
}

fn navigate_to(input: &str) {
    let target = normalize_address(input);
    // A single Enter press can surface as RAWKEYDOWN followed by KEYDOWN; don't navigate twice.
    let now = std::time::Instant::now();
    let duplicate = LAST_SUBMIT.with(|ls| {
        let mut ls = ls.borrow_mut();
        let dup = matches!(
            ls.as_ref(),
            Some((prev, at)) if *prev == target && now.duration_since(*at) < std::time::Duration::from_millis(500)
        );
        *ls = Some((target.clone(), now));
        dup
    });
    if duplicate {
        return;
    }
    let Some(browser) = main_browser() else {
        return;
    };
    let Some(frame) = browser.main_frame() else {
        return;
    };
    frame.load_url(Some(&CefString::from(target.as_str())));
}

fn visible_url(url: &str) -> &str {
    let s = url.trim();
    if s == "about:blank" {
        ""
    } else {
        s
    }
}

fn title_from_url(url: &str) -> String {
    let s = url.trim();
    if s.is_empty() || s == "about:blank" {
        return "New Tab".to_string();
    }
    let after = s.split("://").nth(1).unwrap_or(s);
    let host = after.split(['/', '?', '#']).next().unwrap_or(after);
    if host.is_empty() {
        return "New Tab".to_string();
    }
    host.strip_prefix("www.").unwrap_or(host).to_string()
}

fn truncate_label(s: &str, max_units: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for ch in s.chars() {
        let w = if (ch as u32) >= 0x2E80 { 2 } else { 1 };
        if units + w > max_units {
            out.push('…');
            return out;
        }
        units += w;
        out.push(ch);
    }
    out
}

fn arg_value(cmd_line: &CommandLine, name: &str) -> String {
    let key = CefString::from(name);
    CefString::from(&cmd_line.switch_value(Some(&key))).to_string()
}

fn update_tab_styles(ui: &UiHandles) {
    for (si, space) in ui.spaces.iter().enumerate() {
        let space_active = si == ui.active_space;
        let chip_color = if space_active {
            COLOR_SPACE_CHIP_ACTIVE
        } else {
            COLOR_SPACE_CHIP_INACTIVE
        };
        for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
            space.chip.set_text_color(state, chip_color);
        }
        if !space_active {
            continue;
        }
        for t in &space.tabs {
            let active = space.active_id == Some(t.id);
            t.tab_panel.set_background_color(if active {
                COLOR_TAB_ACTIVE
            } else {
                COLOR_TAB_INACTIVE
            });
            let color = if active {
                COLOR_TEXT_ACTIVE
            } else {
                COLOR_TEXT_INACTIVE
            };
            for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
                t.title_button.set_text_color(state, color);
                t.close_button.set_text_color(state, color);
            }
            t.close_button.set_text_color(ButtonState::HOVERED, COLOR_TEXT_ACTIVE);
        }
    }
}

/// Remove every child of a box-layout panel (views are kept alive by our own handles).
fn clear_children(panel: &Panel) {
    while panel.child_view_count() > 0 {
        if let Some(mut v) = panel.child_view_at(0) {
            panel.remove_child_view(Some(&mut v));
        } else {
            break;
        }
    }
}

/// Rebuild the tab bar so it shows the active space's tabs followed by the "+" button.
fn rebuild_tab_bar(ui: &mut UiHandles) {
    clear_children(&ui.tab_bar);
    if let Some(space) = ui.spaces.get(ui.active_space) {
        for t in &space.tabs {
            let mut v = View::from(&t.tab_panel);
            ui.tab_bar.add_child_view(Some(&mut v));
        }
    }
    let mut plus = View::from(&ui.plus_button);
    ui.tab_bar.add_child_view(Some(&mut plus));
}

/// Rebuild the space bar so it shows one chip per space followed by the "+" button.
fn rebuild_space_bar(ui: &mut UiHandles) {
    clear_children(&ui.space_bar);
    for space in &ui.spaces {
        let mut v = View::from(&space.chip);
        ui.space_bar.add_child_view(Some(&mut v));
    }
    let mut plus = View::from(&ui.space_plus_button);
    ui.space_bar.add_child_view(Some(&mut plus));
}

// ---------------------------------------------------------------- bookmarks

fn navigate_active_tab(url: &str) {
    let Some(browser) = main_browser() else {
        return;
    };
    if let Some(frame) = browser.main_frame() {
        frame.load_url(Some(&CefString::from(url)));
    }
}

/// Sync the toolbar star with the active tab's URL (filled star = bookmarked).
fn update_star(ui: &UiHandles) {
    let url = ui.active_tab().map(|t| t.url.clone()).unwrap_or_default();
    let on = bookmarks::is_bookmarkable(&url) && bookmarks::contains(&ui.bookmarks, &url);
    let glyph = if on { "★" } else { "☆" };
    ui.star_button.set_text(Some(&CefString::from(glyph)));
    let tip = if on {
        "Remove bookmark (Ctrl+D)"
    } else {
        "Bookmark this page (Ctrl+D)"
    };
    ui.star_button.set_tooltip_text(Some(&CefString::from(tip)));
    let color = if on { COLOR_STAR_ON } else { COLOR_TEXT_ACTIVE };
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        ui.star_button.set_text_color(state, color);
    }
}

fn make_bookmark_chip(title: &str, url: &str) -> Option<Panel> {
    let short = truncate_label(title, 20);
    let mut title_delegate = RmbBookmarkButton::new(url.to_string());
    let title_button =
        label_button_create(Some(&mut title_delegate), Some(&CefString::from(short.as_str())))?;
    title_button.set_tooltip_text(Some(&CefString::from(format!("{title}\n{url}").as_str())));
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        title_button.set_text_color(state, COLOR_TEXT_ACTIVE);
    }

    let mut remove_delegate = RmbBookmarkRemoveButton::new(url.to_string());
    let remove_button =
        label_button_create(Some(&mut remove_delegate), Some(&CefString::from("×")))?;
    remove_button.set_tooltip_text(Some(&CefString::from("Remove bookmark")));
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        remove_button.set_text_color(state, COLOR_TEXT_INACTIVE);
    }
    remove_button.set_text_color(ButtonState::HOVERED, COLOR_TEXT_ACTIVE);

    let chip = panel_create(None)?;
    chip.set_background_color(COLOR_BOOKMARK_CHIP);
    chip.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_horizontal_spacing: 4,
        inside_border_vertical_spacing: 2,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut tv = View::from(&title_button);
    chip.add_child_view(Some(&mut tv));
    let mut rv = View::from(&remove_button);
    chip.add_child_view(Some(&mut rv));
    Some(chip)
}

/// Rebuild the bookmarks bar from `ui.bookmarks` and hide it while there are no bookmarks.
/// Layout: one dropdown chip per top-level Edge folder, then chips for bar-level/local bookmarks,
/// then the "sync from Edge" chip.
fn rebuild_bookmarks_bar_now() {
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        clear_children(&ui.bookmarks_bar);
        let mut top_folders: Vec<String> = Vec::new();
        for bm in &ui.bookmarks {
            if let Some(folder) = bm.folder.as_deref() {
                if let Some(top) = folder.split('/').next() {
                    if !top.is_empty() && !top_folders.iter().any(|f| f == top) {
                        top_folders.push(top.to_string());
                    }
                }
            }
        }
        FOLDER_MENU_BUTTONS.with(|cell| cell.borrow_mut().clear());
        for name in &top_folders {
            if let Some((chip, button)) = make_folder_chip(name) {
                FOLDER_MENU_BUTTONS.with(|cell| cell.borrow_mut().push(button));
                let mut v = View::from(&chip);
                ui.bookmarks_bar.add_child_view(Some(&mut v));
            }
        }
        for bm in &ui.bookmarks {
            if bm.folder.as_deref().map_or(true, |f| f.is_empty()) {
                if let Some(chip) = make_bookmark_chip(&bm.title, &bm.url) {
                    let mut v = View::from(&chip);
                    ui.bookmarks_bar.add_child_view(Some(&mut v));
                }
            }
        }
        if !ui.bookmarks.is_empty() {
            if let Some(chip) = make_sync_chip() {
                let mut v = View::from(&chip);
                ui.bookmarks_bar.add_child_view(Some(&mut v));
            }
        }
        ui.bookmarks_bar
            .set_visible(if ui.bookmarks.is_empty() { 0 } else { 1 });
    });
    schedule_main_hit_log();
}

/// Dropdown chip for a top-level Edge folder (e.g. `▾ 360收藏夹`); clicking opens a native menu
/// with the folder's subfolders and bookmarks.
fn make_folder_chip(folder: &str) -> Option<(Panel, MenuButton)> {
    let label = format!("▾ {}", truncate_label(folder, 34));
    let mut delegate = RmbFolderMenuButton::new(folder.to_string());
    let button = menu_button_create(Some(&mut delegate), Some(&CefString::from(label.as_str())))?;
    button.set_tooltip_text(Some(&CefString::from(
        format!("打开「{folder}」收藏夹（来自 Edge）").as_str(),
    )));
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        button.set_text_color(state, COLOR_TEXT_ACTIVE);
    }
    let chip = panel_create(None)?;
    chip.set_background_color(COLOR_BOOKMARK_CHIP);
    chip.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_horizontal_spacing: 4,
        inside_border_vertical_spacing: 2,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut bv = View::from(&button);
    chip.add_child_view(Some(&mut bv));
    Some((chip, button))
}

/// Chip at the end of the bar that re-reads Edge's favourites file on demand.
fn make_sync_chip() -> Option<Panel> {
    let mut delegate = RmbSyncBookmarksButton::new();
    let button = label_button_create(Some(&mut delegate), Some(&CefString::from("⟳ 同步收藏夹")))?;
    button.set_tooltip_text(Some(&CefString::from(
        "重新从 Edge 同步收藏夹（本浏览器里添加的书签会保留）",
    )));
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        button.set_text_color(state, COLOR_TEXT_INACTIVE);
    }
    button.set_text_color(ButtonState::HOVERED, COLOR_TEXT_ACTIVE);
    let chip = panel_create(None)?;
    chip.set_background_color(COLOR_BOOKMARKS_BAR);
    chip.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_horizontal_spacing: 2,
        inside_border_vertical_spacing: 2,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut bv = View::from(&button);
    chip.add_child_view(Some(&mut bv));
    Some(chip)
}

/// Re-read Edge's favourites file and merge it into `ui.bookmarks`; persists when changed.
fn sync_edge_now() {
    let changed = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return false;
        };
        let before = ui.bookmarks.clone();
        match bookmarks::sync_from_edge(&mut ui.bookmarks) {
            Some(n) => {
                dbg_ui!(
                    "[rmb-bm] edge sync entries={n} total={} before={}",
                    ui.bookmarks.len(),
                    before.len()
                );
                if ui.bookmarks != before {
                    bookmarks::save(&ui.profile_dir, &ui.bookmarks);
                    update_star(ui);
                    true
                } else {
                    false
                }
            }
            None => {
                dbg_ui!("[rmb-bm] edge sync failed: no readable Edge Bookmarks file");
                false
            }
        }
    });
    if changed {
        schedule_bookmarks_refresh();
    }
}

/// Append one level of a bookmark folder menu: direct bookmarks first, then submenus (in order of
/// first appearance) for each child folder.
fn build_folder_menu(
    model: &mut MenuModel,
    path: &str,
    entries: &[(String, String, String)],
    urls: &Rc<RefCell<Vec<String>>>,
    keep: &Rc<RefCell<Vec<MenuModel>>>,
) {
    for (folder, title, url) in entries {
        if folder == path {
            let id = {
                let mut u = urls.borrow_mut();
                u.push(url.clone());
                u.len() as i32
            };
            let label = truncate_label(title, 60);
            model.add_item(id, Some(&CefString::from(label.as_str())));
        }
    }
    let prefix = format!("{path}/");
    let mut subs: Vec<String> = Vec::new();
    for (folder, _, _) in entries {
        if let Some(rest) = folder.strip_prefix(&prefix) {
            if let Some(seg) = rest.split('/').next() {
                if !seg.is_empty() && !subs.iter().any(|s| s == seg) {
                    subs.push(seg.to_string());
                }
            }
        }
    }
    for seg in subs {
        let child_path = format!("{prefix}{seg}");
        let label = truncate_label(&seg, 44);
        let Some(mut sub) = model.add_sub_menu(0, Some(&CefString::from(label.as_str()))) else {
            continue;
        };
        keep.borrow_mut().push(sub.clone());
        build_folder_menu(&mut sub, &child_path, entries, urls, keep);
    }
}

fn open_folder_menu(
    folder: &str,
    menu_button: Option<&mut MenuButton>,
    screen_point: Option<&Point>,
) {
    let Some(button) = menu_button else {
        return;
    };
    let entries: Vec<(String, String, String)> = UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return Vec::new();
        };
        ui.bookmarks
            .iter()
            .filter_map(|b| {
                let folder = b.folder.as_deref()?;
                if folder.is_empty() {
                    return None;
                }
                Some((folder.to_string(), b.title.clone(), b.url.clone()))
            })
            .collect()
    });
    if entries.is_empty() {
        return;
    }
    let urls = Rc::new(RefCell::new(Vec::<String>::new()));
    let mut model_delegate = RmbBookmarkMenuDelegate::new(urls.clone());
    let Some(mut model) = menu_model_create(Some(&mut model_delegate)) else {
        dbg_ui!("[rmb-bm] menu_model_create failed");
        return;
    };
    let keep = Rc::new(RefCell::new(Vec::<MenuModel>::new()));
    build_folder_menu(&mut model, folder, &entries, &urls, &keep);
    let (items, subs) = (urls.borrow().len(), keep.borrow().len());
    keep.borrow_mut().push(model.clone());
    // CEF shows the menu asynchronously; keep the models alive until the next menu opens.
    MENU_KEEP.with(|cell| {
        *cell.borrow_mut() = std::mem::take(&mut *keep.borrow_mut());
    });
    dbg_ui!(
        "[rmb-bm] showing folder menu folder={folder} items={items} submenus={subs} entries={} point={:?}",
        entries.len(),
        screen_point.map(|p| (p.x, p.y))
    );
    button.show_menu(Some(&mut model), screen_point, MenuAnchorPosition::TOPLEFT);
}

/// Debug-only geometry dump of main-window hit targets (consumed by UI tests).
fn log_main_hits_for(ui: &UiHandles) {
    let fmt = |r: Rect| format!("({},{},{}x{})", r.x, r.y, r.width, r.height);
    dbg_ui!(
        "[rmb-hit] w={} star={} key={} bm_bar={} bm_children={}",
        ui.tab_bar.bounds().width,
        fmt(ui.star_button.bounds()),
        fmt(ui.key_button.bounds()),
        fmt(ui.bookmarks_bar.bounds()),
        ui.bookmarks_bar.child_view_count()
    );
    for i in 0..ui.bookmarks_bar.child_view_count() {
        if let Some(v) = ui.bookmarks_bar.child_view_at(i as i32) {
            dbg_ui!("[rmb-hit] bm{i}={}", fmt(v.bounds()));
            if let Some(panel) = v.as_panel() {
                for j in 0..panel.child_view_count() {
                    if let Some(c) = panel.child_view_at(j as i32) {
                        dbg_ui!("[rmb-hit] bm{i}c{j}={}", fmt(c.bounds()));
                    }
                }
            }
        }
    }
}

wrap_task! {
    struct RmbMainHitTask {}

    impl Task {
        fn execute(&self) {
            log_main_hits();
        }
    }
}

fn schedule_main_hit_log() {
    let mut task = RmbMainHitTask::new();
    match task_runner_get_for_thread(ThreadId::UI) {
        Some(runner) => {
            runner.post_delayed_task(Some(&mut task), 300);
        }
        None => {
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

fn log_main_hits() {
    if !debug_ui() {
        return;
    }
    UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            log_main_hits_for(ui);
        }
    });
}

fn schedule_bookmarks_refresh() {
    let mut task = RmbBookmarksRefreshTask::new();
    post_task(ThreadId::UI, Some(&mut task));
}

fn toggle_bookmark_active() {
    let changed = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return false;
        };
        let Some(tab) = ui.active_tab() else {
            return false;
        };
        let (url, title) = (tab.url.clone(), tab.title.clone());
        if !bookmarks::is_bookmarkable(&url) {
            return false;
        }
        bookmarks::toggle(&mut ui.bookmarks, &title, &url);
        bookmarks::save(&ui.profile_dir, &ui.bookmarks);
        dbg_ui!(
            "[rmb-bm] toggled url={url} count={}",
            ui.bookmarks.len()
        );
        update_star(ui);
        true
    });
    if changed {
        schedule_bookmarks_refresh();
    }
}

fn remove_bookmark(url: &str) {
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        if bookmarks::remove(&mut ui.bookmarks, url) {
            bookmarks::save(&ui.profile_dir, &ui.bookmarks);
            update_star(ui);
            dbg_ui!("[rmb-bm] removed url={url} count={}", ui.bookmarks.len());
        }
    });
    schedule_bookmarks_refresh();
}

wrap_task! {
    struct RmbBookmarksRefreshTask {}

    impl Task {
        fn execute(&self) {
            rebuild_bookmarks_bar_now();
        }
    }
}

wrap_button_delegate! {
    struct RmbBookmarkButton {
        url: String,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 150, height: 26 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            dbg_ui!("[rmb-bm] open {}", self.url);
            navigate_active_tab(&self.url);
        }
    }
}

wrap_button_delegate! {
    struct RmbBookmarkRemoveButton {
        url: String,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 22, height: 26 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            remove_bookmark(&self.url);
        }
    }
}

wrap_menu_button_delegate! {
    struct RmbFolderMenuButton {
        folder: String,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            let units: i32 = self
                .folder
                .chars()
                .map(|c| if (c as u32) >= 0x2E80 { 2 } else { 1 })
                .sum();
            Size { width: (44 + units * 7).clamp(76, 230), height: 26 }
        }
    }
    impl ButtonDelegate {}
    impl MenuButtonDelegate {
        fn on_menu_button_pressed(
            &self,
            menu_button: Option<&mut MenuButton>,
            screen_point: Option<&Point>,
            _button_pressed_lock: Option<&mut MenuButtonPressedLock>,
        ) {
            dbg_ui!("[rmb-bm] folder menu pressed folder={}", self.folder);
            open_folder_menu(&self.folder, menu_button, screen_point);
        }
    }
}

wrap_menu_model_delegate! {
    struct RmbBookmarkMenuDelegate {
        urls: Rc<RefCell<Vec<String>>>,
    }
    impl MenuModelDelegate {
        fn execute_command(
            &self,
            _menu_model: Option<&mut MenuModel>,
            command_id: i32,
            _event_flags: EventFlags,
        ) {
            if command_id <= 0 {
                return;
            }
            let url = {
                let urls = self.urls.borrow();
                urls.get((command_id - 1) as usize).cloned()
            };
            if let Some(url) = url {
                dbg_ui!("[rmb-bm] open {url}");
                navigate_active_tab(&url);
            }
        }
    }
}

wrap_button_delegate! {
    struct RmbSyncBookmarksButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 108, height: 26 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            sync_edge_now();
        }
    }
}

wrap_button_delegate! {
    struct RmbBookmarkStarButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 34, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            toggle_bookmark_active();
        }
    }
}

wrap_button_delegate! {
    struct RmbVaultOpenButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 40, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            open_vault_window();
        }
    }
}

/// CEF only accepts a per-context cache path that is a *direct child* of the root cache path,
/// and treats each one as a separate Chromium profile (own cookies, storage and cache).
fn space_cache_dir(profile_dir: &std::path::Path, space_id: u64) -> PathBuf {
    profile_dir.join(format!("space-{space_id}"))
}

/// CEF compares the cache path against the root cache path component-wise, so separators must
/// match the ones CEF uses (backslashes on Windows) no matter how the user wrote the data dir.
fn normalized_dir(p: &std::path::Path) -> String {
    let s = p.to_string_lossy().to_string();
    if cfg!(windows) {
        s.replace('/', "\\")
    } else {
        s
    }
}

fn create_space_context(profile_dir: &std::path::Path, space_id: u64) -> Option<RequestContext> {
    let dir = space_cache_dir(profile_dir, space_id);
    let dir_str = normalized_dir(&dir);
    let settings = RequestContextSettings {
        cache_path: CefString::from(dir_str.as_str()),
        persist_session_cookies: 1,
        ..Default::default()
    };
    let ctx = request_context_create_context(Some(&settings), None);
    dbg_ui!("[rmb-space] request context for space {space_id} at {dir_str}: {}", ctx.is_some());
    ctx
}

fn create_browser_view(url: &str, context: Option<&RequestContext>) -> Option<BrowserView> {
    let url = CefString::from(url);
    let settings = BrowserSettings::default();
    let mut client = RmbClient::new();
    let mut delegate = RmbBrowserViewDelegate::new();
    let mut ctx = context.cloned();
    let view = browser_view_create(
        Some(&mut client),
        Some(&url),
        Some(&settings),
        None,
        ctx.as_mut(),
        Some(&mut delegate),
    );
    dbg_ui!("[rmb-tab] browser_view_create ctx={} ok={}", ctx.is_some(), view.is_some());
    view
}

fn make_tab_widgets(id: u64, title: &str) -> Option<(Panel, LabelButton, LabelButton)> {
    let mut title_delegate = RmbTabTitleButton::new(id);
    let title_button =
        label_button_create(Some(&mut title_delegate), Some(&CefString::from(title)))?;
    title_button.set_tooltip_text(Some(&CefString::from(title)));

    let mut close_delegate = RmbTabCloseButton::new(id);
    let close_button =
        label_button_create(Some(&mut close_delegate), Some(&CefString::from("×")))?;
    close_button.set_tooltip_text(Some(&CefString::from("Close tab")));

    let tab_panel = panel_create(None)?;
    tab_panel.set_background_color(COLOR_TAB_INACTIVE);
    let _layout = tab_panel.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_horizontal_spacing: 6,
        inside_border_vertical_spacing: 2,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut title_view = View::from(&title_button);
    tab_panel.add_child_view(Some(&mut title_view));
    let mut close_view = View::from(&close_button);
    tab_panel.add_child_view(Some(&mut close_view));

    Some((tab_panel, title_button, close_button))
}

/// Register an already-created BrowserView as a new tab in the active space, and activate it.
fn register_new_tab(browser_view: BrowserView, url: &str) -> Option<u64> {
    let (id, insert_index) = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        ui.next_tab_id += 1;
        let len = ui.active_space_ref().map(|s| s.tabs.len()).unwrap_or(0);
        Some((ui.next_tab_id, len))
    })?;

    let browser_id = browser_view.browser().map(|b| b.identifier());
    let initial_title = truncate_label(&title_from_url(url), 22);
    let (tab_panel, title_button, close_button) = make_tab_widgets(id, &initial_title)?;
    let mut panel_view = View::from(&tab_panel);
    let entry = TabEntry {
        id,
        browser_view,
        browser_id,
        tab_panel,
        title_button,
        close_button,
        title: title_from_url(url),
        url: url.to_string(),
    };

    let inserted = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return false;
        };
        // Tabs go before the "+" button, which always stays at the end of the tab bar.
        ui.tab_bar
            .add_child_view_at(Some(&mut panel_view), insert_index as i32);
        let Some(space) = ui.active_space_mut() else {
            return false;
        };
        space.tabs.push(entry);
        true
    });
    if !inserted {
        return None;
    }

    activate_tab(id);
    Some(id)
}

wrap_task! {
    struct RmbRetryOpenTabTask {
        url: String,
        attempts: u32,
    }

    impl Task {
        fn execute(&self) {
            open_new_tab_attempt(&self.url, self.attempts + 1);
        }
    }
}

fn open_new_tab(url: &str) -> Option<u64> {
    open_new_tab_attempt(url, 0)
}

fn open_new_tab_attempt(url: &str, attempts: u32) -> Option<u64> {
    let context = UI.with(|cell| {
        cell.borrow().as_ref().and_then(|ui| {
            ui.active_space_ref().and_then(|s| s.context.clone())
        })
    });
    match create_browser_view(url, context.as_ref()) {
        Some(browser_view) => register_new_tab(browser_view, url),
        None => {
            // A freshly created per-Space profile initializes asynchronously; CEF refuses to
            // create the browser view until it is ready, so retry shortly on the UI thread.
            dbg_ui!("[rmb-tab] browser not ready (attempt {attempts}) url={url}; scheduling retry");
            if attempts < 100 {
                let mut task = RmbRetryOpenTabTask::new(url.to_string(), attempts);
                match task_runner_get_for_thread(ThreadId::UI) {
                    Some(runner) => {
                        runner.post_delayed_task(Some(&mut task), 100);
                    }
                    None => {
                        post_task(ThreadId::UI, Some(&mut task));
                    }
                }
            }
            None
        }
    }
}

fn find_tab_anywhere(ui: &UiHandles, id: u64) -> Option<&TabEntry> {
    ui.spaces
        .iter()
        .flat_map(|s| s.tabs.iter())
        .find(|t| t.id == id)
}

/// Put `id`'s BrowserView into the content host (detaching whatever was shown before) and sync
/// the address bar / window title / focus to it. `None` leaves the content host empty.
fn show_tab_in_content(ui: &mut UiHandles, id: Option<u64>) {
    if let Some(old_id) = ui.shown_tab.take() {
        if old_id != id.unwrap_or(0) {
            if let Some(old_view) = find_tab_anywhere(ui, old_id).map(|t| t.browser_view.clone()) {
                let mut v = View::from(&old_view);
                ui.content.remove_child_view(Some(&mut v));
            }
        }
    }
    let Some(id) = id else {
        return;
    };
    let Some((new_view, stored_url, title)) = find_tab_anywhere(ui, id)
        .map(|t| (t.browser_view.clone(), t.url.clone(), t.title.clone()))
    else {
        return;
    };
    {
        let mut v = View::from(&new_view);
        ui.content.add_child_view(Some(&mut v));
        ui.content_layout.set_flex_for_view(Some(&mut v), 1);
    }
    ui.shown_tab = Some(id);

    let shown_url = new_view
        .browser()
        .and_then(|b| b.main_frame())
        .map(|f| CefString::from(&f.url()).to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or(stored_url);
    ui.address
        .set_text(Some(&CefString::from(visible_url(&shown_url))));
    if let Some(window) = ui.any_window() {
        if !title.is_empty() {
            window.set_title(Some(&CefString::from(title.as_str())));
        }
    }
    View::from(&new_view).request_focus();
}

fn activate_tab(id: u64) {
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        let Some(idx) = ui.tab_index_of(id) else {
            return;
        };
        let already = ui
            .active_space_ref()
            .map(|s| s.active_id == Some(id))
            .unwrap_or(false);
        if already && ui.shown_tab == Some(id) {
            let view = ui.active_space_ref().map(|s| s.tabs[idx].browser_view.clone());
            if let Some(view) = view {
                View::from(&view).request_focus();
            }
            return;
        }
        if let Some(space) = ui.active_space_mut() {
            space.active_id = Some(id);
        }
        update_tab_styles(ui);
        show_tab_in_content(ui, Some(id));
    });
}

fn switch_space_now(id: u64) {
    let need_tab = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return false;
        };
        let Some(idx) = ui.space_index_of(id) else {
            return false;
        };
        if ui.active_space == idx && ui.shown_tab.is_some() {
            return false;
        }
        ui.active_space = idx;
        rebuild_tab_bar(ui);
        update_tab_styles(ui);
        let active = ui.active_space_ref().and_then(|s| s.active_id);
        show_tab_in_content(ui, active);
        active.is_none()
    });
    dbg_ui!("[rmb-space] switched to {id} need_tab={need_tab}");
    if need_tab {
        // Switching into an empty Space: give it a fresh blank tab.
        open_new_tab("about:blank");
    }
}

fn add_space_now() {
    let created = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return false;
        };
        ui.next_space_id += 1;
        let id = ui.next_space_id;
        let name = format!("Space {id}");
        let mut delegate = RmbSpaceChipButton::new(id);
        let Some(chip) =
            label_button_create(Some(&mut delegate), Some(&CefString::from(name.as_str())))
        else {
            return false;
        };
        let tip = format!("{name}: isolated cookies, storage and cache");
        chip.set_tooltip_text(Some(&CefString::from(tip.as_str())));
        let context = create_space_context(&ui.profile_dir, id);
        ui.spaces.push(SpaceState {
            id,
            chip,
            tabs: Vec::new(),
            active_id: None,
            context,
        });
        rebuild_space_bar(ui);
        ui.active_space = ui.spaces.len() - 1;
        rebuild_tab_bar(ui);
        update_tab_styles(ui);
        true
    });
    dbg_ui!("[rmb-space] add space created={created}");
    if created {
        open_new_tab("about:blank");
    }
}

struct RemovePlan {
    // Keep the view handle alive until the browser close has been initiated.
    _browser_view: BrowserView,
    browser: Option<Browser>,
    next_active: Option<u64>,
    next_space: Option<u64>,
    window: Option<Window>,
    all_empty: bool,
}

fn remove_tab(id: u64) -> Option<RemovePlan> {
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        let si = ui.active_space;
        let ti = ui.tab_index_of(id)?;
        let was_active = ui
            .active_space_ref()
            .map(|s| s.active_id == Some(id))
            .unwrap_or(false);
        let tab = {
            let space = ui.active_space_mut()?;
            space.tabs.remove(ti)
        };
        let browser = tab.browser_view.browser();
        let window = tab.browser_view.window();

        {
            let mut pv = View::from(&tab.tab_panel);
            ui.tab_bar.remove_child_view(Some(&mut pv));
        }
        if was_active || ui.shown_tab == Some(id) {
            let mut bv = View::from(&tab.browser_view);
            ui.content.remove_child_view(Some(&mut bv));
            if ui.shown_tab == Some(id) {
                ui.shown_tab = None;
            }
        }
        let (next_active, next_space, all_empty) = {
            let len = ui.active_space_ref().map(|s| s.tabs.len()).unwrap_or(0);
            let next_active = if was_active && len > 0 {
                match ui.active_space_ref() {
                    Some(space) => Some(space.tabs[ti.min(len - 1)].id),
                    None => None,
                }
            } else {
                None
            };
            let next_space = if len == 0 {
                ui.spaces
                    .iter()
                    .enumerate()
                    .find(|(i, s)| *i != si && s.active_id.is_some() && !s.tabs.is_empty())
                    .map(|(_, s)| s.id)
            } else {
                None
            };
            let all_empty = ui.spaces.iter().all(|s| s.tabs.is_empty());
            (next_active, next_space, all_empty)
        };
        if was_active && next_active.is_none() {
            if let Some(space) = ui.active_space_mut() {
                space.active_id = None;
            }
        }
        update_tab_styles(ui);
        Some(RemovePlan {
            _browser_view: tab.browser_view,
            browser,
            next_active,
            next_space,
            window,
            all_empty,
        })
    })
}

fn finish_removed_tab(plan: RemovePlan, close_browser: bool) {
    if close_browser {
        let has_browser = plan.browser.is_some();
        let host = plan.browser.as_ref().and_then(|b| b.host());
        let mut tried = -1;
        let mut forced = -1;
        if let Some(host) = host.as_ref() {
            tried = host.try_close_browser();
            dbg_ui!("[rmb-tab] try_close_browser={tried}");
            if tried == 0 {
                forced = 1;
                host.close_browser(1);
            }
        }
        dbg_ui!("[rmb-tab] finish_removed close={close_browser} has_browser={has_browser} host={} tried={tried} forced={forced}", host.is_some());
    }
    if let Some(next) = plan.next_active {
        activate_tab(next);
    } else if let Some(space_id) = plan.next_space {
        // Active space ran out of tabs but other spaces still have pages: hop to the next one.
        switch_space_now(space_id);
    } else if plan.all_empty {
        if let Some(window) = plan.window.as_ref() {
            if window.is_closed() == 0 {
                window.close();
            }
        }
    } else if let Some(window) = plan.window.as_ref() {
        // Should not happen (empty space + no other tabbed space), but never strand the window.
        dbg_ui!("[rmb-tab] no tabs left anywhere; closing window");
        if window.is_closed() == 0 {
            window.close();
        }
    }
}

wrap_task! {
    struct RmbCloseTabTask {
        tab_id: u64,
    }

    impl Task {
        fn execute(&self) {
            dbg_ui!("[rmb-tab] deferred close task running tab={}", self.tab_id);
            close_tab_now(self.tab_id);
        }
    }
}

wrap_task! {
    struct RmbSwitchSpaceTask {
        space_id: u64,
    }

    impl Task {
        fn execute(&self) {
            dbg_ui!("[rmb-space] deferred switch task running space={}", self.space_id);
            switch_space_now(self.space_id);
        }
    }
}

wrap_task! {
    struct RmbAddSpaceTask {}

    impl Task {
        fn execute(&self) {
            dbg_ui!("[rmb-space] deferred add-space task running");
            add_space_now();
        }
    }
}

fn close_tab(id: u64) {
    // Called from a button/keyboard callback: destroying the view tree that owns the
    // button while its callback is still on the stack crashes CEF, so defer one turn.
    let mut task = RmbCloseTabTask::new(id);
    let ok = post_task(ThreadId::UI, Some(&mut task));
    dbg_ui!("[rmb-tab] schedule close tab={id} post_task={ok}");
}

fn close_tab_now(id: u64) {
    dbg_ui!("[rmb-tab] close_tab_now tab={id}");
    if let Some(plan) = remove_tab(id) {
        finish_removed_tab(plan, true);
    }
}

fn close_active_tab() {
    let active = UI.with(|ui| {
        ui.borrow()
            .as_ref()
            .and_then(|h| h.active_space_ref().and_then(|s| s.active_id))
    });
    if let Some(id) = active {
        close_tab(id);
    }
}

fn cycle_tab(delta: isize) {
    let next = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let space = ui.active_space_ref()?;
        let active_id = space.active_id?;
        let idx = space.tabs.iter().position(|t| t.id == active_id)?;
        let n = space.tabs.len();
        if n == 0 {
            return None;
        }
        let nxt = (idx as isize + delta).rem_euclid(n as isize) as usize;
        Some(space.tabs[nxt].id)
    });
    if let Some(id) = next {
        activate_tab(id);
    }
}

fn switch_space(id: u64) {
    let mut task = RmbSwitchSpaceTask::new(id);
    post_task(ThreadId::UI, Some(&mut task));
}

fn switch_space_index(index: usize) {
    let id = UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|ui| ui.spaces.get(index).map(|s| s.id))
    });
    if let Some(id) = id {
        switch_space(id);
    }
}

fn add_space() {
    let mut task = RmbAddSpaceTask::new();
    post_task(ThreadId::UI, Some(&mut task));
}

fn handle_title_change(browser: &mut Browser, title: &str) -> bool {
    let browser_id = browser.identifier();
    let browser_view = {
        let mut b = browser.clone();
        browser_view_get_for_browser(Some(&mut b))
    };
    let info = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        let (si, ti) = ui.locate(browser_id, browser_view.as_ref())?;
        let active_space = ui.active_space;
        let active_id = ui.spaces[si].active_id;
        let tab = &mut ui.spaces[si].tabs[ti];
        tab.browser_id = Some(browser_id);
        let full = {
            let t = title.trim();
            if t.is_empty() || (tab.url == "about:blank" && t == "about:blank") {
                title_from_url(&tab.url)
            } else {
                t.to_string()
            }
        };
        tab.title = full.clone();
        let short = truncate_label(&full, 22);
        tab.title_button.set_text(Some(&CefString::from(short.as_str())));
        tab.title_button.set_tooltip_text(Some(&CefString::from(full.as_str())));
        let is_active = si == active_space && active_id == Some(tab.id);
        let window = if is_active { tab.browser_view.window() } else { None };
        window.map(|w| (full, w))
    });
    if let Some((full, window)) = info {
        window.set_title(Some(&CefString::from(full.as_str())));
    }
    true
}

fn handle_address_change(browser: &mut Browser, url: &str) {
    let browser_id = browser.identifier();
    let browser_view = {
        let mut b = browser.clone();
        browser_view_get_for_browser(Some(&mut b))
    };
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        let Some((si, ti)) = ui.locate(browser_id, browser_view.as_ref()) else {
            return;
        };
        let active_space = ui.active_space;
        let active_id = ui.spaces[si].active_id;
        let tab = &mut ui.spaces[si].tabs[ti];
        tab.browser_id = Some(browser_id);
        tab.url = url.to_string();
        let is_active = si == active_space && active_id == Some(tab.id);
        if is_active {
            ui.address
                .set_text(Some(&CefString::from(visible_url(url))));
            update_star(ui);
        }
        if debug_ui() {
            let fmt = |r: Rect| format!("({},{},{}x{})", r.x, r.y, r.width, r.height);
            dbg_ui!(
                "[rmb-geom] space_bar={} tab_bar={} content={} children={}",
                fmt(ui.space_bar.bounds()),
                fmt(ui.tab_bar.bounds()),
                fmt(ui.content.bounds()),
                ui.tab_bar.child_view_count()
            );
            for i in 0..ui.tab_bar.child_view_count() {
                if let Some(v) = ui.tab_bar.child_view_at(i as i32) {
                    dbg_ui!("[rmb-geom] child {i} {}", fmt(v.bounds()));
                }
            }
            if let Some(t) = ui.active_tab() {
                dbg_ui!(
                    "[rmb-geom] shown={:?} browser_view={} content_children={}",
                    ui.shown_tab,
                    fmt(View::from(&t.browser_view).bounds()),
                    ui.content.child_view_count()
                );
            }
            if let Some(space) = ui.spaces.get(active_space) {
                for t in &space.tabs {
                    dbg_ui!(
                        "[rmb-geom] tab {} panel={} title={} close={}",
                        t.id,
                        fmt(t.tab_panel.bounds()),
                        fmt(t.title_button.bounds()),
                        fmt(t.close_button.bounds())
                    );
                }
            }
            log_main_hits_for(ui);
        }
    });
}

// ---------------------------------------------------------------- toolbar / tab delegates

wrap_button_delegate! {
    struct RmbBackButton {}
    impl ViewDelegate {}
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            if let Some(browser) = main_browser() {
                if browser.can_go_back() != 0 {
                    browser.go_back();
                }
            }
        }
    }
}

wrap_button_delegate! {
    struct RmbForwardButton {}
    impl ViewDelegate {}
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            if let Some(browser) = main_browser() {
                if browser.can_go_forward() != 0 {
                    browser.go_forward();
                }
            }
        }
    }
}

wrap_button_delegate! {
    struct RmbReloadButton {}
    impl ViewDelegate {}
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            if let Some(browser) = main_browser() {
                browser.reload();
            }
        }
    }
}

wrap_button_delegate! {
    struct RmbNewTabButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 28, height: 28 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            open_new_tab("about:blank");
        }
    }
}

wrap_button_delegate! {
    struct RmbSpaceChipButton {
        space_id: u64,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 80, height: 24 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            switch_space(self.space_id);
        }
    }
}

wrap_button_delegate! {
    struct RmbNewSpaceButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 28, height: 24 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            add_space();
        }
    }
}

wrap_button_delegate! {
    struct RmbTabTitleButton {
        tab_id: u64,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 160, height: 28 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            activate_tab(self.tab_id);
        }
    }
}

wrap_button_delegate! {
    struct RmbTabCloseButton {
        tab_id: u64,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 24, height: 28 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            dbg_ui!("[rmb-tab] close button pressed tab={}", self.tab_id);
            close_tab(self.tab_id);
        }
    }
}

wrap_textfield_delegate! {
    struct RmbAddressDelegate {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 600, height: 32 }
        }
    }
    impl TextfieldDelegate {
        fn on_key_event(
            &self,
            textfield: Option<&mut Textfield>,
            event: Option<&KeyEvent>,
        ) -> i32 {
            let (Some(tf), Some(ev)) = (textfield, event) else {
                return 0;
            };
            if std::env::var_os("RMB_DEBUG_KEYS").is_some() {
                eprintln!(
                    "[rmb-shell] address key type={:?} vk={}",
                    ev.type_, ev.windows_key_code
                );
            }
            // Enter may arrive as RAWKEYDOWN and/or KEYDOWN depending on platform routing.
            if ev.type_ != KeyEventType::KEYDOWN && ev.type_ != KeyEventType::RAWKEYDOWN {
                return 0;
            }
            match ev.windows_key_code {
                13 => {
                    // VK_RETURN: navigate to what was typed.
                    let text = CefString::from(&tf.text()).to_string();
                    navigate_to(&text);
                    1
                }
                27 => {
                    // VK_ESCAPE: restore the current page URL in the address bar.
                    if let Some(browser) = main_browser() {
                        if let Some(frame) = browser.main_frame() {
                            let current = CefString::from(&frame.url()).to_string();
                            tf.set_text(Some(&CefString::from(visible_url(&current))));
                        }
                    }
                    1
                }
                _ => 0,
            }
        }
    }
}

// ---------------------------------------------------------------- password vault

struct VaultData {
    entries: Vec<vault::Credential>,
    key: [u8; 32],
    profile_dir: PathBuf,
}

struct VaultUi {
    window: Option<Window>,
    filter: Textfield,
    new_button: LabelButton,
    list: Panel,
    site: Textfield,
    username: Textfield,
    password: Textfield,
    save_button: LabelButton,
    new_form_button: LabelButton,
    delete_button: LabelButton,
    status: LabelButton,
    selected: Option<usize>,
}

thread_local! {
    static VAULT_UI: RefCell<Option<VaultUi>> = const { RefCell::new(None) };
    static VAULT_DATA: RefCell<Option<VaultData>> = const { RefCell::new(None) };
}

/// Load the vault from the profile directory (DPAPI-wrapped key -> silent unlock). The data
/// stays in memory for the lifetime of the process so autofill and the vault window share it.
fn ensure_vault_data() -> bool {
    if VAULT_DATA.with(|d| d.borrow().is_some()) {
        return true;
    }
    let Some(dir) = UI.with(|ui| ui.borrow().as_ref().map(|h| h.profile_dir.clone())) else {
        return false;
    };
    let Some(key) = vault::load_or_create_key(&dir) else {
        dbg_ui!("[rmb-vault] failed to load/create vault key in {}", dir.display());
        return false;
    };
    let entries = vault::load(&dir, &key);
    dbg_ui!("[rmb-vault] unlocked {} entries from {}", entries.len(), dir.display());
    VAULT_DATA.with(|d| {
        *d.borrow_mut() = Some(VaultData {
            entries,
            key,
            profile_dir: dir,
        });
    });
    true
}

fn persist_vault() -> bool {
    VAULT_DATA.with(|d| {
        let b = d.borrow();
        let Some(v) = b.as_ref() else {
            return false;
        };
        vault::save(&v.profile_dir, &v.key, &v.entries)
    })
}

fn vault_entry(idx: usize) -> Option<vault::Credential> {
    VAULT_DATA.with(|d| {
        d.borrow()
            .as_ref()
            .and_then(|v| v.entries.get(idx).cloned())
    })
}

fn set_vault_status(text: &str) {
    VAULT_UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            ui.status.set_text(Some(&CefString::from(text)));
        }
    });
}

fn logins_label(n: usize) -> String {
    if n == 1 {
        "1 login".to_string()
    } else {
        format!("{n} logins")
    }
}

fn make_vault_row(idx: usize, title: &str) -> Option<Panel> {
    let mut title_delegate = RmbVaultRowButton::new(idx);
    let title_button =
        label_button_create(Some(&mut title_delegate), Some(&CefString::from(title)))?;
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        title_button.set_text_color(state, COLOR_TEXT_ACTIVE);
    }
    let mut fill_delegate = RmbVaultFillButton::new(idx);
    let fill_button =
        label_button_create(Some(&mut fill_delegate), Some(&CefString::from("Fill")))?;
    fill_button.set_tooltip_text(Some(&CefString::from(
        "Fill this login into the active tab",
    )));
    let mut del_delegate = RmbVaultDeleteButton::new(idx);
    let del_button =
        label_button_create(Some(&mut del_delegate), Some(&CefString::from("Del")))?;
    del_button.set_tooltip_text(Some(&CefString::from("Delete this login")));

    let row = panel_create(None)?;
    row.set_background_color(0xFF_FFFF_FF);
    row.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 4,
        inside_border_horizontal_spacing: 4,
        inside_border_vertical_spacing: 2,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut tv = View::from(&title_button);
    row.add_child_view(Some(&mut tv));
    let mut fv = View::from(&fill_button);
    row.add_child_view(Some(&mut fv));
    let mut dv = View::from(&del_button);
    row.add_child_view(Some(&mut dv));
    Some(row)
}

/// Rebuild the credential list for the current filter text.
fn vault_refresh_list() {
    VAULT_UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        clear_children(&ui.list);
        let filter_text = CefString::from(&ui.filter.text()).to_string();
        let filter = filter_text.trim().to_ascii_lowercase();
        let entries = VAULT_DATA.with(|d| {
            d.borrow()
                .as_ref()
                .map(|v| v.entries.clone())
                .unwrap_or_default()
        });
        let total = entries.len();
        let mut shown = 0usize;
        for (idx, c) in entries.iter().enumerate() {
            let hay = format!("{} {} {} {}", c.site, c.url, c.username, c.note).to_ascii_lowercase();
            if !filter.is_empty() && !hay.contains(&filter) {
                continue;
            }
            // Keep rows inside the list panel's fixed area (10 rows * 30px = 300px < 349px).
            if shown >= 10 {
                break;
            }
            let title = format!("{} — {}", c.site, c.username);
            let short = truncate_label(&title, 34);
            if let Some(row) = make_vault_row(idx, &short) {
                let mut v = View::from(&row);
                ui.list.add_child_view(Some(&mut v));
                shown += 1;
            }
        }
        dbg_ui!("[rmb-vault] refresh filter={filter:?} shown={shown} total={total}");
        let status = if !filter.is_empty() {
            format!("{shown} of {} match", logins_label(total))
        } else if total > shown {
            format!("{shown} of {} shown — type to filter", logins_label(total))
        } else {
            format!("{} saved", logins_label(total))
        };
        ui.status.set_text(Some(&CefString::from(status.as_str())));
        if let Some(w) = ui.window.as_ref() {
            w.set_title(Some(&CefString::from(
                format!("RMB Vault — {}", logins_label(total)).as_str(),
            )));
        }
    });
    schedule_vault_hit_log();
}

fn schedule_vault_refresh() {
    let mut task = RmbVaultRefreshTask::new();
    post_task(ThreadId::UI, Some(&mut task));
}

wrap_task! {
    struct RmbVaultRefreshTask {}

    impl Task {
        fn execute(&self) {
            vault_refresh_list();
        }
    }
}

fn vault_select(idx: usize) {
    let Some(c) = vault_entry(idx) else {
        return;
    };
    VAULT_UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        ui.selected = Some(idx);
        ui.site.set_text(Some(&CefString::from(c.site.as_str())));
        ui.username.set_text(Some(&CefString::from(c.username.as_str())));
        ui.password.set_text(Some(&CefString::from(c.password.as_str())));
        let msg = format!("Editing {} — click Save to update, New to add another.", c.site);
        ui.status.set_text(Some(&CefString::from(msg.as_str())));
    });
    dbg_ui!("[rmb-vault] select idx={idx}");
}

fn vault_fill(idx: usize) {
    let Some(c) = vault_entry(idx) else {
        return;
    };
    let Some(browser) = main_browser() else {
        set_vault_status("No active tab to fill.");
        return;
    };
    let Some(frame) = browser.main_frame() else {
        set_vault_status("Active tab has no frame yet.");
        return;
    };
    let script = vault::autofill_script(&c.username, &c.password);
    frame.execute_java_script(Some(&CefString::from(script.as_str())), None, 0);
    dbg_ui!("[rmb-vault] fill idx={idx} site={}", c.site);
    set_vault_status(&format!("Filled {} into the active tab.", c.site));
}

fn vault_clear_form(ui: &mut VaultUi) {
    ui.selected = None;
    ui.site.set_text(Some(&CefString::from("")));
    ui.username.set_text(Some(&CefString::from("")));
    ui.password.set_text(Some(&CefString::from("")));
}

fn vault_delete_idx(idx: usize) {
    let removed = VAULT_DATA.with(|d| {
        let mut borrow = d.borrow_mut();
        let Some(v) = borrow.as_mut() else {
            return false;
        };
        if idx < v.entries.len() {
            v.entries.remove(idx);
            true
        } else {
            false
        }
    });
    if !removed {
        return;
    }
    persist_vault();
    VAULT_UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if let Some(ui) = borrow.as_mut() {
            if ui.selected == Some(idx) {
                vault_clear_form(ui);
            } else if let Some(sel) = ui.selected {
                if sel > idx {
                    ui.selected = Some(sel - 1);
                }
            }
        }
    });
    dbg_ui!("[rmb-vault] deleted idx={idx}");
    schedule_vault_refresh();
}

fn vault_save_form() {
    let Some((site, username, password, selected)) = VAULT_UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        Some((
            CefString::from(&ui.site.text()).to_string().trim().to_string(),
            CefString::from(&ui.username.text()).to_string().trim().to_string(),
            CefString::from(&ui.password.text()).to_string(),
            ui.selected,
        ))
    }) else {
        return;
    };
    if site.is_empty() {
        set_vault_status("Site is required (a domain like example.com or https://example.com).");
        return;
    }
    if password.is_empty() {
        set_vault_status("Password is required.");
        return;
    }
    let url = if site.starts_with("http://") || site.starts_with("https://") {
        site.clone()
    } else if site.contains('.') && !site.contains(' ') && !site.contains('/') {
        format!("https://{site}")
    } else {
        String::new()
    };
    let cred = vault::Credential {
        site: site.clone(),
        url,
        username: username.clone(),
        password,
        note: String::new(),
    };
    let saved_idx = VAULT_DATA.with(|d| {
        let mut borrow = d.borrow_mut();
        let v = borrow.as_mut()?;
        if let Some(i) = selected {
            if i < v.entries.len() {
                v.entries[i] = cred;
                return Some(i);
            }
        }
        if let Some(i) = v
            .entries
            .iter()
            .position(|e| e.site.eq_ignore_ascii_case(&cred.site) && e.username == cred.username)
        {
            v.entries[i] = cred;
            return Some(i);
        }
        v.entries.push(cred);
        Some(v.entries.len() - 1)
    });
    let Some(idx) = saved_idx else {
        set_vault_status("Vault is not loaded.");
        return;
    };
    let ok = persist_vault();
    VAULT_UI.with(|cell| {
        if let Some(ui) = cell.borrow_mut().as_mut() {
            ui.selected = Some(idx);
        }
    });
    vault_refresh_list();
    let count = VAULT_DATA.with(|d| d.borrow().as_ref().map(|v| v.entries.len()).unwrap_or(0));
    let msg = if ok {
        format!("Saved {site} ({}).", logins_label(count))
    } else {
        "Failed to write vault.json!".to_string()
    };
    set_vault_status(&msg);
    dbg_ui!("[rmb-vault] save idx={idx} ok={ok} count={count}");
}

fn vault_new_form() {
    VAULT_UI.with(|cell| {
        if let Some(ui) = cell.borrow_mut().as_mut() {
            vault_clear_form(ui);
            ui.status
                .set_text(Some(&CefString::from("New login — fill in Site, Username, Password and click Save.")));
            ui.site.request_focus();
        }
    });
}

fn vault_delete_selected() {
    let selected = VAULT_UI.with(|cell| cell.borrow().as_ref().and_then(|ui| ui.selected));
    match selected {
        Some(idx) => vault_delete_idx(idx),
        None => set_vault_status("Select a row first, or use Del on a row."),
    }
}

fn make_form_row(label: &str, field: &Textfield) -> Panel {
    let mut label_delegate = RmbNoopLabelButton::new();
    let label_button = label_button_create(
        Some(&mut label_delegate),
        Some(&CefString::from(label)),
    )
    .expect("vault form label");
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        label_button.set_text_color(state, COLOR_TEXT_ACTIVE);
    }
    let row = panel_create(None).expect("vault form row");
    let layout = row
        .set_to_box_layout(Some(&BoxLayoutSettings {
            horizontal: 1,
            between_child_spacing: 6,
            inside_border_horizontal_spacing: 0,
            inside_border_vertical_spacing: 2,
            cross_axis_alignment: AxisAlignment::CENTER,
            default_flex: 0,
            ..Default::default()
        }))
        .expect("vault form row layout");
    let mut lv = View::from(&label_button);
    row.add_child_view(Some(&mut lv));
    let mut fv = View::from(field);
    row.add_child_view(Some(&mut fv));
    layout.set_flex_for_view(Some(&mut fv), 1);
    row
}

fn open_vault_window() {
    let existing = VAULT_UI.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if let Some(win) = existing {
        win.show();
        return;
    }
    if !ensure_vault_data() {
        return;
    }

    let mut filter_delegate = RmbVaultFilterDelegate::new();
    let filter = textfield_create(Some(&mut filter_delegate)).expect("vault filter");
    filter.set_placeholder_text(Some(&CefString::from("Filter by site or username")));

    let mut new_delegate = RmbVaultNewButton::new();
    let new_button = label_button_create(Some(&mut new_delegate), Some(&CefString::from("New")))
        .expect("vault new button");
    new_button.set_tooltip_text(Some(&CefString::from("Add a new login")));

    let list = panel_create(None).expect("vault list panel");
    list.set_background_color(0xFF_F1F3_F4);
    list.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        between_child_spacing: 2,
        inside_border_horizontal_spacing: 2,
        inside_border_vertical_spacing: 2,
        cross_axis_alignment: AxisAlignment::STRETCH,
        default_flex: 0,
        ..Default::default()
    }))
    .expect("vault list layout");

    let site = textfield_create(Some(&mut RmbVaultFieldDelegate::new())).expect("vault site");
    site.set_placeholder_text(Some(&CefString::from("example.com or https://example.com")));
    let username = textfield_create(Some(&mut RmbVaultFieldDelegate::new())).expect("vault user");
    username.set_placeholder_text(Some(&CefString::from("Username / e-mail")));
    let password = textfield_create(Some(&mut RmbVaultFieldDelegate::new())).expect("vault pass");
    password.set_placeholder_text(Some(&CefString::from("Password")));
    password.set_password_input(1);

    let mut save_delegate = RmbVaultSaveButton::new();
    let save_button = label_button_create(Some(&mut save_delegate), Some(&CefString::from("Save")))
        .expect("vault save button");
    save_button.set_tooltip_text(Some(&CefString::from("Save the form (adds or updates)")));
    let mut new_form_delegate = RmbVaultNewButton::new();
    let new_form_button =
        label_button_create(Some(&mut new_form_delegate), Some(&CefString::from("New")))
            .expect("vault new form button");
    let mut del_delegate = RmbVaultDeleteSelectedButton::new();
    let delete_button =
        label_button_create(Some(&mut del_delegate), Some(&CefString::from("Delete selected")))
            .expect("vault delete button");

    let mut status_delegate = RmbNoopLabelButton::new();
    let status = label_button_create(Some(&mut status_delegate), Some(&CefString::from("")))
        .expect("vault status label");
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        status.set_text_color(state, COLOR_TEXT_INACTIVE);
    }

    // header row: filter + New
    let header = panel_create(None).expect("vault header");
    let header_layout = header
        .set_to_box_layout(Some(&BoxLayoutSettings {
            horizontal: 1,
            between_child_spacing: 6,
            inside_border_horizontal_spacing: 0,
            inside_border_vertical_spacing: 0,
            cross_axis_alignment: AxisAlignment::CENTER,
            default_flex: 0,
            ..Default::default()
        }))
        .expect("vault header layout");
    let mut filter_view = View::from(&filter);
    header.add_child_view(Some(&mut filter_view));
    header_layout.set_flex_for_view(Some(&mut filter_view), 1);
    let mut new_view = View::from(&new_button);
    header.add_child_view(Some(&mut new_view));

    // form rows
    let site_row = make_form_row("Site", &site);
    let user_row = make_form_row("Username", &username);
    let pass_row = make_form_row("Password", &password);

    // action row
    let actions = panel_create(None).expect("vault actions");
    actions
        .set_to_box_layout(Some(&BoxLayoutSettings {
            horizontal: 1,
            between_child_spacing: 6,
            inside_border_horizontal_spacing: 0,
            inside_border_vertical_spacing: 0,
            cross_axis_alignment: AxisAlignment::CENTER,
            default_flex: 0,
            ..Default::default()
        }))
        .expect("vault actions layout");
    for button in [&save_button, &new_form_button, &delete_button] {
        let mut v = View::from(button);
        actions.add_child_view(Some(&mut v));
    }

    let root = panel_create(None).expect("vault root");
    let root_layout = root
        .set_to_box_layout(Some(&BoxLayoutSettings {
            horizontal: 0,
            cross_axis_alignment: AxisAlignment::STRETCH,
            between_child_spacing: 6,
            inside_border_horizontal_spacing: 10,
            inside_border_vertical_spacing: 10,
            default_flex: 0,
            ..Default::default()
        }))
        .expect("vault root layout");
    let mut header_view = View::from(&header);
    root.add_child_view(Some(&mut header_view));
    let mut list_view = View::from(&list);
    root.add_child_view(Some(&mut list_view));
    root_layout.set_flex_for_view(Some(&mut list_view), 1);
    for row in [&site_row, &user_row, &pass_row, &actions] {
        let mut v = View::from(row);
        root.add_child_view(Some(&mut v));
    }
    let mut status_view = View::from(&status);
    root.add_child_view(Some(&mut status_view));

    VAULT_UI.with(|cell| {
        *cell.borrow_mut() = Some(VaultUi {
            window: None,
            filter: filter.clone(),
            new_button: new_button.clone(),
            list: list.clone(),
            site: site.clone(),
            username: username.clone(),
            password: password.clone(),
            save_button: save_button.clone(),
            new_form_button: new_form_button.clone(),
            delete_button: delete_button.clone(),
            status: status.clone(),
            selected: None,
        });
    });

    let mut delegate = RmbVaultWindowDelegate::new(RefCell::new(Some(root)));
    let win = window_create_top_level(Some(&mut delegate));
    if let Some(w) = win {
        VAULT_UI.with(|cell| {
            if let Some(ui) = cell.borrow_mut().as_mut() {
                ui.window = Some(w);
            }
        });
        vault_refresh_list();
        dbg_ui!("[rmb-vault] window opened");
    }
}

fn close_vault_window() {
    let win = VAULT_UI.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if let Some(w) = win {
        if w.is_closed() == 0 {
            w.close();
        }
    }
}

wrap_task! {
    struct RmbVaultHitTask {}

    impl Task {
        fn execute(&self) {
            log_vault_hits();
        }
    }
}

fn schedule_vault_hit_log() {
    let mut task = RmbVaultHitTask::new();
    match task_runner_get_for_thread(ThreadId::UI) {
        Some(runner) => {
            runner.post_delayed_task(Some(&mut task), 300);
        }
        None => {
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

/// Debug-only geometry dump of the vault window widgets (consumed by UI tests).
fn log_vault_hits() {
    if !debug_ui() {
        return;
    }
    VAULT_UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return;
        };
        let fmt = |r: Rect| format!("({},{},{}x{})", r.x, r.y, r.width, r.height);
        let list = ui.list.bounds();
        dbg_ui!(
            "[rmb-vhit] w={} filter={} new={} site={} user={} pass={} save={} addnew={} delsel={} list={}",
            list.width,
            fmt(ui.filter.bounds()),
            fmt(ui.new_button.bounds()),
            fmt(ui.site.bounds()),
            fmt(ui.username.bounds()),
            fmt(ui.password.bounds()),
            fmt(ui.save_button.bounds()),
            fmt(ui.new_form_button.bounds()),
            fmt(ui.delete_button.bounds()),
            fmt(list.clone())
        );
        dbg_ui!("[rmb-vhit] rows={}", ui.list.child_view_count());
        for i in 0..ui.list.child_view_count().min(2) {
            if let Some(row) = ui.list.child_view_at(i as i32) {
                dbg_ui!("[rmb-vhit] row{i}={}", fmt(row.bounds()));
                if let Some(panel) = row.as_panel() {
                    for j in 0..panel.child_view_count() {
                        if let Some(c) = panel.child_view_at(j as i32) {
                            dbg_ui!("[rmb-vhit] row{i}c{j}={}", fmt(c.bounds()));
                        }
                    }
                }
            }
        }
    });
}

/// Inject the matching login (if any) into a freshly loaded page.
fn autofill_for_url(url: &str, frame: &mut Frame) -> bool {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return false;
    }
    if !ensure_vault_data() {
        return false;
    }
    let cred = VAULT_DATA.with(|d| {
        d.borrow()
            .as_ref()
            .and_then(|v| vault::find_for_url(&v.entries, url).cloned())
    });
    let Some(c) = cred else {
        return false;
    };
    let script = vault::autofill_script(&c.username, &c.password);
    frame.execute_java_script(Some(&CefString::from(script.as_str())), None, 0);
    dbg_ui!("[rmb-vault] autofill {url} -> {}", c.site);
    true
}

wrap_load_handler! {
    struct RmbLoadHandler;

    impl LoadHandler {
        fn on_load_end(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _http_status_code: i32,
        ) {
            let Some(frame) = frame else {
                return;
            };
            if frame.is_main() == 0 {
                return;
            }
            let url = CefString::from(&frame.url()).to_string();
            autofill_for_url(&url, frame);
        }
    }
}

wrap_textfield_delegate! {
    struct RmbVaultFilterDelegate {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 360, height: 30 }
        }
    }
    impl TextfieldDelegate {
        fn on_key_event(
            &self,
            _textfield: Option<&mut Textfield>,
            event: Option<&KeyEvent>,
        ) -> i32 {
            if let Some(ev) = event {
                dbg_ui!("[rmb-vault] filter key {:?} vk={}", ev.type_, ev.windows_key_code);
                let enter_down =
                    ev.type_ == KeyEventType::KEYDOWN && ev.windows_key_code == 13;
                if enter_down || ev.type_ == KeyEventType::KEYUP {
                    schedule_vault_refresh();
                }
            }
            0
        }
    }
}

wrap_textfield_delegate! {
    struct RmbVaultFieldDelegate {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 400, height: 30 }
        }
    }
    impl TextfieldDelegate {}
}

wrap_button_delegate! {
    struct RmbVaultRowButton {
        idx: usize,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 380, height: 28 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            vault_select(self.idx);
        }
    }
}

wrap_button_delegate! {
    struct RmbVaultFillButton {
        idx: usize,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 56, height: 28 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            vault_fill(self.idx);
        }
    }
}

wrap_button_delegate! {
    struct RmbVaultDeleteButton {
        idx: usize,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 44, height: 28 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            vault_delete_idx(self.idx);
        }
    }
}

wrap_button_delegate! {
    struct RmbVaultSaveButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 90, height: 30 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            vault_save_form();
        }
    }
}

wrap_button_delegate! {
    struct RmbVaultNewButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 70, height: 30 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            vault_new_form();
        }
    }
}

wrap_button_delegate! {
    struct RmbVaultDeleteSelectedButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 130, height: 30 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            vault_delete_selected();
        }
    }
}

wrap_button_delegate! {
    struct RmbNoopLabelButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 78, height: 28 }
        }
    }
    impl ButtonDelegate {}
}

wrap_window_delegate! {
    struct RmbVaultWindowDelegate {
        root: RefCell<Option<Panel>>,
    }

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 680, height: 600 }
        }
    }

    impl PanelDelegate {}

    impl WindowDelegate {
        fn on_window_created(&self, window: Option<&mut Window>) {
            let Some(window) = window else {
                return;
            };
            {
                let root = self.root.borrow();
                if let Some(root) = root.as_ref() {
                    let mut view = View::from(root);
                    window.add_child_view(Some(&mut view));
                }
            }
            window.set_title(Some(&CefString::from("RMB Vault")));
            window.show();
            VAULT_UI.with(|cell| {
                if let Some(ui) = cell.borrow().as_ref() {
                    ui.filter.request_focus();
                }
            });
            vault_refresh_list();
        }

        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            VAULT_UI.with(|cell| {
                cell.borrow_mut().take();
            });
            self.root.borrow_mut().take();
            dbg_ui!("[rmb-vault] window destroyed");
        }

        fn can_resize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_maximize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_minimize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_close(&self, _window: Option<&mut Window>) -> i32 {
            1
        }
    }
}

// ---------------------------------------------------------------- window / browser shell

wrap_window_delegate! {
    struct RmbWindowDelegate {
        browser_view: RefCell<Option<BrowserView>>,
        // Root container (tab bar + toolbar + content) for the main window; None for popup windows.
        root: RefCell<Option<Panel>>,
        initial_show_state: ShowState,
    }

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 1280, height: 800 }
        }
    }

    impl PanelDelegate {}

    impl WindowDelegate {
        fn on_window_created(&self, window: Option<&mut Window>) {
            let Some(window) = window else {
                return;
            };
            let is_main = self.root.borrow().is_some();
            if is_main {
                let root = self.root.borrow();
                if let Some(root) = root.as_ref() {
                    let mut view = View::from(root);
                    window.add_child_view(Some(&mut view));
                }
                drop(root);
                init_control_ui(window);
                // Keyboard shortcuts (main window only).
                window.set_accelerator(CMD_NEW_TAB, 0x54, 0, 1, 0, 1); // Ctrl+T
                window.set_accelerator(CMD_CLOSE_TAB, 0x57, 0, 1, 0, 1); // Ctrl+W
                window.set_accelerator(CMD_NEXT_TAB, 0x09, 0, 1, 0, 1); // Ctrl+Tab
                window.set_accelerator(CMD_PREV_TAB, 0x09, 1, 1, 0, 1); // Ctrl+Shift+Tab
                window.set_accelerator(CMD_FOCUS_ADDRESS, 0x4C, 0, 1, 0, 1); // Ctrl+L
                window.set_accelerator(CMD_RELOAD, 0x52, 0, 1, 0, 1); // Ctrl+R
                window.set_accelerator(CMD_BOOKMARK, 0x44, 0, 1, 0, 1); // Ctrl+D
                window.set_accelerator(CMD_NEW_SPACE, 0x4E, 1, 1, 0, 1); // Ctrl+Shift+N
                for digit in 1..=9i32 {
                    window.set_accelerator(CMD_SPACE_BASE + digit, 0x31 + (digit - 1), 0, 1, 0, 1);
                }
            } else {
                // Popup window: plain browser view.
                let browser_view = self.browser_view.borrow();
                if let Some(browser_view) = browser_view.as_ref() {
                    let mut view = View::from(browser_view);
                    window.add_child_view(Some(&mut view));
                }
            }

            if is_main {
                let active = UI.with(|ui| {
                    ui.borrow()
                        .as_ref()
                        .and_then(|h| h.active_tab())
                        .map(|t| (t.browser_view.clone(), t.title.clone()))
                });
                if let Some((view, title)) = active {
                    if !title.is_empty() {
                        window.set_title(Some(&CefString::from(title.as_str())));
                    }
                    View::from(&view).request_focus();
                }
            } else if let Some(browser_view) = self.browser_view.borrow().as_ref() {
                let view = View::from(browser_view);
                view.request_focus();
            }

            if self.initial_show_state != ShowState::HIDDEN {
                window.show();
            }
        }

        // CEF's Rust wrapper defaults these to 0 (false), which leaves the native
        // minimize/maximize buttons disabled and the window unresizable — opt in explicitly.
        fn can_resize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_maximize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn can_minimize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }

        fn on_window_closing(&self, _window: Option<&mut Window>) {
            if self.root.borrow().is_some() {
                // Main window is going away; close the vault window and stop tab bookkeeping
                // before CEF tears browsers down.
                close_vault_window();
                UI.with(|ui| {
                    ui.borrow_mut().take();
                });
            }
        }

        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            let was_main = self.root.borrow().is_some();
            *self.browser_view.borrow_mut() = None;
            *self.root.borrow_mut() = None;
            if was_main {
                UI.with(|ui| {
                    ui.borrow_mut().take();
                });
                quit_message_loop();
            }
        }

        fn can_close(&self, _window: Option<&mut Window>) -> i32 {
            if self.root.borrow().is_some() {
                // Main window: closing it closes every tab.
                return 1;
            }
            let browser_view = self.browser_view.borrow();
            let Some(browser_view) = browser_view.as_ref() else {
                return 1;
            };
            if let Some(browser) = browser_view.browser() {
                if let Some(browser_host) = browser.host() {
                    return browser_host.try_close_browser();
                }
            }
            1
        }

        fn on_accelerator(&self, _window: Option<&mut Window>, command_id: i32) -> i32 {
            if self.root.borrow().is_none() {
                return 0;
            }
            match command_id {
                CMD_NEW_TAB => {
                    open_new_tab("about:blank");
                    1
                }
                CMD_CLOSE_TAB => {
                    close_active_tab();
                    1
                }
                CMD_NEXT_TAB => {
                    cycle_tab(1);
                    1
                }
                CMD_PREV_TAB => {
                    cycle_tab(-1);
                    1
                }
                CMD_FOCUS_ADDRESS => {
                    UI.with(|ui| {
                        if let Some(h) = ui.borrow().as_ref() {
                            h.address.request_focus();
                            h.address.select_all(1);
                        }
                    });
                    1
                }
                CMD_RELOAD => {
                    if let Some(browser) = main_browser() {
                        browser.reload();
                    }
                    1
                }
                CMD_NEW_SPACE => {
                    add_space();
                    1
                }
                CMD_BOOKMARK => {
                    toggle_bookmark_active();
                    1
                }
                id if id > CMD_SPACE_BASE && id <= CMD_SPACE_BASE + 9 => {
                    switch_space_index((id - CMD_SPACE_BASE - 1) as usize);
                    1
                }
                _ => 0,
            }
        }
    }
}

wrap_browser_view_delegate! {
    struct RmbBrowserViewDelegate {}

    impl ViewDelegate {}

    impl BrowserViewDelegate {
        fn browser_runtime_style(&self) -> RuntimeStyle {
            dbg_ui!("[rmb-popup] browser_runtime_style called");
            RuntimeStyle::ALLOY
        }

        fn delegate_for_popup_browser_view(
            &self,
            _browser_view: Option<&mut BrowserView>,
            _settings: Option<&BrowserSettings>,
            _client: Option<&mut Client>,
            _is_devtools: i32,
        ) -> Option<BrowserViewDelegate> {
            dbg_ui!("[rmb-popup] delegate_for_popup_browser_view called");
            // Without this, CEF falls back to its default popup delegate and opens a stock
            // Chromium-style window instead of calling our on_popup_browser_view_created.
            Some(RmbBrowserViewDelegate::new())
        }

        fn on_popup_browser_view_created(
            &self,
            _browser_view: Option<&mut BrowserView>,
            popup_browser_view: Option<&mut BrowserView>,
            is_devtools: i32,
        ) -> i32 {
            dbg_ui!("[rmb-popup] on_popup_browser_view_created called is_devtools={is_devtools}");
            let Some(popup) = popup_browser_view.cloned() else {
                return 0;
            };
            // target=_blank / window.open from a tab opens as a new tab in the tab bar.
            if is_devtools == 0 {
                let url = popup
                    .browser()
                    .and_then(|b| b.main_frame())
                    .map(|f| CefString::from(&f.url()).to_string())
                    .unwrap_or_default();
                if register_new_tab(popup.clone(), &url).is_some() {
                    return 1;
                }
            }
            // DevTools or fallback: separate top-level window.
            let mut window_delegate = RmbWindowDelegate::new(
                RefCell::new(Some(popup)),
                RefCell::new(None),
                ShowState::NORMAL,
            );
            window_create_top_level(Some(&mut window_delegate));
            1
        }

        fn on_browser_destroyed(
            &self,
            browser_view: Option<&mut BrowserView>,
            browser: Option<&mut Browser>,
        ) {
            let Some(browser) = browser else {
                return;
            };
            let browser_id = browser.identifier();
            let bv = browser_view.cloned();
            // Only tabs registered in the main window are cleaned up here; popups are ignored.
            let removed = remove_tab_by_browser(browser_id, bv.as_ref());
            if let Some(plan) = removed {
                finish_removed_tab(plan, false);
            }
        }
    }
}

fn remove_tab_by_browser(browser_id: i32, browser_view: Option<&BrowserView>) -> Option<RemovePlan> {
    let id = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let (si, ti) = ui.locate(browser_id, browser_view)?;
        Some(ui.spaces[si].tabs[ti].id)
    })?;
    remove_tab(id)
}

wrap_task! {
    struct RmbExternalCloseTask {
        browser_id: i32,
    }

    impl Task {
        fn execute(&self) {
            dbg_ui!("[rmb-tab] external close task browser={}", self.browser_id);
            if let Some(plan) = remove_tab_by_browser(self.browser_id, None) {
                finish_removed_tab(plan, true);
            }
        }
    }
}

wrap_display_handler! {
    struct RmbDisplayHandler;

    impl DisplayHandler {
        fn on_title_change(&self, browser: Option<&mut Browser>, title: Option<&CefString>) {
            let (Some(browser), Some(title)) = (browser, title) else {
                return;
            };
            handle_title_change(browser, &title.to_string());
        }

        fn on_address_change(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            url: Option<&CefString>,
        ) {
            let (Some(browser), Some(frame), Some(url)) = (browser, frame, url) else {
                return;
            };
            if frame.is_main() == 0 {
                return;
            }
            handle_address_change(browser, &url.to_string());
        }
    }
}

wrap_life_span_handler! {
    struct RmbLifeSpanHandler;

    impl LifeSpanHandler {
        fn do_close(&self, browser: Option<&mut Browser>) -> i32 {
            // Allowing every close lets TryCloseBrowser()/CloseBrowser() finish on the CEF side;
            // the owning window or BrowserView reference is torn down by the shell.
            if let Some(browser) = browser {
                let id = browser.identifier();
                // Tabs closed from outside the shell UI (CDP Target.closeTarget / Page.close /
                // window.close) reach DoClose without going through the close button, so tear
                // their BrowserView down on a later turn to let CEF finish closing the target.
                // Shell-initiated closes have already removed the tab from UI before closing.
                let known = UI.with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .map(|ui| ui.locate(id, None).is_some())
                        .unwrap_or(false)
                });
                if known {
                    let mut task = RmbExternalCloseTask::new(id);
                    let ok = post_task(ThreadId::UI, Some(&mut task));
                    dbg_ui!("[rmb-tab] schedule external close browser={id} post_task={ok}");
                }
            }
            1
        }

        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: i32,
            _target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: i32,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut i32>,
        ) -> i32 {
            dbg_ui!("[rmb-popup] on_before_popup called");
            0
        }
    }
}

/// Keep in sync with `default_download_dir()` in ../../src/browser.rs: both sides must resolve
/// the same folder so MCP `browser_downloads` can find files saved by the shell.
fn downloads_dir() -> PathBuf {
    if let Ok(d) = std::env::var("RMB_DOWNLOAD_DIR") {
        let d = d.trim();
        if !d.is_empty() {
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

fn safe_download_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches(['.', ' ']).to_string();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "download".to_string()
    } else {
        trimmed
    }
}

wrap_download_handler! {
    struct RmbDownloadHandler;

    impl DownloadHandler {
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            _url: Option<&CefString>,
            _request_method: Option<&CefString>,
        ) -> i32 {
            1
        }

        fn on_before_download(
            &self,
            _browser: Option<&mut Browser>,
            _download_item: Option<&mut DownloadItem>,
            suggested_name: Option<&CefString>,
            callback: Option<&mut BeforeDownloadCallback>,
        ) -> i32 {
            let Some(callback) = callback else {
                return 0;
            };
            let suggested = suggested_name
                .map(|s| s.to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "download".to_string());
            let dir = downloads_dir();
            let _ = std::fs::create_dir_all(&dir);
            let path = dir.join(safe_download_name(&suggested));
            dbg_ui!(
                "[rmb-download] before name={suggested} path={}",
                path.display()
            );
            // Chromium's download target handling expects native separators on Windows.
            let path_string = normalized_dir(&path);
            callback.cont(Some(&CefString::from(path_string.as_str())), 0);
            1
        }

        fn on_download_updated(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            _callback: Option<&mut DownloadItemCallback>,
        ) {
            if !debug_ui() {
                return;
            }
            let Some(item) = download_item else {
                return;
            };
            let path = CefString::from(&item.full_path()).to_string();
            dbg_ui!(
                "[rmb-download] updated path={path} received={} total={} percent={} complete={} canceled={}",
                item.received_bytes(),
                item.total_bytes(),
                item.percent_complete(),
                item.is_complete(),
                item.is_canceled()
            );
        }
    }
}

wrap_client! {
    struct RmbClient;

    impl Client {
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(RmbDisplayHandler::new())
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(RmbLoadHandler::new())
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(RmbLifeSpanHandler::new())
        }

        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(RmbDownloadHandler::new())
        }
    }
}

wrap_browser_process_handler! {
    struct RmbBrowserProcessHandler;

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            debug_assert_ne!(currently_on(ThreadId::UI), 0);

            let command_line = command_line_get_global().expect("Failed to get command line");
            let start_url = {
                let u = arg_value(&command_line, "url");
                if u.is_empty() { DEFAULT_URL.to_string() } else { u }
            };

            // --- toolbar widgets: back / forward / reload + address bar ---
            let mut back_delegate = RmbBackButton::new();
            let back = label_button_create(
                Some(&mut back_delegate),
                Some(&CefString::from("←")),
            )
            .expect("create back button");
            back.set_tooltip_text(Some(&CefString::from("Back")));

            let mut forward_delegate = RmbForwardButton::new();
            let forward = label_button_create(
                Some(&mut forward_delegate),
                Some(&CefString::from("→")),
            )
            .expect("create forward button");
            forward.set_tooltip_text(Some(&CefString::from("Forward")));

            let mut reload_delegate = RmbReloadButton::new();
            let reload = label_button_create(
                Some(&mut reload_delegate),
                Some(&CefString::from("↻")),
            )
            .expect("create reload button");
            reload.set_tooltip_text(Some(&CefString::from("Reload")));

            let mut address_delegate = RmbAddressDelegate::new();
            let address =
                textfield_create(Some(&mut address_delegate)).expect("create address bar");
            address.set_placeholder_text(Some(&CefString::from("Search or enter address")));

            let mut star_delegate = RmbBookmarkStarButton::new();
            let star_button =
                label_button_create(Some(&mut star_delegate), Some(&CefString::from("☆")))
                    .expect("create bookmark star");
            star_button.set_tooltip_text(Some(&CefString::from("Bookmark this page (Ctrl+D)")));

            let mut key_delegate = RmbVaultOpenButton::new();
            let key_button =
                label_button_create(Some(&mut key_delegate), Some(&CefString::from("🔑")))
                    .expect("create password vault button");
            key_button.set_tooltip_text(Some(&CefString::from("Password vault")));

            let toolbar = panel_create(None).expect("create toolbar panel");
            toolbar.set_background_color(COLOR_TOOLBAR);
            let toolbar_layout = toolbar
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 1,
                    between_child_spacing: 4,
                    inside_border_horizontal_spacing: 8,
                    inside_border_vertical_spacing: 6,
                    cross_axis_alignment: AxisAlignment::CENTER,
                    default_flex: 0,
                    ..Default::default()
                }))
                .expect("toolbar box layout");
            for button in [&back, &forward, &reload] {
                let mut v = View::from(button);
                toolbar.add_child_view(Some(&mut v));
            }
            let mut address_view = View::from(&address);
            toolbar.add_child_view(Some(&mut address_view));
            toolbar_layout.set_flex_for_view(Some(&mut address_view), 1);
            let mut star_view = View::from(&star_button);
            toolbar.add_child_view(Some(&mut star_view));
            let mut key_view = View::from(&key_button);
            toolbar.add_child_view(Some(&mut key_view));

            let profile_dir = {
                let exe_dir = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                    .unwrap_or_else(|| PathBuf::from("."));
                std::env::var("RMB_USER_DATA_DIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| exe_dir.join("rmb-shell-data"))
            };

            // --- space bar: one chip per isolated Space + "+" ---
            let space_bar = panel_create(None).expect("create space bar panel");
            space_bar.set_background_color(COLOR_SPACE_BAR);
            space_bar
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 1,
                    between_child_spacing: 2,
                    inside_border_horizontal_spacing: 6,
                    inside_border_vertical_spacing: 3,
                    cross_axis_alignment: AxisAlignment::CENTER,
                    default_flex: 0,
                    ..Default::default()
                }))
                .expect("space bar box layout");
            let mut new_space_delegate = RmbNewSpaceButton::new();
            let space_plus_button = label_button_create(
                Some(&mut new_space_delegate),
                Some(&CefString::from("+")),
            )
            .expect("create new space button");
            space_plus_button
                .set_tooltip_text(Some(&CefString::from("New Space (Ctrl+Shift+N)")));

            // First space (Space 1) with its own isolated request context.
            let mut first_chip_delegate = RmbSpaceChipButton::new(1);
            let first_chip = label_button_create(
                Some(&mut first_chip_delegate),
                Some(&CefString::from("Space 1")),
            )
            .expect("create space chip");
            first_chip.set_tooltip_text(Some(&CefString::from(
                "Space 1: isolated cookies, storage and cache",
            )));
            let first_context = create_space_context(&profile_dir, 1);

            // --- tab bar ---
            let tab_bar = panel_create(None).expect("create tab bar panel");
            tab_bar.set_background_color(COLOR_TAB_BAR);
            tab_bar
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 1,
                    between_child_spacing: 2,
                    inside_border_horizontal_spacing: 6,
                    inside_border_vertical_spacing: 4,
                    cross_axis_alignment: AxisAlignment::CENTER,
                    default_flex: 0,
                    ..Default::default()
                }))
                .expect("tab bar box layout");
            let mut new_tab_delegate = RmbNewTabButton::new();
            let new_tab_button = label_button_create(
                Some(&mut new_tab_delegate),
                Some(&CefString::from("+")),
            )
            .expect("create new tab button");
            new_tab_button.set_tooltip_text(Some(&CefString::from("New tab (Ctrl+T)")));

            // --- bookmarks bar: one chip per bookmark, hidden while empty ---
            let bookmarks_bar = panel_create(None).expect("create bookmarks bar");
            bookmarks_bar.set_background_color(COLOR_BOOKMARKS_BAR);
            bookmarks_bar
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 1,
                    between_child_spacing: 4,
                    inside_border_horizontal_spacing: 6,
                    inside_border_vertical_spacing: 3,
                    cross_axis_alignment: AxisAlignment::CENTER,
                    default_flex: 0,
                    ..Default::default()
                }))
                .expect("bookmarks bar layout");
            bookmarks_bar.set_visible(0);
            let saved_bookmarks = bookmarks::load(&profile_dir);
            let mut initial_bookmarks = saved_bookmarks.clone();
            if let Some(n) = bookmarks::sync_from_edge(&mut initial_bookmarks) {
                if initial_bookmarks != saved_bookmarks {
                    bookmarks::save(&profile_dir, &initial_bookmarks);
                }
                dbg_ui!(
                    "[rmb-bm] startup edge sync entries={n} total={}",
                    initial_bookmarks.len()
                );
            }

            // --- content host: only the active tab's BrowserView lives here ---
            let content = panel_create(None).expect("create content host");
            let content_layout = content
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 0,
                    cross_axis_alignment: AxisAlignment::STRETCH,
                    default_flex: 1,
                    ..Default::default()
                }))
                .expect("content box layout");

            // Publish handles before the first tab is created.
            UI.with(|cell| {
                *cell.borrow_mut() = Some(UiHandles {
                    space_bar: space_bar.clone(),
                    tab_bar: tab_bar.clone(),
                    content: content.clone(),
                    content_layout,
                    address: address.clone(),
                    star_button: star_button.clone(),
                    key_button: key_button.clone(),
                    bookmarks_bar: bookmarks_bar.clone(),
                    bookmarks: initial_bookmarks,
                    plus_button: new_tab_button.clone(),
                    space_plus_button: space_plus_button.clone(),
                    spaces: vec![SpaceState {
                        id: 1,
                        chip: first_chip.clone(),
                        tabs: Vec::new(),
                        active_id: None,
                        context: first_context,
                    }],
                    active_space: 0,
                    shown_tab: None,
                    next_tab_id: 0,
                    next_space_id: 1,
                    profile_dir,
                });
            });
            UI.with(|cell| {
                let mut borrow = cell.borrow_mut();
                if let Some(ui) = borrow.as_mut() {
                    rebuild_space_bar(ui);
                    rebuild_tab_bar(ui);
                    update_tab_styles(ui);
                }
            });
            rebuild_bookmarks_bar_now();

            // First tab.
            open_new_tab(&start_url);

            // --- root layout: space bar, tab bar, toolbar, content (fills the rest) ---
            let root = panel_create(None).expect("create root panel");
            let root_layout = root
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 0,
                    cross_axis_alignment: AxisAlignment::STRETCH,
                    default_flex: 0,
                    ..Default::default()
                }))
                .expect("root box layout");
            let mut space_bar_view = View::from(&space_bar);
            root.add_child_view(Some(&mut space_bar_view));
            let mut tab_bar_view = View::from(&tab_bar);
            root.add_child_view(Some(&mut tab_bar_view));
            let mut toolbar_view = View::from(&toolbar);
            root.add_child_view(Some(&mut toolbar_view));
            let mut bookmarks_view = View::from(&bookmarks_bar);
            root.add_child_view(Some(&mut bookmarks_view));
            let mut content_view = View::from(&content);
            root.add_child_view(Some(&mut content_view));
            root_layout.set_flex_for_view(Some(&mut content_view), 1);

            let mut window_delegate = RmbWindowDelegate::new(
                RefCell::new(None),
                RefCell::new(Some(root)),
                ShowState::NORMAL,
            );
            window_create_top_level(Some(&mut window_delegate));
        }
    }
}

wrap_app! {
    pub struct RmbApp;

    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(RmbBrowserProcessHandler::new())
        }
    }
}

fn main() {
    // CEF API version must be registered before any other CEF call.
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    let args = args::Args::new();
    let Some(cmd_line) = args.as_cmd_line() else {
        eprintln!("rmb-shell: failed to parse command line");
        std::process::exit(1);
    };

    // Sub-processes spawned by CEF re-enter main; execute_process handles them and tells us
    // whether this is the browser process (ret == -1) or a helper process (ret >= 0).
    let switch = CefString::from("type");
    let is_browser_process = cmd_line.has_switch(Some(&switch)) != 1;
    let ret = execute_process(Some(args.as_main_args()), None::<&mut App>, std::ptr::null_mut());
    if !is_browser_process {
        std::process::exit(if ret >= 0 { 0 } else { 1 });
    }
    assert_eq!(ret, -1, "CEF browser process initialization failed");

    let debug_port = std::env::var("RMB_REMOTE_DEBUG_PORT")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(DEFAULT_DEBUG_PORT);

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let data_dir = std::env::var("RMB_USER_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| exe_dir.join("rmb-shell-data"));
    // The global request context uses `data_dir`; per-Space contexts use direct children of it.
    let cache = CefString::from(normalized_dir(&data_dir).as_str());

    let mut app = RmbApp::new();
    let settings = Settings {
        no_sandbox: 1,
        remote_debugging_port: debug_port,
        cache_path: cache,
        ..Default::default()
    };

    println!(
        "rmb-shell: starting (CDP: http://127.0.0.1:{debug_port}, data: {})",
        data_dir.display()
    );
    assert_eq!(
        initialize(
            Some(args.as_main_args()),
            Some(&settings),
            Some(&mut app),
            std::ptr::null_mut(),
        ),
        1,
        "CEF initialize failed"
    );

    let control_port = std::env::var("RMB_CONTROL_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(DEFAULT_CONTROL_PORT);
    if control_port != 0 {
        start_control_server(control_port);
        start_control_poller();
    }

    run_message_loop();
    // Drop UI-thread CEF handles before shutting CEF down.
    UI.with(|ui| {
        ui.borrow_mut().take();
    });
    shutdown();
}
