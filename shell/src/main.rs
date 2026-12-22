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

// Build as a GUI-subsystem program: no console window is ever created for the browser
// process or any of its CEF helper processes (the "black box" of Chromium log lines).
// `not(test)` keeps the unit-test harness attached to the console so `cargo test` can print.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod backup;
mod backup_ui;
mod bookmarks;
mod history;
mod import;
mod pill;
mod update;
mod vault;

use cef::*;
use std::cell::RefCell;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

#[cfg(windows)]
use windows_sys::Win32::Foundation::POINT;
#[cfg(windows)]
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
#[cfg(windows)]
use windows_sys::Win32::UI::Shell::ShellExecuteW;
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, MessageBoxW, IDYES, MB_ICONINFORMATION, MB_SETFOREGROUND,
    MB_TOPMOST, MB_YESNO,
};

fn debug_ui() -> bool {
    std::env::var_os("RMB_DEBUG_UI").is_some()
}

/// Write one line to stderr without ever panicking: in a GUI-subsystem process stderr may be
/// closed (double-click launch), in which case the write error is simply dropped.
fn log_write(text: &str) {
    let _ = std::io::stderr().write_all(text.as_bytes());
}

#[macro_export]
macro_rules! dbg_ui {
    ($($arg:tt)*) => {
        if debug_ui() {
            log_write(&format!("{}\n", format_args!($($arg)*)));
        }
    };
}

#[macro_export]
macro_rules! rmb_log {
    ($($arg:tt)*) => {
        log_write(&format!("{}\n", format_args!($($arg)*)));
    };
}

const DEFAULT_URL: &str = "https://example.com/";
const DEFAULT_DEBUG_PORT: i32 = 9222;

/// Bumped together with shell/Cargo.toml, shell/rmb.rc and the NSIS installer.
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Where the startup update check looks for the newest manifest (first reachable wins).
/// OEC home hub first (instant on the home network), then the public GitHub mirrors.
const UPDATE_MANIFEST_URLS: [&str; 3] = [
    "http://10.126.126.2/update.json",
    "https://raw.githubusercontent.com/landline909/rust-mcp-browser/main/update.json",
    "https://cdn.jsdelivr.net/gh/landline909/rust-mcp-browser@main/update.json",
];
/// Download guide page (served from `site/` via the OEC portal for now).
/// PLACEHOLDER: replace with the public address once the domain / ICP decision is made;
/// `update.json` may also carry its own `page`, which wins over this constant.
const DOWNLOAD_GUIDE_URL: &str = "http://10.126.126.2/rmb/";
/// `RMB_DOWNLOAD_PAGE` overrides the guide page (testing / self-hosted mirror).
fn download_guide_url(manifest_page: &str) -> String {
    if let Ok(v) = std::env::var("RMB_DOWNLOAD_PAGE") {
        let v = v.trim().to_string();
        if !v.is_empty() {
            return v;
        }
    }
    let page = manifest_page.trim();
    if page.is_empty() {
        DOWNLOAD_GUIDE_URL.to_string()
    } else {
        page.to_string()
    }
}

const COLOR_TOOLBAR: u32 = 0xFF_F1F3_F4;
const COLOR_TAB_BAR: u32 = 0xFF_DADCE0;
const COLOR_TAB_ACTIVE: u32 = 0xFFFF_FFFF;
const COLOR_TAB_INACTIVE: u32 = 0xFF_E8EAED;
const COLOR_TEXT_ACTIVE: u32 = 0xFF_202124;
const COLOR_TEXT_INACTIVE: u32 = 0xFF_5F6368;
const COLOR_BOOKMARKS_BAR: u32 = 0xFF_F8F9FA;
const COLOR_STAR_ON: u32 = 0xFF_E37400;
const COLOR_BOOKMARK_CHIP: u32 = 0xFF_E8F0FE;
// Hover / pressed feedback (ARGB) for the hand-rolled chips and toolbar buttons.
const COLOR_HOVER_NEUTRAL: u32 = 0xFF_DDE1E6;
const COLOR_PRESSED_NEUTRAL: u32 = 0xFF_CBD0D6;
const COLOR_HOVER_BLUE: u32 = 0xFF_D7E3FB;
const COLOR_PRESSED_BLUE: u32 = 0xFF_C2D5F7;
// Left mode button (history/search arrow vs incognito X), drawn on the grey tab bar.
const COLOR_MODE_HOVER: u32 = 0xFF_E8EBEF;
const COLOR_MODE_PRESSED: u32 = 0xFF_CFD4DA;
const COLOR_MODE_OPEN: u32 = 0xFF_D2E3FC;
const COLOR_MODE_OPEN_HOVER: u32 = 0xFF_C3D9FA;
const COLOR_MODE_OPEN_PRESSED: u32 = 0xFF_B1CBF7;
const COLOR_INCOGNITO: u32 = 0xFF_7B3FE4;
const COLOR_INCOGNITO_HOVER: u32 = 0xFF_8E58EC;
const COLOR_INCOGNITO_PRESSED: u32 = 0xFF_6A32C9;

// Window accelerator command ids (main window only).
const CMD_NEW_TAB: i32 = 1001;
const CMD_CLOSE_TAB: i32 = 1002;
const CMD_NEXT_TAB: i32 = 1003;
const CMD_PREV_TAB: i32 = 1004;
const CMD_FOCUS_ADDRESS: i32 = 1005;
const CMD_RELOAD: i32 = 1006;
const CMD_NEW_SPACE: i32 = 1007;
const CMD_BOOKMARK: i32 = 1008;
const CMD_HISTORY: i32 = 1009;
const CMD_SPACE_BASE: i32 = 1100; // Ctrl+1..9 -> CMD_SPACE_BASE + digit

/// Accent colours (ARGB, label, menu text) for Spaces — ego-style coloured dot + name.
const SPACE_COLORS: [(u32, &str); 6] = [
    (0xFF_1A73E8, "蓝色"),
    (0xFF_188038, "绿色"),
    (0xFF_E37400, "橙色"),
    (0xFF_7B3FE4, "紫色"),
    (0xFF_D93025, "红色"),
    (0xFF_009688, "青色"),
];

// Bookmark manager command ids (only used inside the folder dropdown menu).
const BM_CMD_NEW_BOOKMARK: i32 = 9001;
const BM_CMD_NEW_FOLDER: i32 = 9002;
const BM_CMD_MANAGE: i32 = 9003;

struct TabEntry {
    id: u64,
    browser_view: BrowserView,
    browser_id: Option<i32>,
    tab_panel: Panel,
    title_button: LabelButton,
    close_button: LabelButton,
    title: String,
    url: String,
    /// Opened while its Space was in incognito mode: never recorded in history / closed tabs.
    incognito: bool,
}

/// Handles used by the toolbar/tab callbacks (all UI-thread only).
/// A Space is an isolated workspace: its own tab list and its own CEF request context
/// (separate cookie jar / storage / cache under `<profile>/spaces/space-<id>`).
struct SpaceState {
    id: u64,
    /// User-visible name (ego-style Space label, renameable from the Space menu).
    name: String,
    /// Accent colour (ARGB) for the dot + label.
    color: u32,
    tabs: Vec<TabEntry>,
    active_id: Option<u64>,
    context: Option<RequestContext>,
    /// Incognito mode: tabs opened now use an in-memory request context (no cookies / cache
    /// survive) and nothing is written to history or recently-closed.
    incognito: bool,
    incognito_ctx: Option<RequestContext>,
}

/// Space preferences persisted to `<profile>/spaces.json` so names / colours survive restarts.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct SavedSpace {
    id: u64,
    name: String,
    color: u32,
}

fn load_saved_spaces(profile_dir: &std::path::Path) -> Vec<SavedSpace> {
    let mut v: Vec<SavedSpace> = std::fs::read_to_string(profile_dir.join("spaces.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default();
    if v.is_empty() {
        v.push(SavedSpace {
            id: 1,
            name: "Space 1".to_string(),
            color: SPACE_COLORS[0].0,
        });
    }
    v
}

fn save_spaces(ui: &UiHandles) {
    let saved: Vec<SavedSpace> = ui
        .spaces
        .iter()
        .map(|s| SavedSpace {
            id: s.id,
            name: s.name.clone(),
            color: s.color,
        })
        .collect();
    if let Ok(json) = serde_json::to_string_pretty(&saved) {
        let _ = std::fs::write(ui.profile_dir.join("spaces.json"), json);
    }
}

struct UiHandles {
    /// Compact Space icon at the left of the tab bar (`● ▾`, tinted with the Space colour).
    space_button: MenuButton,
    space_chip: Panel,
    /// Left mode button (`▾` normal / `▴` history panel open / `✕` incognito).
    mode_button: LabelButton,
    mode_chip: Panel,
    /// True while the ego-style history & search panel is open.
    panel_open: bool,
    tab_bar: Panel,
    content: Panel,
    content_layout: BoxLayout,
    address: Textfield,
    star_button: LabelButton,
    key_button: LabelButton,
    bookmarks_bar: Panel,
    bookmarks: Vec<bookmarks::Bookmark>,
    bookmarks_meta: bookmarks::Meta,
    plus_button: LabelButton,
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
    /// Keeps bookmark folder menus alive while CEF shows them asynchronously.
    static MENU_KEEP: RefCell<Vec<MenuModel>> = const { RefCell::new(Vec::new()) };
    /// Folder dropdown buttons of the bookmarks bar (used by the debug-only menu trigger).
    static FOLDER_MENU_BUTTONS: RefCell<Vec<MenuButton>> = const { RefCell::new(Vec::new()) };
    /// Chip panels of the folder dropdown buttons (used to align the dropdown under the chip).
    static FOLDER_CHIPS: RefCell<Vec<(String, View)>> = const { RefCell::new(Vec::new()) };
    /// Hover targets that live as long as the window (toolbar buttons).
    static HOVER_FIXED: RefCell<Vec<HoverTarget>> = const { RefCell::new(Vec::new()) };
    /// Hover targets rebuilt whenever the bookmarks bar is rebuilt.
    static HOVER_BOOKMARKS: RefCell<Vec<HoverTarget>> = const { RefCell::new(Vec::new()) };
    /// Bookmark manager ("收藏夹管理") window state.
    static BM_UI: RefCell<Option<BookmarkUi>> = const { RefCell::new(None) };
    /// Rows currently shown in the bookmark manager list (rebuilt on every change).
    static BM_ROWS: RefCell<Vec<BmRow>> = const { RefCell::new(Vec::new()) };
    /// Space rename / create dialog state.
    static SPACE_DIALOG: RefCell<Option<SpaceDialogUi>> = const { RefCell::new(None) };
    /// Last cursor position seen by the hover poller (DIP screen coords, button pressed).
    static LAST_CURSOR: std::cell::Cell<(i32, i32, bool)> = const { std::cell::Cell::new((-100_000, -100_000, false)) };
    /// Visual state of the left mode button: 0 normal, 1 history panel open, 2 incognito.
    static MODE_VISUAL: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
    /// History & search panel state.
    static HIST_UI: RefCell<Option<HistoryUi>> = const { RefCell::new(None) };
    /// Monotonic id so a closing panel cannot clear a newly opened one.
    static HIST_GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Browsing history + recently closed tabs (persisted to <profile>/history.json).
    static HIST_STORE: RefCell<history::Store> = RefCell::new(history::Store::default());
}

static MAIN_WINDOW_HWND: AtomicIsize = AtomicIsize::new(0);

// ---------------------------------------------------------------- hover feedback
//
// CEF Views has no mouse-enter/leave callbacks, so a tiny poller watches the cursor while
// the main window is in the foreground and posts the position to the UI thread. Views are
// only touched on the UI thread (`bounds` / `convert_point_from_screen` are UI-thread APIs).

struct HoverTarget {
    view: View,
    panel: Panel,
    normal: u32,
    hover: u32,
    pressed: u32,
    state: u8,
    /// 0 = fixed colours; 1 = left mode button (colours follow the current mode).
    dynamic: u8,
}

fn register_hover(fixed: bool, view: &View, panel: &Panel, normal: u32, hover: u32, pressed: u32) {
    let target = HoverTarget {
        view: view.clone(),
        panel: panel.clone(),
        normal,
        hover,
        pressed,
        state: 0,
        dynamic: 0,
    };
    if fixed {
        HOVER_FIXED.with(|cell| cell.borrow_mut().push(target));
    } else {
        HOVER_BOOKMARKS.with(|cell| cell.borrow_mut().push(target));
    }
}

fn register_mode_hover(view: &View, panel: &Panel) {
    HOVER_FIXED.with(|cell| {
        cell.borrow_mut().push(HoverTarget {
            view: view.clone(),
            panel: panel.clone(),
            normal: 0,
            hover: 0,
            pressed: 0,
            state: 0,
            dynamic: 1,
        })
    });
}

/// Background colour of the left mode chip for a hover state (0 normal, 1 hovered, 2 pressed).
fn mode_chip_color(state: u8) -> u32 {
    match MODE_VISUAL.with(|c| c.get()) {
        2 => match state {
            0 => COLOR_INCOGNITO,
            1 => COLOR_INCOGNITO_HOVER,
            _ => COLOR_INCOGNITO_PRESSED,
        },
        1 => match state {
            0 => COLOR_MODE_OPEN,
            1 => COLOR_MODE_OPEN_HOVER,
            _ => COLOR_MODE_OPEN_PRESSED,
        },
        _ => match state {
            0 => COLOR_TAB_BAR,
            1 => COLOR_MODE_HOVER,
            _ => COLOR_MODE_PRESSED,
        },
    }
}

/// CEF's safe Rust wrapper for `convert_point_from_screen` converts a temporary copy and throws
/// the result away, so call the raw vtable entry (in/out point, DIP screen coordinates).
fn view_screen_to_local(view: &View, x: i32, y: i32) -> Option<(i32, i32)> {
    unsafe {
        let base = cef::rc::Rc::as_base(view);
        let raw = base as *const _ as *mut cef::sys::_cef_view_t;
        let f = (*raw).convert_point_from_screen?;
        let mut pt = cef::sys::cef_point_t { x, y };
        if f(raw, &mut pt) != 0 {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }
}

/// Paint the chip background on the wrapper panel *and* on every child button: the inner
/// LabelButton paints its own (theme) background, which would otherwise hide the panel colour.
fn paint_chip(view: &View, panel: &Panel, color: u32) {
    panel.set_background_color(color);
    for i in 0..panel.child_view_count() {
        if let Some(c) = panel.child_view_at(i as i32) {
            c.set_background_color(color);
        }
    }
    view.invalidate_layout();
}

fn apply_hover_list(list: &mut [HoverTarget], x: i32, y: i32, pressed: bool, force: bool) {
    for t in list.iter_mut() {
        let b = t.view.bounds();
        let loc = view_screen_to_local(&t.view, x, y);
        let inside = match loc {
            Some((lx, ly)) => lx >= 0 && ly >= 0 && lx < b.width && ly < b.height,
            None => false,
        };
        let next = if inside { if pressed { 2 } else { 1 } } else { 0 };
        if next != t.state || force {
            t.state = next;
            let color = if t.dynamic == 1 {
                mode_chip_color(next)
            } else {
                match next {
                    0 => t.normal,
                    1 => t.hover,
                    _ => t.pressed,
                }
            };
            paint_chip(&t.view, &t.panel, color);
        }
    }
}

fn apply_hover(x: i32, y: i32, pressed: bool, force: bool) {
    HOVER_FIXED.with(|cell| apply_hover_list(&mut cell.borrow_mut(), x, y, pressed, force));
    HOVER_BOOKMARKS.with(|cell| apply_hover_list(&mut cell.borrow_mut(), x, y, pressed, force));
}

/// Repaint every chip with the last known cursor position (used when the mode changes while
/// the cursor itself did not move, e.g. right after clicking the mode button).
fn refresh_hover_now() {
    let (x, y, pressed) = LAST_CURSOR.with(|c| c.get());
    apply_hover(x, y, pressed, true);
}

/// Cursor position in DIP screen coordinates (matches CEF View::bounds_in_screen()).
fn cursor_dip() -> (i32, i32) {
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt) != 0 {
            let scale = pill::dpi_scale();
            return (
                (pt.x as f32 / scale).round() as i32,
                (pt.y as f32 / scale).round() as i32,
            );
        }
    }
    (-100_000, -100_000)
}

wrap_task! {
    struct RmbHoverTask {
        inside: i32,
        x: i32,
        y: i32,
        pressed: i32,
        force: i32,
    }
    impl Task {
        fn execute(&self) {
            let (x, y) = if self.inside != 0 {
                (self.x, self.y)
            } else {
                (-100_000, -100_000)
            };
            let pressed = self.pressed != 0;
            LAST_CURSOR.with(|c| c.set((x, y, pressed)));
            apply_hover(x, y, pressed, self.force != 0);
        }
    }
}

/// Poll the cursor while the main window is foreground; post only when something changes.
/// `force` is set when the window (re)gains foreground so every chip's normal colour is
/// repainted even if CEF reset backgrounds on a theme change.
fn start_hover_poller() {
    std::thread::spawn(move || {
        let mut last: Option<(i32, i32, i32, bool, bool)> = None;
        let mut was_fg = false;
        loop {
            std::thread::sleep(Duration::from_millis(40));
            let mut cur: (i32, i32, i32, bool, bool) = (0, -100_000, -100_000, false, false);
            let hwnd = MAIN_WINDOW_HWND.load(Ordering::Relaxed);
            if hwnd != 0 {
                unsafe {
                    let fg = GetForegroundWindow() as isize;
                    let fg_match = fg == hwnd;
                    let force = fg_match && !was_fg;
                    was_fg = fg_match;
                    if fg_match {
                        let mut pt = POINT::default();
                        if GetCursorPos(&mut pt) != 0 {
                            let scale = pill::dpi_scale();
                            let x = (pt.x as f32 / scale).round() as i32;
                            let y = (pt.y as f32 / scale).round() as i32;
                            let pressed = (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0;
                            cur = (1, x, y, pressed, force);
                        }
                    }
                }
            }
            if last != Some(cur) {
                last = Some(cur);
                let mut task = RmbHoverTask::new(
                    cur.0,
                    cur.1,
                    cur.2,
                    if cur.3 { 1 } else { 0 },
                    if cur.4 { 1 } else { 0 },
                );
                post_task(ThreadId::UI, Some(&mut task));
            }
        }
    });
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

struct ControlState {
    /// `control_now_ms()` timestamp of the last AI activity (None = never / cleared).
    last_activity_ms: Option<u64>,
    taken_over: bool,
    tool: String,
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
        // Import bookmarks / passwords from the other browsers on this PC (runs on the UI
        // thread so it can update the live bookmarks list and the open vault window).
        ("POST", "/control/import") => {
            let what = query_param(query, "what").unwrap_or_else(|| "all".to_string());
            let (want_bookmarks, want_passwords) = match what.as_str() {
                "bookmarks" => (true, false),
                "passwords" => (false, true),
                _ => (true, true),
            };
            let (tx, rx) = std::sync::mpsc::sync_channel::<String>(1);
            let mut task = RmbImportTask::new("control-api".to_string(), want_bookmarks, want_passwords, Some(tx));
            post_task(ThreadId::UI, Some(&mut task));
            match rx.recv_timeout(Duration::from_secs(20)) {
                Ok(json) => ("200 OK", json),
                Err(_) => (
                    "504 Gateway Timeout",
                    "{\"ok\":false,\"error\":\"import did not finish in time\"}".to_string(),
                ),
            }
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
        // Debug-only: same as clicking 「检查更新…」 in the Space menu.
        ("POST", "/control/dev/check-update") if debug_ui() => {
            start_manual_update_check();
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
            rmb_log!("rmb-shell: control endpoint 127.0.0.1:{port} unavailable: {e}");
            return;
        }
    };
    rmb_log!("rmb-shell: control endpoint http://127.0.0.1:{port}");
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

/// Stamp our own application icon (resource id 1 in rmb-shell.exe) onto the main window's
/// title bar / Alt+Tab. The taskbar already picks the exe icon automatically, but CEF's
/// top-level window keeps its built-in Chrome icon in the caption unless we set it here.
#[cfg(windows)]
fn apply_exe_icon(hwnd: isize) {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON,
        LR_DEFAULTCOLOR, LR_SHARED, SM_CXICON, SM_CXSMICON, SM_CYICON, SM_CYSMICON, WM_SETICON,
    };
    if hwnd == 0 {
        return;
    }
    unsafe {
        let hinst = GetModuleHandleW(std::ptr::null());
        if hinst.is_null() {
            return;
        }
        let name = 1usize as *const u16; // MAKEINTRESOURCEW(1): IDI icon in rmb.rc
        let small = LoadImageW(
            hinst,
            name,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_DEFAULTCOLOR | LR_SHARED,
        );
        let big = LoadImageW(
            hinst,
            name,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXICON),
            GetSystemMetrics(SM_CYICON),
            LR_DEFAULTCOLOR | LR_SHARED,
        );
        let w = hwnd as windows_sys::Win32::Foundation::HWND;
        if !small.is_null() {
            SendMessageW(w, WM_SETICON, ICON_SMALL as usize, small as isize);
        }
        if !big.is_null() {
            SendMessageW(w, WM_SETICON, ICON_BIG as usize, big as isize);
        }
    }
}

#[cfg(not(windows))]
fn apply_exe_icon(_hwnd: isize) {}

/// Create the pill as a native child window over the page content. UI thread only.
fn init_control_ui(window: &mut Window) -> Option<()> {
    let hwnd = window.window_handle().0 as isize;
    MAIN_WINDOW_HWND.store(hwnd, Ordering::Relaxed);
    apply_exe_icon(hwnd);
    pill::init(hwnd, toggle_manual_takeover);
    Some(())
}

/// Sync the pill with the control state. UI thread only.
fn apply_control_ui() {
    let (busy, taken_over) = control_snapshot();
    pill::update(busy || taken_over, taken_over);
}

wrap_task! {
    struct RmbControlRefreshTask {}
    impl Task {
        fn execute(&self) {
            apply_control_ui();
        }
    }
}

/// Poll the control state (and the main window's client size, so the pill stays docked
/// bottom-right when the window is resized) off the UI thread; post a task only on change.
/// (A lease has to expire on its own after the last AI call, so this cannot be push-only.)
fn start_control_poller() {
    std::thread::spawn(move || {
        let mut last: Option<(bool, bool, i32, i32)> = None;
        loop {
            std::thread::sleep(Duration::from_millis(200));
            let (busy, taken_over) = control_snapshot();
            let (cw, ch) = pill::client_size().unwrap_or((0, 0));
            let cur = (busy, taken_over, cw, ch);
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
        // LAN / local addresses stay on plain http (many routers, NASes and intranet
        // services - e.g. 192.168.1.2 - do not serve HTTPS at all); public names get https.
        let scheme = if is_local_host(s) { "http" } else { "https" };
        format!("{scheme}://{s}")
    } else {
        format!("https://www.bing.com/search?q={}", percent_encode(s))
    }
}

/// True when the typed address points at a local / intranet host that should be opened with
/// http:// instead of being upgraded to https://: bare IPv4, IPv6 literals, localhost, or a
/// single-label / .local-style host name (optionally followed by `:port` and a path).
fn is_local_host(host_port: &str) -> bool {
    let host_port = host_port.rsplit_once('@').map(|(_, h)| h).unwrap_or(host_port);
    let authority = host_port.split(['/', '?', '#']).next().unwrap_or(host_port);
    if authority.starts_with('[') {
        return true;
    }
    let host = match authority.rsplit_once(':') {
        Some((h, port)) if !h.is_empty() && port.chars().all(|c| c.is_ascii_digit()) => h,
        _ => authority,
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let is_ipv4 = labels.len() == 4
        && labels.iter().all(|o| {
            !o.is_empty()
                && o.len() <= 3
                && o.chars().all(|c| c.is_ascii_digit())
                && o.parse::<u16>().map(|n| n <= 255).unwrap_or(false)
        });
    if is_ipv4 {
        return true;
    }
    if labels.len() == 1 {
        // single-label host name like "oec" / "nas" / "router"
        return true;
    }
    let lower = host.to_ascii_lowercase();
    [".local", ".lan", ".internal", ".intranet", ".corp", ".home", ".localhost", ".localdomain"]
        .iter()
        .any(|suffix| lower.ends_with(suffix))
}

/// Whether `url` (https / wss) points at a local device such as a router or NAS.
fn is_local_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "wss" {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    is_local_host(authority)
}

fn navigate_to(input: &str) {
    let target = normalize_address(input);
    rmb_log!("[rmb-nav] input={input:?} target={target:?}");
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

/// Refresh the compact Space icon (`● ▾`, tinted with the active Space's colour).
fn update_space_button(ui: &UiHandles) {
    let Some(space) = ui.active_space_ref() else {
        return;
    };
    ui.space_button.set_text(Some(&CefString::from("● ▾")));
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        ui.space_button.set_text_color(state, space.color);
    }
    let tip = format!(
        "空间：{}（点击切换 / 新建 / 重命名 / 换色 / 删除）",
        space.name
    );
    ui.space_button.set_tooltip_text(Some(&CefString::from(tip.as_str())));
}

/// Refresh the left mode button + address bar placeholder for the current mode:
///   `▾` normal  →  `▴` history & search panel open  →  `✕` incognito (purple).
fn update_mode_button(ui: &UiHandles) {
    let incognito = ui
        .active_space_ref()
        .map(|s| s.incognito)
        .unwrap_or(false);
    let visual = if incognito {
        2
    } else if ui.panel_open {
        1
    } else {
        0
    };
    MODE_VISUAL.with(|c| c.set(visual));
    let (glyph, tip, text_color) = match visual {
        2 => (
            "✕",
            "无痕浏览中：不记录历史、不留 Cookie；点一下回到正常模式",
            0xFFFF_FFFFu32,
        ),
        1 => (
            "▴",
            "历史记录与搜索已打开；再点一下切到无痕浏览（X）",
            0xFF_1A73E8u32,
        ),
        _ => (
            "▾",
            "历史记录与搜索（Ctrl+Shift+A）；再点一下切到无痕浏览",
            COLOR_TEXT_ACTIVE,
        ),
    };
    ui.mode_button.set_text(Some(&CefString::from(glyph)));
    ui.mode_button
        .set_tooltip_text(Some(&CefString::from(tip)));
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        ui.mode_button.set_text_color(state, text_color);
    }
    let placeholder = if incognito {
        "无痕浏览：不记录历史，退出后清除登录与缓存"
    } else {
        "Search or enter address"
    };
    ui.address
        .set_placeholder_text(Some(&CefString::from(placeholder)));
    refresh_hover_now();
}

fn update_tab_styles(ui: &UiHandles) {
    update_space_button(ui);
    update_mode_button(ui);
    for (si, space) in ui.spaces.iter().enumerate() {
        if si != ui.active_space {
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

/// Number of fixed chips in front of the tabs in the tab bar: Space icon, then mode button.
const TAB_BAR_LEADING: i32 = 2;

/// Rebuild the tab bar: [Space icon][mode button][tabs…][+].
fn rebuild_tab_bar(ui: &mut UiHandles) {
    clear_children(&ui.tab_bar);
    let mut space_v = View::from(&ui.space_chip);
    ui.tab_bar.add_child_view(Some(&mut space_v));
    let mut mode_v = View::from(&ui.mode_chip);
    ui.tab_bar.add_child_view(Some(&mut mode_v));
    if let Some(space) = ui.spaces.get(ui.active_space) {
        for t in &space.tabs {
            let mut v = View::from(&t.tab_panel);
            ui.tab_bar.add_child_view(Some(&mut v));
        }
    }
    let mut plus = View::from(&ui.plus_button);
    ui.tab_bar.add_child_view(Some(&mut plus));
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
    let chip_view = View::from(&chip);
    register_hover(false, &chip_view, &chip, COLOR_BOOKMARK_CHIP, COLOR_HOVER_BLUE, COLOR_PRESSED_BLUE);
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
        HOVER_BOOKMARKS.with(|cell| cell.borrow_mut().clear());
        // Top-level folders: Edge folders plus folders the user created (even when empty).
        let mut top_folders: Vec<String> = Vec::new();
        for path in bookmarks::all_folders(&ui.bookmarks_meta, &ui.bookmarks) {
            if let Some(top) = path.split('/').next() {
                if !top.is_empty() && !top_folders.iter().any(|f| f == top) {
                    top_folders.push(top.to_string());
                }
            }
        }
        FOLDER_MENU_BUTTONS.with(|cell| cell.borrow_mut().clear());
        FOLDER_CHIPS.with(|cell| cell.borrow_mut().clear());
        for name in &top_folders {
            if let Some((chip, button)) = make_folder_chip(name) {
                FOLDER_MENU_BUTTONS.with(|cell| cell.borrow_mut().push(button));
                FOLDER_CHIPS.with(|cell| {
                    cell.borrow_mut().push((name.clone(), View::from(&chip)))
                });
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
        let has_any = !ui.bookmarks.is_empty()
            || !top_folders.is_empty()
            || !ui.bookmarks_meta.folders.is_empty();
        if has_any {
            if let Some(chip) = make_sync_chip() {
                let mut v = View::from(&chip);
                ui.bookmarks_bar.add_child_view(Some(&mut v));
            }
            if let Some(chip) = make_manager_chip() {
                let mut v = View::from(&chip);
                ui.bookmarks_bar.add_child_view(Some(&mut v));
            }
        }
        ui.bookmarks_bar.set_visible(if has_any { 1 } else { 0 });
    });
    schedule_main_hit_log();
}

/// Chip at the end of the bar that opens the bookmark manager (360-style editing).
fn make_manager_chip() -> Option<Panel> {
    let mut delegate = RmbManagerOpenButton::new();
    let button = label_button_create(Some(&mut delegate), Some(&CefString::from("✎ 管理收藏夹")))?;
    button.set_tooltip_text(Some(&CefString::from(
        "管理收藏夹：新建 / 重命名 / 编辑网址 / 移动到文件夹 / 删除",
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
        inside_border_horizontal_spacing: 6,
        inside_border_vertical_spacing: 2,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut bv = View::from(&button);
    chip.add_child_view(Some(&mut bv));
    let chip_view = View::from(&chip);
    register_hover(false, &chip_view, &chip, COLOR_BOOKMARKS_BAR, COLOR_HOVER_NEUTRAL, COLOR_PRESSED_NEUTRAL);
    Some(chip)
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
    let chip_view = View::from(&chip);
    register_hover(false, &chip_view, &chip, COLOR_BOOKMARK_CHIP, COLOR_HOVER_BLUE, COLOR_PRESSED_BLUE);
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
        inside_border_horizontal_spacing: 6,
        inside_border_vertical_spacing: 2,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut bv = View::from(&button);
    chip.add_child_view(Some(&mut bv));
    let chip_view = View::from(&chip);
    register_hover(false, &chip_view, &chip, COLOR_BOOKMARKS_BAR, COLOR_HOVER_NEUTRAL, COLOR_PRESSED_NEUTRAL);
    Some(chip)
}

/// Wrap a toolbar glyph button in a padded panel that gets a hover / pressed background.
fn make_tool_chip(button_view: View) -> Option<Panel> {
    let chip = panel_create(None)?;
    chip.set_background_color(COLOR_TOOLBAR);
    chip.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_horizontal_spacing: 8,
        inside_border_vertical_spacing: 4,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut v = button_view;
    chip.add_child_view(Some(&mut v));
    let chip_view = View::from(&chip);
    register_hover(true, &chip_view, &chip, COLOR_TOOLBAR, COLOR_HOVER_NEUTRAL, COLOR_PRESSED_NEUTRAL);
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
        let mut meta = ui.bookmarks_meta.clone();
        match bookmarks::sync_from_edge(&mut ui.bookmarks, &mut meta) {
            Some(n) => {
                dbg_ui!(
                    "[rmb-bm] edge sync entries={n} total={} before={}",
                    ui.bookmarks.len(),
                    before.len()
                );
                let meta_changed = meta != ui.bookmarks_meta;
                ui.bookmarks_meta = meta;
                if ui.bookmarks != before {
                    bookmarks::save(&ui.profile_dir, &ui.bookmarks);
                }
                if meta_changed {
                    bookmarks::save_meta(&ui.profile_dir, &ui.bookmarks_meta);
                }
                if ui.bookmarks != before || meta_changed {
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
    // Drop the menu straight below the chip, aligned with its left edge (the chip panel's
    // screen bounds give the exact left edge of the visible pill).
    let btn_view = View::from(&*button);
    let chip_view = FOLDER_CHIPS.with(|cell| {
        cell.borrow()
            .iter()
            .find(|(name, _)| name == folder)
            .map(|(_, v)| v.clone())
    });
    let bounds = chip_view.unwrap_or(btn_view).bounds_in_screen();
    let anchor = Point {
        x: bounds.x,
        y: bounds.y + bounds.height + 2,
    };
    dbg_ui!(
        "[rmb-bm] open menu folder={} cb_point={:?} chip_bounds=({},{} {}x{}) anchor=({},{})",
        folder,
        screen_point.map(|p| (p.x, p.y)),
        bounds.x,
        bounds.y,
        bounds.width,
        bounds.height,
        anchor.x,
        anchor.y
    );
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
    let urls = Rc::new(RefCell::new(Vec::<String>::new()));
    let mut model_delegate = RmbBookmarkMenuDelegate::new(urls.clone(), folder.to_string());
    let Some(mut model) = menu_model_create(Some(&mut model_delegate)) else {
        dbg_ui!("[rmb-bm] menu_model_create failed");
        return;
    };
    let keep = Rc::new(RefCell::new(Vec::<MenuModel>::new()));
    // Editing entries on top of the folder menu (360-style: always reachable, even when the
    // folder holds many bookmarks).
    model.add_item(
        BM_CMD_NEW_BOOKMARK,
        Some(&CefString::from("＋ 在此文件夹新建书签…")),
    );
    model.add_item(
        BM_CMD_NEW_FOLDER,
        Some(&CefString::from("＋ 新建子文件夹…")),
    );
    model.add_item(BM_CMD_MANAGE, Some(&CefString::from("✎ 管理收藏夹…")));
    model.add_separator();
    build_folder_menu(&mut model, folder, &entries, &urls, &keep);
    let (items, subs) = (urls.borrow().len(), keep.borrow().len());
    keep.borrow_mut().push(model.clone());
    // CEF shows the menu asynchronously; keep the models alive until the next menu opens.
    MENU_KEEP.with(|cell| {
        *cell.borrow_mut() = std::mem::take(&mut *keep.borrow_mut());
    });
    dbg_ui!(
        "[rmb-bm] showing folder menu folder={folder} items={items} submenus={subs} entries={} anchor=({},{})",
        entries.len(),
        anchor.x,
        anchor.y
    );
    button.show_menu(Some(&mut model), Some(&anchor), MenuAnchorPosition::TOPLEFT);
}

// ---------------------------------------------------------------- bookmark manager (360-style)
//
// A separate window opened from the "✎ 管理收藏夹" chip on the bar or from a folder dropdown
// ("在此文件夹新建书签…" / "新建子文件夹…" / "管理收藏夹…"). Left: searchable list of every
// folder (indented tree) and bookmark; right/bottom: the form for the selected item or a new
// one. One form covers the whole 360-style toolset: 新建书签、新建文件夹、重命名、改网址、
// 移动到其他文件夹（改「文件夹」字段）、删除.

#[derive(Clone, Debug, PartialEq)]
enum BmRow {
    Folder(String),
    /// `entry_key` of the bookmark (folder + normalized URL).
    Bookmark(String),
}

#[derive(Clone, Debug)]
enum BmPreset {
    None,
    NewBookmark { folder: String },
    NewFolder { parent: String },
    SelectFolder(String),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum BmNew {
    None,
    Bookmark,
    Folder,
}

struct BookmarkUi {
    window: Option<Window>,
    filter: Textfield,
    list: Panel,
    title: Textfield,
    url: Textfield,
    folder: Textfield,
    status: LabelButton,
    selected: Option<BmRow>,
    pending_new: BmNew,
}

fn set_label_text(label: &LabelButton, text: &str) {
    label.set_text(Some(&CefString::from(text)));
    label.set_tooltip_text(Some(&CefString::from(text)));
}

fn bm_status(text: &str) {
    BM_UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            set_label_text(&ui.status, text);
        }
    });
}

fn bm_clear_form(ui: &mut BookmarkUi) {
    ui.title.set_text(Some(&CefString::from("")));
    ui.url.set_text(Some(&CefString::from("")));
    ui.folder.set_text(Some(&CefString::from("")));
}

fn bm_select(row: BmRow) {
    let mut status = String::new();
    BM_UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        ui.pending_new = BmNew::None;
        match &row {
            BmRow::Folder(path) => {
                let leaf = path.rsplit('/').next().unwrap_or(path).to_string();
                let parent = path
                    .rsplit_once('/')
                    .map(|(p, _)| p.to_string())
                    .unwrap_or_default();
                ui.title.set_text(Some(&CefString::from(leaf.as_str())));
                ui.url.set_text(Some(&CefString::from("")));
                ui.folder.set_text(Some(&CefString::from(parent.as_str())));
                status = format!(
                    "文件夹 {path}：改「标题」后点「保存」即重命名；「删除」会连同里面的书签一起删"
                );
            }
            BmRow::Bookmark(key) => {
                let found = UI.with(|cell| {
                    let borrow = cell.borrow();
                    let ui = borrow.as_ref()?;
                    let b = ui.bookmarks.iter().find(|b| &bookmarks::entry_key(b) == key)?;
                    Some((b.title.clone(), b.url.clone(), b.folder.clone().unwrap_or_default()))
                });
                if let Some((title, url, folder)) = found {
                    ui.title.set_text(Some(&CefString::from(title.as_str())));
                    ui.url.set_text(Some(&CefString::from(url.as_str())));
                    ui.folder.set_text(Some(&CefString::from(folder.as_str())));
                    status = "书签：改好「标题」「网址」「文件夹」后点「保存」；文件夹留空为根目录，填 工作/项目 即移动".to_string();
                } else {
                    return;
                }
            }
        }
        ui.selected = Some(row.clone());
        set_label_text(&ui.status, &status);
    });
}

fn bm_new(kind: BmNew) {
    BM_UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        let selected_folder = match &ui.selected {
            Some(BmRow::Folder(p)) => Some(p.clone()),
            _ => None,
        };
        let form_folder = CefString::from(&ui.folder.text()).to_string();
        ui.pending_new = kind;
        ui.selected = None;
        match kind {
            BmNew::Bookmark => {
                let folder = selected_folder.unwrap_or(form_folder);
                bm_clear_form(ui);
                ui.folder.set_text(Some(&CefString::from(folder.as_str())));
                set_label_text(
                    &ui.status,
                    "新建书签：填「标题」「网址」「文件夹」后点「保存」",
                );
                ui.title.request_focus();
            }
            BmNew::Folder => {
                let parent = selected_folder.or_else(|| {
                    let f = form_folder.trim().to_string();
                    if f.is_empty() { None } else { Some(f) }
                });
                bm_clear_form(ui);
                if let Some(p) = &parent {
                    ui.folder.set_text(Some(&CefString::from(p.as_str())));
                }
                set_label_text(
                    &ui.status,
                    "新建文件夹：填「标题」；「文件夹」填上一级位置，留空为顶层",
                );
                ui.title.request_focus();
            }
            BmNew::None => {}
        }
    });
}

/// Build the list rows (folders tree first, then bookmarks, filtered by the search box).
fn bm_rebuild_rows() {
    let query = BM_UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|ui| CefString::from(&ui.filter.text()).to_string().trim().to_lowercase())
            .unwrap_or_default()
    });
    let (rows, labels): (Vec<BmRow>, Vec<(String, bool)>) = UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return (Vec::new(), Vec::new());
        };
        let mut folder_rows: Vec<(BmRow, String)> = Vec::new();
        let mut rows = Vec::new();
        let mut labels = Vec::new();
        for path in bookmarks::all_folders(&ui.bookmarks_meta, &ui.bookmarks) {
            if !query.is_empty() && !path.to_lowercase().contains(&query) {
                continue;
            }
            let depth = path.matches('/').count();
            let leaf = path.rsplit('/').next().unwrap_or(path.as_str());
            let prefix = format!("{path}/");
            let count = ui
                .bookmarks
                .iter()
                .filter(|b| {
                    b.folder
                        .as_deref()
                        .map(|f| f == path || f.starts_with(&prefix))
                        .unwrap_or(false)
                })
                .count();
            let label = format!("{}📁 {}  ({count})", "　".repeat(depth), leaf);
            folder_rows.push((BmRow::Folder(path), label));
        }
        for bm in &ui.bookmarks {
            let folder_text = bm.folder.clone().unwrap_or_default();
            if !query.is_empty() {
                let hay = format!("{} {} {}", bm.title, bm.url, folder_text).to_lowercase();
                if !hay.contains(&query) {
                    continue;
                }
            }
            let where_ = if folder_text.is_empty() {
                "收藏栏".to_string()
            } else {
                format!("📁 {folder_text}")
            };
            let label = format!(
                "    🔖 {}   ·   {}   ·   {}",
                truncate_label(&bm.title, 30),
                where_,
                truncate_label(&bm.url, 48)
            );
            rows.push(BmRow::Bookmark(bookmarks::entry_key(bm)));
            labels.push((label, false));
        }
        if query.is_empty() {
            // Tree view: folders first, then all bookmarks.
            let mut fr: Vec<BmRow> = Vec::with_capacity(folder_rows.len() + rows.len());
            let mut fl: Vec<(String, bool)> = Vec::with_capacity(folder_rows.len() + labels.len());
            for (r, l) in folder_rows {
                fr.push(r);
                fl.push((l, true));
            }
            fr.extend(rows);
            fl.extend(labels);
            (fr, fl)
        } else {
            // Search: matching bookmarks on top (visible without scrolling), matching folders after.
            for (r, l) in folder_rows {
                rows.push(r);
                labels.push((l, true));
            }
            (rows, labels)
        }
    });
    BM_ROWS.with(|cell| *cell.borrow_mut() = rows.clone());
    BM_UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return;
        };
        clear_children(&ui.list);
        for (i, (label, is_folder)) in labels.iter().enumerate() {
            let Some(row) = rows.get(i) else { continue };
            let mut delegate = RmbBmRowButton::new(row.clone());
            if let Some(btn) =
                label_button_create(Some(&mut delegate), Some(&CefString::from(label.as_str())))
            {
                btn.set_horizontal_alignment(HorizontalAlignment::LEFT);
                let color = if *is_folder { COLOR_TEXT_ACTIVE } else { 0xFF_3C4043 };
                for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
                    btn.set_text_color(state, color);
                }
                let mut v = View::from(&btn);
                ui.list.add_child_view(Some(&mut v));
            }
        }
    });
}

/// Persist bookmarks + meta and refresh the bar / star on the main window.
fn bm_persist_and_refresh() {
    UI.with(|cell| {
        let borrow = cell.borrow();
        if let Some(ui) = borrow.as_ref() {
            bookmarks::save(&ui.profile_dir, &ui.bookmarks);
            bookmarks::save_meta(&ui.profile_dir, &ui.bookmarks_meta);
            update_star(ui);
        }
    });
    schedule_bookmarks_refresh();
}

fn bm_save() {
    let Some((pending, selected, title, url, folder_raw)) = BM_UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        Some((
            ui.pending_new,
            ui.selected.clone(),
            CefString::from(&ui.title.text()).to_string(),
            CefString::from(&ui.url.text()).to_string(),
            CefString::from(&ui.folder.text()).to_string(),
        ))
    }) else {
        return;
    };
    let result: Result<Option<BmRow>, String> = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return Err("收藏夹尚未就绪".into());
        };
        let mut meta = ui.bookmarks_meta.clone();
        let out = match pending {
            BmNew::Bookmark => bookmarks::add(
                &mut ui.bookmarks,
                &mut meta,
                &title,
                &url,
                Some(folder_raw.as_str()),
            )
            .map(|idx| Some(BmRow::Bookmark(bookmarks::entry_key(&ui.bookmarks[idx])))),
            BmNew::Folder => {
                let parent = bookmarks::clean_folder(&folder_raw);
                bookmarks::add_folder(&mut meta, &ui.bookmarks, parent.as_deref(), &title)
                    .map(|p| Some(BmRow::Folder(p)))
            }
            BmNew::None => match &selected {
                Some(BmRow::Bookmark(key)) => {
                    let idx = ui
                        .bookmarks
                        .iter()
                        .position(|b| &bookmarks::entry_key(b) == key)
                        .ok_or_else(|| "这条书签已经不存在了".to_string());
                    idx.and_then(|idx| {
                        bookmarks::update(
                            &mut ui.bookmarks,
                            &mut meta,
                            idx,
                            &title,
                            &url,
                            Some(folder_raw.as_str()),
                        )
                        .map(|_| Some(BmRow::Bookmark(bookmarks::entry_key(&ui.bookmarks[idx]))))
                    })
                }
                Some(BmRow::Folder(path)) => {
                    bookmarks::rename_folder(&mut meta, &mut ui.bookmarks, path, &title)
                        .map(|p| Some(BmRow::Folder(p)))
                }
                None => Err("请先在列表里选择要修改的文件夹或书签".into()),
            },
        };
        ui.bookmarks_meta = meta;
        out
    });
    match result {
        Ok(Some(row)) => {
            bm_persist_and_refresh();
            bm_rebuild_rows();
            bm_select(row.clone());
            match row {
                BmRow::Folder(p) => bm_status(&format!("已保存：文件夹「{p}」")),
                BmRow::Bookmark(_) => bm_status("已保存修改；点列表里的任意一项可继续编辑"),
            }
        }
        Ok(None) => {}
        Err(e) => bm_status(&format!("⚠ {e}")),
    }
}

fn bm_delete() {
    let Some((pending, selected)) = BM_UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        Some((ui.pending_new, ui.selected.clone()))
    }) else {
        return;
    };
    if pending != BmNew::None {
        bm_new(BmNew::None);
        BM_UI.with(|cell| {
            let mut borrow = cell.borrow_mut();
            if let Some(ui) = borrow.as_mut() {
                ui.pending_new = BmNew::None;
                bm_clear_form(ui);
                set_label_text(&ui.status, "已取消新建");
            }
        });
        return;
    }
    let Some(sel) = selected else {
        bm_status("请先在列表里选择要删除的文件夹或书签");
        return;
    };
    let msg: Result<String, String> = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return Err("收藏夹尚未就绪".into());
        };
        let mut meta = ui.bookmarks_meta.clone();
        let out = match &sel {
            BmRow::Bookmark(key) => {
                if let Some(idx) = ui
                    .bookmarks
                    .iter()
                    .position(|b| &bookmarks::entry_key(b) == key)
                {
                    let b = bookmarks::remove_at(&mut ui.bookmarks, &mut meta, idx);
                    Ok(format!("已删除书签「{}」", b.map(|b| b.title).unwrap_or_default()))
                } else {
                    Err("这条书签已经不存在了".into())
                }
            }
            BmRow::Folder(path) => {
                let n = bookmarks::remove_folder(&mut meta, &mut ui.bookmarks, path);
                Ok(format!("已删除文件夹「{path}」（含 {n} 条书签）"))
            }
        };
        ui.bookmarks_meta = meta;
        out
    });
    match msg {
        Ok(text) => {
            BM_UI.with(|cell| {
                let mut borrow = cell.borrow_mut();
                if let Some(ui) = borrow.as_mut() {
                    ui.selected = None;
                    bm_clear_form(ui);
                }
            });
            bm_persist_and_refresh();
            bm_rebuild_rows();
            bm_status(&text);
        }
        Err(e) => bm_status(&format!("⚠ {e}")),
    }
}

fn bm_apply_preset(preset: BmPreset) {
    match preset {
        BmPreset::None => {
            bm_status("在列表里选一项编辑，或点「＋ 新建书签」「＋ 新建文件夹」添加");
        }
        BmPreset::NewBookmark { folder } => {
            bm_new(BmNew::Bookmark);
            BM_UI.with(|cell| {
                let mut borrow = cell.borrow_mut();
                if let Some(ui) = borrow.as_mut() {
                    ui.folder.set_text(Some(&CefString::from(folder.as_str())));
                }
            });
        }
        BmPreset::NewFolder { parent } => {
            bm_new(BmNew::Folder);
            BM_UI.with(|cell| {
                let mut borrow = cell.borrow_mut();
                if let Some(ui) = borrow.as_mut() {
                    ui.folder.set_text(Some(&CefString::from(parent.as_str())));
                }
            });
        }
        BmPreset::SelectFolder(path) => {
            bm_select(BmRow::Folder(path));
        }
    }
}

fn open_bookmark_manager(preset: BmPreset) {
    let existing = BM_UI.with(|cell| {
        cell.borrow().as_ref().map(|ui| ui.window.clone()).flatten()
    });
    if let Some(win) = existing {
        if win.is_closed() == 0 {
            win.show();
            win.activate();
            bm_apply_preset(preset);
            return;
        }
    }

    let mut filter_delegate = RmbBmFilterDelegate::new();
    let filter = textfield_create(Some(&mut filter_delegate)).expect("bm filter");
    filter.set_placeholder_text(Some(&CefString::from("搜索书签：标题 / 网址 / 文件夹")));

    let mut new_bookmark_delegate = RmbBmNewBookmarkButton::new();
    let new_bookmark_button = label_button_create(
        Some(&mut new_bookmark_delegate),
        Some(&CefString::from("＋ 新建书签")),
    )
    .expect("bm new bookmark");
    new_bookmark_button.set_tooltip_text(Some(&CefString::from("新建一条书签（可指定文件夹）")));

    let mut new_folder_delegate = RmbBmNewFolderButton::new();
    let new_folder_button = label_button_create(
        Some(&mut new_folder_delegate),
        Some(&CefString::from("＋ 新建文件夹")),
    )
    .expect("bm new folder");
    new_folder_button.set_tooltip_text(Some(&CefString::from("新建一个文件夹")));

    let mut import_delegate = RmbBmImportButton::new();
    let import_button = label_button_create(
        Some(&mut import_delegate),
        Some(&CefString::from("⇣ 导入其它浏览器")),
    )
    .expect("bm import");
    import_button.set_tooltip_text(Some(&CefString::from(
        "从其它浏览器导入收藏和已存密码，只在本机完成",
    )));
    let backup_button = backup_ui::make_bm_backup_button().expect("bm backup button");

    let list = panel_create(None).expect("bm list");
    list.set_background_color(0xFF_F7F8FA);
    list.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        between_child_spacing: 1,
        inside_border_horizontal_spacing: 4,
        inside_border_vertical_spacing: 4,
        cross_axis_alignment: AxisAlignment::STRETCH,
        default_flex: 0,
        ..Default::default()
    }))
    .expect("bm list layout");

    let mut scroll_delegate = RmbScrollHostDelegate::new();
    let scroll = scroll_view_create(Some(&mut scroll_delegate)).expect("bm scroll");
    {
        let mut list_view = View::from(&list);
        scroll.set_content_view(Some(&mut list_view));
    }

    let mut title_delegate = RmbBmFieldDelegate::new();
    let title_field = textfield_create(Some(&mut title_delegate)).expect("bm title");
    title_field.set_placeholder_text(Some(&CefString::from("标题（书签标题 / 文件夹名称）")));
    let mut url_delegate = RmbBmFieldDelegate::new();
    let url_field = textfield_create(Some(&mut url_delegate)).expect("bm url");
    url_field.set_placeholder_text(Some(&CefString::from("网址（仅书签需要），如 https://example.com")));
    let mut folder_delegate = RmbBmFieldDelegate::new();
    let folder_field = textfield_create(Some(&mut folder_delegate)).expect("bm folder");
    folder_field.set_placeholder_text(Some(&CefString::from(
        "文件夹：留空 = 收藏栏根目录；多级用 / 分隔，如 工作/项目",
    )));

    let mut save_delegate = RmbBmSaveButton::new();
    let save_button = label_button_create(Some(&mut save_delegate), Some(&CefString::from("保存")))
        .expect("bm save");
    save_button.set_tooltip_text(Some(&CefString::from("保存修改 / 创建新项目（回车同效）")));
    let mut delete_delegate = RmbBmDeleteButton::new();
    let delete_button =
        label_button_create(Some(&mut delete_delegate), Some(&CefString::from("删除")))
            .expect("bm delete");
    delete_button.set_tooltip_text(Some(&CefString::from("删除选中的书签或文件夹（连同其中书签）")));

    let mut status_delegate = RmbBmStatusLabel::new();
    let status = label_button_create(Some(&mut status_delegate), Some(&CefString::from("")))
        .expect("bm status");
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        status.set_text_color(state, COLOR_TEXT_INACTIVE);
    }
    status.set_horizontal_alignment(HorizontalAlignment::LEFT);

    // header: search + new buttons
    let header = panel_create(None).expect("bm header");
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
        .expect("bm header layout");
    let mut filter_view = View::from(&filter);
    header.add_child_view(Some(&mut filter_view));
    header_layout.set_flex_for_view(Some(&mut filter_view), 1);
    let mut bk_view = View::from(&backup_button);
    header.add_child_view(Some(&mut bk_view));
    let mut ib_view = View::from(&import_button);
    header.add_child_view(Some(&mut ib_view));
    let mut nb_view = View::from(&new_bookmark_button);
    header.add_child_view(Some(&mut nb_view));
    let mut nf_view = View::from(&new_folder_button);
    header.add_child_view(Some(&mut nf_view));

    let title_row = make_form_row("标题", &title_field);
    let url_row = make_form_row("网址", &url_field);
    let folder_row = make_form_row("文件夹", &folder_field);

    let actions = panel_create(None).expect("bm actions");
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
        .expect("bm actions layout");
    for button in [&save_button, &delete_button] {
        let mut v = View::from(button);
        actions.add_child_view(Some(&mut v));
    }

    let root = panel_create(None).expect("bm root");
    let root_layout = root
        .set_to_box_layout(Some(&BoxLayoutSettings {
            horizontal: 0,
            cross_axis_alignment: AxisAlignment::STRETCH,
            between_child_spacing: 6,
            inside_border_horizontal_spacing: 12,
            inside_border_vertical_spacing: 10,
            default_flex: 0,
            ..Default::default()
        }))
        .expect("bm root layout");
    let mut header_view = View::from(&header);
    root.add_child_view(Some(&mut header_view));
    let mut scroll_view_v = View::from(&scroll);
    root.add_child_view(Some(&mut scroll_view_v));
    root_layout.set_flex_for_view(Some(&mut scroll_view_v), 1);
    for row in [&title_row, &url_row, &folder_row] {
        let mut v = View::from(row);
        root.add_child_view(Some(&mut v));
    }
    let mut actions_view = View::from(&actions);
    root.add_child_view(Some(&mut actions_view));
    let mut status_view = View::from(&status);
    root.add_child_view(Some(&mut status_view));

    BM_UI.with(|cell| {
        *cell.borrow_mut() = Some(BookmarkUi {
            window: None,
            filter: filter.clone(),
            list: list.clone(),
            title: title_field.clone(),
            url: url_field.clone(),
            folder: folder_field.clone(),
            status: status.clone(),
            selected: None,
            pending_new: BmNew::None,
        });
    });

    let mut delegate = RmbBmWindowDelegate::new(RefCell::new(Some(root)));
    let win = window_create_top_level(Some(&mut delegate));
    if let Some(w) = win {
        BM_UI.with(|cell| {
            if let Some(ui) = cell.borrow_mut().as_mut() {
                ui.window = Some(w);
            }
        });
        bm_rebuild_rows();
        bm_apply_preset(preset);
        dbg_ui!("[rmb-bm] manager opened");
    }
}

fn close_bookmark_manager() {
    let win = BM_UI.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if let Some(w) = win {
        if w.is_closed() == 0 {
            w.close();
        }
    }
}

wrap_view_delegate! {
    struct RmbScrollHostDelegate {}
    impl ViewDelegate {}
}

wrap_textfield_delegate! {
    struct RmbBmFilterDelegate {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 360, height: 32 }
        }
    }
    impl TextfieldDelegate {
        fn on_key_event(
            &self,
            _textfield: Option<&mut Textfield>,
            event: Option<&KeyEvent>,
        ) -> i32 {
            if let Some(ev) = event {
                if ev.type_ == KeyEventType::KEYDOWN || ev.type_ == KeyEventType::KEYUP {
                    bm_rebuild_rows();
                }
            }
            0
        }
    }
}

wrap_textfield_delegate! {
    struct RmbBmFieldDelegate {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 460, height: 32 }
        }
    }
    impl TextfieldDelegate {
        fn on_key_event(
            &self,
            _textfield: Option<&mut Textfield>,
            event: Option<&KeyEvent>,
        ) -> i32 {
            if let Some(ev) = event {
                let down = ev.type_ == KeyEventType::KEYDOWN || ev.type_ == KeyEventType::RAWKEYDOWN;
                if down && ev.windows_key_code == 13 {
                    let mut task = RmbBmSaveTask::new();
                    post_task(ThreadId::UI, Some(&mut task));
                    return 1;
                }
            }
            0
        }
    }
}

wrap_task! {
    struct RmbBmSaveTask {}
    impl Task {
        fn execute(&self) {
            bm_save();
        }
    }
}

wrap_button_delegate! {
    struct RmbBmRowButton {
        row: BmRow,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 560, height: 28 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            bm_select(self.row.clone());
        }
    }
}

wrap_button_delegate! {
    struct RmbBmSaveButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 96, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            bm_save();
        }
    }
}

wrap_button_delegate! {
    struct RmbBmDeleteButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 96, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            bm_delete();
        }
    }
}

wrap_button_delegate! {
    struct RmbBmImportButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 150, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            bm_import_now();
        }
    }
}

wrap_button_delegate! {
    struct RmbBmNewBookmarkButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 116, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            bm_new(BmNew::Bookmark);
        }
    }
}

wrap_button_delegate! {
    struct RmbBmNewFolderButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 130, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            bm_new(BmNew::Folder);
        }
    }
}

wrap_button_delegate! {
    struct RmbBmStatusLabel {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 660, height: 24 }
        }
    }
    impl ButtonDelegate {}
}

wrap_window_delegate! {
    struct RmbBmWindowDelegate {
        root: RefCell<Option<Panel>>,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 840, height: 660 }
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
            window.set_title(Some(&CefString::from("收藏夹管理")));
            window.show();
            window.center_window(Some(&Size { width: 840, height: 660 }));
            BM_UI.with(|cell| {
                if let Some(ui) = cell.borrow().as_ref() {
                    ui.filter.request_focus();
                }
            });
            bm_rebuild_rows();
        }
        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            BM_UI.with(|cell| {
                cell.borrow_mut().take();
            });
            BM_ROWS.with(|cell| cell.borrow_mut().clear());
            self.root.borrow_mut().take();
            dbg_ui!("[rmb-bm] manager destroyed");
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

wrap_button_delegate! {
    struct RmbManagerOpenButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 112, height: 26 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            open_bookmark_manager(BmPreset::None);
        }
    }
}

// ---------------------------------------------------------------- Space UI (ego-style)
//
// Top-left shows only the active Space as "● Name ▾" in the Space's accent colour (like ego's
// Space 1 pill). Clicking opens a menu: every Space (current one ticked), 新建 / 重命名 / 颜色 /
// 删除. Names and colours persist in <profile>/spaces.json.

// ---------------------------------------------------------------- left mode button & history panel
//
// One compact button at the left of the tab bar cycles like ego's tab-search arrow:
//   ▾  normal       click -> open the history & search panel
//   ▴  panel open   click -> close the panel and turn on incognito (X)
//   ✕  incognito    click -> back to normal
// The panel also closes (back to ▾) on Esc, clicking outside it, or picking an entry; those
// paths never switch to incognito.

#[derive(Clone, Debug)]
enum HistAction {
    OpenTab { space_id: u64, tab_id: u64 },
    Reopen { url: String },
    Visit { url: String },
}

struct HistRowView {
    title: String,
    subtitle: String,
    action: HistAction,
    closable: bool,
}

struct HistoryUi {
    window: Option<Window>,
    search: Textfield,
    list: Panel,
    gen: u64,
}

fn focus_main_window() {
    UI.with(|cell| {
        if let Some(win) = cell.borrow().as_ref().and_then(|ui| ui.any_window()) {
            win.activate();
        }
    });
}

/// Turn incognito mode on/off for the active Space. Turning it on creates an in-memory
/// request context for tabs opened while it stays on; turning it off drops that context, so
/// everything stored by incognito tabs disappears (cookies, storage, cache).
fn set_active_space_incognito(on: bool) {
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        let idx = ui.active_space.min(ui.spaces.len().saturating_sub(1));
        let Some(space) = ui.spaces.get_mut(idx) else {
            return;
        };
        space.incognito = on;
        if on {
            if space.incognito_ctx.is_none() {
                space.incognito_ctx = create_incognito_context();
            }
        } else {
            space.incognito_ctx = None;
        }
        let name = space.name.clone();
        update_mode_button(ui);
        dbg_ui!("[rmb-mode] incognito={on} space={name}");
    });
}

/// Three-state cycle of the left button: ▾ normal -> ▴ panel -> ✕ incognito -> ▾ normal.
fn mode_button_clicked() {
    let (incognito, panel_open) = UI.with(|cell| {
        let borrow = cell.borrow();
        match borrow.as_ref() {
            Some(ui) => (
                ui.active_space_ref().map(|s| s.incognito).unwrap_or(false),
                ui.panel_open,
            ),
            None => (false, false),
        }
    });
    dbg_ui!(
        "[rmb-mode] click incognito={incognito} panel_open={panel_open}"
    );
    if incognito {
        // ✕ -> ▾ normal.
        set_active_space_incognito(false);
    } else if panel_open {
        // ▴ -> ✕ incognito: close the panel and switch to a private tab.
        close_history_panel();
        set_active_space_incognito(true);
        open_new_tab("about:blank");
    } else {
        // ▾ -> ▴ open the panel.
        open_history_panel();
    }
}

/// Ctrl+Shift+A: open the panel (or refocus its search box when already open).
fn hist_open_from_shortcut() {
    let open = UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|ui| ui.panel_open)
            .unwrap_or(false)
    });
    if open {
        hist_focus_search();
    } else {
        open_history_panel();
    }
}

fn hist_focus_search() {
    HIST_UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            ui.search.request_focus();
            ui.search.select_all(1);
        }
    });
}

fn open_history_panel() {
    let existing = HIST_UI.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if let Some(win) = existing {
        if win.is_closed() == 0 {
            UI.with(|cell| {
                if let Some(ui) = cell.borrow_mut().as_mut() {
                    ui.panel_open = true;
                    update_mode_button(ui);
                }
            });
            hist_rebuild_rows();
            hist_focus_search();
            return;
        }
    }

    let mut search_delegate = RmbHistSearchDelegate::new();
    let search = textfield_create(Some(&mut search_delegate)).expect("hist search");
    search.set_placeholder_text(Some(&CefString::from(
        "搜索标签页、历史记录，或输入网址 / 关键词后回车",
    )));

    let list = panel_create(None).expect("hist list");
    list.set_background_color(0xFF_FFFFFF);
    list.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        between_child_spacing: 2,
        inside_border_horizontal_spacing: 6,
        inside_border_vertical_spacing: 6,
        cross_axis_alignment: AxisAlignment::STRETCH,
        default_flex: 0,
        ..Default::default()
    }))
    .expect("hist list layout");

    let mut scroll_delegate = RmbScrollHostDelegate::new();
    let scroll = scroll_view_create(Some(&mut scroll_delegate)).expect("hist scroll");
    {
        let mut list_view = View::from(&list);
        scroll.set_content_view(Some(&mut list_view));
    }

    let root = panel_create(None).expect("hist root");
    root.set_background_color(0xFF_FFFFFF);
    let root_layout = root
        .set_to_box_layout(Some(&BoxLayoutSettings {
            horizontal: 0,
            cross_axis_alignment: AxisAlignment::STRETCH,
            between_child_spacing: 8,
            inside_border_horizontal_spacing: 14,
            inside_border_vertical_spacing: 12,
            default_flex: 0,
            ..Default::default()
        }))
        .expect("hist root layout");
    let mut search_view = View::from(&search);
    root.add_child_view(Some(&mut search_view));
    let mut scroll_view_v = View::from(&scroll);
    root.add_child_view(Some(&mut scroll_view_v));
    root_layout.set_flex_for_view(Some(&mut scroll_view_v), 1);

    let gen = HIST_GEN.with(|c| {
        let g = c.get() + 1;
        c.set(g);
        g
    });
    HIST_UI.with(|cell| {
        *cell.borrow_mut() = Some(HistoryUi {
            window: None,
            search: search.clone(),
            list: list.clone(),
            gen,
        });
    });

    let mut delegate = RmbHistWindowDelegate::new(RefCell::new(Some(root)), gen);
    let win = window_create_top_level(Some(&mut delegate));
    if let Some(w) = win {
        HIST_UI.with(|cell| {
            if let Some(ui) = cell.borrow_mut().as_mut() {
                ui.window = Some(w.clone());
            }
        });
        let (bx, by, bh) = UI.with(|cell| {
            borrow_ui_mode_bounds(cell).unwrap_or((8, 38, 28))
        });
        let width = 440;
        let height = 580;
        let x = (bx - 4).max(8);
        let y = by + bh + 4;
        w.set_bounds(Some(&Rect { x, y, width, height }));
        w.set_always_on_top(1);
        w.show();
        w.activate();
    }
    UI.with(|cell| {
        if let Some(ui) = cell.borrow_mut().as_mut() {
            ui.panel_open = true;
            update_mode_button(ui);
        }
    });
    hist_rebuild_rows();
    hist_focus_search();
    dbg_ui!("[rmb-hist] panel opened gen={gen}");
}

fn borrow_ui_mode_bounds(cell: &RefCell<Option<UiHandles>>) -> Option<(i32, i32, i32)> {
    let borrow = cell.borrow();
    let ui = borrow.as_ref()?;
    let b = View::from(&ui.mode_chip).bounds_in_screen();
    Some((b.x, b.y, b.height))
}

fn close_history_panel() {
    let win = HIST_UI.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if let Some(w) = win {
        if w.is_closed() == 0 {
            w.close();
        }
    }
    let closing_gen = HIST_UI.with(|cell| {
        cell.borrow_mut().take().map(|u| u.gen)
    });
    let _ = closing_gen;
    UI.with(|cell| {
        if let Some(ui) = cell.borrow_mut().as_mut() {
            if ui.panel_open {
                ui.panel_open = false;
                update_mode_button(ui);
            }
        }
    });
    dbg_ui!("[rmb-hist] panel closed");
}

/// The panel lost activation: close it — unless the click landed on the mode button, whose own
/// handler runs the three-state cycle (panel open -> incognito).
fn hist_handle_deactivate(gen: u64) {
    let is_current = HIST_UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|u| u.gen == gen && u.window.is_some())
            .unwrap_or(false)
    });
    if !is_current {
        return;
    }
    let over_mode = UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return false;
        };
        let b = View::from(&ui.mode_chip).bounds_in_screen();
        let (cx, cy) = cursor_dip();
        cx >= b.x - 3 && cx < b.x + b.width + 3 && cy >= b.y - 3 && cy < b.y + b.height + 3
    });
    if over_mode {
        // Let the mode button's click handler close the panel and switch to incognito.
        return;
    }
    close_history_panel();
}

fn hist_collect(query: &str) -> (Vec<HistRowView>, Vec<HistRowView>, Vec<HistRowView>) {
    let now = history::now_secs();
    let q = query.trim().to_lowercase();
    let hit = |title: &str, url: &str| -> bool {
        q.is_empty() || format!("{title} {url}").to_lowercase().contains(&q)
    };
    let open: Vec<HistRowView> = UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return Vec::new();
        };
        let n = ui.spaces.len();
        let mut order: Vec<usize> = Vec::with_capacity(n);
        if ui.active_space < n {
            order.push(ui.active_space);
        }
        for i in 0..n {
            if i != ui.active_space {
                order.push(i);
            }
        }
        let mut rows = Vec::new();
        for si in order {
            let Some(space) = ui.spaces.get(si) else { continue };
            for t in &space.tabs {
                let title = if t.title.trim().is_empty() || t.title == t.url {
                    title_from_url(&t.url)
                } else {
                    t.title.clone()
                };
                if !hit(&title, &t.url) {
                    continue;
                }
                let sub = format!("{} · {}", history::domain_of(&t.url), space.name);
                rows.push(HistRowView {
                    title,
                    subtitle: sub,
                    action: HistAction::OpenTab {
                        space_id: space.id,
                        tab_id: t.id,
                    },
                    closable: si == ui.active_space,
                });
            }
        }
        rows
    });
    let (closed, hist) = HIST_STORE.with(|cell| {
        let store = cell.borrow();
        let closed: Vec<HistRowView> = store
            .closed
            .iter()
            .filter(|v| hit(if v.title.is_empty() { &v.url } else { &v.title }, &v.url))
            .take(12)
            .map(|v| {
                let title = if v.title.trim().is_empty() {
                    title_from_url(&v.url)
                } else {
                    v.title.clone()
                };
                HistRowView {
                    title,
                    subtitle: format!(
                        "{} · {}",
                        history::domain_of(&v.url),
                        history::time_ago(v.time, now)
                    ),
                    action: HistAction::Reopen {
                        url: v.url.clone(),
                    },
                    closable: false,
                }
            })
            .collect();
        let hist: Vec<HistRowView> = store
            .history
            .iter()
            .filter(|v| hit(if v.title.is_empty() { &v.url } else { &v.title }, &v.url))
            .take(60)
            .map(|v| {
                let title = if v.title.trim().is_empty() {
                    title_from_url(&v.url)
                } else {
                    v.title.clone()
                };
                HistRowView {
                    title,
                    subtitle: format!(
                        "{} · {}",
                        history::domain_of(&v.url),
                        history::time_ago(v.time, now)
                    ),
                    action: HistAction::Visit {
                        url: v.url.clone(),
                    },
                    closable: false,
                }
            })
            .collect();
        (closed, hist)
    });
    (open, closed, hist)
}

fn hist_add_header(list: &Panel, text: &str) {
    let mut delegate = RmbHistHeaderLabel::new();
    if let Some(lbl) = label_button_create(Some(&mut delegate), Some(&CefString::from(text))) {
        lbl.set_horizontal_alignment(HorizontalAlignment::LEFT);
        for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
            lbl.set_text_color(state, 0xFF_5F6368);
        }
        let mut v = View::from(&lbl);
        list.add_child_view(Some(&mut v));
    }
}

fn hist_add_row(list: &Panel, row: &HistRowView) {
    let Some(texts) = panel_create(None) else {
        return;
    };
    texts.set_background_color(0xFF_FFFFFF);
    if texts.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        between_child_spacing: 0,
        inside_border_horizontal_spacing: 2,
        inside_border_vertical_spacing: 0,
        cross_axis_alignment: AxisAlignment::STRETCH,
        default_flex: 0,
        ..Default::default()
    })).is_none() {
        return;
    }
    let mut title_delegate = RmbHistRowButton::new(row.action.clone());
    if let Some(title_btn) = label_button_create(
        Some(&mut title_delegate),
        Some(&CefString::from(truncate_label(&row.title, 52).as_str())),
    ) {
        title_btn.set_horizontal_alignment(HorizontalAlignment::LEFT);
        title_btn.set_tooltip_text(Some(&CefString::from(row.title.as_str())));
        for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
            title_btn.set_text_color(state, 0xFF_202124);
        }
        let mut v = View::from(&title_btn);
        texts.add_child_view(Some(&mut v));
    }
    let mut sub_delegate = RmbHistRowButton::new(row.action.clone());
    if let Some(sub_btn) = label_button_create(
        Some(&mut sub_delegate),
        Some(&CefString::from(truncate_label(&row.subtitle, 56).as_str())),
    ) {
        sub_btn.set_horizontal_alignment(HorizontalAlignment::LEFT);
        for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
            sub_btn.set_text_color(state, 0xFF_80868B);
        }
        let mut v = View::from(&sub_btn);
        texts.add_child_view(Some(&mut v));
    }

    let Some(row_panel) = panel_create(None) else {
        return;
    };
    row_panel.set_background_color(0xFF_FFFFFF);
    let Some(row_layout) = row_panel.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 4,
        inside_border_horizontal_spacing: 4,
        inside_border_vertical_spacing: 4,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    })) else {
        return;
    };
    let mut texts_view = View::from(&texts);
    row_panel.add_child_view(Some(&mut texts_view));
    row_layout.set_flex_for_view(Some(&mut texts_view), 1);
    if row.closable {
        if let HistAction::OpenTab { tab_id, .. } = row.action {
            let mut close_delegate = RmbHistCloseButton::new(tab_id);
            if let Some(close_btn) =
                label_button_create(Some(&mut close_delegate), Some(&CefString::from("×")))
            {
                close_btn.set_tooltip_text(Some(&CefString::from("关闭这个标签页")));
                for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
                    close_btn.set_text_color(state, 0xFF_5F6368);
                }
                let mut v = View::from(&close_btn);
                row_panel.add_child_view(Some(&mut v));
            }
        }
    }
    let mut rv = View::from(&row_panel);
    list.add_child_view(Some(&mut rv));
}

fn hist_rebuild_rows() {
    let Some((query, list)) = HIST_UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        Some((CefString::from(&ui.search.text()).to_string(), ui.list.clone()))
    }) else {
        return;
    };
    let (open, closed, hist) = hist_collect(&query);
    clear_children(&list);
    let mut any = false;
    if !open.is_empty() {
        hist_add_header(&list, "打开的标签页");
        for r in &open {
            hist_add_row(&list, r);
        }
        any = true;
    }
    if !closed.is_empty() {
        hist_add_header(&list, "最近关闭的标签页");
        for r in &closed {
            hist_add_row(&list, r);
        }
        any = true;
    }
    if !hist.is_empty() {
        hist_add_header(&list, "历史记录");
        for r in &hist {
            hist_add_row(&list, r);
        }
        any = true;
    }
    if !any {
        if query.trim().is_empty() {
            hist_add_header(&list, "还没有历史记录");
            hist_add_header(&list, "打开过的网页会出现在这里，也可以在上面的搜索框输入网址或关键词。");
        } else {
            hist_add_header(&list, "没有匹配的标签页或历史记录");
            hist_add_header(&list, "按回车：按网址打开，或用 Bing 搜索。");
        }
    }
}

fn hist_submit() {
    let Some(query) = HIST_UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|ui| CefString::from(&ui.search.text()).to_string().trim().to_string())
    }) else {
        return;
    };
    if query.is_empty() {
        return;
    }
    let (open, closed, hist) = hist_collect(&query);
    if let Some(r) = open.first() {
        hist_run_action(r.action.clone());
        return;
    }
    if let Some(r) = closed.first() {
        hist_run_action(r.action.clone());
        return;
    }
    if let Some(r) = hist.first() {
        hist_run_action(r.action.clone());
        return;
    }
    close_history_panel();
    focus_main_window();
    let target = normalize_address(&query);
    dbg_ui!("[rmb-hist] submit query={query} -> {target}");
    navigate_active_tab(&target);
}

fn hist_run_action(action: HistAction) {
    match action {
        HistAction::OpenTab { space_id, tab_id } => {
            dbg_ui!("[rmb-hist] open tab space={space_id} tab={tab_id}");
            close_history_panel();
            switch_space_now(space_id);
            activate_tab(tab_id);
            focus_main_window();
        }
        HistAction::Reopen { url } => {
            dbg_ui!("[rmb-hist] reopen {url}");
            close_history_panel();
            let dir = UI.with(|c| c.borrow().as_ref().map(|ui| ui.profile_dir.clone()));
            if let Some(dir) = dir {
                HIST_STORE.with(|cell| {
                    let mut st = cell.borrow_mut();
                    history::take_closed(&mut st, &url);
                    history::save(&dir, &st);
                });
            }
            open_new_tab(&url);
            focus_main_window();
        }
        HistAction::Visit { url } => {
            dbg_ui!("[rmb-hist] visit {url}");
            close_history_panel();
            navigate_active_tab(&url);
            focus_main_window();
        }
    }
}

wrap_task! {
    struct RmbModeClickTask {}
    impl Task {
        fn execute(&self) {
            mode_button_clicked();
        }
    }
}

wrap_task! {
    struct RmbHistOpenTask {}
    impl Task {
        fn execute(&self) {
            hist_open_from_shortcut();
        }
    }
}

wrap_task! {
    struct RmbHistDeactivateTask {
        gen: u64,
    }
    impl Task {
        fn execute(&self) {
            hist_handle_deactivate(self.gen);
        }
    }
}

wrap_task! {
    struct RmbHistActionTask {
        action: HistAction,
    }
    impl Task {
        fn execute(&self) {
            hist_run_action(self.action.clone());
        }
    }
}

wrap_task! {
    struct RmbHistCloseTabTask {
        tab_id: u64,
    }
    impl Task {
        fn execute(&self) {
            close_tab(self.tab_id);
            let mut task = RmbHistRefreshTask::new();
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

wrap_task! {
    struct RmbHistRefreshTask {}
    impl Task {
        fn execute(&self) {
            hist_rebuild_rows();
        }
    }
}

wrap_button_delegate! {
    struct RmbModeButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 28, height: 24 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            let mut task = RmbModeClickTask::new();
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

wrap_button_delegate! {
    struct RmbHistRowButton {
        action: HistAction,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 360, height: 20 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            let mut task = RmbHistActionTask::new(self.action.clone());
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

wrap_button_delegate! {
    struct RmbHistCloseButton {
        tab_id: u64,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 26, height: 24 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            let mut task = RmbHistCloseTabTask::new(self.tab_id);
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

wrap_button_delegate! {
    struct RmbHistHeaderLabel {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 390, height: 22 }
        }
    }
    impl ButtonDelegate {}
}

wrap_textfield_delegate! {
    struct RmbHistSearchDelegate {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 400, height: 32 }
        }
    }
    impl TextfieldDelegate {
        fn on_key_event(
            &self,
            _textfield: Option<&mut Textfield>,
            event: Option<&KeyEvent>,
        ) -> i32 {
            if let Some(ev) = event {
                let down = ev.type_ == KeyEventType::KEYDOWN || ev.type_ == KeyEventType::RAWKEYDOWN;
                if down && ev.windows_key_code == 13 {
                    hist_submit();
                    return 1;
                }
                if down && ev.windows_key_code == 27 {
                    close_history_panel();
                    focus_main_window();
                    return 1;
                }
                if ev.type_ == KeyEventType::KEYDOWN || ev.type_ == KeyEventType::KEYUP {
                    hist_rebuild_rows();
                }
            }
            0
        }
    }
}

wrap_window_delegate! {
    struct RmbHistWindowDelegate {
        root: RefCell<Option<Panel>>,
        gen: u64,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 440, height: 580 }
        }
    }
    impl PanelDelegate {}
    impl WindowDelegate {
        fn on_window_created(&self, window: Option<&mut Window>) {
            let Some(window) = window else {
                return;
            };
            let root = self.root.borrow();
            if let Some(root) = root.as_ref() {
                let mut view = View::from(root);
                window.add_child_view(Some(&mut view));
            }
        }
        fn is_frameless(&self, _window: Option<&mut Window>) -> i32 {
            1
        }
        fn with_standard_window_buttons(&self, _window: Option<&mut Window>) -> i32 {
            0
        }
        fn can_resize(&self, _window: Option<&mut Window>) -> i32 {
            0
        }
        fn can_maximize(&self, _window: Option<&mut Window>) -> i32 {
            0
        }
        fn can_minimize(&self, _window: Option<&mut Window>) -> i32 {
            0
        }
        fn can_close(&self, _window: Option<&mut Window>) -> i32 {
            1
        }
        fn on_window_activation_changed(
            &self,
            _window: Option<&mut Window>,
            active: i32,
        ) {
            if active == 0 {
                let mut task = RmbHistDeactivateTask::new(self.gen);
                post_task(ThreadId::UI, Some(&mut task));
            }
        }
        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            let matched = HIST_UI.with(|cell| {
                let mut borrow = cell.borrow_mut();
                if borrow.as_ref().map(|u| u.gen) == Some(self.gen) {
                    borrow.take();
                    true
                } else {
                    false
                }
            });
            self.root.borrow_mut().take();
            if matched {
                UI.with(|cell| {
                    if let Some(ui) = cell.borrow_mut().as_mut() {
                        if ui.panel_open {
                            ui.panel_open = false;
                            update_mode_button(ui);
                        }
                    }
                });
                dbg_ui!("[rmb-hist] panel destroyed gen={}", self.gen);
            }
        }
    }
}

const SPACE_MENU_BASE: i32 = 200; // ids 201..= are "switch to Space at index id-201"
const SPACE_MENU_NEW: i32 = 250;
const SPACE_MENU_RENAME: i32 = 251;
const SPACE_MENU_DELETE: i32 = 252;
const SPACE_MENU_CHECK_UPDATE: i32 = 253;
const SPACE_MENU_COLOR_BASE: i32 = 260; // + preset colour index (0..6)

#[derive(Clone, Copy, Debug, PartialEq)]
enum SpaceDialogMode {
    New,
    Rename(u64),
}

struct SpaceDialogUi {
    window: Option<Window>,
    mode: SpaceDialogMode,
    name: Textfield,
    preview: LabelButton,
    status: LabelButton,
    pending_color: u32,
}

fn open_space_menu(menu_button: Option<&mut MenuButton>, _screen_point: Option<&Point>) {
    let Some(button) = menu_button else {
        return;
    };
    let Some((snapshot, active)) = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let snap: Vec<(usize, String, usize)> = ui
            .spaces
            .iter()
            .enumerate()
            .map(|(i, s)| (i, s.name.clone(), s.tabs.len()))
            .collect();
        Some((snap, ui.active_space))
    }) else {
        return;
    };
    let mut delegate = RmbSpaceMenuDelegate::new();
    let Some(mut model) = menu_model_create(Some(&mut delegate)) else {
        return;
    };
    let keep = Rc::new(RefCell::new(Vec::<MenuModel>::new()));
    for (idx, name, tabs) in &snapshot {
        if *idx - active.min(*idx) > 40 {
            continue;
        }
        let label = if *idx == active {
            format!("✓  ● {name}  （{tabs} 个标签）")
        } else {
            format!("     ● {name}  （{tabs} 个标签）")
        };
        model.add_item(SPACE_MENU_BASE + 1 + *idx as i32, Some(&CefString::from(label.as_str())));
    }
    model.add_separator();
    model.add_item(SPACE_MENU_NEW, Some(&CefString::from("＋ 新建空间…")));
    model.add_item(SPACE_MENU_RENAME, Some(&CefString::from("✎ 重命名当前空间…")));
    if let Some(sub) = model.add_sub_menu(0, Some(&CefString::from("🎨 空间颜色"))) {
        for (ci, (_, cname)) in SPACE_COLORS.iter().enumerate() {
            sub.add_item(
                SPACE_MENU_COLOR_BASE + ci as i32,
                Some(&CefString::from(format!("● {cname}").as_str())),
            );
        }
        keep.borrow_mut().push(sub.clone());
    }
    if snapshot.len() > 1 {
        model.add_item(SPACE_MENU_DELETE, Some(&CefString::from("🗑 删除当前空间")));
    }
    model.add_separator();
    model.add_item(SPACE_MENU_CHECK_UPDATE, Some(&CefString::from("⟳ 检查更新…")));
    keep.borrow_mut().push(model.clone());
    MENU_KEEP.with(|cell| {
        *cell.borrow_mut() = std::mem::take(&mut *keep.borrow_mut());
    });
    let bounds = View::from(&*button).bounds_in_screen();
    let anchor = Point {
        x: bounds.x,
        y: bounds.y + bounds.height + 2,
    };
    dbg_ui!(
        "[rmb-space] open menu spaces={} active={} anchor=({},{})",
        snapshot.len(),
        active,
        anchor.x,
        anchor.y
    );
    button.show_menu(Some(&mut model), Some(&anchor), MenuAnchorPosition::TOPLEFT);
}

wrap_menu_model_delegate! {
    struct RmbSpaceMenuDelegate {}
    impl MenuModelDelegate {
        fn execute_command(
            &self,
            _menu_model: Option<&mut MenuModel>,
            command_id: i32,
            _event_flags: EventFlags,
        ) {
            dbg_ui!("[rmb-space] menu command={command_id}");
            match command_id {
                SPACE_MENU_NEW => open_space_dialog(SpaceDialogMode::New),
                SPACE_MENU_RENAME => {
                    let id = UI.with(|cell| {
                        cell.borrow()
                            .as_ref()
                            .and_then(|ui| ui.active_space_ref().map(|s| s.id))
                    });
                    if let Some(id) = id {
                        open_space_dialog(SpaceDialogMode::Rename(id));
                    }
                }
                SPACE_MENU_DELETE => {
                    let mut task = RmbRemoveSpaceTask::new();
                    post_task(ThreadId::UI, Some(&mut task));
                }
                SPACE_MENU_CHECK_UPDATE => start_manual_update_check(),
                id if id >= SPACE_MENU_COLOR_BASE && id < SPACE_MENU_COLOR_BASE + SPACE_COLORS.len() as i32 => {
                    set_active_space_color((id - SPACE_MENU_COLOR_BASE) as usize);
                }
                id if id > SPACE_MENU_BASE && id < SPACE_MENU_NEW => {
                    switch_space_index((id - SPACE_MENU_BASE - 1) as usize);
                }
                _ => {}
            }
        }
    }
}

wrap_menu_button_delegate! {
    struct RmbSpaceMenuButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 44, height: 24 }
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
            open_space_menu(menu_button, screen_point);
        }
    }
}

wrap_task! {
    struct RmbRemoveSpaceTask {}
    impl Task {
        fn execute(&self) {
            remove_active_space_now();
        }
    }
}

wrap_task! {
    struct RmbAddSpaceNamedTask {
        name: String,
        color: u32,
    }
    impl Task {
        fn execute(&self) {
            add_space_now_named(self.name.clone(), self.color);
        }
    }
}

wrap_task! {
    struct RmbSpaceDialogSaveTask {}
    impl Task {
        fn execute(&self) {
            space_dialog_save();
        }
    }
}

wrap_task! {
    struct RmbSpaceDialogCloseTask {}
    impl Task {
        fn execute(&self) {
            space_dialog_close_now();
        }
    }
}

wrap_button_delegate! {
    struct RmbSpacePreviewLabel {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 190, height: 30 }
        }
    }
    impl ButtonDelegate {}
}

wrap_button_delegate! {
    struct RmbSpaceColorButton {
        idx: usize,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 34, height: 30 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            space_dialog_pick_color(self.idx);
        }
    }
}

wrap_button_delegate! {
    struct RmbSpaceSaveButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 96, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            let mut task = RmbSpaceDialogSaveTask::new();
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

wrap_button_delegate! {
    struct RmbSpaceCancelButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 96, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            let mut task = RmbSpaceDialogCloseTask::new();
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

wrap_textfield_delegate! {
    struct RmbSpaceNameDelegate {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 380, height: 34 }
        }
    }
    impl TextfieldDelegate {
        fn on_key_event(
            &self,
            _textfield: Option<&mut Textfield>,
            event: Option<&KeyEvent>,
        ) -> i32 {
            if let Some(ev) = event {
                let down = ev.type_ == KeyEventType::KEYDOWN || ev.type_ == KeyEventType::RAWKEYDOWN;
                if down && ev.windows_key_code == 13 {
                    let mut task = RmbSpaceDialogSaveTask::new();
                    post_task(ThreadId::UI, Some(&mut task));
                    return 1;
                }
            }
            0
        }
    }
}

fn space_dialog_set_preview(ui: &SpaceDialogUi) {
    let cname = SPACE_COLORS
        .iter()
        .find(|(c, _)| *c == ui.pending_color)
        .map(|(_, n)| *n)
        .unwrap_or("自定义");
    ui.preview
        .set_text(Some(&CefString::from(format!("● 颜色：{cname}").as_str())));
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        ui.preview.set_text_color(state, ui.pending_color);
    }
}

fn space_dialog_pick_color(idx: usize) {
    let Some((color, _)) = SPACE_COLORS.get(idx) else {
        return;
    };
    SPACE_DIALOG.with(|cell| {
        if let Some(ui) = cell.borrow_mut().as_mut() {
            ui.pending_color = *color;
            space_dialog_set_preview(ui);
        }
    });
}

fn open_space_dialog(mode: SpaceDialogMode) {
    // Pre-fill values from the current state of the Spaces.
    let (name_text, color, next_name) = UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return (String::new(), SPACE_COLORS[0].0, "Space 1".to_string());
        };
        let next_name = format!("Space {}", ui.next_space_id + 1);
        match mode {
            SpaceDialogMode::New => {
                let color = SPACE_COLORS[ui.spaces.len() % SPACE_COLORS.len()].0;
                (next_name.clone(), color, next_name)
            }
            SpaceDialogMode::Rename(id) => ui
                .spaces
                .iter()
                .find(|s| s.id == id)
                .map(|s| (s.name.clone(), s.color, next_name.clone()))
                .unwrap_or((next_name.clone(), SPACE_COLORS[0].0, next_name)),
        }
    });

    let existing = SPACE_DIALOG.with(|cell| cell.borrow().as_ref().map(|u| u.window.clone()));
    if let Some(win) = existing.flatten() {
        if win.is_closed() == 0 {
            SPACE_DIALOG.with(|cell| {
                if let Some(ui) = cell.borrow_mut().as_mut() {
                    ui.mode = mode;
                    ui.name.set_text(Some(&CefString::from(name_text.as_str())));
                    ui.pending_color = color;
                    space_dialog_set_preview(ui);
                    set_label_text(&ui.status, "");
                }
            });
            let title = match mode {
                SpaceDialogMode::New => "新建空间",
                SpaceDialogMode::Rename(_) => "重命名空间",
            };
            win.set_title(Some(&CefString::from(title)));
            win.show();
            win.activate();
            SPACE_DIALOG.with(|cell| {
                if let Some(ui) = cell.borrow().as_ref() {
                    ui.name.request_focus();
                    ui.name.select_all(1);
                }
            });
            return;
        }
    }

    let mut name_delegate = RmbSpaceNameDelegate::new();
    let name_field = textfield_create(Some(&mut name_delegate)).expect("space name");
    name_field.set_placeholder_text(Some(&CefString::from(next_name.as_str())));
    name_field.set_text(Some(&CefString::from(name_text.as_str())));

    let mut preview_delegate = RmbSpacePreviewLabel::new();
    let preview = label_button_create(Some(&mut preview_delegate), Some(&CefString::from("●")))
        .expect("space preview");
    preview.set_horizontal_alignment(HorizontalAlignment::LEFT);

    let mut save_delegate = RmbSpaceSaveButton::new();
    let save_button =
        label_button_create(Some(&mut save_delegate), Some(&CefString::from("保存")))
            .expect("space save");
    save_button.set_tooltip_text(Some(&CefString::from("保存（回车同效）")));
    let mut cancel_delegate = RmbSpaceCancelButton::new();
    let cancel_button =
        label_button_create(Some(&mut cancel_delegate), Some(&CefString::from("取消")))
            .expect("space cancel");

    let mut status_delegate = RmbBmStatusLabel::new();
    let status = label_button_create(Some(&mut status_delegate), Some(&CefString::from("")))
        .expect("space status");
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        status.set_text_color(state, COLOR_TEXT_INACTIVE);
    }

    // Colour swatches row
    let colors_row = panel_create(None).expect("space colors row");
    colors_row
        .set_to_box_layout(Some(&BoxLayoutSettings {
            horizontal: 1,
            between_child_spacing: 4,
            inside_border_horizontal_spacing: 0,
            inside_border_vertical_spacing: 0,
            cross_axis_alignment: AxisAlignment::CENTER,
            default_flex: 0,
            ..Default::default()
        }))
        .expect("space colors layout");
    let mut preview_view = View::from(&preview);
    colors_row.add_child_view(Some(&mut preview_view));
    for (ci, (c, _)) in SPACE_COLORS.iter().enumerate() {
        let mut del = RmbSpaceColorButton::new(ci);
        if let Some(b) =
            label_button_create(Some(&mut del), Some(&CefString::from("●")))
        {
            for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
                b.set_text_color(state, *c);
            }
            let cname = SPACE_COLORS[ci].1;
            b.set_tooltip_text(Some(&CefString::from(format!("{cname}（点此选用）").as_str())));
            let mut v = View::from(&b);
            colors_row.add_child_view(Some(&mut v));
        }
    }

    let actions = panel_create(None).expect("space actions");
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
        .expect("space actions layout");
    for b in [&save_button, &cancel_button] {
        let mut v = View::from(b);
        actions.add_child_view(Some(&mut v));
    }

    let mut hint_delegate = RmbBmStatusLabel::new();
    let hint = label_button_create(Some(&mut hint_delegate), Some(&CefString::from("空间名称。每个空间有独立的标签页、登录状态和缓存。")))
        .expect("space hint");
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        hint.set_text_color(state, COLOR_TEXT_INACTIVE);
    }

    let root = panel_create(None).expect("space dialog root");
    root.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        cross_axis_alignment: AxisAlignment::STRETCH,
        between_child_spacing: 10,
        inside_border_horizontal_spacing: 16,
        inside_border_vertical_spacing: 14,
        default_flex: 0,
        ..Default::default()
    }))
    .expect("space dialog layout");
    for v in [
        View::from(&hint),
        View::from(&name_field),
        View::from(&colors_row),
    ] {
        let mut v = v;
        root.add_child_view(Some(&mut v));
    }
    let mut actions_view = View::from(&actions);
    root.add_child_view(Some(&mut actions_view));
    let mut status_view = View::from(&status);
    root.add_child_view(Some(&mut status_view));

    SPACE_DIALOG.with(|cell| {
        *cell.borrow_mut() = Some(SpaceDialogUi {
            window: None,
            mode,
            name: name_field.clone(),
            preview: preview.clone(),
            status: status.clone(),
            pending_color: color,
        });
        if let Some(ui) = cell.borrow_mut().as_mut() {
            space_dialog_set_preview(ui);
        }
    });

    let mut delegate = RmbSpaceDialogWindowDelegate::new(RefCell::new(Some(root)));
    let win = window_create_top_level(Some(&mut delegate));
    if let Some(w) = win {
        let title = match mode {
            SpaceDialogMode::New => "新建空间",
            SpaceDialogMode::Rename(_) => "重命名空间",
        };
        w.set_title(Some(&CefString::from(title)));
        SPACE_DIALOG.with(|cell| {
            if let Some(ui) = cell.borrow_mut().as_mut() {
                ui.window = Some(w.clone());
            }
        });
        dbg_ui!("[rmb-space] dialog opened mode={:?}", mode);
    }
}

fn space_dialog_close_now() {
    let win = SPACE_DIALOG.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if let Some(w) = win {
        if w.is_closed() == 0 {
            w.close();
        }
    }
}

/// Recolour the active Space (menu "🎨 空间颜色" → swatch) and persist it.
fn set_active_space_color(ci: usize) {
    let Some((color, cname)) = SPACE_COLORS.get(ci) else {
        return;
    };
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        let idx = ui.active_space.min(ui.spaces.len().saturating_sub(1));
        let Some(space) = ui.spaces.get_mut(idx) else {
            return;
        };
        space.color = *color;
        let name = space.name.clone();
        save_spaces(ui);
        update_space_button(ui);
        dbg_ui!("[rmb-space] colour {cname} for space {name}");
    });
}

fn space_dialog_set_status(text: &str) {    SPACE_DIALOG.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            set_label_text(&ui.status, text);
        }
    });
}

fn space_dialog_save() {
    let Some((mode, name, color)) = SPACE_DIALOG.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        Some((
            ui.mode,
            CefString::from(&ui.name.text()).to_string(),
            ui.pending_color,
        ))
    }) else {
        return;
    };
    let name = name.trim().to_string();
    if name.is_empty() {
        space_dialog_set_status("⚠ 请输入空间名称");
        return;
    }
    if name.chars().count() > 24 {
        space_dialog_set_status("⚠ 名称太长了，最多 24 个字");
        return;
    }
    match mode {
        SpaceDialogMode::New => {
            let mut task = RmbAddSpaceNamedTask::new(name, color);
            post_task(ThreadId::UI, Some(&mut task));
            space_dialog_close_now();
        }
        SpaceDialogMode::Rename(id) => {
            let ok = UI.with(|cell| {
                let mut borrow = cell.borrow_mut();
                let Some(ui) = borrow.as_mut() else {
                    return false;
                };
                let Some(space) = ui.spaces.iter_mut().find(|s| s.id == id) else {
                    return false;
                };
                space.name = name;
                space.color = color;
                save_spaces(ui);
                update_space_button(ui);
                true
            });
            if ok {
                dbg_ui!("[rmb-space] renamed space id={id}");
                space_dialog_close_now();
            } else {
                space_dialog_set_status("⚠ 空间不存在（可能已被删除）");
            }
        }
    }
}

wrap_window_delegate! {
    struct RmbSpaceDialogWindowDelegate {
        root: RefCell<Option<Panel>>,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 460, height: 250 }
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
            window.show();
            window.center_window(Some(&Size { width: 460, height: 250 }));
            SPACE_DIALOG.with(|cell| {
                if let Some(ui) = cell.borrow().as_ref() {
                    ui.name.request_focus();
                    ui.name.select_all(1);
                }
            });
        }
        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            SPACE_DIALOG.with(|cell| {
                cell.borrow_mut().take();
            });
            self.root.borrow_mut().take();
            dbg_ui!("[rmb-space] dialog destroyed");
        }
        fn can_resize(&self, _window: Option<&mut Window>) -> i32 {
            0
        }
        fn can_maximize(&self, _window: Option<&mut Window>) -> i32 {
            0
        }
        fn can_minimize(&self, _window: Option<&mut Window>) -> i32 {
            0
        }
        fn can_close(&self, _window: Option<&mut Window>) -> i32 {
            1
        }
    }
}

fn close_space_dialog() {
    let win = SPACE_DIALOG.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if let Some(w) = win {
        if w.is_closed() == 0 {
            w.close();
        }
    }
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
    dbg_ui!("[rmb-bm] toggle_bookmark_active");
    let changed = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return false;
        };
        let Some(tab) = ui.active_tab() else {
            dbg_ui!("[rmb-bm] toggle: no active tab");
            return false;
        };
        let (url, title) = (tab.url.clone(), tab.title.clone());
        if !bookmarks::is_bookmarkable(&url) {
            dbg_ui!("[rmb-bm] toggle: not bookmarkable url={url}");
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
        let idx = bookmarks::local_position(&ui.bookmarks, url)
            .or_else(|| bookmarks::position(&ui.bookmarks, url));
        if let Some(idx) = idx {
            let mut meta = ui.bookmarks_meta.clone();
            if bookmarks::remove_at(&mut ui.bookmarks, &mut meta, idx).is_some() {
                ui.bookmarks_meta = meta;
                bookmarks::save(&ui.profile_dir, &ui.bookmarks);
                bookmarks::save_meta(&ui.profile_dir, &ui.bookmarks_meta);
                update_star(ui);
                dbg_ui!("[rmb-bm] removed url={url} count={}", ui.bookmarks.len());
            }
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
        folder: String,
    }
    impl MenuModelDelegate {
        fn execute_command(
            &self,
            _menu_model: Option<&mut MenuModel>,
            command_id: i32,
            _event_flags: EventFlags,
        ) {
            match command_id {
                BM_CMD_NEW_BOOKMARK => {
                    open_bookmark_manager(BmPreset::NewBookmark {
                        folder: self.folder.clone(),
                    });
                    return;
                }
                BM_CMD_NEW_FOLDER => {
                    open_bookmark_manager(BmPreset::NewFolder {
                        parent: self.folder.clone(),
                    });
                    return;
                }
                BM_CMD_MANAGE => {
                    open_bookmark_manager(BmPreset::SelectFolder(self.folder.clone()));
                    return;
                }
                _ => {}
            }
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
            dbg_ui!("[rmb-bm] star pressed");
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

/// In-memory request context for incognito tabs: empty cache path => cookies, localStorage and
/// cache live only in memory and vanish when the context is dropped.
fn create_incognito_context() -> Option<RequestContext> {
    let settings = RequestContextSettings {
        cache_path: CefString::from(""),
        persist_session_cookies: 0,
        ..Default::default()
    };
    let ctx = request_context_create_context(Some(&settings), None);
    dbg_ui!("[rmb-mode] in-memory incognito context ok={}", ctx.is_some());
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
    let (id, insert_index, incognito) = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        ui.next_tab_id += 1;
        let space = ui.active_space_ref()?;
        Some((ui.next_tab_id, space.tabs.len(), space.incognito))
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
        incognito,
    };

    let inserted = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return false;
        };
        // Tabs go after the two leading chips and before the "+" button at the end.
        ui.tab_bar.add_child_view_at(
            Some(&mut panel_view),
            insert_index as i32 + TAB_BAR_LEADING,
        );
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
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        let idx = ui.active_space.min(ui.spaces.len().saturating_sub(1));
        let space = ui.spaces.get_mut(idx)?;
        if space.incognito {
            if space.incognito_ctx.is_none() {
                space.incognito_ctx = create_incognito_context();
            }
            space.incognito_ctx.clone()
        } else {
            space.context.clone()
        }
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
    update_star(ui);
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
    let (name, color) = UI.with(|cell| {
        let borrow = cell.borrow();
        borrow
            .as_ref()
            .map(|ui| {
                (
                    format!("Space {}", ui.next_space_id + 1),
                    SPACE_COLORS[ui.spaces.len() % SPACE_COLORS.len()].0,
                )
            })
            .unwrap_or_else(|| ("Space 1".to_string(), SPACE_COLORS[0].0))
    });
    add_space_now_named(name, color);
}

fn add_space_now_named(name: String, color: u32) {
    let created = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return false;
        };
        ui.next_space_id += 1;
        let id = ui.next_space_id;
        let context = create_space_context(&ui.profile_dir, id);
        dbg_ui!("[rmb-space] add space id={id} name={name} color={color:08x}");
        ui.spaces.push(SpaceState {
            id,
            name,
            color,
            tabs: Vec::new(),
            active_id: None,
            context,
            incognito: false,
            incognito_ctx: None,
        });
        ui.active_space = ui.spaces.len() - 1;
        save_spaces(ui);
        rebuild_tab_bar(ui);
        update_tab_styles(ui);
        true
    });
    if created {
        open_new_tab("about:blank");
    }
}

/// Close every browser of the active Space and drop the Space (menu "🗑 删除当前空间").
fn remove_active_space_now() {
    struct Closing {
        browsers: Vec<(Option<Browser>, BrowserView)>,
    }
    let outcome: Option<(Closing, String, bool)> = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return None;
        };
        if ui.spaces.len() <= 1 {
            dbg_ui!("[rmb-space] delete refused: only one space");
            return None;
        }
        let idx = ui.active_space.min(ui.spaces.len() - 1);
        let removed = ui.spaces.remove(idx);
        let new_idx = idx.min(ui.spaces.len() - 1);
        ui.active_space = new_idx;
        // Detach the shown browser view if it belonged to the removed Space.
        if let Some(shown) = ui.shown_tab {
            if let Some(t) = removed.tabs.iter().find(|t| t.id == shown) {
                let mut bv = View::from(&t.browser_view);
                ui.content.remove_child_view(Some(&mut bv));
            }
            ui.shown_tab = None;
        }
        let mut browsers = Vec::new();
        for t in removed.tabs.iter() {
            browsers.push((t.browser_view.browser(), t.browser_view.clone()));
        }
        let name = ui.active_space_ref().map(|s| s.name.clone()).unwrap_or_default();
        rebuild_tab_bar(ui);
        update_tab_styles(ui);
        save_spaces(ui);
        let active = ui.active_space_ref().and_then(|s| s.active_id);
        show_tab_in_content(ui, active);
        let need_tab = active.is_none();
        dbg_ui!(
            "[rmb-space] removed space idx={idx} closed_tabs={} now={name} need_tab={need_tab}",
            browsers.len()
        );
        Some((Closing { browsers }, name, need_tab))
    });
    if let Some((closing, _name, need_tab)) = outcome {
        // Close browsers only after the UI borrow is released (close callbacks re-enter UI).
        for (browser, _view) in closing.browsers.iter() {
            let Some(host) = browser.as_ref().and_then(|b| b.host()) else {
                continue;
            };
            if host.try_close_browser() == 0 {
                host.close_browser(1);
            }
        }
        drop(closing);
        if need_tab {
            open_new_tab("about:blank");
        }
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
        let profile_dir = ui.profile_dir.clone();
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
        if !tab.incognito && history::is_recordable(&tab.url) {
            HIST_STORE.with(|cell| {
                let mut store = cell.borrow_mut();
                history::push_closed(&mut store, &tab.url, &tab.title);
                history::save(&profile_dir, &store);
            });
        }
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
        let profile_dir = ui.profile_dir.clone();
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
        if !tab.incognito && history::is_recordable(&tab.url) {
            let url = tab.url.clone();
            HIST_STORE.with(|cell| {
                let mut store = cell.borrow_mut();
                history::update_title(&mut store, &url, &full);
                history::save(&profile_dir, &store);
            });
        }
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
        let profile_dir = ui.profile_dir.clone();
        let active_space = ui.active_space;
        let active_id = ui.spaces[si].active_id;
        let tab = &mut ui.spaces[si].tabs[ti];
        tab.browser_id = Some(browser_id);
        tab.url = url.to_string();
        if !tab.incognito && history::is_recordable(url) {
            HIST_STORE.with(|cell| {
                let mut store = cell.borrow_mut();
                history::record_visit(&mut store, url, "");
                history::save(&profile_dir, &store);
            });
        }
        let is_active = si == active_space && active_id == Some(tab.id);
        if is_active {
            ui.address
                .set_text(Some(&CefString::from(visible_url(url))));
            update_star(ui);
        }
        if debug_ui() {
            let fmt = |r: Rect| format!("({},{},{}x{})", r.x, r.y, r.width, r.height);
            dbg_ui!(
                "[rmb-geom] space_btn={} mode_btn={} tab_bar={} content={} children={}",
                fmt(View::from(&ui.space_chip).bounds()),
                fmt(View::from(&ui.mode_chip).bounds()),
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
                rmb_log!(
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
    let script = vault::autofill_script(&c.username, &c.password);
    // Login forms (e.g. Aliyun) can live in a cross-origin iframe; a manual Fill reaches every
    // frame of the tab that looks like a same-site login frame, not just the main frame.
    let mut ids = CefStringList::new();
    browser.frame_identifiers(Some(&mut ids));
    let mut frames: Vec<Frame> = ids
        .into_iter()
        .filter_map(|id| browser.frame_by_identifier(Some(&CefString::from(id.as_str()))))
        .collect();
    if !frames.iter().any(|f| f.is_main() != 0) {
        if let Some(f) = browser.main_frame() {
            frames.insert(0, f);
        }
    }
    if frames.is_empty() {
        set_vault_status("Active tab has no frame yet.");
        return;
    }
    let mut filled = 0usize;
    for frame in frames {
        let frame_url = CefString::from(&frame.url()).to_string();
        if frame.is_main() == 0 {
            let Some(host) = vault::host_of(&frame_url) else {
                continue;
            };
            if !vault::frame_may_host_login(&frame_url) || !vault::same_site_for_frame(&c, &host) {
                continue;
            }
        }
        frame.execute_java_script(Some(&CefString::from(script.as_str())), None, 0);
        filled += 1;
    }
    dbg_ui!("[rmb-vault] fill idx={idx} site={} frames={filled}", c.site);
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

    let mut import_delegate = RmbVaultImportButton::new();
    let import_button =
        label_button_create(Some(&mut import_delegate), Some(&CefString::from("Import")))
            .expect("vault import button");
    import_button.set_tooltip_text(Some(&CefString::from(
        "Import bookmarks & saved passwords from Edge / Chrome / 360 / Quark / other browsers on this PC (local only)",
    )));
    let backup_button = backup_ui::make_vault_backup_button().expect("vault backup button");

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
    let mut import_view = View::from(&import_button);
    header.add_child_view(Some(&mut import_view));
    let mut backup_view = View::from(&backup_button);
    header.add_child_view(Some(&mut backup_view));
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

/// Inject the matching login (if any) into a freshly loaded frame.
///
/// `top_url` (the main-frame URL) picks the credential; `frame` may be a same-site login
/// iframe (Aliyun's account.aliyun.com embeds passport.aliyun.com/havanaone/login). The
/// password script itself waits for SPA-rendered fields, so injecting at `load_end` is safe.
fn autofill_for_frame(top_url: &str, frame: &mut Frame, is_main: bool) -> bool {
    if !(top_url.starts_with("http://") || top_url.starts_with("https://")) {
        return false;
    }
    let frame_url = CefString::from(&frame.url()).to_string();
    if !(frame_url.starts_with("http://") || frame_url.starts_with("https://")) {
        return false;
    }
    if !is_main && !vault::frame_may_host_login(&frame_url) {
        return false;
    }
    if !ensure_vault_data() {
        return false;
    }
    let cred = VAULT_DATA.with(|d| {
        d.borrow().as_ref().and_then(|v| {
            let c = vault::find_for_url(&v.entries, top_url)?;
            if !is_main {
                let frame_host = vault::host_of(&frame_url)?;
                if !vault::same_site_for_frame(c, &frame_host) {
                    return None;
                }
            }
            Some(c.clone())
        })
    });
    let Some(c) = cred else {
        return false;
    };
    let script = vault::autofill_script(&c.username, &c.password);
    frame.execute_java_script(Some(&CefString::from(script.as_str())), None, 0);
    dbg_ui!(
        "[rmb-vault] autofill top={top_url} frame={frame_url} -> {}",
        c.site
    );
    true
}

wrap_load_handler! {
    struct RmbLoadHandler;

    impl LoadHandler {
        fn on_load_end(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _http_status_code: i32,
        ) {
            let Some(frame) = frame else {
                return;
            };
            let frame_url = CefString::from(&frame.url()).to_string();
            if frame.is_main() != 0 {
                autofill_for_frame(&frame_url, frame, true);
                return;
            }
            let Some(browser) = browser else {
                return;
            };
            let Some(main) = browser.main_frame() else {
                return;
            };
            let top_url = CefString::from(&main.url()).to_string();
            autofill_for_frame(&top_url, frame, false);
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
    struct RmbVaultImportButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 84, height: 30 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            vault_import_now();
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
                window.set_accelerator(CMD_HISTORY, 0x41, 1, 1, 0, 1); // Ctrl+Shift+A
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
                // Main window is going away; close helper windows and stop tab bookkeeping
                // before CEF tears browsers down.
                close_vault_window();
                close_bookmark_manager();
                close_space_dialog();
                close_history_panel();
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
                CMD_HISTORY => {
                    let mut task = RmbHistOpenTask::new();
                    post_task(ThreadId::UI, Some(&mut task));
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

wrap_request_handler! {
    struct RmbRequestHandler;

    impl RequestHandler {
        /// Local devices (routers, NAS boxes, printers, intranet panels) almost always serve
        /// a self-signed certificate and many of them redirect their plain http page to
        /// https. Chromium's default is to stop on "Your connection is not private" with no
        /// way forward in an embedded browser, so accept the certificate for local hosts and
        /// let the page load. Public sites keep the normal error.
        fn on_certificate_error(
            &self,
            _browser: Option<&mut Browser>,
            cert_error: Errorcode,
            request_url: Option<&CefString>,
            _ssl_info: Option<&mut Sslinfo>,
            callback: Option<&mut Callback>,
        ) -> i32 {
            let url = request_url.map(|u| u.to_string()).unwrap_or_default();
            if is_local_url(&url) {
                rmb_log!("[rmb-cert] allow local self-signed cert (err={cert_error:?}) url={url}");
                if let Some(cb) = callback {
                    cb.cont();
                }
                return 1;
            }
            rmb_log!("[rmb-cert] reject cert (err={cert_error:?}) url={url}");
            0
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

        fn request_handler(&self) -> Option<RequestHandler> {
            Some(RmbRequestHandler::new())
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
            toolbar.set_background_color(COLOR_TOOLBAR);
            for button in [&back, &forward, &reload] {
                if let Some(chip) = make_tool_chip(View::from(button)) {
                    let mut cv = View::from(&chip);
                    toolbar.add_child_view(Some(&mut cv));
                }
            }
            let mut address_view = View::from(&address);
            toolbar.add_child_view(Some(&mut address_view));
            toolbar_layout.set_flex_for_view(Some(&mut address_view), 1);
            if let Some(chip) = make_tool_chip(View::from(&star_button)) {
                let mut cv = View::from(&chip);
                toolbar.add_child_view(Some(&mut cv));
            }
            if let Some(chip) = make_tool_chip(View::from(&key_button)) {
                let mut cv = View::from(&chip);
                toolbar.add_child_view(Some(&mut cv));
            }

            let profile_dir = {
                let exe_dir = std::env::current_exe()
                    .ok()
                    .and_then(|p| p.parent().map(|d| d.to_path_buf()))
                    .unwrap_or_else(|| PathBuf::from("."));
                std::env::var("RMB_USER_DATA_DIR")
                    .map(PathBuf::from)
                    .unwrap_or_else(|_| exe_dir.join("rmb-shell-data"))
            };
            HIST_STORE.with(|cell| {
                *cell.borrow_mut() = history::load(&profile_dir);
            });

            // --- leading chips of the tab bar: compact Space icon + left mode button ---
            // (no separate Space row any more: `● ▾` opens the Space menu, ▾/▴/✕ is the
            //  history & search / incognito button)
            let mut space_button_delegate = RmbSpaceMenuButton::new();
            let space_button = menu_button_create(
                Some(&mut space_button_delegate),
                Some(&CefString::from("● ▾")),
            )
            .expect("create space menu button");
            let space_chip = panel_create(None).expect("create space chip");
            space_chip.set_background_color(COLOR_TAB_BAR);
            space_chip
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 1,
                    between_child_spacing: 0,
                    inside_border_horizontal_spacing: 2,
                    inside_border_vertical_spacing: 2,
                    cross_axis_alignment: AxisAlignment::CENTER,
                    default_flex: 0,
                    ..Default::default()
                }))
                .expect("space chip layout");
            {
                let mut v = View::from(&space_button);
                space_chip.add_child_view(Some(&mut v));
            }

            let mut mode_delegate = RmbModeButton::new();
            let mode_button =
                label_button_create(Some(&mut mode_delegate), Some(&CefString::from("▾")))
                    .expect("create mode button");
            let mode_chip = panel_create(None).expect("create mode chip");
            mode_chip.set_background_color(COLOR_TAB_BAR);
            mode_chip
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 1,
                    between_child_spacing: 0,
                    inside_border_horizontal_spacing: 2,
                    inside_border_vertical_spacing: 2,
                    cross_axis_alignment: AxisAlignment::CENTER,
                    default_flex: 0,
                    ..Default::default()
                }))
                .expect("mode chip layout");
            {
                let mut v = View::from(&mode_button);
                mode_chip.add_child_view(Some(&mut v));
            }
            {
                let space_chip_view = View::from(&space_chip);
                register_hover(
                    true,
                    &space_chip_view,
                    &space_chip,
                    COLOR_TAB_BAR,
                    COLOR_MODE_HOVER,
                    COLOR_MODE_PRESSED,
                );
                let mode_chip_view = View::from(&mode_chip);
                register_mode_hover(&mode_chip_view, &mode_chip);
            }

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
            let mut initial_meta = bookmarks::load_meta(&profile_dir);
            let meta_before = initial_meta.clone();
            if let Some(n) = bookmarks::sync_from_edge(&mut initial_bookmarks, &mut initial_meta) {
                if initial_bookmarks != saved_bookmarks {
                    bookmarks::save(&profile_dir, &initial_bookmarks);
                }
                if initial_meta != meta_before {
                    bookmarks::save_meta(&profile_dir, &initial_meta);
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

            // --- spaces: restore saved names/colours (or start with Space 1) ---
            let saved_spaces = load_saved_spaces(&profile_dir);
            let mut spaces: Vec<SpaceState> = Vec::new();
            let mut next_space_id = 1u64;
            for s in &saved_spaces {
                next_space_id = next_space_id.max(s.id);
                let context = create_space_context(&profile_dir, s.id);
                spaces.push(SpaceState {
                    id: s.id,
                    name: s.name.clone(),
                    color: s.color,
                    tabs: Vec::new(),
                    active_id: None,
                    context,
                    incognito: false,
                    incognito_ctx: None,
                });
            }

            // Publish handles before the first tab is created.
            UI.with(|cell| {
                *cell.borrow_mut() = Some(UiHandles {
                    space_button: space_button.clone(),
                    space_chip: space_chip.clone(),
                    mode_button: mode_button.clone(),
                    mode_chip: mode_chip.clone(),
                    panel_open: false,
                    tab_bar: tab_bar.clone(),
                    content: content.clone(),
                    content_layout,
                    address: address.clone(),
                    star_button: star_button.clone(),
                    key_button: key_button.clone(),
                    bookmarks_bar: bookmarks_bar.clone(),
                    bookmarks: initial_bookmarks,
                    bookmarks_meta: initial_meta,
                    plus_button: new_tab_button.clone(),
                    spaces,
                    active_space: 0,
                    shown_tab: None,
                    next_tab_id: 0,
                    next_space_id,
                    profile_dir,
                });
            });
            UI.with(|cell| {
                let mut borrow = cell.borrow_mut();
                if let Some(ui) = borrow.as_mut() {
                    rebuild_tab_bar(ui);
                    update_tab_styles(ui);
                }
            });
            rebuild_bookmarks_bar_now();

            // First tab.
            open_new_tab(&start_url);

            // --- root layout: tab bar (with Space icon + mode button), toolbar, bookmarks, content ---
            let root = panel_create(None).expect("create root panel");
            let root_layout = root
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 0,
                    cross_axis_alignment: AxisAlignment::STRETCH,
                    default_flex: 0,
                    ..Default::default()
                }))
                .expect("root box layout");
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
            start_update_check();
            start_import_check();
        }
    }
}

wrap_app! {
    pub struct RmbApp;

    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(RmbBrowserProcessHandler::new())
        }

        /// Keep Chromium's native theme (views, menus, text fields, scrollbars, error
        /// pages) in the light palette no matter what Windows' app colour mode is. Without
        /// this, a machine in dark app mode renders half of this chrome light (the colours
        /// painted by hand below) and half dark (everything CEF themes), which looks broken.
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            if let Some(cmd) = command_line {
                let switch = CefString::from("force-light-mode");
                if cmd.has_switch(Some(&switch)) == 0 {
                    cmd.append_switch(Some(&switch));
                }
            }
        }
    }
}

// ---------------------------------------------------------------- startup update check
//
// A few seconds after the first window appears, fetch `update.json` on a background thread.
// If it advertises a newer version than APP_VERSION, ask (native prompt) whether to download
// the installer. `RMB_UPDATE_URL` overrides the manifest list (semicolon-separated; empty
// disables the check) for testing or a self-hosted mirror.

fn update_manifest_urls() -> Vec<String> {
    match std::env::var("RMB_UPDATE_URL") {
        Ok(v) => v
            .split(';')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        Err(_) => UPDATE_MANIFEST_URLS.iter().map(|s| s.to_string()).collect(),
    }
}

/// Prompt at most once per new version per 24h (so "稍后" does not nag on every launch).
fn update_should_prompt(profile_dir: &std::path::Path, version: &str) -> bool {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct State {
        version: String,
        at: u64,
    }
    if let Ok(s) = std::fs::read_to_string(profile_dir.join("update-state.json")) {
        if let Ok(st) = serde_json::from_str::<State>(&s) {
            if st.version == version && history::now_secs().saturating_sub(st.at) < 24 * 3600 {
                return false;
            }
        }
    }
    true
}

fn update_mark_prompted(profile_dir: &std::path::Path, version: &str) {
    #[derive(serde::Serialize)]
    struct State<'a> {
        version: &'a str,
        at: u64,
    }
    if let Ok(s) = serde_json::to_string(&State {
        version,
        at: history::now_secs(),
    }) {
        let _ = std::fs::write(profile_dir.join("update-state.json"), s);
    }
}

wrap_task! {
    struct RmbUpdatePromptTask {
        version: String,
        notes: String,
        url: String,
        file: String,
        page: String,
        sha256: String,
        manual: bool,
    }
    impl Task {
        fn execute(&self) {
            show_update_prompt(
                &self.version,
                &self.notes,
                &self.url,
                &self.file,
                &self.page,
                &self.sha256,
                self.manual,
            );
        }
    }
}

/// Opens the download guide in a new tab on the UI thread (safe to call from worker threads).
fn post_open_guide(url: String) {
    let mut task = RmbOpenGuideTask::new(url);
    post_task(ThreadId::UI, Some(&mut task));
}

wrap_task! {
    struct RmbOpenGuideTask {
        url: String,
    }
    impl Task {
        fn execute(&self) {
            if open_new_tab(&self.url).is_none() {
                navigate_active_tab(&self.url);
            }
            rmb_log!("[rmb-update] opened download guide {}", self.url);
        }
    }
}

// Result of a manual "检查更新" (startup checks stay silent).
wrap_task! {
    struct RmbUpdateDoneTask {
        manual: bool,
        latest: String,
    }
    impl Task {
        fn execute(&self) {
            if !self.manual {
                return;
            }
            if self.latest.is_empty() {
                let guide = download_guide_url("");
                if update_confirm(
                    "RMB Browser 更新",
                    &format!("检查更新失败，连不上更新服务。\n\n打开下载页手动下载？\n{guide}"),
                ) {
                    if open_new_tab(&guide).is_none() {
                        navigate_active_tab(&guide);
                    }
                }
            } else {
                update_message(
                    "RMB Browser 更新",
                    &format!("当前已是最新版本 v{APP_VERSION}（线上 v{}）。", self.latest),
                );
                rmb_log!("[rmb-update] manual check: up to date (latest={})", self.latest);
            }
        }
    }
}

/// Run a local exe (the installer) with the shell; returns whether the shell call succeeded.
#[cfg(windows)]
fn shell_open(path: &str) -> bool {
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let verb = wide("open");
    let target = wide(path);
    let r = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    r as isize > 32
}

/// True when an update url points straight at an installer .exe (as opposed to a web page).
fn is_installer_url(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    path.to_ascii_lowercase().ends_with(".exe")
}

#[cfg(windows)]
fn update_message(title: &str, text: &str) {
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let (wt, wc) = (wide(text), wide(title));
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            wt.as_ptr(),
            wc.as_ptr(),
            windows_sys::Win32::UI::WindowsAndMessaging::MB_OK
                | MB_ICONINFORMATION
                | MB_TOPMOST,
        );
    }
}

/// Yes/No prompt used by the manual update check.
#[cfg(windows)]
fn update_confirm(title: &str, text: &str) -> bool {
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let wt = wide(text);
    let wc = wide(title);
    let hwnd: windows_sys::Win32::Foundation::HWND = MAIN_WINDOW_HWND.load(Ordering::Relaxed) as _;
    let answer = unsafe {
        MessageBoxW(
            hwnd,
            wt.as_ptr(),
            wc.as_ptr(),
            MB_YESNO | MB_ICONINFORMATION | MB_TOPMOST | MB_SETFOREGROUND,
        )
    };
    answer == IDYES
}

#[cfg(not(windows))]
fn update_confirm(_title: &str, _text: &str) -> bool {
    false
}

#[cfg(windows)]
fn update_installer_name(version: &str, url: &str) -> String {
    let from_url = url.split(['?', '#']).next().unwrap_or(url).rsplit(['/', '\\']).next().unwrap_or("");
    if from_url.to_ascii_lowercase().ends_with(".exe") && from_url.len() < 80 {
        from_url.to_string()
    } else {
        format!("RMB-Browser-Setup-{version}.exe")
    }
}

/// "是" on the update prompt:
/// 1. If the manifest points at a reachable installer file (e.g. a mapped OEC share), copy it
///    to %TEMP% and run it — the NSIS installer stops the running browser, upgrades in place
///    and keeps the profile (bookmarks / spaces / history).
/// 2. If `url` is a direct installer link, download it to %TEMP%, verify the optional SHA-256
///    from the manifest, then run it.
/// 3. If `url` is a page, open it in a new tab.
/// 4. Otherwise (or whenever a step fails) open the download guide page (`page` / built-in).
#[cfg(windows)]
fn update_apply(version: &str, file: &str, url: &str, page: &str, sha256: &str) {
    let guide = download_guide_url(page);
    let sha = sha256.trim().to_string();
    let file = file.trim();
    if !file.is_empty() {
        let src = PathBuf::from(file);
        if src.exists() {
            let version = version.to_string();
            let file_owned = file.to_string();
            let sha = sha.clone();
            let guide_t = guide.clone();
            std::thread::spawn(move || {
                let tmp_dir = std::env::var_os("TEMP")
                    .map(PathBuf::from)
                    .unwrap_or_else(std::env::temp_dir);
                let name = src
                    .file_name()
                    .map(|n| n.to_os_string())
                    .unwrap_or_else(|| std::ffi::OsString::from(format!("RMB-Browser-Setup-{version}.exe")));
                let dest = tmp_dir.join(name);
                let copied = std::fs::copy(&src, &dest).is_ok();
                if copied && !sha.is_empty() {
                    if let Err(e) = update::verify_file_sha256(&dest, &sha) {
                        let _ = std::fs::remove_file(&dest);
                        rmb_log!("[rmb-update] sha256 mismatch (file): {e}");
                        update_message(
                            "RMB Browser 更新",
                            &format!("安装包校验没通过，已删除：{e}\n\n请从下载页重新下载：\n{guide_t}"),
                        );
                        post_open_guide(guide_t);
                        return;
                    }
                }
                let ok = if copied { shell_open(&dest.to_string_lossy()) } else { shell_open(&file_owned) };
                rmb_log!("[rmb-update] launch installer ok={ok} src={file_owned}");
                if !ok {
                    update_message(
                        "RMB Browser 更新",
                        &format!("打不开安装程序。\n\n请从下载页重新下载：\n{guide_t}"),
                    );
                    post_open_guide(guide_t);
                }
            });
            return;
        }
        rmb_log!("[rmb-update] installer not reachable: {file}");
    }
    let url = url.trim();
    if !url.is_empty() && is_installer_url(url) {
        let version_for_thread = version.to_string();
        let url_owned = url.to_string();
        let guide_t = guide.clone();
        std::thread::spawn(move || {
            let tmp_dir = std::env::var_os("TEMP")
                .map(PathBuf::from)
                .unwrap_or_else(std::env::temp_dir);
            let dest = tmp_dir.join(update_installer_name(&version_for_thread, &url_owned));
            rmb_log!("[rmb-update] downloading installer {url_owned} -> {}", dest.display());
            match update::download(&url_owned, &dest) {
                Ok(bytes) => {
                    if !sha.is_empty() {
                        if let Err(e) = update::verify_file_sha256(&dest, &sha) {
                            let _ = std::fs::remove_file(&dest);
                            rmb_log!("[rmb-update] sha256 mismatch: {e}");
                            update_message(
                                "RMB Browser 更新",
                                &format!("安装包校验没通过，已删除：{e}\n\n请从下载页重新下载：\n{guide_t}"),
                            );
                            post_open_guide(guide_t);
                            return;
                        }
                    }
                    let ok = shell_open(&dest.to_string_lossy());
                    rmb_log!(
                        "[rmb-update] downloaded {bytes} bytes, launch installer ok={ok} path={}",
                        dest.display()
                    );
                    if !ok {
                        update_message(
                            "RMB Browser 更新",
                            &format!(
                                "安装包已下载，但打不开安装程序：\n{}\n\n请手动双击运行，或从下载页重新下载：\n{guide_t}",
                                dest.display()
                            ),
                        );
                        post_open_guide(guide_t);
                    }
                }
                Err(e) => {
                    rmb_log!("[rmb-update] download failed: {e} url={url_owned}");
                    update_message(
                        "RMB Browser 更新",
                        &format!("下载安装包失败：{e}\n\n已给你打开下载页，也可以稍后重试：\n{guide_t}"),
                    );
                    post_open_guide(guide_t);
                }
            }
        });
        update_message(
            "RMB Browser 更新",
            &format!(
                "正在下载 v{version} 安装包…\n\n下载完成后会自动打开安装程序，书签、空间、历史、密码都会保留。"
            ),
        );
        return;
    }
    if !url.is_empty() {
        if open_new_tab(url).is_none() {
            navigate_active_tab(url);
        }
        return;
    }
    // No installer link in the manifest: show the download guide.
    if open_new_tab(&guide).is_none() {
        navigate_active_tab(&guide);
    }
}

#[cfg(windows)]
fn show_update_prompt(version: &str, notes: &str, url: &str, file: &str, page: &str, sha256: &str, manual: bool) {
    let profile_dir = UI.with(|ui| ui.borrow().as_ref().map(|u| u.profile_dir.clone()));
    if !manual {
        if let Some(dir) = &profile_dir {
            if !update_should_prompt(dir, version) {
                return;
            }
        }
    }
    let mut text = format!("发现新版本 v{version}（当前 v{APP_VERSION}）。\n");
    if !notes.is_empty() {
        text.push_str(&format!("\n{notes}\n"));
    }
    text.push_str("\n现在下载并安装？书签、空间、历史、密码都会保留。");
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let wtext = wide(&text);
    let wcap = wide("RMB Browser 更新");
    let hwnd: windows_sys::Win32::Foundation::HWND = MAIN_WINDOW_HWND.load(Ordering::Relaxed) as _;
    let answer = unsafe {
        MessageBoxW(
            hwnd,
            wtext.as_ptr(),
            wcap.as_ptr(),
            MB_YESNO | MB_ICONINFORMATION | MB_TOPMOST | MB_SETFOREGROUND,
        )
    };
    rmb_log!("[rmb-update] prompt version={version} answer={answer} manual={manual}");
    if let Some(dir) = &profile_dir {
        update_mark_prompted(dir, version);
    }
    if answer == IDYES {
        update_apply(version, file, url, page, sha256);
    }
}

#[cfg(not(windows))]
fn show_update_prompt(_version: &str, _notes: &str, _url: &str, _file: &str, _page: &str, _sha256: &str, _manual: bool) {}

/// Startup check: silent, runs once a few seconds after launch.
fn start_update_check() {
    spawn_update_check(false);
}

/// Manual check from the space menu: no 24h suppression, reports the result.
fn start_manual_update_check() {
    spawn_update_check(true);
}

fn spawn_update_check(manual: bool) {
    let urls = update_manifest_urls();
    if urls.is_empty() {
        if manual {
            update_message("RMB Browser 更新", "没有配置更新地址，无法检查更新。");
        }
        return;
    }
    std::thread::spawn(move || {
        // Let the window finish painting first; a slow network never blocks the UI.
        if !manual {
            std::thread::sleep(Duration::from_millis(2500));
        }
        let mut latest = String::new();
        for url in urls {
            let Ok(body) = update::fetch(&url) else { continue };
            let Some(manifest) = update::parse_manifest(&body) else { continue };
            latest = manifest.version.clone();
            if !update::version_gt(&manifest.version, APP_VERSION) {
                rmb_log!("[rmb-update] up to date (latest={}) manual={manual}", manifest.version);
                break;
            }
            rmb_log!(
                "[rmb-update] found {} (current {}), url={} manual={manual}",
                manifest.version,
                APP_VERSION,
                manifest.url
            );
            let mut task = RmbUpdatePromptTask::new(
                manifest.version,
                manifest.notes,
                manifest.url,
                manifest.file,
                manifest.page,
                manifest.sha256,
                manual,
            );
            post_task(ThreadId::UI, Some(&mut task));
            return;
        }
        if latest.is_empty() {
            rmb_log!("[rmb-update] check failed (no reachable manifest) manual={manual}");
        }
        let mut done = RmbUpdateDoneTask::new(manual, latest);
        post_task(ThreadId::UI, Some(&mut done));
    });
}

// ---------------------------------------------------------------- import from other browsers

wrap_task! {
    struct RmbImportTask {
        trigger: String,
        want_bookmarks: bool,
        want_passwords: bool,
        reply: Option<std::sync::mpsc::SyncSender<String>>,
    }
    impl Task {
        fn execute(&self) {
            let report = run_import_now(&self.trigger, self.want_bookmarks, self.want_passwords);
            if let Some(tx) = &self.reply {
                let payload = serde_json::json!({ "ok": true, "report": report });
                let _ = tx.send(payload.to_string());
            }
        }
    }
}

/// Runs right after startup (posted from `on_context_initialized`): imports bookmarks and saved
/// passwords from the other browsers on this PC into the profile. Repeated runs only pick up
/// what is new (URL / host+username de-duplication, tombstones for deleted entries).
fn start_import_check() {
    let mut task = RmbImportTask::new("startup".to_string(), true, true, None);
    post_task(ThreadId::UI, Some(&mut task));
}

/// Pull bookmarks (Edge sync + other Chromium browsers) and passwords (v10 / legacy DPAPI
/// logins + exported password CSV files in the download folder) into this profile. Persists and
/// refreshes the UI. Must be called on the UI thread.
fn run_import_now(trigger: &str, want_bookmarks: bool, want_passwords: bool) -> import::Report {
    let mut report = import::Report::default();
    let profile_dir = UI.with(|ui| ui.borrow().as_ref().map(|h| h.profile_dir.clone()));
    let Some(profile_dir) = profile_dir else {
        return report;
    };

    if want_bookmarks {
        let mut changed = false;
        let mut skipped = 0usize;
        UI.with(|cell| {
            let mut borrow = cell.borrow_mut();
            let Some(ui) = borrow.as_mut() else {
                return;
            };
            let before = ui.bookmarks.clone();
            let mut meta = ui.bookmarks_meta.clone();
            // Edge keeps its own live-synced folders; other browsers go under their own label.
            if let Some(n) = bookmarks::sync_from_edge(&mut ui.bookmarks, &mut meta) {
                dbg_ui!(
                    "[rmb-import] edge sync entries={n} total={}",
                    ui.bookmarks.len()
                );
            }
            let (added, skipped_n, notes) = import::import_bookmarks(&mut ui.bookmarks, &mut meta);
            report.bookmarks_added = added;
            skipped = skipped_n;
            report.notes.extend(notes);
            let meta_changed = meta != ui.bookmarks_meta;
            ui.bookmarks_meta = meta;
            if ui.bookmarks != before {
                bookmarks::save(&ui.profile_dir, &ui.bookmarks);
                changed = true;
            }
            if meta_changed {
                bookmarks::save_meta(&ui.profile_dir, &ui.bookmarks_meta);
                changed = true;
            }
            if changed {
                update_star(ui);
            }
        });
        report.bookmarks_skipped = skipped;
        if changed {
            schedule_bookmarks_refresh();
        }
    }

    if want_passwords && ensure_vault_data() {
        let mut state = import::load_state(&profile_dir);
        let mut added = 0usize;
        let mut existing_n = 0usize;
        let mut app_bound = 0usize;
        let mut failed = 0usize;
        let mut notes: Vec<String> = Vec::new();
        let mut vault_changed = false;
        VAULT_DATA.with(|d| {
            let mut borrow = d.borrow_mut();
            if let Some(v) = borrow.as_mut() {
                let (new_creds, summary) = import::import_passwords(&v.entries, &mut state);
                added = summary.added;
                existing_n = summary.existing;
                app_bound = summary.app_bound;
                failed = summary.failed;
                notes = summary.notes;
                if !new_creds.is_empty() {
                    v.entries.extend(new_creds);
                    vault_changed = true;
                }
            }
        });
        if vault_changed {
            persist_vault();
        }
        import::save_state(&profile_dir, &state);
        report.passwords_added = added;
        report.passwords_existing = existing_n;
        report.passwords_app_bound = app_bound;
        report.passwords_failed = failed;
        report.notes.extend(notes);
        if vault_changed {
            // Keep an open vault window in sync (the list is rebuilt from VAULT_DATA).
            let vault_open = VAULT_UI.with(|c| c.borrow().is_some());
            if vault_open {
                vault_refresh_list();
            }
        }
    }

    rmb_log!("[rmb-import] trigger={trigger} {}", report.describe());
    report
}

/// "Import" button in the vault window: import now and show the result in the status line.
fn vault_import_now() {
    let report = run_import_now("vault-button", true, true);
    vault_refresh_list();
    set_vault_status(&report.summary());
    dbg_ui!("[rmb-import] vault button {}", report.describe());
}

/// "⇣ 导入其它浏览器" button in the bookmark manager.
fn bm_import_now() {
    let report = run_import_now("bookmark-manager", true, true);
    bm_rebuild_rows();
    bm_status(&report.summary());
    dbg_ui!("[rmb-import] bookmark manager {}", report.describe());
}

fn main() {
    // CEF API version must be registered before any other CEF call.
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    let args = args::Args::new();
    let Some(cmd_line) = args.as_cmd_line() else {
        rmb_log!("rmb-shell: failed to parse command line");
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

    let cef_log = CefString::from(normalized_dir(&data_dir.join("cef.log")).as_str());
    let mut app = RmbApp::new();
    let settings = Settings {
        no_sandbox: 1,
        remote_debugging_port: debug_port,
        cache_path: cache,
        log_file: cef_log,
        log_severity: LogSeverity::ERROR,
        ..Default::default()
    };

    rmb_log!(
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
    start_hover_poller();

    run_message_loop();
    // Drop UI-thread CEF handles before shutting CEF down.
    UI.with(|ui| {
        ui.borrow_mut().take();
    });
    shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_addresses_stay_on_http() {
        assert_eq!(normalize_address("192.168.1.2"), "http://192.168.1.2");
        assert_eq!(
            normalize_address("192.168.1.2:8080/admin"),
            "http://192.168.1.2:8080/admin"
        );
        assert_eq!(normalize_address("10.0.0.5"), "http://10.0.0.5");
        assert_eq!(normalize_address("localhost:3000"), "http://localhost:3000");
        assert_eq!(normalize_address("oec:8080"), "http://oec:8080");
        assert!(normalize_address("oec").starts_with("https://www.bing.com/search?q="));
        assert_eq!(normalize_address("nas.local/files"), "http://nas.local/files");
        assert_eq!(normalize_address("http://192.168.1.2"), "http://192.168.1.2");
        assert_eq!(normalize_address("127.0.0.1"), "http://127.0.0.1");
    }

    #[test]
    fn public_domains_default_to_https() {
        assert_eq!(normalize_address("bing.com"), "https://bing.com");
        assert_eq!(
            normalize_address("example.org/path?q=1"),
            "https://example.org/path?q=1"
        );
        assert_eq!(normalize_address("https://example.com"), "https://example.com");
        assert!(normalize_address("weather today").starts_with("https://www.bing.com/search?q="));
    }

    #[test]
    fn local_https_certs_are_accepted() {
        assert!(is_local_url("https://192.168.1.2/"));
        assert!(is_local_url("https://192.168.1.2:8443/admin"));
        assert!(is_local_url("https://localhost:9443/"));
        assert!(is_local_url("https://nas.local/"));
        assert!(is_local_url("wss://192.168.1.2:8080/ws"));
        assert!(!is_local_url("https://example.com/"));
        assert!(!is_local_url("https://www.bing.com/search?q=192.168.1.2"));
        assert!(!is_local_url("http://192.168.1.2/"));
    }

    #[test]
    fn installer_urls_are_recognized() {
        assert!(is_installer_url("http://10.126.126.2/RMB-Browser-Setup-0.2.0.exe"));
        assert!(is_installer_url("https://example.com/a/setup.EXE?x=1"));
        assert!(!is_installer_url("https://github.com/landline909/rust-mcp-browser/releases"));
        assert!(!is_installer_url("https://example.com/download?file=setup.exe"));
        assert_eq!(
            update_installer_name("0.3.0", "http://10.126.126.2/RMB-Browser-Setup-0.3.0.exe"),
            "RMB-Browser-Setup-0.3.0.exe"
        );
        assert_eq!(update_installer_name("0.3.0", ""), "RMB-Browser-Setup-0.3.0.exe");
    }
}
