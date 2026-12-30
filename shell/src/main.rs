//! RMB Shell — a minimal native browser window built on Chromium Embedded Framework (CEF).
//!
//! This is the P1 milestone of rust-mcp-browser: a self-hosted browser shell written in Rust
//! that exposes a DevTools (CDP) endpoint so the MCP server can drive it.
//!
//! Usage:
//!   rmb-shell [--url=https://example.com]
//!   rmb-shell --write-mcp-config [--force]   (one-click WorkBuddy connector setup)
//!   rmb-shell --version | --help
//!
//! Environment:
//!   RMB_REMOTE_DEBUG_PORT  CDP port (default 9222)
//!   RMB_USER_DATA_DIR      cache/profile directory (default: <exe dir>/rmb-shell-data)

// Build as a GUI-subsystem program: no console window is ever created for the browser
// process or any of its CEF helper processes (the "black box" of Chromium log lines).
// `not(test)` keeps the unit-test harness attached to the console so `cargo test` can print.
#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod aura;
mod backup;
mod backup_ui;
mod bookmarks;
#[cfg(windows)]
mod bubble;
#[cfg(not(windows))]
use platform_linux::bubble;
mod char_lock;
mod dl_toast;
mod downloads;
mod favicon;
mod headless;
mod history;
mod import;
mod mcp_config;
mod ntp;
mod overview_page;
mod pill;
mod perms;
mod platform;
#[cfg(not(windows))]
mod platform_linux;
#[cfg(not(windows))]
mod bubble_linux;
#[cfg(not(windows))]
mod x11_linux;
mod session;
mod settings;
mod shield;
mod space_close;
mod space_preview;
mod ui_kit;
mod ui_theme;
mod ui_windows;
mod update;
mod vault;
#[cfg(windows)]
mod wx_login;

use cef::*;
use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;

#[cfg(windows)]
use windows_sys::Win32::Foundation::{POINT, RECT};
#[cfg(windows)]
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON};
#[cfg(windows)]
use windows_sys::Win32::UI::Shell::ShellExecuteW;
#[cfg(windows)]
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
#[cfg(windows)]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetForegroundWindow, GetWindowLongPtrW, GetCursorPos,
    GetWindowPlacement, GetWindowRect, IsIconic, IsWindowVisible, IsZoomed, MessageBoxW,
    SetWindowLongPtrW, SetWindowPos,
    ShowWindow,
    GWL_EXSTYLE, IDCANCEL, IDNO, IDYES, MB_ICONINFORMATION,
    MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO, MB_YESNOCANCEL, SW_HIDE, SW_MAXIMIZE, SW_RESTORE,
    SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, WINDOWPLACEMENT,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};
#[cfg(windows)]
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;

// Win32 message-box result codes used by the password-save prompt. On non-Windows
// `update_confirm3` is the stub below, which always answers IDCANCEL.
#[cfg(not(windows))]
const IDYES: i32 = 6;
#[cfg(not(windows))]
const IDNO: i32 = 7;
#[cfg(not(windows))]
const IDCANCEL: i32 = 2;

fn debug_ui() -> bool {
    std::env::var_os("RMB_DEBUG_UI").is_some()
}

/// Write one line to stderr without ever panicking: in a GUI-subsystem process stderr may be
/// closed (double-click launch), in which case the write error is simply dropped.
fn log_write(text: &str) {
    let _ = std::io::stderr().write_all(text.as_bytes());
}

/// Raw native handle of a CEF top-level window as `isize`: the HWND on Windows, the X11 window
/// id on Linux (CEF returns `HWND` there, `cef_window_handle_t = c_ulong` here).
#[cfg(windows)]
pub(crate) fn window_handle_id(window: &Window) -> isize {
    window.window_handle().0 as isize
}

/// Raw native handle of a CEF top-level window as `isize`: the HWND on Windows, the X11 window
/// id on Linux (CEF returns `HWND` there, `cef_window_handle_t = c_ulong` here).
#[cfg(not(windows))]
pub(crate) fn window_handle_id(window: &Window) -> isize {
    window.window_handle() as isize
}

#[macro_export]
macro_rules! dbg_ui {
    ($($arg:tt)*) => {
        if $crate::debug_ui() {
            $crate::log_write(&format!("{}\n", format_args!($($arg)*)));
        }
    };
}

#[macro_export]
macro_rules! rmb_log {
    ($($arg:tt)*) => {
        $crate::log_write(&format!("{}\n", format_args!($($arg)*)));
    };
}

const DEFAULT_DEBUG_PORT: i32 = 9222;

/// Bumped together with shell/Cargo.toml, shell/rmb.rc and the NSIS installer.
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Where the startup update check looks for the newest manifest (first reachable wins).
/// Public download mirror first (supay.tech host, serves friends and LAN alike), then
/// the public GitHub mirrors.
const UPDATE_MANIFEST_URLS: [&str; 3] = [
    "https://rmb.supay.tech/update.json",
    "https://raw.githubusercontent.com/landline909/rust-mcp-browser/main/update.json",
    "https://cdn.jsdelivr.net/gh/landline909/rust-mcp-browser@main/update.json",
];
/// Download guide page (served from `site/` on the public mirror).
/// `update.json` may also carry its own `page`, which wins over this constant.
const DOWNLOAD_GUIDE_URL: &str = "https://rmb.supay.tech/rmb/";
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

// Hand-painted colours come from `ui_theme::colors()` (light table = the 0.7.11 palette,
// dark table = Batch 3), so every surface follows the theme resolved once at startup.
/// Font lists for the CEF Views controls (the type scale is 13 / 12 / 11 / 15 / 22).
const UI_FONT: &str = "Microsoft YaHei UI, 13px";
const UI_FONT_SMALL: &str = "Microsoft YaHei UI, 12px";
#[allow(dead_code)]
const UI_FONT_TITLE: &str = "Microsoft YaHei UI, Bold 15px";
/// Section headings inside windows (13px bold).
const UI_FONT_SECTION: &str = "Microsoft YaHei UI, Bold 13px";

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

// Page context-menu command ids.
const CM_NEW_TAB: i32 = 7001;
const CM_NEW_WINDOW: i32 = 7002;
const CM_COPY_LINK: i32 = 7003;
const CM_SAVE_IMAGE: i32 = 7004;
const CM_COPY_IMAGE: i32 = 7005;
const CM_COPY_SELECTION: i32 = 7010;
const CM_SEARCH_SELECTION: i32 = 7011;
const CM_UNDO: i32 = 7020;
const CM_REDO: i32 = 7021;
const CM_CUT: i32 = 7022;
const CM_PASTE: i32 = 7023;
const CM_SELECT_ALL: i32 = 7024;
const CM_BACK: i32 = 7030;
const CM_FORWARD: i32 = 7031;
const CM_RELOAD: i32 = 7032;
const CM_SAVE_PAGE: i32 = 7033;
const CM_PRINT: i32 = 7034;
const CM_FIND: i32 = 7035;
const CM_ZOOM_IN: i32 = 7036;
const CM_ZOOM_OUT: i32 = 7037;
const CM_ZOOM_RESET: i32 = 7038;
const CM_MUTE_TAB: i32 = 7041;
const CM_VIEW_SOURCE: i32 = 7039;
const CM_DEVTOOLS: i32 = 7040;

// Tab menu command ids (the "▾" button at the right end of the tab bar).
const TAB_MENU_PIN: i32 = 9101;
const TAB_MENU_CLOSE: i32 = 9102;
const TAB_MENU_CLOSE_OTHERS: i32 = 9103;
const TAB_MENU_CLOSE_RIGHT: i32 = 9104;
const TAB_MENU_MOVE_LEFT: i32 = 9105;
const TAB_MENU_MOVE_RIGHT: i32 = 9106;
const TAB_MENU_RESTORE: i32 = 9107;
const TAB_MENU_NEW_WINDOW: i32 = 9108;
const TAB_MENU_CHECK_UPDATE: i32 = 9109;
const TAB_MENU_SETTINGS: i32 = 9110;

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
    icon_button: LabelButton,
    title_button: LabelButton,
    audio_button: LabelButton,
    close_button: LabelButton,
    title: String,
    url: String,
    /// Opened while its Space was in incognito mode: never recorded in history / closed tabs.
    incognito: bool,
    /// Page zoom level (0.0 = 100%, CEF zoom-level steps of 0.5).
    zoom: f64,
    /// Pinned tabs sit at the left of the tab bar, show a 📌 prefix and ignore the close button.
    pinned: bool,
    /// CEF AudioHandler reported an active audio stream for this tab.
    audible: bool,
    /// This tab's audio is muted (browser host set_audio_muted).
    muted: bool,
}

/// Handles used by the toolbar/tab callbacks (all UI-thread only).
/// A Space is an isolated workspace: its own tab list and its own CEF request context
/// (separate cookie jar / storage / cache under `<profile>/spaces/space-<id>`).
struct SpaceState {
    id: u64,
    /// User-visible name (ego-style Space label, renameable from the Space menu).
    name: String,
    /// Who created this Space: "user" (default / 新建空间) or "agent" (AI task Space).
    origin: String,
    /// Who currently owns the Space: "user", "agent" (AI task running) or
    /// "agentDelegatedToUser" (finish({keep}) left it to the user; overview marks it 「AI 留下」).
    ownership: String,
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
    /// Ownership metadata (absent in pre-0.7.24 files → user / user).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ownership: Option<String>,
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
            origin: None,
            ownership: None,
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
            origin: Some(s.origin.clone()),
            ownership: Some(s.ownership.clone()),
        })
        .collect();
    if let Ok(json) = serde_json::to_string_pretty(&saved) {
        let _ = std::fs::write(ui.profile_dir.join("spaces.json"), json);
    }
}

/// Write a one-off backup of `<profile>/spaces.json` before a startup migration touches it.
/// Returns the backup path when the file existed and was copied.
fn backup_spaces_json(profile_dir: &std::path::Path, stamp: &str) -> Option<PathBuf> {
    let src = profile_dir.join("spaces.json");
    let raw = std::fs::read(&src).ok()?;
    let dst = profile_dir.join(format!("spaces.json.bak-{stamp}"));
    std::fs::write(&dst, &raw).ok()?;
    Some(dst)
}

fn dir_size_bytes(path: &std::path::Path) -> u64 {
    let Ok(meta) = std::fs::metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(path) {
        for e in entries.flatten() {
            total = total.saturating_add(dir_size_bytes(&e.path()));
        }
    }
    total
}

/// Name of a legacy per-Space Chromium profile directory: `space-<digits>`.
fn is_legacy_space_dir_name(name: &str) -> bool {
    match name.strip_prefix("space-") {
        Some(rest) => !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()),
        None => false,
    }
}

fn legacy_space_dirs(profile_dir: &std::path::Path) -> Vec<PathBuf> {
    let mut legacy: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(profile_dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !e.path().is_dir() {
                continue;
            }
            if is_legacy_space_dir_name(&name) || name == "spaces" {
                legacy.push(e.path());
            }
        }
    }
    legacy.sort();
    legacy
}

#[derive(Default, Debug)]
struct SpaceDirMigration {
    moved: Vec<String>,
    dirs: usize,
    bytes: u64,
    backup_dir: Option<PathBuf>,
}

/// 0.7.32: every Space now shares the profile's global CEF request context (one cookie jar).
/// Legacy per-Space Chromium profiles (`<profile>/space-<id>`, plus any `<profile>/spaces/`
/// directory) are moved aside into `<profile>/spaces.bak-<stamp>/` instead of deleted, so the
/// user's main profile (cookies, logins, bookmarks) is never touched. 0.7.38: `prune_spaces_backups`
/// keeps only the newest backup and removes older ones on startup.
fn migrate_space_dirs(profile_dir: &std::path::Path, stamp: &str) -> SpaceDirMigration {
    let mut report = SpaceDirMigration::default();
    let legacy = legacy_space_dirs(profile_dir);
    if legacy.is_empty() {
        return report;
    }
    let backup_dir = profile_dir.join(format!("spaces.bak-{stamp}"));
    if std::fs::create_dir_all(&backup_dir).is_err() {
        rmb_log!(
            "[rmb-migrate] could not create {}; legacy Space dirs left in place",
            backup_dir.display()
        );
        return report;
    }
    for dir in legacy {
        let Some(name) = dir.file_name().map(|n| n.to_string_lossy().to_string()) else {
            continue;
        };
        let bytes = dir_size_bytes(&dir);
        let dst = backup_dir.join(&name);
        if std::fs::rename(&dir, &dst).is_ok() {
            report.moved.push(name);
            report.dirs += 1;
            report.bytes = report.bytes.saturating_add(bytes);
        } else {
            rmb_log!(
                "[rmb-migrate] failed to move {} -> {}",
                dir.display(),
                dst.display()
            );
        }
    }
    report.backup_dir = Some(backup_dir);
    rmb_log!(
        "[rmb-migrate] moved {} legacy Space dir(s), {} MB -> {}",
        report.dirs,
        report.bytes / (1024 * 1024),
        report
            .backup_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default()
    );
    report
}

/// 0.7.38: remove old `spaces.bak-<stamp>` migration backups. Each backup is a full copy of
/// the legacy per-Space profiles (hundreds of MB) and they would otherwise pile up forever.
/// `keep` names the backup created by THIS startup's migration (if any); everything else is
/// deleted — so a fresh backup survives one launch cycle as a safety net, then goes away.
/// Returns `(removed_dirs, freed_bytes)`.
fn prune_spaces_backups(profile_dir: &std::path::Path, keep: Option<&str>) -> (usize, u64) {
    let mut backups: Vec<(String, PathBuf)> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(profile_dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with("spaces.bak-") && e.path().is_dir() {
                if Some(name.as_str()) == keep {
                    continue;
                }
                backups.push((name, e.path()));
            }
        }
    }
    backups.sort_by(|a, b| a.0.cmp(&b.0));
    let mut removed = 0usize;
    let mut freed = 0u64;
    for (name, path) in backups {
        let bytes = dir_size_bytes(&path);
        if std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
            freed = freed.saturating_add(bytes);
            rmb_log!(
                "[rmb-migrate] pruned old backup {name} ({} MB)",
                bytes / (1024 * 1024)
            );
        } else {
            rmb_log!("[rmb-migrate] failed to prune old backup {name}");
        }
    }
    (removed, freed)
}

/// 0.7.32 startup cleanup: drop historical empty Spaces from spaces.json.
/// Rules:
///   a) `origin == "user" && name == "Agent 任务"` with no saved tabs (pre-0.7.24 MCP
///      Spaces, where `origin` did not exist yet and every task Space got that name);
///   b) any other empty Space that is not the active Space, not agent-owned/delegated and not
///      the last remaining Space;
///   c) `agent` / `agentDelegatedToUser` Spaces are kept here (AI-owned task Spaces are still
///      dropped at restore time, kept ones stay as 「AI 留下」).
/// Always keeps at least one Space. Returns (kept, removed) with removed = (id, name).
fn filter_saved_spaces(
    saved: Vec<SavedSpace>,
    tab_counts: &std::collections::HashMap<u64, usize>,
    active_space_id: Option<u64>,
) -> (Vec<SavedSpace>, Vec<(u64, String)>) {
    let mut kept: Vec<SavedSpace> = Vec::new();
    let mut dropped: Vec<SavedSpace> = Vec::new();
    for s in saved {
        let origin = s.origin.clone().unwrap_or_else(|| "user".to_string());
        let ownership = s.ownership.clone().unwrap_or_else(|| "user".to_string());
        let tabs = *tab_counts.get(&s.id).unwrap_or(&0);
        if origin == "user" && s.name.trim() == "Agent 任务" && tabs == 0 {
            dropped.push(s);
            continue;
        }
        let protected = tabs > 0
            || active_space_id == Some(s.id)
            || origin == "agent"
            || ownership == "agent"
            || ownership == "agentDelegatedToUser";
        if !protected {
            dropped.push(s);
            continue;
        }
        kept.push(s);
    }
    if kept.is_empty() {
        if !dropped.is_empty() {
            kept.push(dropped.remove(0));
        }
    }
    let removed = dropped.into_iter().map(|s| (s.id, s.name)).collect();
    (kept, removed)
}

/// Tabs per Space id from `<profile>/session.json` (missing/corrupt file = no counts).
fn session_tab_counts(profile_dir: &std::path::Path) -> std::collections::HashMap<u64, usize> {
    let mut map = std::collections::HashMap::new();
    let Ok(text) = std::fs::read_to_string(profile_dir.join("session.json")) else {
        return map;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return map;
    };
    if let Some(spaces) = v.get("spaces").and_then(|x| x.as_array()) {
        for sp in spaces {
            let id = sp.get("id").and_then(|x| x.as_u64()).unwrap_or(0);
            let n = sp
                .get("tabs")
                .and_then(|x| x.as_array())
                .map(|a| a.len())
                .unwrap_or(0);
            if id != 0 {
                map.insert(id, n);
            }
        }
    }
    map
}

fn session_active_space(profile_dir: &std::path::Path) -> Option<u64> {
    let text = std::fs::read_to_string(profile_dir.join("session.json")).ok()?;
    let v = serde_json::from_str::<serde_json::Value>(&text).ok()?;
    v.get("active_space").and_then(|x| x.as_u64())
}

struct UiHandles {
    /// Space overview button at the right of the tab bar (ego's grid glyph), tinted on hover.
    space_button: LabelButton,
    space_chip: Panel,
    /// Left mode button (chevron normal / up history panel open / X incognito).
    mode_button: LabelButton,
    mode_chip: Panel,
    /// Hide/show bookmarks bar button, placed left of the Space button (`藏` / `显`).
    hide_bm_button: LabelButton,
    hide_bm_chip: Panel,
    /// 0.7.39: AI task pop-out toggle (between the bookmarks-bar button and the Space button).
    agent_popout_button: LabelButton,
    agent_popout_chip: Panel,
    /// Custom window controls (ego draws them in the tab bar; the window is frameless).
    win_min_button: LabelButton,
    win_max_button: LabelButton,
    win_close_button: LabelButton,
    win_min_chip: Panel,
    win_max_chip: Panel,
    win_close_chip: Panel,
    /// Empty area of the tab bar that drags the frameless window.
    drag_strip: LabelButton,
    /// Space overview mode (ego's grid button opens a card overview inside the window).
    overview_open: bool,
    toolbar: Panel,
    overview_panel: Panel,
    overview_panel_layout: BoxLayout,
    overview_title: LabelButton,
    overview_refresh: LabelButton,
    overview_refresh_chip: Panel,
    overview_update_chip: Panel,
    overview_spacer: LabelButton,
    /// True while the ego-style history & search panel is open.
    panel_open: bool,
    tab_bar: Panel,
    content: Panel,
    content_layout: BoxLayout,
    address: Textfield,
    /// Transient zoom percentage chip right of the address bar (hidden unless zooming).
    zoom_toast: LabelButton,
    star_button: LabelButton,
    key_button: LabelButton,
    /// 0.7.41: toolbar 下载内容 button — recoloured blue while downloading / unread done.
    download_button: LabelButton,
    bookmarks_bar: Panel,
    bookmarks: Vec<bookmarks::Bookmark>,
    bookmarks_meta: bookmarks::Meta,
    plus_chip: Panel,
    /// "▾" menu button at the right end of the tab bar: pin / close others / close right / move.
    tab_menu_chip: Panel,
    spaces: Vec<SpaceState>,
    active_space: usize,
    /// Tab whose BrowserView is currently attached to `content` (may belong to a hidden space
    /// or be None while switching).
    shown_tab: Option<u64>,
    next_tab_id: u64,
    next_space_id: u64,
    profile_dir: PathBuf,
    /// Find-in-page bar (hidden until Ctrl+F).
    find_bar: Panel,
    find_field: Textfield,
    find_label: LabelButton,
    find_open: bool,
    /// 0.7.40 bottom download bar (hidden until a page download starts): file name + status
    /// text, plus 打开 / 文件夹 / ✕ buttons acting on `download_bar_path`.
    download_bar: Panel,
    download_label: LabelButton,
    download_open_btn: LabelButton,
    download_reveal_btn: LabelButton,
    download_bar_path: String,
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
/// 0.7.33: top-level HWND of the Agent task window the mouse shield is currently armed on
/// (0 = disarmed). Written on the UI thread, read by the control poller so it can detect
/// move / resize / maximize / DPI changes and refresh the shield rect within one tick.
static SHIELD_TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
/// AI-driven quiet launch (`--hidden` / `RMB_HIDDEN=1`, automation switches; unless `--show`
/// or `RMB_SHOW_WINDOW=1`): the main window is never shown (no taskbar button, no focus
/// change) while CDP stays fully usable.
static HIDDEN_LAUNCH: AtomicBool = AtomicBool::new(false);

fn env_flag(name: &str) -> bool {
    std::env::var(name)
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

/// Non-empty env var (automation launchers export a port number, not `1`/`true`).
fn env_present(name: &str) -> bool {
    std::env::var(name)
        .map(|v| !v.trim().is_empty())
        .unwrap_or(false)
}

/// Pure decision for `HIDDEN_LAUNCH`: only an explicit `--hidden` / `RMB_HIDDEN=1` hides the
/// main window; `--show` / `RMB_SHOW_WINDOW=1` wins over it (0.7.20).
/// Automation switches (`--remote-debugging-port` / `--user-data-dir`, `RMB_REMOTE_DEBUG_PORT`,
/// `RMB_CONTROL_PORT`) no longer imply hidden: AI-driven browsing opens the normal visible
/// window and works in its own new Space (ego-style TaskSpace), like a user would.
fn resolve_hidden_launch(
    hidden_switch: bool,
    show_switch: bool,
    hidden_env: bool,
    show_window_env: bool,
) -> bool {
    let show_explicit = show_window_env || show_switch;
    !show_explicit && (hidden_switch || hidden_env)
}

fn hidden_launch() -> bool {
    HIDDEN_LAUNCH.load(Ordering::Relaxed)
}
thread_local! {
    /// CEF handle of the main window (UI thread only): drives the custom min/max/close buttons.
    static MAIN_WINDOW: RefCell<Option<Window>> = const { RefCell::new(None) };
}
/// Cursor + window origin (physical screen px) captured when a title-strip drag starts.
#[cfg(windows)]
#[derive(Clone, Copy)]
struct DragState {
    cx: i32,
    cy: i32,
    wx: i32,
    wy: i32,
}

/// Linux: cursor anchor and window origin in CEF screen coordinates (DIP), plus the window
/// size to keep. `sent` remembers the last position handed to `Window::set_bounds` so idle
/// poll ticks do not re-apply it.
#[cfg(not(windows))]
#[derive(Clone, Copy)]
struct DragState {
    cx: i32,
    cy: i32,
    wx: i32,
    wy: i32,
    ww: i32,
    wh: i32,
    sent: (i32, i32),
}

thread_local! {
    /// Active title-strip drag: while the button is held, each poll tick moves the window by
    /// the cursor delta from this anchor.
    static WINDOW_DRAG: Cell<Option<DragState>> = const { Cell::new(None) };
    /// Linux: ticks left before a restored (was maximized) window is anchored for dragging.
    #[cfg(not(windows))]
    static PENDING_DRAG_START: Cell<u32> = const { Cell::new(0) };
}

/// Start following the cursor ourselves. Handing the drag to the OS via
/// `WM_NCLBUTTONDOWN`/`HTCAPTION` does nothing for the CEF frameless window while it sits at
/// the top-left corner `(0, 0)` (the default launch position) or at negative screen
/// coordinates — which is exactly how the browser opens, so dragging appeared dead.
#[cfg(windows)]
fn begin_window_drag() {
    let Some(hwnd) = main_window_hwnd() else { return };
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt) == 0 {
            return;
        }
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc) == 0 {
            return;
        }
        WINDOW_DRAG.with(|c| {
            c.set(Some(DragState {
                cx: pt.x,
                cy: pt.y,
                wx: rc.left,
                wy: rc.top,
            }))
        });
        dbg_ui!("[rmb-drag] begin at ({},{})", rc.left, rc.top);
    }
}

/// Linux: anchor the drag at the current cursor and window bounds. The cursor is physical
/// px (XQueryPointer) mapped to CEF screen DIP like every other hit test; `Window::bounds()`
/// and `Window::set_bounds()` share that space.
#[cfg(not(windows))]
fn begin_window_drag() {
    let Some(win) = MAIN_WINDOW.with(|c| c.borrow().clone()) else { return };
    let Some((px, py)) = cursor_pos() else { return };
    let (cx, cy) = physical_screen_to_cef(px, py);
    let rb = win.bounds();
    if rb.width <= 0 || rb.height <= 0 {
        return;
    }
    WINDOW_DRAG.with(|c| {
        c.set(Some(DragState {
            cx,
            cy,
            wx: rb.x,
            wy: rb.y,
            ww: rb.width,
            wh: rb.height,
            sent: (rb.x, rb.y),
        }))
    });
    dbg_ui!("[rmb-drag] begin at ({},{}) size {}x{}", rb.x, rb.y, rb.width, rb.height);
}

/// One poll tick while the button is held: move the window by the cursor delta.
#[cfg(windows)]
fn drive_window_drag() {
    let Some(hwnd) = main_window_hwnd() else { return };
    let Some(d) = WINDOW_DRAG.with(|c| c.get()) else { return };
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt) == 0 {
            return;
        }
        let nx = d.wx + (pt.x - d.cx);
        let ny = d.wy + (pt.y - d.cy);
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            nx,
            ny,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Linux: one poll tick while the button is held: move the window by the cursor delta with
/// `Window::set_bounds` (CEF Views keeps its own layout in sync, unlike a raw XMoveWindow).
#[cfg(not(windows))]
fn drive_window_drag() {
    let Some(d) = WINDOW_DRAG.with(|c| c.get()) else { return };
    let Some((px, py)) = cursor_pos() else { return };
    let (cx, cy) = physical_screen_to_cef(px, py);
    let nx = d.wx + (cx - d.cx);
    let ny = d.wy + (cy - d.cy);
    if (nx, ny) == d.sent {
        return;
    }
    let Some(win) = MAIN_WINDOW.with(|c| c.borrow().clone()) else { return };
    win.set_bounds(Some(&Rect {
        x: nx,
        y: ny,
        width: d.ww,
        height: d.wh,
    }));
    WINDOW_DRAG.with(|c| {
        if let Some(mut cur) = c.get() {
            cur.sent = (nx, ny);
            c.set(Some(cur));
        }
    });
}

/// A press on the strip of a maximized window only becomes a drag after the pointer moves a
/// few pixels: restore the window under the cursor and start the cursor-driven drag.
#[cfg(windows)]
fn restore_and_drag() {
    let Some(hwnd) = main_window_hwnd() else { return };
    let mut pt = POINT::default();
    unsafe {
        GetCursorPos(&mut pt);
        let mut rc = RECT::default();
        GetWindowRect(hwnd, &mut rc);
        let mut wp: WINDOWPLACEMENT = std::mem::zeroed();
        wp.length = std::mem::size_of::<WINDOWPLACEMENT>() as u32;
        if GetWindowPlacement(hwnd, &mut wp) != 0 {
            let nw = (wp.rcNormalPosition.right - wp.rcNormalPosition.left).max(240);
            let nh = (wp.rcNormalPosition.bottom - wp.rcNormalPosition.top).max(160);
            let max_w = (rc.right - rc.left).max(1);
            let ratio = ((pt.x - rc.left) as f32 / max_w as f32).clamp(0.0, 1.0);
            let new_x = pt.x - (nw as f32 * ratio).round() as i32;
            let dpi = windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd);
            let dpi_scale = if dpi > 0 { dpi as f32 / 96.0 } else { pill::dpi_scale() };
            let strip_off = (16.0 * dpi_scale).round() as i32;
            let new_y = (pt.y - strip_off).max(rc.top + 4);
            ShowWindow(hwnd, SW_RESTORE);
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                new_x,
                new_y,
                nw,
                nh,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            refresh_max_button();
        }
        begin_window_drag();
    }
}

/// Linux: restore first and anchor the drag a few poll ticks later once CEF has applied the
/// restored bounds (`PENDING_DRAG_START` in `RmbHoverTask::execute`).
#[cfg(not(windows))]
fn restore_and_drag() {
    let Some(win) = MAIN_WINDOW.with(|c| c.borrow().clone()) else { return };
    win.restore();
    PENDING_DRAG_START.with(|c| c.set(4));
}

/// Hide the main window for an AI quiet launch: no taskbar button (WS_EX_TOOLWINDOW) and no
/// activation (WS_EX_NOACTIVATE). Apply before the first show so no taskbar entry is ever made.
#[cfg(windows)]
fn prepare_hidden_window_style(hwnd: isize) {
    use windows_sys::Win32::Foundation::HWND;
    let h = hwnd as HWND;
    if h.is_null() {
        return;
    }
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let app_window = 0x0004_0000isize; // WS_EX_APPWINDOW
        let next = (ex | WS_EX_TOOLWINDOW as isize | WS_EX_NOACTIVATE as isize) & !app_window;
        SetWindowLongPtrW(h, GWL_EXSTYLE, next);
    }
}

#[cfg(not(windows))]
fn prepare_hidden_window_style(_hwnd: isize) {}

/// Hide the (just shown for compositor setup) main window without activating anything.
#[cfg(windows)]
fn hide_main_window_native(hwnd: isize) {
    use windows_sys::Win32::Foundation::HWND;
    let h = hwnd as HWND;
    if !h.is_null() {
        unsafe {
            ShowWindow(h, SW_HIDE);
        }
    }
}

#[cfg(not(windows))]
fn hide_main_window_native(_hwnd: isize) {}

/// Main-window handle for native state queries / ShowWindow.
#[cfg(windows)]
fn main_window_hwnd() -> Option<windows_sys::Win32::Foundation::HWND> {
    MAIN_WINDOW.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|w| window_handle_id(w) as windows_sys::Win32::Foundation::HWND)
    })
}

/// Screen bounds of a child of the hand-laid-out tab bar: `View::bounds()` is bar-local and
/// CEF's `bounds_in_screen()` mis-reports such children (it returns the bar's own rect), so
/// the bar origin is added here instead.
fn tab_bar_child_screen(bar_screen: &Rect, v: &View) -> Rect {
    let b = v.bounds();
    Rect {
        x: bar_screen.x + b.x,
        y: bar_screen.y + b.y,
        width: b.width,
        height: b.height,
    }
}

/// Screen rect of a child of the hand-laid-out tab bar, read from the bounds cache written by
/// `layout_tab_bar` (CEF's own child bounds may still hold a stale FillLayout pass).
fn tab_bar_child_cached(ui: &UiHandles, idx: i32) -> Option<Rect> {
    let bar = View::from(&ui.tab_bar).bounds_in_screen();
    TAB_BOUNDS.with(|b| {
        b.borrow()
            .iter()
            .find(|(i, _)| *i == idx)
            .map(|(_, r)| Rect {
                x: bar.x + r.x,
                y: bar.y + r.y,
                width: r.width,
                height: r.height,
            })
    })
}

/// True when the DIP screen point lies on the empty strip of the tab bar.
fn drag_strip_contains(x: i32, y: i32) -> bool {
    UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return false;
        };
        let idx = if ui.overview_open {
            4
        } else {
            match ui.active_space_ref() {
                Some(sp) => sp.tabs.len() as i32 + 3,
                None => return false,
            }
        };
        let b = match tab_bar_child_cached(ui, idx) {
            Some(r) => r,
            None => {
                let bar = View::from(&ui.tab_bar).bounds_in_screen();
                tab_bar_child_screen(&bar, &View::from(&ui.drag_strip))
            }
        };
        b.width > 0 && b.height > 0 && x >= b.x && x < b.x + b.width && y >= b.y && y < b.y + b.height
    })
}

/// In-progress press on a tab chip: past the movement threshold it reorders tabs live.
#[derive(Clone, Copy)]
struct TabDragState {
    space_id: u64,
    tab_id: u64,
    start_x: i32,
    start_y: i32,
    /// Cursor offset from the chip's left edge (logical px) so the chip does not jump on grab.
    grab_dx: i32,
    active: bool,
}

thread_local! {
    static TAB_DRAG: Cell<Option<TabDragState>> = const { Cell::new(None) };
}

/// Tab chip under the CEF screen point `(x, y)`, ignoring its close / audio buttons so a
/// click there keeps its own meaning. Used to start a tab drag.
fn tab_drag_hit(x: i32, y: i32) -> Option<(u64, u64, i32)> {
    UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        if ui.overview_open {
            return None;
        }
        let space = ui.spaces.get(ui.active_space)?;
        let inside = |b: &Rect| {
            b.width > 0 && b.height > 0 && x >= b.x && x < b.x + b.width && y >= b.y && y < b.y + b.height
        };
        for (pos, t) in space.tabs.iter().enumerate() {
            let Some(pb) = tab_bar_child_cached(ui, 1 + pos as i32) else { continue };
            if !inside(&pb) {
                continue;
            }
            // Close / audio buttons live inside the tab panel, so add the panel origin.
            let cb = View::from(&t.close_button).bounds();
            let ab = View::from(&t.audio_button).bounds();
            let close = Rect {
                x: pb.x + cb.x,
                y: pb.y + cb.y,
                width: cb.width,
                height: cb.height,
            };
            let audio = Rect {
                x: pb.x + ab.x,
                y: pb.y + ab.y,
                width: ab.width,
                height: ab.height,
            };
            if inside(&close) || inside(&audio) {
                return None;
            }
            return Some((space.id, t.id, x - pb.x));
        }
        None
    })
}

/// Target index for a dragged tab among the slot indices `same` of its own kind (pinned vs
/// normal): the slot after the last other tab whose centre is left of the cursor.
fn dragged_slot(same: &[usize], from: usize, left_of_cursor: impl Fn(usize) -> bool) -> usize {
    let mut pos = 0usize;
    for &i in same {
        if i != from && left_of_cursor(i) {
            pos += 1;
        }
    }
    same[pos.min(same.len().saturating_sub(1))]
}

/// True when the cursor has left the tab strip (dragged down into the page or off the bar):
/// releasing there tears the tab into its own window instead of reordering it.
fn tab_drag_outside(x: i32, y: i32) -> bool {
    UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return false;
        };
        let tb = View::from(&ui.tab_bar).bounds_in_screen();
        if tb.width <= 0 || tb.height <= 0 {
            return false;
        }
        y > tb.y + tb.height + 12 || y < tb.y - 8 || x < tb.x - 8 || x > tb.x + tb.width + 8
    })
}

/// Live reorder while a tab chip is dragged: move the dragged tab to the slot under cursor.
/// The other tabs glide to their new slots (ease-out) instead of snapping.
fn drag_tab_to(x: i32) -> bool {
    let mut moved = false;
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else { return };
        let Some(state) = TAB_DRAG.with(|c| c.get()) else { return };
        let Some(si) = ui.spaces.iter().position(|s| s.id == state.space_id) else { return };
        let Some(from) = ui.spaces[si].tabs.iter().position(|t| t.id == state.tab_id) else {
            return;
        };
        let Some(geom) = compute_tab_bar_geom(ui) else { return };
        let bar_x = View::from(&ui.tab_bar).bounds_in_screen().x;
        let centers: std::collections::HashMap<u64, i32> = geom
            .slots
            .iter()
            .map(|(id, sx, w)| (*id, bar_x + sx + w / 2))
            .collect();
        let pinned = ui.spaces[si].tabs[from].pinned;
        let same: Vec<usize> = ui.spaces[si]
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, t)| t.pinned == pinned)
            .map(|(i, _)| i)
            .collect();
        let target = {
            let tabs = &ui.spaces[si].tabs;
            dragged_slot(&same, from, |i| {
                centers.get(&tabs[i].id).map(|c| x > *c).unwrap_or(false)
            })
        };
        if target == from {
            return;
        }
        // Start the glide from the tabs' current visual positions (cached hand layout; CEF's
        // own `bounds()` can already be the FillLayout-stretched rect).
        let cached = TAB_BOUNDS.with(|b| b.borrow().clone());
        for (pos, t) in ui.spaces[si].tabs.iter().enumerate() {
            let child_idx = 1 + pos as i32;
            let cur = cached
                .iter()
                .find(|(i, _)| *i == child_idx)
                .map(|(_, r)| r.x as f32)
                .unwrap_or_else(|| View::from(&t.tab_panel).bounds().x as f32);
            TAB_ANIM_X.with(|m| {
                m.borrow_mut().insert(t.id, cur);
            });
        }
        let entry = ui.spaces[si].tabs.remove(from);
        let tid = entry.id;
        ui.spaces[si].tabs.insert(target, entry);
        layout_tab_bar(ui, false);
        update_tab_styles(ui);
        dbg_ui!("[rmb-tabdrag] move tab={tid} {} -> {}", from, target);
        moved = true;
    });
    moved
}

/// While a tab chip is dragged, let it follow the cursor along the strip (lifted above its
/// neighbours). `x`/`y` are CEF logical screen coordinates.
fn drag_tab_follow(x: i32, y: i32) {
    UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else { return };
        let Some(state) = TAB_DRAG.with(|c| c.get()) else { return };
        let Some(sp) = ui.spaces.iter().find(|s| s.id == state.space_id) else { return };
        let Some(t) = sp.tabs.iter().find(|t| t.id == state.tab_id) else { return };
        let bar = View::from(&ui.tab_bar).bounds_in_screen();
        let Some(geom) = compute_tab_bar_geom(ui) else { return };
        let Some(&(_, _, w)) = geom.slots.iter().find(|(id, ..)| *id == state.tab_id) else {
            return;
        };
        let max_x = (bar.width - w).max(0);
        let bx = (x - bar.x - state.grab_dx).clamp(0, max_x);
        // Slight lift while pulled below the strip (tear-off gesture).
        let by = if y > bar.y + bar.height { TAB_PILL_Y + 3 } else { TAB_PILL_Y };
        let r = Rect {
            x: bx,
            y: by,
            width: w,
            height: 32,
        };
        View::from(&t.tab_panel).set_bounds(Some(&r));
        DRAG_CHIP_BOUNDS.with(|c| c.set(Some((bx, by, w, 32))));
        let child_idx = sp.tabs.iter().position(|x| x.id == t.id).unwrap_or(0) as i32 + 1;
        TAB_BOUNDS.with(|b| {
            let mut b = b.borrow_mut();
            if let Some(e) = b.iter_mut().find(|(i, _)| *i == child_idx) {
                e.1 = r;
            } else {
                b.push((child_idx, r));
            }
        });
        TAB_ANIM_X.with(|m| {
            m.borrow_mut().insert(t.id, bx as f32);
        });
    });
}

thread_local! {
    /// Last press on the drag strip: a quick second press toggles maximize/restore.
    static LAST_DRAG_PRESS: Cell<Option<(Instant, i32, i32)>> = const { Cell::new(None) };
    /// A press on a maximized window's strip waiting for pointer movement before restoring.
    static PENDING_RESTORE_DRAG: Cell<Option<(i32, i32)>> = const { Cell::new(None) };
}

fn toggle_maximize_restore() {
    // Drive the native zoom state directly: CEF's Window::maximize() can no-op when called
    // from a poller task while the mouse button is still held, whereas ShowWindow is reliable.
    #[cfg(windows)]
    if let Some(hwnd) = main_window_hwnd() {
        unsafe {
            let zoomed = IsZoomed(hwnd) != 0;
            dbg_ui!("[rmb-drag] toggle zoomed={}", zoomed as i32);
            ShowWindow(hwnd, if zoomed { SW_RESTORE } else { SW_MAXIMIZE });
        }
    }
    // Linux: CEF Views window maximize/restore map to _NET_WM_STATE / ConfigureNotify.
    #[cfg(not(windows))]
    if let Some(win) = MAIN_WINDOW.with(|c| c.borrow().clone()) {
        let zoomed = win.is_maximized() != 0;
        dbg_ui!("[rmb-drag] toggle zoomed={}", zoomed as i32);
        if zoomed {
            win.restore();
        } else {
            win.maximize();
        }
    }
    refresh_max_button();
}

/// True when the main window is currently maximized (zoom state).
#[cfg(windows)]
fn main_window_is_maximized() -> bool {
    main_window_hwnd().map(|h| unsafe { IsZoomed(h) != 0 }).unwrap_or(false)
}

#[cfg(not(windows))]
fn main_window_is_maximized() -> bool {
    MAIN_WINDOW.with(|c| c.borrow().as_ref().map(|w| w.is_maximized() != 0).unwrap_or(false))
}

/// A press on the tab-bar drag strip: double-click toggles maximize, single press drags.
fn handle_drag_strip_press(x: i32, y: i32) {
    let dbl = LAST_DRAG_PRESS.with(|c| {
        if let Some((t, px, py)) = c.get() {
            if t.elapsed() < Duration::from_millis(450) && (px - x).abs() <= 6 && (py - y).abs() <= 6 {
                return true;
            }
        }
        false
    });
    dbg_ui!("[rmb-drag] press x={} y={} dbl={}", x, y, dbl);
    if dbl {
        LAST_DRAG_PRESS.with(|c| c.set(None));
        PENDING_RESTORE_DRAG.with(|c| c.set(None));
        WINDOW_DRAG.with(|c| c.set(None));
        toggle_maximize_restore();
        return;
    }
    LAST_DRAG_PRESS.with(|c| c.set(Some((Instant::now(), x, y))));
    let zoomed = main_window_is_maximized();
    if zoomed {
        // Wait for movement: a plain click (or the first half of a double-click) must not
        // restore the window; see the pending check in RmbHoverTask::execute.
        PENDING_RESTORE_DRAG.with(|c| c.set(Some((x, y))));
        return;
    }
    PENDING_RESTORE_DRAG.with(|c| c.set(None));
    begin_window_drag();
}

/// Normalized profile data dir of this process (set in `main`); the control endpoint only
/// accepts `/control/open` for the same profile so two profiles never cross-open URLs.
static DATA_DIR: OnceLock<String> = OnceLock::new();

// ---------------------------------------------------------------- settings / session / misc state

thread_local! {
    /// User settings, loaded from `<profile>/settings.json` once the profile dir is known.
    static SETTINGS: RefCell<settings::Settings> = RefCell::new(settings::Settings::default());
    /// In-memory download records shown by the downloads window.
    static DOWNLOADS: RefCell<Vec<downloads::Item>> = const { RefCell::new(Vec::new()) };
    /// Live CEF download callbacks keyed by download id (pause / resume / cancel).
    static DOWNLOAD_CTRL: RefCell<std::collections::HashMap<u32, DownloadItemCallback>> =
        RefCell::new(std::collections::HashMap::new());
    /// Find-in-page state (match count for the current query).
    static FIND_STATE: RefCell<(String, i32, i32)> = const { RefCell::new((String::new(), 0, 0)) };
    /// Address-bar history / bookmark completion: (typed prefix, candidates, index).
    static ADDR_AC: RefCell<(String, Vec<String>, usize)> = const { RefCell::new((String::new(), Vec::new(), 0)) };
    /// Tabs of non-active spaces restored from the last session, opened on first visit.
    static PENDING_TABS: RefCell<Vec<(u64, Vec<session::Tab>, usize)>> =
        const { RefCell::new(Vec::new()) };
    /// Extra top-level windows opened with Ctrl+N / "在新窗口打开链接" (single browser view each).
    static EXTRA_WINDOWS: RefCell<Vec<ExtraWindow>> = const { RefCell::new(Vec::new()) };
    /// Dedicated Agent task windows: one per AI task Space, so the AI never hijacks the
    /// user's own window/Space (ego's TaskSpace model, 0.7.28).
    static AGENT_WINDOWS: RefCell<Vec<AgentWindowUi>> = const { RefCell::new(Vec::new()) };
    /// Whether the main window is in F11 fullscreen mode.
    static FULLSCREEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// What the page context menu was opened on (link / image / selection / editable).
    static CTX_MENU: RefCell<CtxInfo> = RefCell::new(CtxInfo::default());
}

#[derive(Clone, Debug, Default)]
struct CtxInfo {
    link: String,
    image: String,
    selection: String,
    page: String,
}

struct ExtraWindow {
    browser_id: i32,
    window: Option<Window>,
    _view: BrowserView,
}

/// Native (CEF Views) chrome of one Agent task window: tab strip on top and the page below,
/// filling the whole window (0.7.34: the bottom ownership bar is the native Win32 pill again,
/// `pill.rs`, floating over the page — no CEF Views strip any more).
struct AgentWindowUi {
    space_id: u64,
    window: Option<Window>,
    root: Panel,
    content: Panel,
    content_layout: BoxLayout,
    shown_tab: Option<u64>,
    /// Last window title written (the Space name), to avoid redundant Win32 title updates.
    shown_title: String,
}

fn settings_now() -> settings::Settings {
    SETTINGS.with(|cell| cell.borrow().clone())
}

/// Mutate + persist the settings, returning the new value (also updates the thread-local copy).
fn settings_mutate(f: impl FnOnce(&mut settings::Settings)) -> settings::Settings {
    let next = SETTINGS.with(|cell| {
        let mut s = cell.borrow_mut();
        f(&mut s);
        s.clone()
    });
    if let Some(dir) = UI.with(|ui| ui.borrow().as_ref().map(|h| h.profile_dir.clone())) {
        settings::save(&dir, &next);
    }
    next
}

fn build_session(ui: &UiHandles) -> session::Session {
    let active_space_id = ui.spaces.get(ui.active_space).map(|s| s.id).unwrap_or(1);
    let mut spaces = Vec::new();
    for sp in &ui.spaces {
        let mut tabs: Vec<session::Tab> = Vec::new();
        let mut active = 0usize;
        // AI task Spaces live in their own Agent window and are not restored into the user's
        // main window on next launch (a kept Space whose ownership was delegated is).
        if sp.origin == "agent" && sp.ownership == "agent" {
            spaces.push(session::Space {
                id: sp.id,
                tabs,
                active: 0,
            });
            continue;
        }
        for t in &sp.tabs {
            let restorable = !t.incognito && session::restorable(&t.url);
            if let Some(aid) = sp.active_id {
                if t.id == aid {
                    active = tabs.len();
                }
            }
            if restorable {
                tabs.push(session::Tab {
                    url: t.url.clone(),
                    title: t.title.clone(),
                });
            }
        }
        if active >= tabs.len() {
            active = tabs.len().saturating_sub(1);
        }
        spaces.push(session::Space {
            id: sp.id,
            tabs,
            active,
        });
    }
    session::Session {
        active_space: active_space_id,
        spaces,
    }
}

fn session_save_now(ui: &UiHandles) {
    session::save(&ui.profile_dir, &build_session(ui));
}

fn session_save() {
    UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            session_save_now(ui);
        }
    });
}

/// Downloads folder: RMB_DOWNLOAD_DIR (tests/overrides) > settings "下载位置" > ~/Downloads.
fn configured_downloads_dir() -> PathBuf {
    if let Ok(d) = std::env::var("RMB_DOWNLOAD_DIR") {
        let d = d.trim();
        if !d.is_empty() {
            return PathBuf::from(d);
        }
    }
    let custom = settings_now().download_dir;
    let custom = custom.trim();
    if !custom.is_empty() {
        return PathBuf::from(custom);
    }
    downloads_dir()
}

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
    /// Tab id for tab-bar pills (0 = every other chip). `update_tab_styles` keeps `normal` in
    /// sync with the active/inactive pill colour, so a tab keeps its own base colour on hover.
    tab: u64,
    /// Child button that is only shown while the chip is hovered (the bookmark `×`).
    reveal: Option<LabelButton>,
}

fn push_hover(
    fixed: bool,
    view: &View,
    panel: &Panel,
    normal: u32,
    hover: u32,
    pressed: u32,
    tab: u64,
    reveal: Option<LabelButton>,
) {
    let target = HoverTarget {
        view: view.clone(),
        panel: panel.clone(),
        normal,
        hover,
        pressed,
        state: 0,
        dynamic: 0,
        tab,
        reveal,
    };
    if fixed {
        HOVER_FIXED.with(|cell| cell.borrow_mut().push(target));
    } else {
        HOVER_BOOKMARKS.with(|cell| cell.borrow_mut().push(target));
    }
}

fn register_hover(fixed: bool, view: &View, panel: &Panel, normal: u32, hover: u32, pressed: u32) {
    push_hover(fixed, view, panel, normal, hover, pressed, 0, None);
}

/// Register a tab pill: same hover/pressed colours as the other chips, plus the tab id so the
/// base colour can follow the active tab.
fn register_tab_hover(view: &View, panel: &Panel, tab: u64, normal: u32) {
    push_hover(
        true,
        view,
        panel,
        normal,
        ui_theme::colors().hover_neutral,
        ui_theme::colors().pressed_neutral,
        tab,
        None,
    );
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
            tab: 0,
            reveal: None,
        })
    });
}

/// Background colour of the left mode chip for a hover state (0 normal, 1 hovered, 2 pressed).
fn mode_chip_color(state: u8) -> u32 {
    match MODE_VISUAL.with(|c| c.get()) {
        2 => match state {
            0 => ui_theme::colors().incognito,
            1 => ui_theme::colors().incognito_hover,
            _ => ui_theme::colors().incognito_pressed,
        },
        1 => match state {
            0 => ui_theme::colors().mode_open,
            1 => ui_theme::colors().mode_open_hover,
            _ => ui_theme::colors().mode_open_pressed,
        },
        _ => match state {
            0 => ui_theme::colors().tab_bar,
            1 => ui_theme::colors().mode_hover,
            _ => ui_theme::colors().mode_pressed,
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
            if let Some(reveal) = &t.reveal {
                reveal.set_visible(if next == 0 { 0 } else { 1 });
            }
        }
    }
}

fn apply_hover(x: i32, y: i32, pressed: bool, force: bool) {
    HOVER_FIXED.with(|cell| apply_hover_list(&mut cell.borrow_mut(), x, y, pressed, force));
    HOVER_BOOKMARKS.with(|cell| apply_hover_list(&mut cell.borrow_mut(), x, y, pressed, force));
    ui_kit::apply_dialog_hover(x, y, pressed, force);
}

/// Repaint every chip with the last known cursor position (used when the mode changes while
/// the cursor itself did not move, e.g. right after clicking the mode button).
fn refresh_hover_now() {
    let (x, y, pressed) = LAST_CURSOR.with(|c| c.get());
    apply_hover(x, y, pressed, true);
}

/// Pure part of the physical-screen -> CEF screen mapping (kept separate so it can be tested
/// without a live window).
///
/// `cef_origin` / `cef_width` come from CEF's own layout (`View::bounds_in_screen()` of the
/// full-width tab bar); `client_origin` / `client_width` are the real Win32 client rect in
/// physical pixels. When the monitor DPI changes after launch (RDP reconnect, resolution /
/// scale switch) the cached task-bar DPI can disagree with CEF's logical layout (e.g. 1.5x vs
/// 1.0x): dividing by the stale scale shifted every hit test and made the tab-bar drag strip
/// unreachable. Measuring the live width ratio keeps both spaces aligned.
fn map_screen_point_to_cef(
    cef_origin: (i32, i32),
    cef_width: i32,
    client_origin: (i32, i32),
    client_width: i32,
    px: i32,
    py: i32,
) -> Option<(i32, i32)> {
    if cef_width <= 0 || client_width <= 0 {
        return None;
    }
    let scale = cef_width as f32 / client_width as f32;
    Some((
        cef_origin.0 + ((px - client_origin.0) as f32 * scale).round() as i32,
        cef_origin.1 + ((py - client_origin.1) as f32 * scale).round() as i32,
    ))
}

/// Convert a physical `GetCursorPos` screen point into CEF's screen coordinate space
/// (`View::bounds_in_screen()` / `ConvertPointFromScreen`). Falls back to the cached DPI scale
/// outside the UI thread or before the UI exists.
#[cfg(windows)]
fn physical_screen_to_cef(px: i32, py: i32) -> (i32, i32) {
    let mapped = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let hwnd = MAIN_WINDOW_HWND.load(Ordering::Relaxed);
        if hwnd == 0 {
            return None;
        }
        let mut origin = POINT::default();
        let mut rc = RECT::default();
        unsafe {
            if ClientToScreen(hwnd as _, &mut origin) == 0 {
                return None;
            }
            if GetClientRect(hwnd as _, &mut rc) == 0 {
                return None;
            }
        }
        let tb = View::from(&ui.tab_bar).bounds_in_screen();
        map_screen_point_to_cef(
            (tb.x, tb.y),
            tb.width,
            (origin.x, origin.y),
            rc.right - rc.left,
            px,
            py,
        )
    });
    mapped.unwrap_or_else(|| {
        let scale = pill::dpi_scale();
        (
            (px as f32 / scale).round() as i32,
            (py as f32 / scale).round() as i32,
        )
    })
}

/// Linux: same live mapping as the Win32 path, with the X11 top-level window's root origin
/// and pixel size standing in for `ClientToScreen`/`GetClientRect` (on Xvfb at 1x both sides
/// are identical, so this reduces to the identity; it keeps hit tests aligned if the CEF
/// layout scale ever differs from the X pixel size).
#[cfg(not(windows))]
fn physical_screen_to_cef(px: i32, py: i32) -> (i32, i32) {
    let mapped = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let hwnd = MAIN_WINDOW_HWND.load(Ordering::Relaxed);
        if hwnd == 0 {
            return None;
        }
        let (ox, oy, ow, _oh) = x11_linux::window_geometry(hwnd)?;
        let tb = View::from(&ui.tab_bar).bounds_in_screen();
        map_screen_point_to_cef((tb.x, tb.y), tb.width, (ox, oy), ow, px, py)
    });
    mapped.unwrap_or_else(|| {
        let scale = pill::dpi_scale();
        ((px as f32 / scale).round() as i32, (py as f32 / scale).round() as i32)
    })
}

/// Raw cursor position in physical screen pixels (`GetCursorPos` / XQueryPointer root px).
#[cfg(windows)]
fn cursor_pos() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    unsafe {
        if GetCursorPos(&mut pt) != 0 {
            return Some((pt.x, pt.y));
        }
    }
    None
}

#[cfg(not(windows))]
fn cursor_pos() -> Option<(i32, i32)> {
    x11_linux::cursor_pos()
}

/// Whether the primary mouse button is held right now (`GetAsyncKeyState(VK_LBUTTON)` /
/// XQueryPointer's `Button1Mask`).
#[cfg(windows)]
fn left_button_down() -> bool {
    unsafe { (GetAsyncKeyState(VK_LBUTTON as i32) as u16 & 0x8000) != 0 }
}

#[cfg(not(windows))]
fn left_button_down() -> bool {
    x11_linux::button_down()
}

/// Native id of the foreground window: HWND on Windows, X11 window id on Linux. When X has
/// no focus owner at all (bare Xvfb without a window manager reports None/PointerRoot) the
/// main window is reported so hover feedback still works there.
#[cfg(windows)]
fn foreground_window_id() -> isize {
    unsafe { GetForegroundWindow() as isize }
}

#[cfg(not(windows))]
fn foreground_window_id() -> isize {
    let fg = x11_linux::foreground_window();
    if fg == 0 {
        MAIN_WINDOW_HWND.load(Ordering::Relaxed)
    } else {
        fg
    }
}

/// Cursor position in CEF screen coordinates (matches CEF View::bounds_in_screen()).
fn cursor_dip() -> (i32, i32) {
    match cursor_pos() {
        Some((px, py)) => physical_screen_to_cef(px, py),
        None => (-100_000, -100_000),
    }
}

wrap_task! {
    struct RmbHoverTask {
        inside: i32,
        x: i32,
        y: i32,
        pressed: i32,
        force: i32,
        // 1 = the main window itself is foreground; 0 = only a secondary window is.
        main_fg: i32,
    }
    impl Task {
        fn execute(&self) {
            // `self.x/self.y` are physical screen pixels from GetCursorPos; CEF views and
            // `bounds_in_screen()` live in the window's logical space, so translate here on the
            // UI thread against the live layout (never the cached task-bar DPI).
            let (x, y) = if self.inside != 0 {
                physical_screen_to_cef(self.x, self.y)
            } else {
                (-100_000, -100_000)
            };
            let pressed = self.pressed != 0;
            let was_pressed = LAST_CURSOR.with(|c| c.get().2);
            LAST_CURSOR.with(|c| c.set((x, y, pressed)));
            let main_fg = self.main_fg != 0;
            if main_fg && pressed && !was_pressed && self.inside != 0 {
                TAB_DRAG.with(|c| c.set(None));
                DRAG_CHIP_BOUNDS.with(|c| c.set(None));
                // A tab chip owns its own hit test first: its panel sits inside the bar, which
                // also contains the empty drag strip.
                if let Some((space_id, tab_id, grab_dx)) = tab_drag_hit(x, y) {
                    let single = UI.with(|cell| {
                        cell.borrow()
                            .as_ref()
                            .map(|ui| {
                                ui.spaces
                                    .get(ui.active_space)
                                    .map(|s| s.tabs.len() == 1)
                                    .unwrap_or(false)
                            })
                            .unwrap_or(false)
                    });
                    if single {
                        // Nothing to reorder with one tab: dragging its chip moves the window.
                        handle_drag_strip_press(x, y);
                    } else {
                        dbg_ui!("[rmb-tabdrag] press tab={tab_id} at ({x},{y})");
                        TAB_DRAG.with(|c| {
                            c.set(Some(TabDragState {
                                space_id,
                                tab_id,
                                start_x: x,
                                start_y: y,
                                grab_dx,
                                active: false,
                            }))
                        });
                    }
                } else if drag_strip_contains(x, y) {
                    handle_drag_strip_press(x, y);
                }
            }
            if self.pressed == 0 || !main_fg {
                let dragged = TAB_DRAG.with(|c| c.take());
                DRAG_CHIP_BOUNDS.with(|c| c.set(None));
                if let Some(st) = dragged.filter(|s| s.active) {
                    let tear_off =
                        self.pressed == 0 && main_fg && self.inside != 0 && tab_drag_outside(x, y);
                    if tear_off {
                        detach_tab_now(st.tab_id, self.x, self.y);
                    } else {
                        UI.with(|cell| {
                            let mut borrow = cell.borrow_mut();
                            if let Some(ui) = borrow.as_mut() {
                                // Glide the dropped chip back into its slot.
                                layout_tab_bar(ui, false);
                                session_save_now(ui);
                            }
                        });
                    }
                }
                PENDING_RESTORE_DRAG.with(|c| c.set(None));
                WINDOW_DRAG.with(|c| c.set(None));
                #[cfg(not(windows))]
                PENDING_DRAG_START.with(|c| c.set(0));
            } else if let Some(mut st) = TAB_DRAG.with(|c| c.get()) {
                if !st.active && ((x - st.start_x).abs() >= 4 || (y - st.start_y).abs() >= 4) {
                    st.active = true;
                    dbg_ui!("[rmb-tabdrag] activate tab={} at ({x},{y})", st.tab_id);
                    TAB_DRAG.with(|c| c.set(Some(st)));
                    // Lift the held chip above its neighbours and remember where every tab
                    // currently sits so the others glide from these positions.
                    UI.with(|cell| {
                        let borrow = cell.borrow();
                        if let Some(ui) = borrow.as_ref() {
                            if let Some(sp) = ui.spaces.iter().find(|s| s.id == st.space_id) {
                                for t in &sp.tabs {
                                    let cur = View::from(&t.tab_panel).bounds().x as f32;
                                    TAB_ANIM_X.with(|m| {
                                        m.borrow_mut().insert(t.id, cur);
                                    });
                                }
                            }
                        }
                    });
                }
                if st.active {
                    drag_tab_follow(x, y);
                    if !tab_drag_outside(x, y) {
                        drag_tab_to(x);
                    }
                }
            } else if let Some((px, py)) = PENDING_RESTORE_DRAG.with(|c| c.get()) {
                if (px - x).abs() >= 4 || (py - y).abs() >= 4 {
                    PENDING_RESTORE_DRAG.with(|c| c.set(None));
                    restore_and_drag();
                }
            } else {
                // Linux: a restored (was maximized) window needs a few ticks before CEF's
                // restored bounds are readable, then the drag anchors on those bounds.
                #[cfg(not(windows))]
                {
                    let n = PENDING_DRAG_START.with(|c| c.get());
                    if n > 0 {
                        PENDING_DRAG_START.with(|c| c.set(n - 1));
                        if n == 1 {
                            begin_window_drag();
                        }
                    }
                }
                drive_window_drag();
            }
            apply_hover(x, y, pressed, self.force != 0);
            if self.force != 0 {
                // Window just gained foreground: re-apply tab colours now that views are painted.
                ui_kit::repaint_backgrounds();
                UI.with(|cell| {
                    if let Some(ui) = cell.borrow().as_ref() {
                        update_tab_styles(ui);
                    }
                });
            }
            update_space_preview(x, y, self.inside != 0 && main_fg);
        }
    }
}

/// Poll the cursor while the main window (or an open secondary window) is foreground; post
/// only when something changes. `force` is set when the window (re)gains foreground so every
/// chip's normal colour is repainted even if CEF reset backgrounds on a theme change.
fn start_hover_poller() {
    std::thread::spawn(move || {
        let mut last: Option<(i32, i32, i32, bool, bool, bool)> = None;
        let mut was_fg = false;
        loop {
            std::thread::sleep(Duration::from_millis(40));
            let mut cur: (i32, i32, i32, bool, bool, bool) =
                (0, -100_000, -100_000, false, false, false);
            let hwnd = MAIN_WINDOW_HWND.load(Ordering::Relaxed);
            if hwnd != 0 {
                let fg = foreground_window_id();
                let main_fg = fg == hwnd;
                let fg_match = main_fg || ui_kit::is_dialog_window(fg);
                let force = fg_match && !was_fg;
                was_fg = fg_match;
                if fg_match {
                    if let Some((px, py)) = cursor_pos() {
                        // Physical pixels: RmbHoverTask::execute maps them into CEF's logical
                        // screen space on the UI thread against the live layout.
                        let pressed = left_button_down();
                        cur = (1, px, py, pressed, force, main_fg);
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
                    if cur.5 { 1 } else { 0 },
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
//   POST /control/activity?tool=<name>[&title=<task>]  the AI is driving the browser right now
//   POST /control/task?op=start|end[&title=<task>]     announce / finish a named AI task
//   POST /control/pointer?x=<px>&y=<px>&label=<text>   show the action bubble next to an element
//   GET  /control/state                 { busy, takenOver, stopped, tool, task }
//   POST /control/takeover              user takes manual control (AI calls are refused)
//   POST /control/stop                  user aborts the task (AI calls are refused until resumed)
//   POST /control/resume                user hands control back to the AI
//
// While the AI is active the Agent task window shows a dark ownership bar at the bottom
// (ego-aligned): [✦] Agent 任务 / Agent 正在控制  │ 接管 终止任务. The bar stays up for the
// whole task (task_active), not just while the 10s activity lease lasts; the spinner runs
// while busy. 接管 flips it to "你正在控制 / 交还给 Agent 终止任务"; 终止任务 flips it to
// "任务已终止 / 恢复 AI" without closing any page; `task end` shows a brief "任务已完成".
// 0.7.33: while the AI owns input (mode 1 Busy) the Agent window's page area is locked —
// a `WH_MOUSE_LL` shield swallows clicks there (bottom bar / tab strip / address bar and
// the user's main window stay clickable), page keys aimed at that window are swallowed,
// and a hint bubble ("Agent 正在控制 · 点「接管」可自己操作") follows the cursor plus the bar
// status flashes the hint after a blocked click. Mode 2/3/4/5 never lock the page.
// Each element action also shows a small "正在浏览网页" bubble next to the target.

const DEFAULT_CONTROL_PORT: u16 = 9223;
const CONTROL_BUSY_MS: u64 = 10_000;
/// How long the "任务已完成" flash stays on the task bar after `task end`.
/// 「任务已完成」flash duration. Kept long enough to be noticed / captured (2.5s was easy
/// to miss entirely); the bar still auto-hides afterwards.
const COMPLETED_FLASH_MS: u64 = 4_000;
/// How long an action bubble stays on screen after the last pointer update.
const POINTER_BUBBLE_MS: u64 = 1_800;

/// One action bubble request (viewport CSS px of the target element + caption).
#[derive(Clone)]
struct PointerMark {
    seq: u64,
    x: f64,
    y: f64,
    label: String,
}

struct ControlState {
    /// `control_now_ms()` timestamp of the last AI activity (None = never / cleared).
    last_activity_ms: Option<u64>,
    taken_over: bool,
    /// User pressed 「终止任务」: every AI call is refused until 「恢复 AI」.
    stopped: bool,
    tool: String,
    /// Title shown on the task bar (empty = no title).
    task_title: String,
    pointer: Option<PointerMark>,
    pointer_seq: u64,
    /// A named AI task is running (`/control/task?op=start` .. `end`). Keeps the task bar up
    /// for the whole task, independent of the 10s activity lease.
    task_active: bool,
    /// Timestamp (control_now_ms) until which the `任务已完成` flash is shown.
    completed_until_ms: Option<u64>,
    /// Agent task Space this control session is attached to (0 = none). Its dedicated
    /// window owns the task bar + input lock; the user's main window is never touched.
    task_space: u64,
    /// 0.7.32: the Agent handed a manual step to the user (`/control/task?op=handoff`) and
    /// waits for them; every other tool call is refused with `user_handoff` until resume.
    needs_user: bool,
    /// 0.7.33: while set (control_now_ms), the Agent window's bottom bar flashes the
    /// "click was blocked" hint after the mouse shield swallowed a click on the locked page.
    shield_hint_until_ms: Option<u64>,
}

/// Snapshot for the task-bar poller.
#[derive(Clone, PartialEq, Eq)]
struct ControlSnap {
    busy: bool,
    taken_over: bool,
    stopped: bool,
    title: String,
    tool: String,
    task_active: bool,
    completed: bool,
    task_space: u64,
    needs_user: bool,
    /// 0.7.33: the blocked-click hint flash on the Agent bar is currently on.
    shield_hint: bool,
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
            stopped: false,
            tool: String::new(),
            task_title: String::new(),
            pointer: None,
            pointer_seq: 0,
            task_active: false,
            completed_until_ms: None,
            task_space: 0,
            needs_user: false,
            shield_hint_until_ms: None,
        })
    })
}

/// Is the AI's 10 s activity lease still warm at `now`? (pure; `control_busy` = at wall clock)
fn busy_at(st: &ControlState, now: u64) -> bool {
    st.last_activity_ms
        .map(|t| now.saturating_sub(t) < CONTROL_BUSY_MS)
        .unwrap_or(false)
}

fn control_busy(st: &ControlState) -> bool {
    busy_at(st, control_now_ms())
}

/// Expire timed state: the "任务已完成" flash (and its kept title) and the 0.7.33 blocked-click
/// bar hint.
fn tick_completed(st: &mut ControlState, now: u64) {
    if let Some(until) = st.completed_until_ms {
        if now >= until {
            st.completed_until_ms = None;
            if !st.task_active {
                st.task_title.clear();
            }
        }
    }
    if let Some(until) = st.shield_hint_until_ms {
        if now >= until {
            st.shield_hint_until_ms = None;
        }
    }
}

/// Task-bar mode from the raw control flags — the single source for the Agent window bar,
/// the input lock and the primary-button transitions (pure, unit-tested).
/// 2 Stopped, 3 Taken, 5 NeedsUser, 4 Completed flash, 1 Busy (default).
fn task_mode(
    stopped: bool,
    taken_over: bool,
    needs_user: bool,
    completed: bool,
    task_active: bool,
    busy: bool,
) -> u8 {
    if stopped {
        2
    } else if taken_over {
        3
    } else if needs_user {
        5
    } else if completed && !task_active && !busy {
        4
    } else {
        1
    }
}

fn agent_mode(snap: &ControlSnap) -> u8 {
    task_mode(
        snap.stopped,
        snap.taken_over,
        snap.needs_user,
        snap.completed,
        snap.task_active,
        snap.busy,
    )
}

fn control_mode(st: &ControlState, busy: bool) -> u8 {
    task_mode(
        st.stopped,
        st.taken_over,
        st.needs_user,
        st.completed_until_ms.is_some(),
        st.task_active,
        busy,
    )
}

/// 0.7.33: true while the AI exclusively owns the Agent task window's input — mode 1 (Busy)
/// of a live Agent task Space. The mouse shield guards that window's page and page keys are
/// swallowed. Mode 2/3/4/5 and "no Agent window / no task Space" lock nothing (so the
/// 「需要你处理」page stays clickable for scanning / typing).
fn agent_owns_input(snap: &ControlSnap) -> bool {
    snap.task_space != 0
        && (snap.task_active || snap.busy)
        && !snap.taken_over
        && !snap.stopped
        && !snap.needs_user
        && !(snap.completed && !snap.task_active && !snap.busy)
}

/// 0.7.33: the Space id owning `browser_id` (tabs across all Spaces, main window and Agent
/// windows alike). Scopes the page keyboard lock to the Agent task window.
fn space_of_browser(browser_id: i32) -> Option<u64> {
    if browser_id <= 0 {
        return None;
    }
    UI.with(|cell| {
        let borrow = cell.try_borrow().ok()?;
        let ui = borrow.as_ref()?;
        for sp in &ui.spaces {
            let owns = sp.tabs.iter().any(|t| {
                t.browser_id == Some(browser_id)
                    || t.browser_view.browser().map(|b| b.identifier()) == Some(browser_id)
            });
            if owns {
                return Some(sp.id);
            }
        }
        None
    })
}

/// 0.7.33: true when a page key event aimed at `browser_id` must be swallowed — the AI owns
/// input (mode 1 Busy) AND the event's browser is a page of that Agent task Space. The
/// user's main-window pages are never swallowed.
fn page_key_locked(browser_id: i32) -> bool {
    let snap = control_snapshot();
    if !agent_owns_input(&snap) {
        return false;
    }
    space_of_browser(browser_id) == Some(snap.task_space)
}

/// 0.7.36: true when an Agent task window's chrome text field (its address bar) has focus.
/// Called from the `WH_KEYBOARD_LL` hook on the UI thread: it lets keys through so the
/// chrome keeps its IME, while keystrokes aimed at the locked page are swallowed before the
/// IME (TSF) can commit them as text into the page.
pub(crate) fn agent_chrome_text_focused() -> bool {
    DETACHED.with(|cell| match cell.try_borrow() {
        Ok(dw) => dw
            .iter()
            .filter(|d| d.agent_space.is_some())
            .any(|d| View::from(&d.address).has_focus() != 0),
        Err(_) => false,
    })
}

/// 接管 transition shared by the bottom-bar button (mode 1 / mode 5) and
/// `POST /control/takeover`: an in-flight task becomes user-controlled (mode 3) and the AI
/// is refused `user_takeover` until the user clicks 「交还给 Agent」.
fn apply_takeover(st: &mut ControlState, busy: bool) -> bool {
    if st.stopped || !(st.task_active || busy) {
        return false;
    }
    st.taken_over = true;
    st.needs_user = false;
    st.pointer = None;
    true
}

/// Primary bottom-bar button click, pure transition (unit-tested matrix, 0.7.33):
///   mode 1 Busy      → 接管        : taken_over (mode 3)
///   mode 3 Taken     → 交还给 Agent: back to Busy (mode 1) for the same task
///   mode 5 NeedsUser → 接管        : taken_over + clear needs_user (mode 3) — NOT back to Busy
///   mode 2 Stopped   → 恢复 AI     : resume the task (mode 1) or clear the bar
///   mode 4 Completed → no primary button (no-op)
/// Returns the mode after the click.
fn apply_primary_action(st: &mut ControlState, busy: bool, now: u64) -> u8 {
    tick_completed(st, now);
    match control_mode(st, busy) {
        2 => {
            st.stopped = false;
            st.taken_over = false;
            st.needs_user = false;
            st.completed_until_ms = None;
            st.pointer = None;
            if st.task_active {
                st.last_activity_ms = Some(now);
            } else {
                st.last_activity_ms = None;
                st.task_title.clear();
            }
        }
        3 => {
            st.taken_over = false;
            st.needs_user = false;
            st.completed_until_ms = None;
            st.pointer = None;
            if st.task_active {
                st.last_activity_ms = Some(now);
            } else {
                st.last_activity_ms = None;
                st.task_title.clear();
            }
        }
        5 => {
            // 0.7.32 bug: this fell into the "clear needs_user back to Busy" branch, so the
            // user clicked 接管 and the bar snapped back to 「Agent 正在控制」. It must enter
            // 「你正在控制」 (mode 3) and lock the AI out with `user_takeover`.
            st.taken_over = true;
            st.needs_user = false;
            st.pointer = None;
        }
        1 => {
            apply_takeover(st, busy);
        }
        _ => {}
    }
    control_mode(st, busy_at(st, now))
}

/// busy means the AI touched the browser within the lease window.
fn control_snapshot() -> ControlSnap {
    let now = control_now_ms();
    let mut st = control_state().lock().unwrap();
    tick_completed(&mut st, now);
    ControlSnap {
        busy: busy_at(&st, now),
        taken_over: st.taken_over,
        stopped: st.stopped,
        title: st.task_title.clone(),
        tool: st.tool.clone(),
        task_active: st.task_active,
        completed: st.completed_until_ms.is_some(),
        task_space: st.task_space,
        needs_user: st.needs_user,
        shield_hint: st.shield_hint_until_ms.is_some(),
    }
}

fn control_state_json() -> String {
    let now = control_now_ms();
    let mut st = control_state().lock().unwrap();
    tick_completed(&mut st, now);
    let busy = control_busy(&st);
    serde_json::json!({
        "busy": busy,
        "takenOver": st.taken_over,
        "stopped": st.stopped,
        "tool": st.tool,
        "task": st.task_title,
        "taskTitle": st.task_title,
        "taskActive": st.task_active,
        "completed": st.completed_until_ms.is_some(),
        "space": st.task_space,
        "taskSpace": st.task_space,
        "needsUser": st.needs_user,
    })
    .to_string()
}

/// Apply one `/control/task?op=` transition to the control state (pure, unit-tested).
/// ops: `start` (begin/resume a task), `end` (finish + completion flash), `handoff`
/// (Agent waits for the user: `needs_user = true`), `resume` (back to Busy).
fn apply_control_task_op(st: &mut ControlState, op: &str, title: Option<String>, now: u64) {
    match op {
        "end" => {
            st.needs_user = false;
            if !st.taken_over && !st.stopped {
                st.task_active = false;
                st.last_activity_ms = None;
                st.pointer = None;
                if !st.task_title.trim().is_empty() {
                    // Keep the title for the brief "任务已完成" flash; tick_completed
                    // clears it when the flash expires.
                    st.completed_until_ms = Some(now + COMPLETED_FLASH_MS);
                } else {
                    st.task_title.clear();
                }
            }
        }
        "handoff" => {
            // 0.7.32: the Agent hands a manual step to the user (「需要你处理」).
            if !st.stopped && !st.taken_over && (st.task_active || st.last_activity_ms.is_some()) {
                st.needs_user = true;
                st.last_activity_ms = Some(now);
                st.pointer = None;
            }
        }
        "resume" => {
            // Back to Busy for the same task (keeps the Space and its pages).
            st.needs_user = false;
            if st.task_active && !st.stopped && !st.taken_over {
                st.last_activity_ms = Some(now);
            }
        }
        "start" if !st.stopped && !st.taken_over => {
            st.task_active = true;
            st.needs_user = false;
            st.completed_until_ms = None;
            st.last_activity_ms = Some(now);
            st.tool = "browser_task".to_string();
            if let Some(t) = title {
                if !t.trim().is_empty() {
                    st.task_title = t;
                }
            }
        }
        _ => {}
    }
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
        // Read-only Space list (0.7.44): ids / names / tab counts / origin / ownership and
        // whether an AI Space currently owns an Agent window (visible or hidden).
        ("GET", "/control/spaces") => {
            let (tx, rx) = std::sync::mpsc::sync_channel::<String>(1);
            let mut task = RmbSpacesTask::new(Some(tx));
            post_task(ThreadId::UI, Some(&mut task));
            match rx.recv_timeout(Duration::from_secs(4)) {
                Ok(json) => ("200 OK", json),
                Err(_) => ("504 Gateway Timeout", "{\"ok\":false,\"error\":\"spaces request timed out\"}".to_string()),
            }
        }
        // Debug-only: visible UI snapshot (address bar text, active Space, panel state).
        ("GET", "/control/dev/ui") if debug_ui() => {
            let (tx, rx) = std::sync::mpsc::sync_channel::<String>(1);
            let mut task = RmbDevUiTask::new(Some(tx));
            post_task(ThreadId::UI, Some(&mut task));
            match rx.recv_timeout(Duration::from_secs(4)) {
                Ok(json) => ("200 OK", json),
                Err(_) => ("504 Gateway Timeout", "{\"ok\":false,\"error\":\"ui request timed out\"}".to_string()),
            }
        }
        // Debug-only: task-bar button rects in pill client pixels (for the isolated UI probe).
        ("GET", "/control/dev/pill") if debug_ui() => {
            let body = match pill::debug_rects() {
                Some((pl, pr, sl, sr, bt, bb, w, h)) => serde_json::json!({
                    "ok": true,
                    "primary": [(pl + pr) / 2, (bt + bb) / 2],
                    "stop": [(sl + sr) / 2, (bt + bb) / 2],
                    "primary_rect": [pl, pr],
                    "stop_rect": [sl, sr],
                    "size": [w, h],
                })
                .to_string(),
                None => "{\"ok\":false}".to_string(),
            };
            ("200 OK", body)
        }
        // Debug-only: input shield state (0.7.33) — armed page rect in physical screen px
        // and the owning Agent window HWND, for the isolated desktop probe.
        ("GET", "/control/dev/shield") if debug_ui() => {
            let body = match shield::armed() {
                Some(((x, y, w, h), owner)) => serde_json::json!({
                    "ok": true,
                    "armed": true,
                    "rect": [x, y, w, h],
                    "owner": owner,
                })
                .to_string(),
                None => "{\"ok\":true,\"armed\":false}".to_string(),
            };
            ("200 OK", body)
        }
        // Debug-only: window aura state (0.7.34) — placed rect in physical screen px, the
        // animated flag, loop period, current frame and the generated alpha-map size, for
        // the isolated desktop probe.
        ("GET", "/control/dev/aura") if debug_ui() => {
            #[cfg(windows)]
            let body = match aura::debug_state() {
                Some((x, y, w, h, visible, period_ms, frame, gen_w, gen_h)) => serde_json::json!({
                    "ok": true,
                    "visible": visible,
                    "rect": [x, y, w, h],
                    "animated": period_ms > 0,
                    "periodMs": period_ms,
                    "frame": frame,
                    "gen": [gen_w, gen_h],
                })
                .to_string(),
                None => "{\"ok\":true,\"visible\":false}".to_string(),
            };
            #[cfg(not(windows))]
            let body = "{\"ok\":true,\"visible\":false}".to_string();
            ("200 OK", body)
        }
        // Read-only: the tabs owned by one Space (`space` omitted/0 = the active Space).
        // The MCP server uses this as the ownership whitelist for CDP page targets: CDP has
        // no Space concept, so a global `Target.getTargets` diff would also pick up the
        // user's own tabs from other Spaces.
        ("GET", "/control/tabs") => {
            let space = query_param(query, "space")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(0);
            let (tx, rx) = std::sync::mpsc::sync_channel::<String>(1);
            let mut task = RmbSpaceTabsTask::new(space, Some(tx));
            post_task(ThreadId::UI, Some(&mut task));
            match rx.recv_timeout(Duration::from_secs(4)) {
                Ok(json) => (
                    if json.contains("\"ok\":true") { "200 OK" } else { "404 Not Found" },
                    json,
                ),
                Err(_) => (
                    "504 Gateway Timeout",
                    "{\"ok\":false,\"error\":\"tabs request timed out\"}".to_string(),
                ),
            }
        }
        ("POST", "/control/activity") => {
            {
                let now = control_now_ms();
                let mut st = control_state().lock().unwrap();
                tick_completed(&mut st, now);
                // While the user holds control (接管) or stopped the task, AI activity must
                // not refresh the lease: the bar stays in the user's state until handed back.
                if !st.stopped && !st.taken_over {
                    st.last_activity_ms = Some(now);
                    if let Some(tool) = query_param(query, "tool") {
                        st.tool = tool;
                    }
                    if let Some(t) = query_param(query, "title") {
                        let t = settings::percent_decode(&t);
                        if !t.trim().is_empty() {
                            st.task_title = t;
                        }
                    }
                }
            }
            ("200 OK", control_state_json())
        }
        // Named AI task: start announces its title, end clears the bar, handoff/resume pause
        // for a manual step and return to Busy (0.7.32).
        ("POST", "/control/task") => {
            let op = query_param(query, "op").unwrap_or_default();
            let title = query_param(query, "title").map(|t| settings::percent_decode(&t));
            {
                let now = control_now_ms();
                let mut st = control_state().lock().unwrap();
                tick_completed(&mut st, now);
                apply_control_task_op(&mut st, &op, title, now);
            }
            let mut task = RmbControlRefreshTask::new();
            post_task(ThreadId::UI, Some(&mut task));
            ("200 OK", control_state_json())
        }
        // Action bubble: x/y are viewport CSS px of the element being acted on.
        ("POST", "/control/pointer") => {
            let x = query_param(query, "x").and_then(|v| v.parse::<f64>().ok());
            let y = query_param(query, "y").and_then(|v| v.parse::<f64>().ok());
            let label = query_param(query, "label")
                .map(|v| settings::percent_decode(&v))
                .unwrap_or_default();
            match (x, y) {
                (Some(x), Some(y)) if x.is_finite() && y.is_finite() => {
                    let mark = {
                        let mut st = control_state().lock().unwrap();
                        st.pointer_seq = st.pointer_seq.wrapping_add(1);
                        if st.stopped || st.taken_over || st.last_activity_ms.is_none() {
                            None
                        } else {
                            let m = PointerMark {
                                seq: st.pointer_seq,
                                x,
                                y,
                                label: if label.is_empty() {
                                    "正在浏览网页".to_string()
                                } else {
                                    label
                                },
                            };
                            st.pointer = Some(m.clone());
                            Some(m)
                        }
                    };
                    if let Some(m) = mark {
                        let mut task = RmbPointerTask::new(m.seq, m.x, m.y, m.label.clone());
                        post_task(ThreadId::UI, Some(&mut task));
                    }
                    ("200 OK", "{\"ok\":true}".to_string())
                }
                _ => ("400 Bad Request", "{\"ok\":false,\"error\":\"x and y required\"}".to_string()),
            }
        }
        ("POST", "/control/takeover") => {
            {
                let now = control_now_ms();
                let mut st = control_state().lock().unwrap();
                tick_completed(&mut st, now);
                // Only an in-flight AI task can be taken over: a stray POST while idle (or
                // after the user stopped the task) must not pop the task bar. Same transition
                // as the bottom-bar 接管 button (`apply_takeover`).
                let busy = control_busy(&st);
                apply_takeover(&mut st, busy);
            }
            let mut task = RmbControlRefreshTask::new();
            post_task(ThreadId::UI, Some(&mut task));
            ("200 OK", control_state_json())
        }
        ("POST", "/control/stop") => {
            {
                let now = control_now_ms();
                let mut st = control_state().lock().unwrap();
                tick_completed(&mut st, now);
                if st.last_activity_ms.is_some() || st.taken_over || st.task_active || st.needs_user {
                    // Abort = pause the AI: no page / Space / window is touched here.
                    st.stopped = true;
                    st.taken_over = false;
                    st.needs_user = false;
                    st.last_activity_ms = None;
                    st.pointer = None;
                }
            }
            let mut task = RmbControlRefreshTask::new();
            post_task(ThreadId::UI, Some(&mut task));
            ("200 OK", control_state_json())
        }
        ("POST", "/control/resume") => {
            {
                let now = control_now_ms();
                let mut st = control_state().lock().unwrap();
                tick_completed(&mut st, now);
                st.taken_over = false;
                st.stopped = false;
                st.needs_user = false;
                st.completed_until_ms = None;
                st.pointer = None;
                if st.task_active {
                    // Handing control back to a still-running task returns to Busy: the bar
                    // stays up with its title and shows "Agent 正在控制" again.
                    st.last_activity_ms = Some(now);
                } else {
                    // No task to hand back to: hide the bar.
                    st.last_activity_ms = None;
                    st.task_title.clear();
                }
            }
            let mut task = RmbControlRefreshTask::new();
            post_task(ThreadId::UI, Some(&mut task));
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
        // Hand a URL from a second launch (default-browser handoff) to this running instance.
        ("POST", "/control/open") => {
            let url = query_param(query, "url")
                .map(|u| settings::percent_decode(&u))
                .unwrap_or_default();
            let profile = query_param(query, "profile")
                .map(|u| settings::percent_decode(&u))
                .unwrap_or_default();
            // AI task Space: open the tab there (and make that Space active) so AI tabs never
            // land in whichever Space the user happens to be viewing. 0 = active Space.
            let space = query_param(query, "space")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(0);
            if url.is_empty() {
                ("400 Bad Request", "{\"ok\":false,\"error\":\"url required\"}".to_string())
            } else if !profile.is_empty()
                && DATA_DIR.get().map(|d| d != &profile).unwrap_or(true)
            {
                ("409 Conflict", "{\"ok\":false,\"error\":\"different profile\"}".to_string())
            } else {
                let mut task = RmbOpenUrlTask::new(url, space);
                post_task(ThreadId::UI, Some(&mut task));
                ("200 OK", "{\"ok\":true}".to_string())
            }
        }
        // AI task Space management (ego-style TaskSpace): `op=new` creates a fresh Space
        // named `title` (empty -> "AI 任务 HH:MM") for the AI task and switches to it; `op=rename`
        // renames the Space `id`; `op=use` switches to `id`; `op=close` removes the Space `id`
        // after closing its tabs (finish; never the last Space). Answers with {ok, id, name}
        // or {ok, id, closed}.
        ("POST", "/control/space") => {
            let op = query_param(query, "op").unwrap_or_else(|| "new".to_string());
            let name = query_param(query, "title")
                .or_else(|| query_param(query, "name"))
                .map(|v| settings::percent_decode(&v))
                .unwrap_or_default();
            let id = query_param(query, "id")
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(0);
            // Closing a Space is destructive (its tabs go away): refuse while the user holds
            // control / stopped the task, or while the AI is still mid-task. `browser_task end`
            // sends `/control/task?op=end` first, so its follow-up close is not blocked.
            let blocked: Option<&'static str> = if op == "close" {
                let now = control_now_ms();
                let mut st = control_state().lock().unwrap();
                tick_completed(&mut st, now);
                if st.stopped {
                    Some("task is stopped: space close refused")
                } else if st.taken_over {
                    Some("user holds control: space close refused")
                } else if st.task_active || control_busy(&st) {
                    Some("AI task is still running: space close refused")
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(err) = blocked {
                (
                    "409 Conflict",
                    serde_json::json!({ "ok": false, "closed": false, "error": err }).to_string(),
                )
            } else {
                let (tx, rx) = std::sync::mpsc::sync_channel::<String>(1);
                let mut task = RmbAiSpaceTask::new(op, id, name, Some(tx));
                post_task(ThreadId::UI, Some(&mut task));
                match rx.recv_timeout(Duration::from_secs(4)) {
                    Ok(json) => (
                        if json.contains("\"ok\":true") { "200 OK" } else { "409 Conflict" },
                        json,
                    ),
                    Err(_) => {
                        ("504 Gateway Timeout", "{\"ok\":false,\"error\":\"space request timed out\"}".to_string())
                    }
                }
            }
        }
        // Debug-only: open helper windows / trigger tab actions for automated checks.
        ("POST", "/control/dev/open") if debug_ui() => {
            let what = query_param(query, "what").unwrap_or_default();
            let arg = query_param(query, "arg").unwrap_or_default();
            let mut task = RmbDevOpenTask::new(what, arg);
            post_task(ThreadId::UI, Some(&mut task));
            ("200 OK", "{\"ok\":true}".to_string())
        }
        // Debug-only: open / close / refresh the Space overview for automated checks.
        ("POST", "/control/dev/overview") if debug_ui() => {
            let op = query_param(query, "op").unwrap_or_default();
            let arg = query_param(query, "arg").unwrap_or_default();
            // `op=link&arg=space/<idx>` / `close/<idx>` feeds the exact route a card / small ×
            // click on the overview page sends (`RmbOverviewActionTask`), for automated tests.
            let action = match op.as_str() {
                "close" => "close".to_string(),
                "refresh" => "refresh".to_string(),
                "diag" => "diag".to_string(),
                "link" => arg,
                _ => "open".to_string(),
            };
            let mut task = RmbOverviewActionTask::new(action);
            post_task(ThreadId::UI, Some(&mut task));
            ("200 OK", "{\"ok\":true}".to_string())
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
        // Debug-only: same as clicking 「检查更新」 in the toolbar or tab menu.
        ("POST", "/control/dev/check-update") if debug_ui() => {
            start_manual_update_check();
            ("200 OK", "{\"ok\":true}".to_string())
        }
        // Debug-only: drive a download row action (pause / resume / cancel / retry).
        ("POST", "/control/dev/download") if debug_ui() => {
            let id: u32 = query_param(query, "id")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            let op = query_param(query, "op").unwrap_or_default();
            let action = match op.as_str() {
                "pause" => 3,
                "resume" => 4,
                "cancel" => 5,
                "retry" => 6,
                _ => 0,
            };
            if id == 0 || action == 0 {
                ("400 Bad Request", "{\"error\":\"bad request\"}".to_string())
            } else {
                let mut task = RmbDownloadActionTask::new(id, action);
                post_task(ThreadId::UI, Some(&mut task));
                ("200 OK", "{\"ok\":true}".to_string())
            }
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
    struct RmbDevOpenTask {
        what: String,
        arg: String,
    }
    impl Task {
        fn execute(&self) {
            match self.what.as_str() {
                "settings" => ui_windows::open_settings_window(),
                "history" => ui_windows::open_history_window(),
                "bookmarks" => open_bookmark_manager(BmPreset::None),
                "downloads" => ui_windows::open_downloads_window(),
                "find" => ui_windows::open_find_bar(),
                "vault" => open_vault_window(),
                "backup" => backup_ui::open_backup_window(),
                "restore" => restore_closed_tab(),
                "mute" => toggle_active_tab_mute(),
                "zoom-in" => zoom_active_tab(ZoomCommand::IN),
                "zoom-out" => zoom_active_tab(ZoomCommand::OUT),
                "zoom-reset" => zoom_active_tab(ZoomCommand::RESET),
                "bm-export" => export_bookmarks_html(),
                "bm-import" => import_bookmarks_html(),
                "tab" => {
                    if let Ok(a) = self.arg.parse::<i32>() {
                        tab_menu_do(a);
                    }
                }
                // 0.7.44 test hook: tear the active tab out into its own window (same path as
                // dragging the tab off the strip), so the close hook regression can close it.
                "detach" => {
                    let tab_id = UI.with(|cell| {
                        cell.borrow()
                            .as_ref()
                            .and_then(|ui| ui.active_space_ref().and_then(|s| s.active_id))
                    });
                    if let Some(id) = tab_id {
                        detach_tab_now(id, 0, 0);
                    }
                }
                other => dbg_ui!("[rmb-dev] unknown open target {other}"),
            }
        }
    }
}

wrap_task! {
    struct RmbOpenUrlTask {
        url: String,
        space: u64,
    }
    impl Task {
        fn execute(&self) {
            let url = self.url.trim();
            if url.is_empty() {
                return;
            }
            if self.space != 0 {
                if open_new_tab_in_space(self.space, url).is_none() {
                    // Never fall back to the user's active tab: an unknown Space means the
                    // AI's own Space is gone; the MCP side recreates it on the next open.
                    dbg_ui!("[rmb-agent] open url in space={} failed (unknown/not ready): {url}", self.space);
                }
                rmb_log!("[rmb-shell] opened external url {url} space={}", self.space);
                return;
            }
            if open_new_tab(url).is_none() {
                navigate_active_tab(url);
            }
            rmb_log!("[rmb-shell] opened external url {url}");
        }
    }
}

// Read-only listing of the tabs owned by one Space, requested over
// `GET /control/tabs?space=<id>` (0 = active Space). Runs on the UI thread and answers
// through `reply`. The MCP server matches CDP page targets against this list by URL so an
// attached session can only ever claim the AI's own tabs — never the user's.
wrap_task! {
    struct RmbSpaceTabsTask {
        space: u64,
        reply: Option<std::sync::mpsc::SyncSender<String>>,
    }
    impl Task {
        fn execute(&self) {
            let payload = UI.with(|cell| {
                let borrow = cell.borrow();
                let ui = borrow.as_ref()?;
                let idx = if self.space == 0 {
                    ui.active_space
                } else {
                    ui.space_index_of(self.space)?
                };
                let s = ui.spaces.get(idx)?;
                let tabs: Vec<serde_json::Value> = s
                    .tabs
                    .iter()
                    .enumerate()
                    .map(|(i, t)| {
                        // main_frame().url() is the real page URL (same string CDP reports);
                        // TabEntry.url is canonicalized (rmb://newtab/) and lags behind.
                        let frame_url = t
                            .browser_view
                            .browser()
                            .and_then(|b| b.main_frame())
                            .map(|f| CefString::from(&f.url()).to_string())
                            .unwrap_or_default();
                        let url = if frame_url.is_empty() {
                            t.url.clone()
                        } else {
                            frame_url
                        };
                        serde_json::json!({
                            "index": i,
                            "id": t.id,
                            "url": url,
                            "title": t.title,
                            "active": s.active_id == Some(t.id),
                        })
                    })
                    .collect();
                Some(serde_json::json!({
                    "ok": true,
                    "space": s.id,
                    "name": s.name,
                    "origin": s.origin,
                    "ownership": s.ownership,
                    "tabs": tabs,
                }))
            });
            let payload = match payload {
                Some(v) => v.to_string(),
                None => serde_json::json!({ "ok": false, "error": "space not found" }).to_string(),
            };
            if let Some(tx) = &self.reply {
                let _ = tx.send(payload);
            }
        }
    }
}

/// Native WS_VISIBLE bit of an HWND (0 on non-Windows / invalid handles).
fn window_visible_flag(hwnd: isize) -> bool {
    #[cfg(windows)]
    {
        hwnd != 0
            && unsafe { IsWindowVisible(hwnd as windows_sys::Win32::Foundation::HWND) != 0 }
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        false
    }
}

/// 0.7.44 (debug-only): live applies of the main window + Agent task windows + torn-off tab
/// windows, for the close-semantics regression (`/control/dev/ui`).
fn dev_windows_json() -> serde_json::Value {
    let main_hwnd = MAIN_WINDOW_HWND.load(Ordering::Relaxed);
    let agents: Vec<serde_json::Value> = AGENT_WINDOWS.with(|cell| {
        cell.borrow()
            .iter()
            .map(|w| {
                let hwnd = w
                    .window
                    .as_ref()
                    .map(|win| window_handle_id(win))
                    .unwrap_or(0);
                let closed = w
                    .window
                    .as_ref()
                    .map(|win| win.is_closed() != 0)
                    .unwrap_or(true);
                serde_json::json!({
                    "space": w.space_id,
                    "hwnd": hwnd,
                    "visible": window_visible_flag(hwnd),
                    "closed": closed,
                })
            })
            .collect()
    });
    let detached: Vec<serde_json::Value> = DETACHED.with(|cell| {
        cell.borrow()
            .iter()
            .filter(|d| d.agent_space.is_none())
            .map(|d| {
                let hwnd = d
                    .window
                    .as_ref()
                    .map(|win| window_handle_id(win))
                    .unwrap_or(0);
                let closed = d
                    .window
                    .as_ref()
                    .map(|win| win.is_closed() != 0)
                    .unwrap_or(true);
                serde_json::json!({
                    "dwId": d.dw_id,
                    "hwnd": hwnd,
                    "visible": window_visible_flag(hwnd),
                    "closed": closed,
                    "title": d.title,
                })
            })
            .collect()
    });
    serde_json::json!({
        "main": { "hwnd": main_hwnd, "visible": window_visible_flag(main_hwnd) },
        "agents": agents,
        "detached": detached,
    })
}

// 0.7.44: snapshot of the Spaces for `GET /control/spaces` (UI thread).
wrap_task! {
    struct RmbSpacesTask {
        reply: Option<std::sync::mpsc::SyncSender<String>>,
    }
    impl Task {
        fn execute(&self) {
            let snap = control_snapshot();
            let payload = UI.with(|cell| {
                let borrow = cell.borrow();
                let Some(ui) = borrow.as_ref() else {
                    return serde_json::json!({ "ok": false });
                };
                let spaces: Vec<serde_json::Value> = ui
                    .spaces
                    .iter()
                    .enumerate()
                    .map(|(i, s)| {
                        let (hwnd, closed) = AGENT_WINDOWS.with(|c| {
                            c.borrow()
                                .iter()
                                .find(|w| w.space_id == s.id)
                                .and_then(|w| w.window.as_ref())
                                .map(|win| (window_handle_id(win), win.is_closed() != 0))
                                .unwrap_or((0, true))
                        });
                        serde_json::json!({
                            "index": i,
                            "id": s.id,
                            "name": s.name,
                            "origin": s.origin,
                            "ownership": s.ownership,
                            "tabs": s.tabs.len(),
                            "active": i == ui.active_space,
                            "taskSpace": s.id == snap.task_space,
                            "agentWindow": hwnd,
                            "agentWindowVisible": window_visible_flag(hwnd),
                            "agentWindowClosed": closed,
                        })
                    })
                    .collect();
                serde_json::json!({
                    "ok": true,
                    "overviewOpen": ui.overview_open,
                    "spaces": spaces,
                })
            });
            if let Some(tx) = &self.reply {
                let _ = tx.send(payload.to_string());
            }
        }
    }
}

wrap_task! {
    struct RmbDevUiTask {
        reply: Option<std::sync::mpsc::SyncSender<String>>,
    }
    impl Task {
        fn execute(&self) {
            let payload = UI.with(|cell| {
                let borrow = cell.borrow();
                let ui = borrow.as_ref()?;
                let address = CefString::from(&ui.address.text()).to_string();
                let space = ui.active_space_ref().map(|s| {
                    serde_json::json!({
                        "id": s.id,
                        "name": s.name,
                        "tabs": s.tabs.len(),
                        "incognito": s.incognito,
                    })
                });
                Some(serde_json::json!({
                    "ok": true,
                    "address": address,
                    "space": space,
                    "shown": ui.shown_tab,
                    "panelOpen": ui.panel_open,
                    // 0.7.44: overview state + native window handles for the close-semantics
                    // regression (debug-only endpoint, `RMB_DEBUG_UI=1`).
                    "overviewOpen": ui.overview_open,
                    "overviewNotice": overview_notice(),
                    "windows": dev_windows_json(),
                }))
            });
            let payload = payload
                .map(|v| v.to_string())
                .unwrap_or_else(|| "{\"ok\":false}".to_string());
            if let Some(tx) = &self.reply {
                let _ = tx.send(payload);
            }
        }
    }
}

// AI task Space (ego-style TaskSpace) operations requested over `/control/space`.
// Runs on the UI thread and answers through `reply` so the HTTP caller gets the new id/name.
wrap_task! {
    struct RmbAiSpaceTask {
        op: String,
        id: u64,
        name: String,
        reply: Option<std::sync::mpsc::SyncSender<String>>,
    }
    impl Task {
        fn execute(&self) {
            let payload = match self.op.as_str() {
                "rename" => match rename_space_now(self.id, &self.name) {
                    Some(title) => {
                        serde_json::json!({ "ok": true, "id": self.id, "name": title })
                    }
                    None => serde_json::json!({
                        "ok": false,
                        "error": "space not found or empty name"
                    }),
                },
                "use" => {
                    let (exists, is_agent) = UI.with(|cell| {
                        cell.borrow()
                            .as_ref()
                            .map(|ui| {
                                ui.space_index_of(self.id)
                                    .map(|i| (true, ui.spaces[i].origin == "agent"))
                                    .unwrap_or((false, false))
                            })
                            .unwrap_or((false, false))
                    });
                    if !exists {
                        serde_json::json!({ "ok": false, "id": self.id })
                    } else if is_agent && !settings_now().agent_popout {
                        // 0.7.39: toolbar AI pop-out toggle is OFF — the Agent may not pop its
                        // task window out via op=use; everything stays silent in its Space.
                        dbg_ui!("[rmb-space] op=use silent (agent_popout off) id={}", self.id);
                        serde_json::json!({ "ok": true, "id": self.id, "silent": true })
                    } else {
                        switch_space_now(self.id);
                        serde_json::json!({ "ok": true, "id": self.id })
                    }
                }
                // finish({keep}) left this Space to the user: flip ownership so the overview
                // marks it 「AI 留下」 and persist it in spaces.json.
                "keep" => {
                    let updated = UI.with(|cell| {
                        let mut borrow = cell.borrow_mut();
                        let ui = borrow.as_mut()?;
                        let idx = ui.space_index_of(self.id)?;
                        let info = {
                            let s = ui.spaces.get_mut(idx)?;
                            s.ownership = "agentDelegatedToUser".to_string();
                            (s.name.clone(), s.origin.clone(), s.ownership.clone())
                        };
                        save_spaces(ui);
                        Some(info)
                    });
                    match updated {
                        Some((name, origin, ownership)) => serde_json::json!({
                            "ok": true,
                            "id": self.id,
                            "name": name,
                            "origin": origin,
                            "ownership": ownership,
                        }),
                        None => serde_json::json!({ "ok": false, "error": "space not found" }),
                    }
                }
                // Finish helper (ego-style finish({keep: []})): close whatever is left in this
                // AI task Space and drop it from the strip; never removes the last Space.
                "close" => {
                    let closed = close_space_now(self.id);
                    serde_json::json!({ "ok": closed, "id": self.id, "closed": closed })
                }
                _ => match create_ai_space_now(&self.name) {
                    Some((id, title)) => {
                        serde_json::json!({ "ok": true, "id": id, "name": title })
                    }
                    None => serde_json::json!({ "ok": false, "error": "browser UI not ready" }),
                },
            };
            // Keep Agent windows / ownership bars in step with renames, keeps and closes.
            apply_control_ui();
            if let Some(tx) = &self.reply {
                let _ = tx.send(payload.to_string());
            }
        }
    }
}

/// Ask an already-running instance with the same profile to open `url`; true when accepted.
fn forward_open_url(url: &str, data_dir: &std::path::Path) -> bool {
    let port = std::env::var("RMB_CONTROL_PORT")
        .ok()
        .and_then(|v| v.parse::<u16>().ok())
        .unwrap_or(DEFAULT_CONTROL_PORT);
    if port == 0 {
        return false;
    }
    let profile = settings::encode_query(&normalized_dir(data_dir));
    let target = format!(
        "/control/open?url={}&profile={}",
        settings::encode_query(url),
        profile
    );
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(300)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(800)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(800)));
    let req = format!(
        "POST {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let mut buf = [0u8; 256];
    let n = stream.read(&mut buf).unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).starts_with("HTTP/1.1 200")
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

/// Task-bar primary button click (ego-aligned; pure transition in `apply_primary_action`):
///   Busy  → 接管           : user takes manual control (AI calls refused with user_takeover)
///   Taken → 交还给 Agent    : return to Busy **without** clearing the task (bar stays up)
///   NeedsUser → 接管       : user takes control for real (mode 3, `user_takeover` for the AI)
///   Stopped → 恢复 AI      : resume the same task (Busy again) or hide when there was none
///   Completed → no button
fn pill_primary_action() {
    {
        let now = control_now_ms();
        let mut st = control_state().lock().unwrap();
        let busy = control_busy(&st);
        let before = control_mode(&st, busy);
        let after = apply_primary_action(&mut st, busy, now);
        rmb_log!("[rmb-pill] primary mode {before} -> {after}");
    }
    apply_control_ui();
}

/// 「终止任务」: pause/abort the running task (every AI call is refused until 恢复 AI).
/// Deliberately does NOT close tabs, clear the task Space or touch the window — an abort
/// must leave exactly what the user was looking at on screen.
fn pill_stop_action() {
    {
        let now = control_now_ms();
        let mut st = control_state().lock().unwrap();
        tick_completed(&mut st, now);
        if st.last_activity_ms.is_none() && !st.taken_over && !st.task_active && !st.needs_user {
            return;
        }
        st.stopped = true;
        st.taken_over = false;
        st.needs_user = false;
        st.last_activity_ms = None;
        st.pointer = None;
    }
    apply_control_ui();
}

fn pill_action(action: pill::PillAction) {
    match action {
        pill::PillAction::Primary => pill_primary_action(),
        pill::PillAction::Stop => pill_stop_action(),
        pill::PillAction::Dismiss => pill_dismiss_action(),
    }
}

/// 「结束任务」 in the Stopped state: close the task bar and clear the task state. Tabs and
/// the Space stay exactly as they are (that is what 终止任务 promised); this is only the
/// exit for the bar itself.
fn pill_dismiss_action() {
    {
        let now = control_now_ms();
        let mut st = control_state().lock().unwrap();
        tick_completed(&mut st, now);
        if !st.stopped && !st.task_active {
            return;
        }
        st.stopped = false;
        st.taken_over = false;
        st.needs_user = false;
        st.task_active = false;
        st.last_activity_ms = None;
        st.pointer = None;
        st.completed_until_ms = None;
        st.task_title.clear();
    }
    apply_control_ui();
}

/// 0.7.33: called (rate-limited inside the task) from the mouse hook when a click on the
/// locked Agent page was swallowed: flash the hint text on the Agent window's bottom bar so
/// the dead click is never silent. Posts to the UI thread (the hook must not touch views).
pub(crate) fn note_shield_block() {
    let mut task = RmbShieldBlockedTask::new();
    post_task(ThreadId::UI, Some(&mut task));
}

wrap_task! {
    struct RmbShieldBlockedTask {}
    impl Task {
        fn execute(&self) {
            let now = control_now_ms();
            {
                let mut st = control_state().lock().unwrap();
                tick_completed(&mut st, now);
                if st.shield_hint_until_ms.is_some() {
                    // Already flashing: do not extend it on every click of a burst.
                    return;
                }
                if !st.stopped && !st.taken_over && !st.needs_user {
                    st.shield_hint_until_ms = Some(now + SHIELD_HINT_MS);
                } else {
                    return;
                }
            }
            apply_control_ui();
        }
    }
}

// ---------------------------------------------------------------- Agent task window (0.7.28)
//
// Ego-style TaskSpace: every AI task Space owns a dedicated top-level window (page content +
// a persistent bottom ownership bar 「接管 / 交还给 Agent / 恢复 AI / 终止任务」). The user's
// main window and its active Space are never switched, covered or mouse-locked by the AI;
// closing the Agent window (or finishing the task) releases its Space cleanly.

/// 0.7.33: how long the blocked-click hint replaces the Busy status line (~1.6 s) after the
/// mouse shield swallowed a click on the locked page.
const SHIELD_HINT_MS: u64 = 1600;

/// 0.7.34: what the Agent window's native pill task bar shows for a control snapshot
/// (pure; unit-tested on every platform). Returns `(visible, mode, title, status)`:
///
/// | state             | mode      | status            | buttons                          |
/// |-------------------|-----------|-------------------|----------------------------------|
/// | no task / idle    | —         | —                 | hidden                           |
/// | 1 Busy            | Busy      | Agent 正在控制    | [接管][终止任务]                 |
/// | 3 Taken           | Taken     | 你正在控制        | [交还给 Agent][终止任务]         |
/// | 2 Stopped         | Stopped   | 任务已终止        | [恢复 AI][结束任务]              |
/// | 4 Completed       | Completed | 任务已完成        | (none, brief flash)              |
/// | 5 NeedsUser       | NeedsUser | 需要你处理        | [接管][终止任务]                 |
///
/// An empty task title falls back to `pill::TITLE_BUSY`; while the 0.7.33 blocked-click hint
/// is up (`shield_hint`) the Busy status line shows that hint instead (the pill reserves its
/// width, so the bar does not jump).
fn agent_pill_view(snap: &ControlSnap) -> (bool, pill::PillMode, String, String) {
    let mode = agent_mode(snap);
    let active = snap.task_active
        || snap.busy
        || snap.stopped
        || snap.taken_over
        || snap.needs_user
        || snap.completed;
    let visible = active && snap.task_space != 0;
    let title = if snap.title.trim().is_empty() {
        pill::TITLE_BUSY.to_string()
    } else {
        snap.title.clone()
    };
    let pmode = match mode {
        2 => pill::PillMode::Stopped,
        3 => pill::PillMode::Taken,
        4 => pill::PillMode::Completed,
        5 => pill::PillMode::NeedsUser,
        _ => pill::PillMode::Busy,
    };
    let status = match pmode {
        pill::PillMode::Busy => {
            if snap.shield_hint {
                pill::STATUS_SHIELD_HINT
            } else {
                pill::STATUS_BUSY
            }
        }
        pill::PillMode::Taken => pill::STATUS_TAKEN,
        pill::PillMode::Stopped => pill::STATUS_STOPPED,
        pill::PillMode::Completed => pill::STATUS_COMPLETED,
        pill::PillMode::NeedsUser => pill::STATUS_NEEDS_USER,
    };
    (visible, pmode, title, status.to_string())
}

/// 0.7.34: the window aura for a control snapshot (pure; unit-tested on every platform).
/// `None` = no aura: nothing running, or no Agent task Space to draw it around.
fn aura_state(snap: &ControlSnap) -> Option<aura::AuraStyle> {
    let (visible, _, _, _) = agent_pill_view(snap);
    if !visible {
        return None;
    }
    aura::style_for_mode(agent_mode(snap))
}

wrap_window_delegate! {
    struct RmbAgentWindowDelegate {
        space_id: u64,
        root: RefCell<Option<Panel>>,
        // Native HWND of the Agent window (set once created), so the pill + aura can be
        // unbound from it when the window goes away. (No `///` inside wrap_*! structs: the
        // macro does not accept doc comments on fields.)
        hwnd: Cell<isize>,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 1180, height: 860 }
        }
    }
    impl PanelDelegate {}
    impl WindowDelegate {
        fn on_window_created(&self, window: Option<&mut Window>) {
            let Some(window) = window else {
                return;
            };
            crate::apply_window_icon(window);
            if let Some(root) = self.root.borrow().as_ref() {
                let mut v = View::from(root);
                window.add_child_view(Some(&mut v));
            }
            #[cfg(windows)]
            let hwnd = window_handle_id(window);
            #[cfg(windows)]
            self.hwnd.set(hwnd);
            // 0.7.44: intercept the user closing this task window (× / Alt+F4): hide instead
            // of destroying; programmatic closes (Space gone) still go through.
            #[cfg(windows)]
            crate::space_close::win::hook_agent(hwnd, self.space_id);
            #[cfg(windows)]
            let prev_fg = unsafe { GetForegroundWindow() };
            #[cfg(windows)]
            crate::place_agent_window(hwnd);
            // 0.7.37: AI tasks run silently in the background (ego-style) — the Agent window is
            // created hidden and out of the taskbar, so a task never pops a window over the
            // user's work or steals focus. The user can open it any time from the Space list /
            // overview: `focus_agent_window` restores a normal, visible window.
            #[cfg(windows)]
            crate::prepare_hidden_window_style(hwnd);
            window.show();
            #[cfg(windows)]
            crate::hide_main_window_native(hwnd);
            // 0.7.34: the task bar is the native GDI pill again (0.7.24–0.7.27 look), docked
            // bottom-centre of this window as a child; it follows the window's client size.
            #[cfg(windows)]
            crate::pill::init(hwnd, crate::pill_action);
            // Never steal keyboard focus from whatever the user was doing: the Agent window
            // is hidden by default, and even while being created the previous foreground
            // window keeps focus.
            #[cfg(windows)]
            unsafe {
                if !prev_fg.is_null() && prev_fg != hwnd as windows_sys::Win32::Foundation::HWND {
                    windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(prev_fg);
                }
            }
        }
        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            self.root.borrow_mut().take();
            #[cfg(windows)]
            {
                let h = self.hwnd.get();
                crate::space_close::win::unhook(h);
                crate::pill::detach(h);
                crate::aura::detach(h);
                crate::rebind_pill_to_main();
            }
            agent_window_gone(self.space_id);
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

/// Re-sync the Agent windows after CEF reset the view backgrounds. The pill paints itself
/// from `ui_theme` on every paint, so it only needs a repaint (no CEF views involved).
fn restyle_agent_windows() {
    #[cfg(windows)]
    pill::refresh();
    sync_agent_windows();
}

/// After an Agent window is gone the single pill is unbound; re-attach it to the main window
/// (hidden) so `pill::dpi_scale()` keeps reporting the right scale for coordinate mapping.
#[cfg(windows)]
fn rebind_pill_to_main() {
    let main = MAIN_WINDOW_HWND.load(Ordering::Relaxed) as isize;
    if main != 0 && pill::parent_hwnd() == 0 {
        pill::init(main, pill_action);
    }
}

#[cfg(not(windows))]
fn rebind_pill_to_main() {}

/// Cascade a new Agent window off the user's main window (clamped to the screen) so it never
/// lands exactly on top of the main window at (0,0).
#[cfg(windows)]
fn place_agent_window(hwnd: isize) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
    };
    let mut x = 80;
    let mut y = 60;
    let main = MAIN_WINDOW_HWND.load(Ordering::Relaxed) as windows_sys::Win32::Foundation::HWND;
    if !main.is_null() {
        let mut r = RECT::default();
        if unsafe { GetWindowRect(main, &mut r) } != 0 {
            x = r.left + 72;
            y = r.top + 48;
        }
    }
    let w = 1180;
    let h = 860;
    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) };
    if sw > 0 && x + w > sw {
        x = (sw - w).max(0);
    }
    if sh > 0 && y + h > sh {
        y = (sh - h).max(0);
    }
    unsafe {
        SetWindowPos(
            hwnd as windows_sys::Win32::Foundation::HWND,
            std::ptr::null_mut(),
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Build one Agent window for a task Space (idempotent). Returns false when the UI isn't ready
/// or window creation failed. UI thread only.
fn create_agent_window_now(space_id: u64, title: &str) -> bool {
    if AGENT_WINDOWS.with(|cell| cell.borrow().iter().any(|w| w.space_id == space_id)) {
        return true;
    }
    // Top chrome: the same tab strip + toolbar + address bar as a torn-off window, so an Agent
    // task window looks and works like a real browser window (0.7.31).
    let dw_id = NEXT_DW_ID.with(|c| {
        let v = c.get();
        c.set(v + 1);
        v
    });
    let Some(chrome) = build_detached_chrome(dw_id, "", "") else {
        return false;
    };
    let content = chrome.content.clone();
    let content_layout = chrome.content_layout.clone();
    let Some(root) = panel_create(None) else {
        return false;
    };
    root.set_background_color(ui_theme::colors().bg);
    let Some(root_layout) = root.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        cross_axis_alignment: AxisAlignment::STRETCH,
        default_flex: 0,
        ..Default::default()
    })) else {
        return false;
    };
    let mut crv = View::from(&chrome.root);
    root.add_child_view(Some(&mut crv));
    root_layout.set_flex_for_view(Some(&mut crv), 1);

    let mut delegate =
        RmbAgentWindowDelegate::new(space_id, RefCell::new(Some(root.clone())), Cell::new(0));
    let Some(win) = window_create_top_level(Some(&mut delegate)) else {
        return false;
    };
    win.set_title(Some(&CefString::from(title)));
    let profile_dir = UI.with(|c| c.borrow().as_ref().map(|u| u.profile_dir.clone()))
        .unwrap_or_else(|| PathBuf::from("."));
    DETACHED.with(|cell| {
        cell.borrow_mut().push(DetachedWindow {
            dw_id,
            browser_id: -1,
            window: Some(win.clone()),
            view: None,
            tab_panel: chrome.tab_panel.clone(),
            tab_icon: chrome.tab_icon.clone(),
            tab_title: chrome.tab_title.clone(),
            tab_close: chrome.tab_close.clone(),
            address: chrome.address.clone(),
            back: chrome.back.clone(),
            forward: chrome.forward.clone(),
            reload: chrome.reload.clone(),
            title: String::new(),
            url: String::new(),
            profile_dir,
            agent_space: Some(space_id),
        });
    });
    AGENT_WINDOWS.with(|cell| {
        cell.borrow_mut().push(AgentWindowUi {
            space_id,
            window: Some(win),
            root,
            content,
            content_layout,
            shown_tab: None,
            shown_title: title.to_string(),
        });
    });
    dbg_ui!("[rmb-agent] window created space={space_id} title={title}");
    sync_agent_windows();
    true
}

/// `RmbAgentWindowDelegate::on_window_destroyed`: drop the cached View handles and, when the
/// Space still exists (the user closed the AI window itself), finish that task cleanly.
fn agent_window_gone(space_id: u64) {
    #[cfg(windows)]
    {
        bubble::hide_action();
        bubble::hide_hint();
    }
    AGENT_WINDOWS.with(|cell| {
        cell.borrow_mut().retain(|w| w.space_id != space_id);
    });
    DETACHED.with(|cell| {
        cell.borrow_mut().retain(|d| d.agent_space != Some(space_id));
    });
    let mut task = RmbAgentWindowClosedTask::new(space_id);
    post_task(ThreadId::UI, Some(&mut task));
}

wrap_task! {
    struct RmbAgentWindowClosedTask {
        space_id: u64,
    }
    impl Task {
        fn execute(&self) {
            let exists = UI.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map(|ui| ui.space_index_of(self.space_id).is_some())
                    .unwrap_or(false)
            });
            if !exists {
                return;
            }
            // The user closed the Agent window while its task Space still existed: tear the
            // Space down and clear the control state so the next AI task starts cleanly
            // (never leave a stale `stopped` flag that would refuse every later task).
            {
                let mut st = control_state().lock().unwrap();
                if st.task_space == self.space_id {
                    st.stopped = false;
                    st.taken_over = false;
                    st.needs_user = false;
                    st.task_active = false;
                    st.last_activity_ms = None;
                    st.pointer = None;
                    st.completed_until_ms = None;
                    st.task_title.clear();
                }
            }
            close_space_now(self.space_id);
            apply_control_ui();
        }
    }
}

/// True when `space_id` has its own Agent window.
fn agent_window_exists(space_id: u64) -> bool {
    AGENT_WINDOWS.with(|cell| cell.borrow().iter().any(|w| w.space_id == space_id && w.window.as_ref().map(|w| w.is_closed() == 0).unwrap_or(false)))
}

/// 0.7.37: undo `prepare_hidden_window_style` when the user explicitly opens an Agent window
/// from the Space list / overview — it becomes a normal taskbar window again.
#[cfg(windows)]
fn restore_shown_window_style(hwnd: isize) {
    use windows_sys::Win32::Foundation::HWND;
    let h = hwnd as HWND;
    if h.is_null() {
        return;
    }
    unsafe {
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        let app_window = 0x0004_0000isize; // WS_EX_APPWINDOW
        let next = (ex & !(WS_EX_TOOLWINDOW as isize | WS_EX_NOACTIVATE as isize)) | app_window;
        SetWindowLongPtrW(h, GWL_EXSTYLE, next);
    }
}

#[cfg(not(windows))]
fn restore_shown_window_style(_hwnd: isize) {}

/// Bring an Agent window to the foreground (e.g. Space chosen from the user's overview/history).
/// 0.7.37: the window starts hidden (silent background task); this is the user's "open it" path,
/// so it restores the normal window style and shows it.
fn focus_agent_window(space_id: u64) -> bool {
    let hwnd = AGENT_WINDOWS.with(|cell| {
        cell.borrow()
            .iter()
            .find(|w| w.space_id == space_id)
            .and_then(|w| w.window.as_ref())
            .map(|w| window_handle_id(w))
    });
    let Some(hwnd) = hwnd else {
        return false;
    };
    #[cfg(windows)]
    unsafe {
        let h = hwnd as windows_sys::Win32::Foundation::HWND;
        restore_shown_window_style(hwnd);
        if IsIconic(h) != 0 {
            ShowWindow(h, windows_sys::Win32::UI::WindowsAndMessaging::SW_RESTORE);
        } else {
            ShowWindow(h, windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW);
        }
        windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(h);
    }
    true
}

/// 0.7.44: wire the Win32 close hooks to the shell's state (idempotent). Registered once in
/// `main()` before any window exists; the hook itself only posts UI tasks.
#[cfg(windows)]
fn install_space_close_callbacks() {
    space_close::win::set_callbacks(space_close::win::Callbacks {
        agent_space_alive: |id| {
            AGENT_WINDOWS.with(|cell| cell.borrow().iter().any(|w| w.space_id == id))
        },
        main_overview_open: || {
            UI.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map(|ui| ui.overview_open)
                    .unwrap_or(false)
            })
        },
        on_agent_user_close: |id| {
            let mut task = RmbAgentUserCloseTask::new(id);
            post_task(ThreadId::UI, Some(&mut task));
        },
        on_main_back_to_overview: || {
            let mut task = RmbMainBackToOverviewTask::new();
            post_task(ThreadId::UI, Some(&mut task));
        },
    });
}

#[cfg(not(windows))]
fn install_space_close_callbacks() {}

/// 0.7.44: hide an Agent task window without destroying it (user clicked its × / Alt+F4).
/// The window object, its BrowserView and the page stay alive; the main window comes to the
/// front showing 「我的空间」. This is `ShowWindow(SW_HIDE)` only — never `win.close()`, which
/// would take the BrowserView with it.
fn hide_agent_window_to_overview(space_id: u64) {
    #[cfg(windows)]
    {
        let hwnd = AGENT_WINDOWS.with(|cell| {
            cell.borrow()
                .iter()
                .find(|w| w.space_id == space_id)
                .and_then(|w| w.window.as_ref())
                .map(|w| window_handle_id(w))
                .unwrap_or(0)
        });
        if hwnd != 0 {
            unsafe {
                let h = hwnd as windows_sys::Win32::Foundation::HWND;
                prepare_hidden_window_style(hwnd);
                ShowWindow(h, SW_HIDE);
            }
            bubble::hide_action();
            bubble::hide_hint();
            aura::hide();
        }
    }
    dbg_ui!("[rmb-space] user closed agent window space={space_id}: hidden, back to overview");
    show_main_overview();
}

/// 0.7.44: bring the main window back to the Space overview (used when a user close of an
/// Agent task window or of the main window in a Space view means "leave this view").
fn show_main_overview() {
    #[cfg(windows)]
    if let Some(h) = main_window_hwnd() {
        unsafe {
            restore_shown_window_style(h as isize);
            if IsIconic(h) != 0 {
                ShowWindow(h, SW_RESTORE);
            } else if IsWindowVisible(h) == 0 {
                ShowWindow(h, windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOW);
            }
            windows_sys::Win32::UI::WindowsAndMessaging::SetForegroundWindow(h);
        }
    }
    set_space_overview(true);
}

wrap_task! {
    struct RmbAgentUserCloseTask {
        space_id: u64,
    }
    impl Task {
        fn execute(&self) {
            hide_agent_window_to_overview(self.space_id);
        }
    }
}

wrap_task! {
    struct RmbMainBackToOverviewTask {}
    impl Task {
        fn execute(&self) {
            dbg_ui!("[rmb-window] user closed main window in a Space view: back to overview");
            show_main_overview();
        }
    }
}

/// Ensure the Agent window for `space_id` exists (creates it for an origin=agent Space).
fn ensure_agent_window_for(space_id: u64) -> bool {
    if agent_window_exists(space_id) {
        return true;
    }
    let info = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let idx = ui.space_index_of(space_id)?;
        Some((ui.spaces[idx].name.clone(), ui.spaces[idx].origin.clone()))
    });
    let Some((name, origin)) = info else {
        return false;
    };
    if origin != "agent" {
        return false;
    }
    create_agent_window_now(space_id, &name)
}

/// Attach the active tab's BrowserView to an Agent window's content host. UI thread only.
fn show_tab_in_agent_window(space_id: u64, tab_id: Option<u64>) {
    let found = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let idx = ui.space_index_of(space_id)?;
        let space = ui.spaces.get(idx)?;
        let prev = AGENT_WINDOWS.with(|c| {
            c.borrow()
                .iter()
                .find(|w| w.space_id == space_id)
                .and_then(|w| w.shown_tab)
        });
        let prev_view = prev.and_then(|pid| {
            ui.spaces
                .iter()
                .flat_map(|s| s.tabs.iter())
                .find(|t| t.id == pid)
                .map(|t| t.browser_view.clone())
        });
        let new_view = tab_id.and_then(|id| {
            space
                .tabs
                .iter()
                .find(|t| t.id == id)
                .map(|t| (t.id, t.browser_view.clone(), t.zoom))
        });
        Some((prev, prev_view, new_view))
    });
    let Some((prev, prev_view, new_view)) = found else {
        return;
    };
    AGENT_WINDOWS.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(w) = guard.iter_mut().find(|w| w.space_id == space_id) else {
            return;
        };
        if let Some(pv) = prev_view.as_ref() {
            let new_id = new_view.as_ref().map(|(id, _, _)| *id);
            if prev != new_id {
                let mut v = View::from(pv);
                w.content.remove_child_view(Some(&mut v));
            }
        }
        match new_view.as_ref() {
            Some((id, view, zoom)) => {
                let newly = w.shown_tab != Some(*id);
                // Publish the shown id BEFORE attaching: `add_child_view` can fire
                // `on_browser_created` synchronously, which consults `shown_tab`.
                w.shown_tab = Some(*id);
                if newly {
                    let mut v = View::from(view);
                    w.content.add_child_view(Some(&mut v));
                    w.content_layout.set_flex_for_view(Some(&mut v), 1);
                }
                if let Some(host) = view.browser().and_then(|b| b.host()) {
                    if (host.zoom_level() - *zoom).abs() > 0.001 {
                        host.set_zoom_level(*zoom);
                    }
                }
                if view.browser().is_some() {
                    View::from(view).request_focus();
                }
            }
            None => {
                w.shown_tab = None;
            }
        }
        View::from(&w.content).invalidate_layout();
    });
    if let Some(tid) = tab_id {
        agent_chrome_sync(space_id, tid);
    }
    dbg_ui!("[rmb-agent] shown tab={tab_id:?} space={space_id}");
}

/// Register a BrowserView as a tab in `space_id` (an Agent Space) without touching the main
/// window's tab bar / active Space, then show it in that Space's Agent window.
fn register_agent_tab(space_id: u64, browser_view: BrowserView, url: &str) -> Option<u64> {
    let (id, incognito, title) = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        let idx = ui.space_index_of(space_id)?;
        ui.next_tab_id += 1;
        let id = ui.next_tab_id;
        let incognito = ui.spaces[idx].incognito;
        Some((id, incognito, title_from_url(url)))
    })?;
    let browser_id = browser_view.browser().map(|b| b.identifier());
    let initial_title = tab_label(&title, false);
    let (tab_panel, icon_button, title_button, audio_button, close_button) =
        make_tab_widgets(id, &initial_title, false)?;
    let entry = TabEntry {
        id,
        browser_view,
        browser_id,
        tab_panel,
        icon_button,
        title_button,
        audio_button,
        close_button,
        title,
        url: url.to_string(),
        incognito,
        zoom: 0.0,
        pinned: false,
        audible: false,
        muted: false,
    };
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        let idx = ui.space_index_of(space_id)?;
        let space = &mut ui.spaces[idx];
        space.tabs.push(entry);
        space.active_id = Some(id);
        Some(())
    })?;
    dbg_ui!("[rmb-agent] tab id={id} added space={space_id} browser={browser_id:?} url={url}");
    show_tab_in_agent_window(space_id, Some(id));
    favicon::apply_cached_to_tab(id);
    session_save();
    Some(id)
}

wrap_task! {
    struct RmbRetryAgentTabTask {
        space_id: u64,
        url: String,
        attempts: u32,
    }
    impl Task {
        fn execute(&self) {
            open_new_tab_in_agent_space(self.space_id, &self.url, self.attempts + 1);
        }
    }
}

fn open_new_tab_in_agent_space(space_id: u64, url: &str, attempts: u32) -> Option<u64> {
    if !ensure_agent_window_for(space_id) {
        return None;
    }
    let context = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let idx = ui.space_index_of(space_id)?;
        let space = ui.spaces.get(idx)?;
        if space.incognito {
            space.incognito_ctx.clone().or_else(create_incognito_context)
        } else {
            space.context.clone()
        }
    });
    let load_url = ntp::resolve_nav_url(url);
    match create_browser_view(&load_url, context.as_ref()) {
        Some(browser_view) => register_agent_tab(space_id, browser_view, url),
        None => {
            dbg_ui!(
                "[rmb-agent] browser not ready (attempt {attempts}) space={space_id} url={url}; retrying"
            );
            if attempts < 100 {
                let mut retry = RmbRetryAgentTabTask::new(space_id, url.to_string(), attempts);
                match task_runner_get_for_thread(ThreadId::UI) {
                    Some(runner) => {
                        runner.post_delayed_task(Some(&mut retry), 100);
                    }
                    None => {
                        post_task(ThreadId::UI, Some(&mut retry));
                    }
                }
            }
            None
        }
    }
}

/// Switch the shown tab inside an Agent Space (its own window). UI thread only.
fn activate_agent_tab(space_id: u64, tab_id: u64) {
    let ok = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return false;
        };
        let Some(idx) = ui.space_index_of(space_id) else {
            return false;
        };
        let space = &mut ui.spaces[idx];
        if !space.tabs.iter().any(|t| t.id == tab_id) {
            return false;
        }
        space.active_id = Some(tab_id);
        true
    });
    if ok {
        show_tab_in_agent_window(space_id, Some(tab_id));
    }
}

/// Drive the Agent task window's native pill task bar from the current control state
/// (persistent while the task Space is AI-owned — not tied to individual MCP calls), and
/// keep the Space name in the window title. UI thread only.
fn sync_agent_windows() {
    let snap = control_snapshot();
    let (want_visible, mode, title, status) = agent_pill_view(&snap);
    // The pill is one native child window: bind it to the task Space's Agent window (the
    // window may have been recreated, so the binding is re-checked on every sync).
    let mut visible = false;
    AGENT_WINDOWS.with(|cell| {
        let mut guard = cell.borrow_mut();
        for w in guard.iter_mut() {
            let info = UI.with(|u| {
                let borrow = u.borrow();
                let ui = borrow.as_ref()?;
                let idx = ui.space_index_of(w.space_id)?;
                let s = &ui.spaces[idx];
                Some((s.name.clone(), s.ownership == "agent"))
            });
            let (name, agent_owned) = match info {
                Some(v) => v,
                None => continue,
            };
            if w.shown_title != name {
                w.shown_title = name.clone();
                if let Some(win) = w.window.as_ref() {
                    win.set_title(Some(&CefString::from(name.as_str())));
                }
            }
            if w.space_id == snap.task_space && agent_owned {
                visible = want_visible;
                #[cfg(windows)]
                if let Some(win) = w.window.as_ref() {
                    let hwnd = window_handle_id(win);
                    if hwnd != 0 && win.is_closed() == 0 && pill::parent_hwnd() != hwnd {
                        pill::init(hwnd, pill_action);
                    }
                }
            }
        }
    });
    pill::update(visible, mode, &title, &status);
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

/// Stamp the same bundled exe icon (rmb.rc resource 1) onto a secondary CEF window.
/// Only the main window went through `init_control_ui` before, so Vault / backup / settings /
/// downloads / history / bookmarks / dialogs / popup windows showed CEF's default blue icon.
#[cfg(windows)]
pub(crate) fn apply_window_icon(window: &Window) {
    apply_exe_icon(window_handle_id(window));
}

#[cfg(not(windows))]
pub(crate) fn apply_window_icon(_window: &Window) {}

/// Create the pill as a native child window over the page content. UI thread only.
fn init_control_ui(window: &mut Window) -> Option<()> {
    let hwnd = window_handle_id(window);
    MAIN_WINDOW_HWND.store(hwnd, Ordering::Relaxed);
    // 0.7.44: a user close (Alt+F4 / WM_CLOSE / the custom ×) in a Space view goes back to
    // the overview; only closing from the overview really quits.
    #[cfg(windows)]
    crate::space_close::win::hook_main(hwnd);
    apply_exe_icon(hwnd);
    pill::init(hwnd, pill_action);
    bubble::init(hwnd);
    Some(())
}

/// 0.7.33: physical-pixel screen rect of the page content view of the Agent window for
/// `space_id`, plus that window's top-level HWND. Recomputed live from the CEF view layout
/// and the Win32 client geometry on every sync, so moving / resizing / maximizing the window
/// or a DPI change never leaves the input shield stale. The bottom ownership bar and the
/// top chrome (tab strip / toolbar / address bar) sit outside `content`. UI thread only.
#[cfg(windows)]
fn agent_shield_target(space_id: u64) -> Option<((i32, i32, i32, i32), isize)> {
    AGENT_WINDOWS.with(|cell| {
        let guard = cell.borrow();
        let w = guard.iter().find(|w| w.space_id == space_id)?;
        let win = w.window.as_ref()?;
        if win.is_closed() != 0 {
            return None;
        }
        let hwnd = window_handle_id(win);
        if hwnd == 0 {
            return None;
        }
        let hwnd_w = hwnd as windows_sys::Win32::Foundation::HWND;
        // 0.7.37: a hidden (silent background) Agent window has no on-screen page area — never
        // arm the mouse/keyboard shields or the aura against an invisible window.
        unsafe {
            if IsWindowVisible(hwnd_w) == 0 || IsIconic(hwnd_w) != 0 {
                return None;
            }
        }
        let mut origin = POINT::default();
        let mut rc = RECT::default();
        unsafe {
            if ClientToScreen(hwnd_w, &mut origin) == 0 || GetClientRect(hwnd_w, &mut rc) == 0 {
                return None;
            }
        }
        let cw = rc.right - rc.left;
        if cw <= 0 {
            return None;
        }
        let root_b = View::from(&w.root).bounds_in_screen();
        let ct = View::from(&w.content).bounds_in_screen();
        if root_b.width <= 0 || ct.width <= 0 || ct.height <= 0 {
            return None;
        }
        // CEF logical space -> physical pixels measured live from the root view's width ratio
        // (same technique as `map_screen_point_to_cef`, so a DPI change cannot misplace it).
        let scale = cw as f32 / root_b.width as f32;
        let x = origin.x + ((ct.x - root_b.x) as f32 * scale).round() as i32;
        let y = origin.y + ((ct.y - root_b.y) as f32 * scale).round() as i32;
        let pw = (ct.width as f32 * scale).round() as i32;
        let ph = (ct.height as f32 * scale).round() as i32;
        if pw <= 0 || ph <= 0 {
            return None;
        }
        Some(((x, y, pw, ph), hwnd))
    })
}

/// Physical screen rect of the window the shield is armed on (poller change detection only).
#[cfg(windows)]
fn shield_target_window_rect() -> (i32, i32, i32, i32) {
    let h = SHIELD_TARGET_HWND.load(Ordering::Relaxed);
    if h == 0 {
        return (0, 0, 0, 0);
    }
    let mut r = RECT::default();
    if unsafe { GetWindowRect(h as windows_sys::Win32::Foundation::HWND, &mut r) } != 0 {
        (r.left, r.top, r.right, r.bottom)
    } else {
        (0, 0, 0, 0)
    }
}

#[cfg(not(windows))]
fn shield_target_window_rect() -> (i32, i32, i32, i32) {
    (0, 0, 0, 0)
}

/// Sync the Agent window pill + aura + input shield + Space icon with the control state.
/// UI thread only.
fn apply_control_ui() {
    let snap = control_snapshot();
    // 0.7.34: the task bar is the native pill on the Agent task window (driven inside
    // `sync_agent_windows`); the user's main window never shows one.
    // 0.7.33: the mouse shield guards ONLY the Agent task window's page content area while
    // the AI owns input (mode 1 Busy). The main window, the task bar, the tab strip and
    // the address bar are never blocked; mode 2/3/4/5 and "no Agent window" disarm it.
    // 0.7.36: the character lock (WM_CHAR / IME / paste, `char_lock`) arms on exactly the
    // same target so "locked" has a single source of truth.
    #[cfg(windows)]
    {
        let target = if agent_owns_input(&snap) {
            agent_shield_target(snap.task_space)
        } else {
            None
        };
        match target {
            Some((rect, hwnd)) => {
                SHIELD_TARGET_HWND.store(hwnd, Ordering::Relaxed);
                shield::update(true, Some(rect), Some(hwnd));
                // 0.7.36: the character lock (WM_CHAR / IME / paste) arms with the same
                // conditions as the mouse shield, on the same page rect.
                char_lock::sync(true, Some((rect, hwnd)));
            }
            None => {
                SHIELD_TARGET_HWND.store(0, Ordering::Relaxed);
                shield::update(false, None, None);
                char_lock::sync(false, None);
            }
        }
    }
    sync_agent_windows();
    // The pill must stay above CEF's render widget (which Chromium re-raises on navigation
    // and after the shield was armed), so bring it back to the top of the sibling order.
    #[cfg(windows)]
    pill::raise();
    // 0.7.34: the ego-style window aura — same visibility as the pill, colour/animation from
    // the control state; hidden whenever there is no Agent task window to wrap.
    #[cfg(windows)]
    {
        let style = aura_state(&snap);
        let target = if style.is_some() {
            agent_shield_target(snap.task_space)
        } else {
            None
        };
        match (style, target) {
            (Some(style), Some((rect, hwnd))) => aura::sync(hwnd, rect, style),
            _ => aura::hide(),
        }
    }
    if !(snap.busy
        || snap.taken_over
        || snap.stopped
        || snap.task_active
        || snap.completed
        || snap.needs_user)
    {
        bubble::hide();
        #[cfg(windows)]
        bubble::hide_action();
    }
    // The ▦ Space button mirrors the AI state (blue pulse / grey / red / green).
    UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            update_space_button(ui);
        }
    });
}

/// Place the action bubble next to the target element (viewport CSS px) inside the page view.
fn show_pointer_bubble(vx: f64, vy: f64, label: &str) {
    // 0.7.28–0.7.33: AI pages live in their own Agent window, so the main-window child bubble
    // could not follow them and the caption was skipped there. 0.7.34 draws it with the
    // top-level click-through popup instead (same look as the main-window bubble).
    let task_space = control_state().lock().unwrap().task_space;
    if task_space != 0 && agent_window_exists(task_space) {
        #[cfg(windows)]
        show_agent_pointer_bubble(task_space, vx, vy, label);
        return;
    }
    let geo = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let tab = ui.active_tab()?;
        let win = tab.browser_view.window()?;
        let b = View::from(&tab.browser_view).bounds_in_screen();
        let c = win.client_area_bounds_in_screen();
        Some((b.x - c.x, b.y - c.y, b.width, b.height))
    });
    let Some((ox, oy, pw, ph)) = geo else {
        return;
    };
    if pw <= 0 || ph <= 0 {
        return;
    }
    let (bw, bh) = bubble::measure(label);
    let mut x = ox + vx.round() as i32 + 16;
    let mut y = oy + vy.round() as i32 + 20;
    let max_x = ox + pw - bw - 6;
    let max_y = oy + ph - bh - 6;
    if x > max_x {
        x = max_x;
    }
    if y > max_y {
        y = max_y;
    }
    if x < ox + 6 {
        x = ox + 6;
    }
    if y < oy + 6 {
        y = oy + 6;
    }
    dbg_ui!("[rmb-pointer] bubble at x={x} y={y} label={label} page=({ox},{oy} {pw}x{ph}) v=({vx},{vy})");
    bubble::show(x, y, label);
}

/// 0.7.34: the AI action bubble over the Agent task window — the same white caption as on
/// the user's page, drawn with the top-level click-through popup (`bubble::show_action`) at
/// the AI pointer's screen position. `(vx, vy)` is the viewport CSS px from `/control/pointer`;
/// the page content rect comes from the Agent window's live CEF layout (physical screen px),
/// so moving / resizing / DPI changes keep it glued to the page. A minimised or hidden Agent
/// window simply shows nothing.
#[cfg(windows)]
fn show_agent_pointer_bubble(space_id: u64, vx: f64, vy: f64, label: &str) {
    let Some((rect, hwnd)) = agent_shield_target(space_id) else {
        return;
    };
    let h = hwnd as windows_sys::Win32::Foundation::HWND;
    unsafe {
        if IsIconic(h) != 0 || IsWindowVisible(h) == 0 {
            return;
        }
    }
    let mut dpi = unsafe { GetDpiForWindow(h) };
    if dpi == 0 {
        dpi = 96;
    }
    let scale = dpi as f32 / 96.0;
    let (px, py, pw, ph) = rect;
    let (bw, bh) = bubble::measure_px(label);
    let mut x = px + (vx as f32 * scale).round() as i32 + 16;
    let mut y = py + (vy as f32 * scale).round() as i32 + 20;
    if x > px + pw - bw - 6 {
        x = px + pw - bw - 6;
    }
    if y > py + ph - bh - 6 {
        y = py + ph - bh - 6;
    }
    if x < px + 6 {
        x = px + 6;
    }
    if y < py + 6 {
        y = py + 6;
    }
    dbg_ui!("[rmb-pointer] agent bubble at x={x} y={y} label={label} page=({px},{py} {pw}x{ph}) v=({vx},{vy})");
    bubble::show_action(x, y, label, Some(rect));
}

wrap_task! {
    struct RmbPointerTask {
        seq: u64,
        x: f64,
        y: f64,
        label: String,
    }
    impl Task {
        fn execute(&self) {
            let alive = {
                let st = control_state().lock().unwrap();
                !st.stopped && !st.taken_over && st.pointer.as_ref().map(|p| p.seq) == Some(self.seq)
            };
            if !alive {
                return;
            }
            show_pointer_bubble(self.x, self.y, &self.label);
            let seq = self.seq;
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(POINTER_BUBBLE_MS));
                let mut task = RmbPointerHideTask::new(seq);
                post_task(ThreadId::UI, Some(&mut task));
            });
        }
    }
}

wrap_task! {
    struct RmbPointerHideTask {
        seq: u64,
    }
    impl Task {
        fn execute(&self) {
            let hide = {
                let mut st = control_state().lock().unwrap();
                let cur = st.pointer.as_ref().map(|p| p.seq);
                if cur == Some(self.seq) {
                    st.pointer = None;
                    true
                } else {
                    // A newer pointer request replaced ours: keep the bubble for that one.
                    cur.is_none() || st.stopped || st.taken_over
                }
            };
            if hide {
                bubble::hide();
                #[cfg(windows)]
                bubble::hide_action();
            }
        }
    }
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
        let mut last: Option<(ControlSnap, i32, i32, bool, u64, (i32, i32, i32, i32))> = None;
        loop {
            std::thread::sleep(Duration::from_millis(200));
            let snap = control_snapshot();
            let (cw, ch) = pill::client_size().unwrap_or((0, 0));
            // CEF's render widget may be raised above our child windows again (e.g. on
            // navigation); re-run the sync so the task bar + shield climb back to the top.
            let covered = pill::covered_by_sibling();
            // 0.7.33: the locked Agent window's physical rect is part of the change key so a
            // move / resize / maximize / DPI change refreshes the shield rect within a tick.
            let agent_rect = shield_target_window_rect();
            // While a task is live, flip the pulse tick every ~320ms so the ▦ Space icon
            // animates even though the control state itself did not change.
            let live = snap.stopped || snap.taken_over || snap.busy || snap.task_active || snap.completed;
            let tick = if live { (control_now_ms() / 320) % 2 } else { 0 };
            let cur = (snap, cw, ch, covered, tick, agent_rect);
            if last.as_ref() != Some(&cur) {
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
        settings::search_url(&settings_now().search_engine, s)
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
    if s == "about:blank" || ntp::is_newtab_url(s) {
        ""
    } else {
        s
    }
}

fn title_from_url(url: &str) -> String {
    let s = url.trim();
    if ntp::is_newtab_url(s) {
        return "新标签页".to_string();
    }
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

/// Short title shown on a tab chip; pinned tabs get a 📌 prefix and a tighter width.
fn tab_label(title: &str, pinned: bool) -> String {
    if pinned {
        format!("📌 {}", truncate_label(title, 11))
    } else {
        truncate_label(title, 22)
    }
}

fn arg_value(cmd_line: &CommandLine, name: &str) -> String {
    let key = CefString::from(name);
    CefString::from(&cmd_line.switch_value(Some(&key))).to_string()
}

/// Does this command-line argument look like a URL to open (default-browser handoff)?
fn is_launch_url(s: &str) -> bool {
    let s = s.trim().trim_matches('"');
    if s.is_empty() || s.starts_with('-') {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
        || lower.starts_with("ftp://")
        || lower.starts_with("about:")
}

/// URL passed on the command line: `--url=…`, `<exe> --single-argument <url>` (registered
/// ProgID command), or a bare positional URL (`rmb-shell.exe "https://…"`).
fn startup_url_from(cmd_line: &CommandLine) -> String {
    let u = arg_value(cmd_line, "url");
    if !u.is_empty() {
        return u;
    }
    let sa = CefString::from("single-argument");
    if cmd_line.has_switch(Some(&sa)) != 0 {
        let v = arg_value(cmd_line, "single-argument").trim().trim_matches('"').to_string();
        if is_launch_url(&v) {
            return v;
        }
    }
    let mut list = CefStringList::new();
    cmd_line.arguments(Some(&mut list));
    for a in list {
        let a = a.trim().trim_matches('"').to_string();
        if is_launch_url(&a) {
            return a;
        }
    }
    String::new()
}

thread_local! {
    /// Last colour painted on the ▦ Space button (skip redundant CEF image uploads).
    static SPACE_ICON_KEY: Cell<u32> = const { Cell::new(u32::MAX) };
    /// Last "需要你处理" dot state painted on the ▦ Space button (0.7.32).
    static SPACE_DOT_KEY: Cell<bool> = const { Cell::new(false) };
}

/// Refresh the Space overview button (ego-style 2×2 grid glyph at the right of the tab bar).
/// Doubles as the AI activity light: blue pulsing while the AI drives (the poller re-posts
/// every ~320ms so the phase flips), grey when the user took over, red when the task was
/// stopped, green on the "任务已完成" flash.
fn update_space_button(ui: &UiHandles) {
    let snap = control_snapshot();
    let color = if snap.stopped {
        ICON_RED_SOFT
    } else if snap.needs_user {
        ICON_RED_SOFT
    } else if snap.taken_over {
        ICON_GRAY
    } else if snap.task_active || snap.busy {
        if (control_now_ms() / 320) % 2 == 0 { ICON_BLUE } else { ICON_BLUE_SOFT }
    } else if snap.completed {
        ICON_GREEN_SOFT
    } else {
        ICON_GRAY
    };
    let key = color ^ if ui_theme::is_dark() { 0x8000_0000 } else { 0 };
    let changed = SPACE_ICON_KEY.with(|c| {
        if c.get() == key {
            false
        } else {
            c.set(key);
            true
        }
    });
    if changed {
        set_icon_states(&ui.space_button, 0xE8A9, color, color, color, 16);
    }
    // 0.7.32: a red dot (●) on the ▦ Space button while the Agent needs the user (handoff).
    let dot = snap.needs_user;
    let dot_changed = SPACE_DOT_KEY.with(|c| {
        if c.get() == dot {
            false
        } else {
            c.set(dot);
            true
        }
    });
    if dot_changed {
        ui.space_button.set_text(Some(&CefString::from(if dot { "●" } else { "" })));
        for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
            ui.space_button.set_text_color(state, if dot { ICON_RED_SOFT } else { ICON_GRAY });
        }
    }
    // No native tooltip here: hovering the ▦ button shows the rich Space preview card instead.
    ui.space_button.set_tooltip_text(None);
}

/// Refresh the AI task pop-out toggle (0.7.39): blue sparkle = `/control/space?op=use` may
/// pop the Agent window out; grey = silent (op=use never shows it, tasks stay in their Space).
fn update_agent_popout_button(ui: &UiHandles) {
    let on = settings_now().agent_popout;
    if on {
        set_icon_states(&ui.agent_popout_button, 0xE8A7, ICON_BLUE, ICON_BLUE, ICON_BLUE, 16);
    } else {
        set_icon_states(&ui.agent_popout_button, 0xE8A7, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
    }
    ui.agent_popout_button.set_tooltip_text(Some(&CefString::from(if on {
        "AI任务弹出"
    } else {
        "AI任务隐藏"
    })));
}

/// Refresh the bookmarks-bar toggle (`藏` while the bar is visible, `显` while hidden).
fn update_hide_bm_button(ui: &UiHandles) {
    let shown = settings_now().bookmarks_bar;
    // 精工图标代替「藏 / 显」文字：显示中 = 划线眼（点一下隐藏）；已隐藏 = 眼睛（点一下显示）
    let glyph = if shown { 0xED1Au32 } else { 0xE7B3u32 };
    set_icon_states(&ui.hide_bm_button, glyph, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
    ui.hide_bm_button.set_tooltip_text(Some(&CefString::from(
        if shown {
            "隐藏收藏栏"
        } else {
            "显示收藏栏"
        },
    )));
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
    // Ego-style outline icons: chevron down / chevron up / close (white on purple).
    let (glyph, color) = match visual {
        2 => (0xE8BBu32, ICON_WHITE),
        1 => (0xE70Eu32, ICON_DARK),
        _ => (0xE70Du32, ICON_GRAY),
    };
    // Keep the hover hints short so the system tooltip cannot sprawl across the toolbar /
    // address bar; while the panel is open the button carries no tooltip at all (the open
    // panel and the placeholder already explain the state).
    let tip: Option<&str> = match visual {
        2 => Some("无痕浏览中：不记录历史，退出后清除登录与缓存"),
        1 => None,
        _ => Some("历史记录与空间面板（Ctrl+Shift+A）；再点一下切到无痕浏览"),
    };
    set_icon(&ui.mode_button, glyph, color, 16);
    ui.mode_button
        .set_tooltip_text(tip.map(CefString::from).as_ref());
    let placeholder = if incognito {
        "无痕浏览：不记录历史，退出后清除登录与缓存"
    } else {
        "搜索或输入网址"
    };
    ui.address
        .set_placeholder_text(Some(&CefString::from(placeholder)));
    refresh_hover_now();
}

fn update_tab_styles(ui: &UiHandles) {
    update_space_button(ui);
    update_mode_button(ui);
    update_hide_bm_button(ui);
    update_agent_popout_button(ui);
    for (si, space) in ui.spaces.iter().enumerate() {
        if si != ui.active_space {
            continue;
        }
        for t in &space.tabs {
            let active = space.active_id == Some(t.id);
            let tab_bg = if active {
                ui_theme::colors().tab_active
            } else {
                ui_theme::colors().tab_inactive
            };
            t.tab_panel.set_background_color(tab_bg);
            t.icon_button.set_background_color(tab_bg);
            t.title_button.set_background_color(tab_bg);
            t.audio_button.set_background_color(tab_bg);
            t.close_button.set_background_color(tab_bg);
            View::from(&t.tab_panel).invalidate_layout();
            View::from(&t.icon_button).invalidate_layout();
            View::from(&t.title_button).invalidate_layout();
            View::from(&t.audio_button).invalidate_layout();
            View::from(&t.close_button).invalidate_layout();
            let color = if active {
                ui_theme::colors().text_active
            } else {
                ui_theme::colors().text_inactive
            };
            for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
                t.title_button.set_text_color(state, color);
            }
            let close_icon = if active { ICON_DARK } else { ICON_GRAY };
            set_icon_states(&t.close_button, 0xE8BB, close_icon, ICON_DARK, ICON_DARK, 14);
            // Keep the tab pill's hover base colour in sync with the active state.
            HOVER_FIXED.with(|cell| {
                for h in cell.borrow_mut().iter_mut() {
                    if h.tab == t.id {
                        h.normal = tab_bg;
                        h.state = 0;
                    }
                }
            });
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

thread_local! {
    /// Title width (px) chosen per tab by `layout_tab_bar`. Empty -> default 160.
    static TAB_TITLE_W: RefCell<std::collections::HashMap<u64, i32>> =
        RefCell::new(std::collections::HashMap::new());
    /// Animated left edge (bar-local px) of each tab panel while tabs glide to a new slot.
    static TAB_ANIM_X: RefCell<std::collections::HashMap<u64, f32>> =
        RefCell::new(std::collections::HashMap::new());
    /// One animation tick task is in flight while true.
    static TAB_ANIM_SCHEDULED: Cell<bool> = const { Cell::new(false) };
    /// Last hand-computed bounds (child index, rect) of every tab-bar child. CEF gives a
    /// delegate panel a default FillLayout that resets all children to the panel rect on
    /// every layout pass, so `RmbTabBarPanel::on_layout_changed` re-applies this cache.
    static TAB_BOUNDS: RefCell<Vec<(i32, Rect)>> = const { RefCell::new(Vec::new()) };
    /// Re-entrancy guard while re-applying `TAB_BOUNDS` from `on_layout_changed`.
    static TAB_BOUNDS_APPLYING: Cell<bool> = const { Cell::new(false) };
    /// Bounds of the chip currently held by a tab drag (follows the cursor): x, y, w, h.
    static DRAG_CHIP_BOUNDS: Cell<Option<(i32, i32, i32, i32)>> = const { Cell::new(None) };
}

/// Height of the tab strip (3 + 32px pill + 3).
const TAB_BAR_H: i32 = 38;
const TAB_PILL_Y: i32 = 3;
/// Fixed part of one tab chip: inner padding 6+6 + favicon slot 20 + close button 24.
const TAB_CHROME_W: i32 = 56;
/// Narrowest a tab title may get before the title is dropped entirely.
const TAB_TITLE_MIN_W: i32 = 0;
const TAB_TITLE_MAX_W: i32 = 160;
/// The flex drag strip between the tab chips and the window buttons still keeps this much room.
const TAB_DRAG_MIN_W: i32 = 100;
/// Width a pinned tab keeps for itself (favicon + pinned chip).
const TAB_PINNED_W: i32 = 148;
/// Gap between two tab-bar children (matches the old BoxLayout spacing of 2).
const TAB_GAP: i32 = 2;

/// Manual geometry of the normal tab bar: fixed chips get explicit bounds and every tab gets
/// its slot. The bar has no BoxLayout so tabs can glide (ease-out) between slots instead of
/// snapping, and the dragged tab can follow the cursor.
struct TabBarGeom {
    /// (child index, x, y, w, h) for every non-tab child, in child order.
    fixed: Vec<(i32, i32, i32, i32, i32)>,
    /// (tab id, x, w) in Space order.
    slots: Vec<(u64, i32, i32)>,
    title_w: i32,
}

fn compute_tab_bar_geom(ui: &UiHandles) -> Option<TabBarGeom> {
    let bar = ui.tab_bar.bounds();
    let bar_w = bar.width;
    let bar_h = if bar.height > 0 { bar.height } else { TAB_BAR_H };
    if bar_w <= 0 {
        return None;
    }
    let tabs: Vec<(u64, bool)> = ui
        .active_space_ref()?
        .tabs
        .iter()
        .map(|t| (t.id, t.pinned))
        .collect();
    let n = tabs.len() as i32;
    if n == 0 {
        return None;
    }
    let count = ui.tab_bar.child_view_count() as i32;
    // Normal bar: [mode][tabs x n][+][tab menu][drag][hide bm][AI popout][Space][-][max][x] => n + 10 views.
    if count != n + 10 {
        return None;
    }
    // 0.7.44: [mode][tabs x n][+][tab menu][drag][hide bm][AI popout][Space][-][max][x]
    // => drag is at n + 3 (it was n + 4, which handed the flex width to the eye chip and made
    // the bookmarks-bar toggle stretch into a long bar across the tab strip).
    let drag_idx = n + 3;
    let mut fixed_pref: Vec<(i32, i32, i32)> = Vec::new(); // (child idx, w, h)
    let mut fixed_w = 0i32;
    for i in 0..count {
        if (1..=n).contains(&i) {
            continue;
        }
        let Some(v) = ui.tab_bar.child_view_at(i) else { continue };
        let ps = v.preferred_size();
        let w = if i == drag_idx { TAB_DRAG_MIN_W } else { ps.width.max(0) };
        let h = if ps.height > 0 { ps.height } else { 28 };
        fixed_pref.push((i, w, h));
        fixed_w += w;
    }
    let gap_total = TAB_GAP * (count - 1);
    let pinned_n = tabs.iter().filter(|(_, p)| *p).count() as i32;
    let flex_n = n - pinned_n;
    let pinned_total = pinned_n * TAB_PINNED_W;
    let avail = bar_w - (fixed_w - TAB_DRAG_MIN_W) - gap_total - pinned_total - TAB_DRAG_MIN_W;
    let per = if flex_n > 0 {
        (avail / flex_n).max(TAB_CHROME_W)
    } else {
        TAB_CHROME_W
    };
    let title_w = if flex_n > 0 {
        (per - TAB_CHROME_W).clamp(TAB_TITLE_MIN_W, TAB_TITLE_MAX_W)
    } else {
        TAB_TITLE_MAX_W
    };
    let flex_tab_w = TAB_CHROME_W + title_w;
    let tabs_total: i32 = tabs
        .iter()
        .map(|(_, p)| if *p { TAB_PINNED_W } else { flex_tab_w })
        .sum();
    let non_drag_fixed: i32 = fixed_pref
        .iter()
        .filter(|(i, ..)| *i != drag_idx)
        .map(|(_, w, _)| *w)
        .sum();
    let drag_w = (bar_w - non_drag_fixed - tabs_total - gap_total).max(TAB_DRAG_MIN_W.min(bar_w));
    // Only give the drag strip exactly what is left (it may exceed the minimum).
    let drag_w = drag_w.max(0);

    let mut fixed = Vec::with_capacity(fixed_pref.len());
    let mut slots = Vec::with_capacity(tabs.len());
    let mut x = 0i32;
    let mut fi = 0usize;
    let mut ti = 0usize;
    for i in 0..count {
        if (1..=n).contains(&i) {
            let w = if tabs[ti].1 { TAB_PINNED_W } else { flex_tab_w };
            slots.push((tabs[ti].0, x, w));
            x += w + TAB_GAP;
            ti += 1;
        } else {
            let (_, fw, fh) = fixed_pref[fi];
            fi += 1;
            let w = if i == drag_idx { drag_w } else { fw };
            let h = fh.min(bar_h).max(1);
            let y = ((bar_h - h) / 2).max(0);
            fixed.push((i, x, y, w, h));
            x += w + TAB_GAP;
        }
    }
    Some(TabBarGeom {
        fixed,
        slots,
        title_w,
    })
}

/// Place the overview-mode tab bar (spacer + title + refresh + update + drag + window buttons).
fn layout_overview_tab_bar(ui: &mut UiHandles) {
    let bar = ui.tab_bar.bounds();
    let bar_w = bar.width;
    let bar_h = if bar.height > 0 { bar.height } else { TAB_BAR_H };
    if bar_w <= 0 {
        return;
    }
    let count = ui.tab_bar.child_view_count() as i32;
    // [spacer][title][refresh][update][drag][Space][-][max][x] => 9 views.
    if count != 9 {
        return;
    }
    let mut widths: Vec<(i32, i32, i32)> = Vec::new();
    let mut fixed_w = 0i32;
    for i in 0..count {
        if i == 0 || i == 4 {
            continue;
        }
        if let Some(v) = ui.tab_bar.child_view_at(i) {
            let ps = v.preferred_size();
            widths.push((i, ps.width.max(0), ps.height.max(1)));
            fixed_w += ps.width.max(0);
        }
    }
    let gap_total = TAB_GAP * (count - 1);
    let free = (bar_w - fixed_w - gap_total).max(0);
    let spacer_w = free * 13 / 21;
    let drag_w = free - spacer_w;
    let mut x = 0i32;
    let mut bounds: Vec<(i32, Rect)> = Vec::new();
    for i in 0..count {
        let (w, h) = if i == 0 {
            (spacer_w, 28)
        } else if i == 4 {
            (drag_w, 28)
        } else {
            widths
                .iter()
                .find(|(idx, ..)| *idx == i)
                .map(|(_, w, h)| (*w, *h))
                .unwrap_or((28, 28))
        };
        let h = h.min(bar_h).max(1);
        let y = ((bar_h - h) / 2).max(0);
        let r = Rect { x, y, width: w, height: h };
        if let Some(v) = ui.tab_bar.child_view_at(i) {
            v.set_bounds(Some(&r));
        }
        bounds.push((i, r));
        x += w + TAB_GAP;
    }
    TAB_BOUNDS.with(|b| *b.borrow_mut() = bounds);
}

/// Lay out the tab bar. `step == true` advances the tab glide animation by one tick.
fn layout_tab_bar(ui: &mut UiHandles, step: bool) {
    if ui.overview_open {
        layout_overview_tab_bar(ui);
        return;
    }
    let Some(geom) = compute_tab_bar_geom(ui) else {
        return;
    };
    let title_w = geom.title_w;
    let mut changed = false;
    {
        let Some(sp) = ui.active_space_ref() else { return };
        for t in &sp.tabs {
            if t.pinned {
                if TAB_TITLE_W.with(|m| m.borrow_mut().remove(&t.id)).is_some() {
                    changed = true;
                }
            } else if TAB_TITLE_W.with(|m| m.borrow_mut().insert(t.id, title_w)) != Some(title_w) {
                changed = true;
            }
        }
    }
    if changed {
        if let Some(sp) = ui.active_space_ref() {
            for t in &sp.tabs {
                View::from(&t.title_button).invalidate_layout();
            }
        }
    }
    let mut bounds: Vec<(i32, Rect)> = Vec::with_capacity(geom.fixed.len() + geom.slots.len());
    for (idx, x, y, w, h) in &geom.fixed {
        let r = Rect {
            x: *x,
            y: *y,
            width: *w,
            height: *h,
        };
        if let Some(v) = ui.tab_bar.child_view_at(*idx) {
            v.set_bounds(Some(&r));
        }
        bounds.push((*idx, r));
    }
    let dragging = TAB_DRAG.with(|c| c.get()).filter(|s| s.active).map(|s| s.tab_id);
    let drag_chip = DRAG_CHIP_BOUNDS.with(|c| c.get());
    let mut targets: std::collections::HashMap<u64, (i32, i32)> =
        std::collections::HashMap::new();
    for (id, x, w) in &geom.slots {
        targets.insert(*id, (*x, *w));
    }
    let mut anim = TAB_ANIM_X.with(|m| m.borrow().clone());
    anim.retain(|id, _| targets.contains_key(id));
    let mut pending = false;
    if let Some(sp) = ui.active_space_ref() {
        for (pos, t) in sp.tabs.iter().enumerate() {
            let child_idx = 1 + pos as i32;
            let Some(&(tx, w)) = targets.get(&t.id) else { continue };
            if Some(t.id) == dragging {
                // The drag code owns its bounds and animation entry while the button is held.
                let r = match drag_chip {
                    Some((bx, by, bw, bh)) => Rect {
                        x: bx,
                        y: by,
                        width: bw,
                        height: bh,
                    },
                    None => Rect {
                        x: tx,
                        y: TAB_PILL_Y,
                        width: w,
                        height: 32,
                    },
                };
                bounds.push((child_idx, r));
                continue;
            }
            let target = tx as f32;
            let mut cur = anim.get(&t.id).copied().unwrap_or(target);
            if step {
                let d = target - cur;
                cur += d * 0.42;
                if (target - cur).abs() < 0.8 {
                    cur = target;
                }
            }
            if (target - cur).abs() > 0.01 {
                pending = true;
            }
            anim.insert(t.id, cur);
            let r = Rect {
                x: cur.round() as i32,
                y: TAB_PILL_Y,
                width: w,
                height: 32,
            };
            View::from(&t.tab_panel).set_bounds(Some(&r));
            bounds.push((child_idx, r));
        }
    }
    TAB_BOUNDS.with(|b| *b.borrow_mut() = bounds);
    TAB_ANIM_X.with(|m| *m.borrow_mut() = anim);
    if pending {
        // Neighbours keep gliding to their new slots even while another chip is held.
        schedule_tab_anim();
    }
}

wrap_task! {
    struct RmbTabAnimTask {}
    impl Task {
        fn execute(&self) {
            TAB_ANIM_SCHEDULED.with(|c| c.set(false));
            UI.with(|cell| {
                let mut borrow = cell.borrow_mut();
                if let Some(ui) = borrow.as_mut() {
                    layout_tab_bar(ui, true);
                }
            });
        }
    }
}

/// Step the tab glide animation ~60 fps until every tab reached its slot.
fn schedule_tab_anim() {
    let already = TAB_ANIM_SCHEDULED.with(|c| {
        if c.get() {
            true
        } else {
            c.set(true);
            false
        }
    });
    if already {
        return;
    }
    let mut task = RmbTabAnimTask::new();
    match task_runner_get_for_thread(ThreadId::UI) {
        Some(runner) => {
            runner.post_delayed_task(Some(&mut task), 16);
        }
        None => {
            TAB_ANIM_SCHEDULED.with(|c| c.set(false));
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

wrap_task! {
    struct RmbTabWidthsTask {}
    impl Task {
        fn execute(&self) {
            UI.with(|cell| {
                let mut borrow = cell.borrow_mut();
                if let Some(ui) = borrow.as_mut() {
                    layout_tab_bar(ui, false);
                }
            });
        }
    }
}

/// Re-fit the tab bar after the window was resized (CEF re-lays out on its own; give the
/// new tab-bar bounds a moment to land first, then place every chip by hand).
fn schedule_tab_widths() {
    let mut task = RmbTabWidthsTask::new();
    match task_runner_get_for_thread(ThreadId::UI) {
        Some(runner) => {
            runner.post_delayed_task(Some(&mut task), 16);
        }
        None => {
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

/// Number of fixed chips in front of the tabs in the tab bar: the left mode button.
const TAB_BAR_LEADING: i32 = 1;

wrap_panel_delegate! {
    struct RmbTabBarPanel {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 800, height: TAB_BAR_H }
        }
        fn on_layout_changed(&self, view: Option<&mut View>, _new_bounds: Option<&Rect>) {
            // A CEF panel owned by a delegate gets a default FillLayout, so every layout pass
            // (window resize, address or title updates) stretches all children to the bar's
            // full rect. Put the hand-computed bounds back. Everything here is thread-local so
            // it stays safe to run while the `UI` cell is mutably borrowed.
            let Some(panel) = view.as_ref().and_then(|v| v.as_panel()) else { return };
            if TAB_BOUNDS_APPLYING.with(|c| c.replace(true)) {
                return;
            }
            let cache = TAB_BOUNDS.with(|b| b.borrow().clone());
            // Re-applying bounds can itself trigger one more FillLayout pass, so verify the
            // result and repeat until every child sits where `layout_tab_bar` put it.
            for _ in 0..6 {
                for (idx, r) in &cache {
                    if let Some(v) = panel.child_view_at(*idx) {
                        let b = v.bounds();
                        if b.x != r.x || b.y != r.y || b.width != r.width || b.height != r.height {
                            v.set_bounds(Some(r));
                        }
                    }
                }
                let ok = cache.iter().all(|(idx, r)| {
                    panel.child_view_at(*idx).map_or(true, |v| {
                        let b = v.bounds();
                        b.x == r.x && b.y == r.y && b.width == r.width && b.height == r.height
                    })
                });
                if ok {
                    break;
                }
            }
            TAB_BOUNDS_APPLYING.with(|c| c.set(false));
        }
    }
    impl PanelDelegate {}
}

/// Rebuild the top bar (ego layout).
/// Normal:  [mode ▾][tabs…][+][tab ▾][drag][藏][▦ Space][—][□][×]
/// Overview:[spacer]["N Space"][⟳][检查更新][drag][▦ Space][—][□][×]  (no tabs / address bar)
fn rebuild_tab_bar(ui: &mut UiHandles) {
    clear_children(&ui.tab_bar);
    TAB_BOUNDS.with(|b| b.borrow_mut().clear());
    // Tab pills are re-registered below; drop the targets of tabs that no longer exist.
    HOVER_FIXED.with(|cell| cell.borrow_mut().retain(|h| h.tab == 0));
    if ui.overview_open {
        ui.overview_title
            .set_text(Some(&CefString::from(format!("{} Space", ui.spaces.len()).as_str())));
        let mut spacer = View::from(&ui.overview_spacer);
        ui.tab_bar.add_child_view(Some(&mut spacer));
        let mut title = View::from(&ui.overview_title);
        ui.tab_bar.add_child_view(Some(&mut title));
        let mut refresh = View::from(&ui.overview_refresh_chip);
        ui.tab_bar.add_child_view(Some(&mut refresh));
        let mut update = View::from(&ui.overview_update_chip);
        ui.tab_bar.add_child_view(Some(&mut update));
        let mut drag = View::from(&ui.drag_strip);
        ui.tab_bar.add_child_view(Some(&mut drag));
        let mut space_v = View::from(&ui.space_chip);
        ui.tab_bar.add_child_view(Some(&mut space_v));
        let mut wmin = View::from(&ui.win_min_chip);
        ui.tab_bar.add_child_view(Some(&mut wmin));
        let mut wmax = View::from(&ui.win_max_chip);
        ui.tab_bar.add_child_view(Some(&mut wmax));
        let mut wclose = View::from(&ui.win_close_chip);
        ui.tab_bar.add_child_view(Some(&mut wclose));
        layout_tab_bar(ui, false);
        return;
    }
    let mut mode_v = View::from(&ui.mode_chip);
    ui.tab_bar.add_child_view(Some(&mut mode_v));
    if let Some(space) = ui.spaces.get(ui.active_space) {
        let active_id = space.active_id;
        for t in &space.tabs {
            let mut v = View::from(&t.tab_panel);
            ui.tab_bar.add_child_view(Some(&mut v));
            // Hovering a tab turns its pill #F1F3F4 (pressed #E4E6E8); the base colour is the
            // active/inactive pill colour, kept current by update_tab_styles().
            let normal = if active_id == Some(t.id) {
                ui_theme::colors().tab_active
            } else {
                ui_theme::colors().tab_inactive
            };
            register_tab_hover(&View::from(&t.tab_panel), &t.tab_panel, t.id, normal);
        }
    }
    let mut plus = View::from(&ui.plus_chip);
    ui.tab_bar.add_child_view(Some(&mut plus));
    let mut tab_menu = View::from(&ui.tab_menu_chip);
    ui.tab_bar.add_child_view(Some(&mut tab_menu));
    let mut drag = View::from(&ui.drag_strip);
    ui.tab_bar.add_child_view(Some(&mut drag));
    let mut hide_bm = View::from(&ui.hide_bm_chip);
    ui.tab_bar.add_child_view(Some(&mut hide_bm));
    let mut agent_popout = View::from(&ui.agent_popout_chip);
    ui.tab_bar.add_child_view(Some(&mut agent_popout));
    let mut space_v = View::from(&ui.space_chip);
    ui.tab_bar.add_child_view(Some(&mut space_v));
    let mut wmin = View::from(&ui.win_min_chip);
    ui.tab_bar.add_child_view(Some(&mut wmin));
    let mut wmax = View::from(&ui.win_max_chip);
    ui.tab_bar.add_child_view(Some(&mut wmax));
    let mut wclose = View::from(&ui.win_close_chip);
    ui.tab_bar.add_child_view(Some(&mut wclose));
    layout_tab_bar(ui, false);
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

// CEF Views replaces private-use-area glyphs (Segoe MDL2 Assets / Fluent Icons) with the
// missing-glyph mark, so the ego-style outline icons are embedded as 2x PNGs rendered from
// the system icon font and shown through LabelButton::set_image (one image per button state).

const ICON_GRAY: u32 = 0x5F63_68;
const ICON_DARK: u32 = 0x1F1F_1F;
const ICON_WHITE: u32 = 0xFFFF_FFFF;
const ICON_BLUE: u32 = 0x1A73_E8;
const ICON_RED: u32 = 0xC42B_1C;
const ICON_LIGHT: u32 = 0x8A8F_98;
/// Extra ▦ Space-button state inks (state colour variants of the same glyph).
const ICON_BLUE_SOFT: u32 = 0x8AB4_F8;
const ICON_RED_SOFT: u32 = 0xF28B_82;
const ICON_GREEN_SOFT: u32 = 0x81C9_95;

/// Dark-theme inks for the three palette glyph colours (dark chrome `#202124`).
const ICON_DARK_DARK: u32 = 0xE8EA_ED;
const ICON_GRAY_DARK: u32 = 0x9AA0_A6;
const ICON_LIGHT_DARK: u32 = 0x8086_8B;

/// Theme mapping is applied once, before the lookup table: light passes the colour through
/// untouched, dark swaps the three theme inks (blue / red / white keep their colour). Every
/// caller (`icon_image`, `set_icon`, `set_icon_states`) goes through `icon_png`, and nothing
/// compares icon colours against each other, so the mapping cannot desync button states.
fn themed_icon_color(color: u32) -> u32 {
    if !ui_theme::is_dark() {
        return color;
    }
    match color {
        ICON_DARK => ICON_DARK_DARK,
        ICON_GRAY => ICON_GRAY_DARK,
        ICON_LIGHT => ICON_LIGHT_DARK,
        other => other,
    }
}

fn icon_png(glyph: u32, color: u32, size: u32) -> Option<&'static [u8]> {
    let color = themed_icon_color(color);
    Some(match (glyph, color, size) {
        (0xE70D, ICON_GRAY, 16) => include_bytes!("icons/e70d_5f6368_16.png"),
        (0xE70D, ICON_DARK, 16) => include_bytes!("icons/e70d_1f1f1f_16.png"),
        (0xE70E, ICON_DARK, 16) => include_bytes!("icons/e70e_1f1f1f_16.png"),
        (0xE8BB, ICON_GRAY, 16) => include_bytes!("icons/e8bb_5f6368_16.png"),
        (0xE8BB, ICON_RED, 16) => include_bytes!("icons/e8bb_c42b1c_16.png"),
        (0xE8BB, ICON_WHITE, 16) => include_bytes!("icons/e8bb_ffffff_16.png"),
        (0xE767, ICON_GRAY, 14) => include_bytes!("icons/e767_5f6368_14.png"),
        (0xE767, ICON_DARK, 14) => include_bytes!("icons/e767_1f1f1f_14.png"),
        (0xE74F, ICON_GRAY, 14) => include_bytes!("icons/e74f_5f6368_14.png"),
        (0xE74F, ICON_DARK, 14) => include_bytes!("icons/e74f_1f1f1f_14.png"),
        (0xE72B, ICON_GRAY, 16) => include_bytes!("icons/e72b_5f6368_16.png"),
        (0xE72B, ICON_DARK, 16) => include_bytes!("icons/e72b_1f1f1f_16.png"),
        (0xE72A, ICON_GRAY, 16) => include_bytes!("icons/e72a_5f6368_16.png"),
        (0xE72A, ICON_DARK, 16) => include_bytes!("icons/e72a_1f1f1f_16.png"),
        (0xE72C, ICON_GRAY, 16) => include_bytes!("icons/e72c_5f6368_16.png"),
        (0xE72C, ICON_DARK, 16) => include_bytes!("icons/e72c_1f1f1f_16.png"),
        (0xE734, ICON_DARK, 16) => include_bytes!("icons/e734_1f1f1f_16.png"),
        (0xE735, ICON_BLUE, 16) => include_bytes!("icons/e735_1a73e8_16.png"),
        (0xE8D7, ICON_GRAY, 16) => include_bytes!("icons/e8d7_5f6368_16.png"),
        (0xE8D7, ICON_DARK, 16) => include_bytes!("icons/e8d7_1f1f1f_16.png"),
        (0xE896, ICON_GRAY, 16) => include_bytes!("icons/e896_5f6368_16.png"),
        (0xE896, ICON_DARK, 16) => include_bytes!("icons/e896_1f1f1f_16.png"),
        (0xE896, ICON_BLUE, 16) => include_bytes!("icons/e896_1a73e8_16.png"),
        (0xE896, ICON_BLUE_SOFT, 16) => include_bytes!("icons/e896_8ab4f8_16.png"),
        (0xE8A9, ICON_GRAY, 16) => include_bytes!("icons/e8a9_5f6368_16.png"),
        (0xE8A9, ICON_DARK, 16) => include_bytes!("icons/e8a9_1f1f1f_16.png"),
        (0xE8A9, ICON_BLUE, 16) => include_bytes!("icons/e8a9_1a73e8_16.png"),
        (0xE8A9, ICON_BLUE_SOFT, 16) => include_bytes!("icons/e8a9_8ab4f8_16.png"),
        (0xE8A9, ICON_RED_SOFT, 16) => include_bytes!("icons/e8a9_f28b82_16.png"),
        (0xE8A9, ICON_GREEN_SOFT, 16) => include_bytes!("icons/e8a9_81c995_16.png"),
        (0xE8A7, ICON_GRAY, 16) => include_bytes!("icons/e8a7_5f6368_16.png"),
        (0xE8A7, ICON_DARK, 16) => include_bytes!("icons/e8a7_1f1f1f_16.png"),
        (0xE8A7, ICON_BLUE, 16) => include_bytes!("icons/e8a7_1a73e8_16.png"),
        (0xE8A7, ICON_GRAY_DARK, 16) => include_bytes!("icons/e8a7_9aa0a6_16.png"),
        (0xE8A7, ICON_DARK_DARK, 16) => include_bytes!("icons/e8a7_e8eaed_16.png"),
        (0xE921, ICON_GRAY, 16) => include_bytes!("icons/e921_5f6368_16.png"),
        (0xE921, ICON_DARK, 16) => include_bytes!("icons/e921_1f1f1f_16.png"),
        (0xE922, ICON_GRAY, 16) => include_bytes!("icons/e922_5f6368_16.png"),
        (0xE922, ICON_DARK, 16) => include_bytes!("icons/e922_1f1f1f_16.png"),
        (0xE923, ICON_GRAY, 16) => include_bytes!("icons/e923_5f6368_16.png"),
        (0xE923, ICON_DARK, 16) => include_bytes!("icons/e923_1f1f1f_16.png"),
        (0xE710, ICON_LIGHT, 24) => include_bytes!("icons/e710_8a8f98_24.png"),
        (0xE774, ICON_GRAY, 12) => include_bytes!("icons/e774_5f6368_12.png"),
        // --- 补齐「文字符号按钮」用的图标（V4 精工同套；键名沿用历史字形码）---
        // 16 号键 = 44×44（22 逻辑 px）；14 号键 = 28×28（14 逻辑 px）；12 号键 = 24×24（12 逻辑 px）
        (0xE8BB, ICON_DARK, 16) => include_bytes!("icons/e8bb_1f1f1f_16.png"),
        (0xE70E, ICON_GRAY, 16) => include_bytes!("icons/e70e_5f6368_16.png"),
        (0xE710, ICON_GRAY, 16) => include_bytes!("icons/e710_5f6368_16.png"),
        (0xE710, ICON_DARK, 16) => include_bytes!("icons/e710_1f1f1f_16.png"),
        (0xE7B3, ICON_GRAY, 16) => include_bytes!("icons/e7b3_5f6368_16.png"),
        (0xE7B3, ICON_DARK, 16) => include_bytes!("icons/e7b3_1f1f1f_16.png"),
        (0xED1A, ICON_GRAY, 16) => include_bytes!("icons/ed1a_5f6368_16.png"),
        (0xED1A, ICON_DARK, 16) => include_bytes!("icons/ed1a_1f1f1f_16.png"),
        (0xE70F, ICON_GRAY, 14) => include_bytes!("icons/e70f_5f6368_14.png"),
        (0xE70F, ICON_DARK, 14) => include_bytes!("icons/e70f_1f1f1f_14.png"),
        (0xE895, ICON_GRAY, 14) => include_bytes!("icons/e895_5f6368_14.png"),
        (0xE895, ICON_DARK, 14) => include_bytes!("icons/e895_1f1f1f_14.png"),
        (0xE8B7, ICON_GRAY, 14) => include_bytes!("icons/e8b7_5f6368_14.png"),
        (0xE8B7, ICON_DARK, 14) => include_bytes!("icons/e8b7_1f1f1f_14.png"),
        (0xE777, ICON_GRAY, 14) => include_bytes!("icons/e777_5f6368_14.png"),
        (0xE777, ICON_DARK, 14) => include_bytes!("icons/e777_1f1f1f_14.png"),
        (0xE777, ICON_GRAY, 16) => include_bytes!("icons/e777_5f6368_16.png"),
        (0xE777, ICON_DARK, 16) => include_bytes!("icons/e777_1f1f1f_16.png"),
        (0xE715, ICON_GRAY, 14) => include_bytes!("icons/e715_5f6368_14.png"),
        (0xE715, ICON_DARK, 14) => include_bytes!("icons/e715_1f1f1f_14.png"),
        (0xE8BB, ICON_GRAY, 14) => include_bytes!("icons/e8bb_5f6368_14.png"),
        (0xE8BB, ICON_DARK, 14) => include_bytes!("icons/e8bb_1f1f1f_14.png"),
        (0xE70E, ICON_GRAY, 14) => include_bytes!("icons/e70e_5f6368_14.png"),
        (0xE70E, ICON_DARK, 14) => include_bytes!("icons/e70e_1f1f1f_14.png"),
        (0xE70D, ICON_GRAY, 14) => include_bytes!("icons/e70d_5f6368_14.png"),
        (0xE70D, ICON_DARK, 14) => include_bytes!("icons/e70d_1f1f1f_14.png"),
        (0xE8BB, ICON_GRAY, 12) => include_bytes!("icons/e8bb_5f6368_12.png"),
        (0xE8BB, ICON_DARK, 12) => include_bytes!("icons/e8bb_1f1f1f_12.png"),
        // --- Batch 3 dark-theme variants (same glyphs, dark ink on the #202124 chrome) ---
        (0xE70D, ICON_GRAY_DARK, 16) => include_bytes!("icons/e70d_9aa0a6_16.png"),
        (0xE70D, ICON_DARK_DARK, 16) => include_bytes!("icons/e70d_e8eaed_16.png"),
        (0xE70E, ICON_DARK_DARK, 16) => include_bytes!("icons/e70e_e8eaed_16.png"),
        (0xE8BB, ICON_GRAY_DARK, 16) => include_bytes!("icons/e8bb_9aa0a6_16.png"),
        (0xE767, ICON_GRAY_DARK, 14) => include_bytes!("icons/e767_9aa0a6_14.png"),
        (0xE767, ICON_DARK_DARK, 14) => include_bytes!("icons/e767_e8eaed_14.png"),
        (0xE74F, ICON_GRAY_DARK, 14) => include_bytes!("icons/e74f_9aa0a6_14.png"),
        (0xE74F, ICON_DARK_DARK, 14) => include_bytes!("icons/e74f_e8eaed_14.png"),
        (0xE72B, ICON_GRAY_DARK, 16) => include_bytes!("icons/e72b_9aa0a6_16.png"),
        (0xE72B, ICON_DARK_DARK, 16) => include_bytes!("icons/e72b_e8eaed_16.png"),
        (0xE72A, ICON_GRAY_DARK, 16) => include_bytes!("icons/e72a_9aa0a6_16.png"),
        (0xE72A, ICON_DARK_DARK, 16) => include_bytes!("icons/e72a_e8eaed_16.png"),
        (0xE72C, ICON_GRAY_DARK, 16) => include_bytes!("icons/e72c_9aa0a6_16.png"),
        (0xE72C, ICON_DARK_DARK, 16) => include_bytes!("icons/e72c_e8eaed_16.png"),
        (0xE734, ICON_DARK_DARK, 16) => include_bytes!("icons/e734_e8eaed_16.png"),
        (0xE8D7, ICON_GRAY_DARK, 16) => include_bytes!("icons/e8d7_9aa0a6_16.png"),
        (0xE8D7, ICON_DARK_DARK, 16) => include_bytes!("icons/e8d7_e8eaed_16.png"),
        (0xE896, ICON_GRAY_DARK, 16) => include_bytes!("icons/e896_9aa0a6_16.png"),
        (0xE896, ICON_DARK_DARK, 16) => include_bytes!("icons/e896_e8eaed_16.png"),
        (0xE8A9, ICON_GRAY_DARK, 16) => include_bytes!("icons/e8a9_9aa0a6_16.png"),
        (0xE8A9, ICON_DARK_DARK, 16) => include_bytes!("icons/e8a9_e8eaed_16.png"),
        (0xE921, ICON_GRAY_DARK, 16) => include_bytes!("icons/e921_9aa0a6_16.png"),
        (0xE921, ICON_DARK_DARK, 16) => include_bytes!("icons/e921_e8eaed_16.png"),
        (0xE922, ICON_GRAY_DARK, 16) => include_bytes!("icons/e922_9aa0a6_16.png"),
        (0xE922, ICON_DARK_DARK, 16) => include_bytes!("icons/e922_e8eaed_16.png"),
        (0xE923, ICON_GRAY_DARK, 16) => include_bytes!("icons/e923_9aa0a6_16.png"),
        (0xE923, ICON_DARK_DARK, 16) => include_bytes!("icons/e923_e8eaed_16.png"),
        (0xE710, ICON_LIGHT_DARK, 24) => include_bytes!("icons/e710_80868b_24.png"),
        (0xE774, ICON_GRAY_DARK, 12) => include_bytes!("icons/e774_9aa0a6_12.png"),
        (0xE8BB, ICON_DARK_DARK, 16) => include_bytes!("icons/e8bb_e8eaed_16.png"),
        (0xE70E, ICON_GRAY_DARK, 16) => include_bytes!("icons/e70e_9aa0a6_16.png"),
        (0xE710, ICON_GRAY_DARK, 16) => include_bytes!("icons/e710_9aa0a6_16.png"),
        (0xE710, ICON_DARK_DARK, 16) => include_bytes!("icons/e710_e8eaed_16.png"),
        (0xE7B3, ICON_GRAY_DARK, 16) => include_bytes!("icons/e7b3_9aa0a6_16.png"),
        (0xE7B3, ICON_DARK_DARK, 16) => include_bytes!("icons/e7b3_e8eaed_16.png"),
        (0xED1A, ICON_GRAY_DARK, 16) => include_bytes!("icons/ed1a_9aa0a6_16.png"),
        (0xED1A, ICON_DARK_DARK, 16) => include_bytes!("icons/ed1a_e8eaed_16.png"),
        (0xE70F, ICON_GRAY_DARK, 14) => include_bytes!("icons/e70f_9aa0a6_14.png"),
        (0xE70F, ICON_DARK_DARK, 14) => include_bytes!("icons/e70f_e8eaed_14.png"),
        (0xE895, ICON_GRAY_DARK, 14) => include_bytes!("icons/e895_9aa0a6_14.png"),
        (0xE895, ICON_DARK_DARK, 14) => include_bytes!("icons/e895_e8eaed_14.png"),
        (0xE8B7, ICON_GRAY_DARK, 14) => include_bytes!("icons/e8b7_9aa0a6_14.png"),
        (0xE8B7, ICON_DARK_DARK, 14) => include_bytes!("icons/e8b7_e8eaed_14.png"),
        (0xE777, ICON_GRAY_DARK, 14) => include_bytes!("icons/e777_9aa0a6_14.png"),
        (0xE777, ICON_DARK_DARK, 14) => include_bytes!("icons/e777_e8eaed_14.png"),
        (0xE777, ICON_GRAY_DARK, 16) => include_bytes!("icons/e777_9aa0a6_16.png"),
        (0xE777, ICON_DARK_DARK, 16) => include_bytes!("icons/e777_e8eaed_16.png"),
        (0xE715, ICON_GRAY_DARK, 14) => include_bytes!("icons/e715_9aa0a6_14.png"),
        (0xE715, ICON_DARK_DARK, 14) => include_bytes!("icons/e715_e8eaed_14.png"),
        (0xE8BB, ICON_GRAY_DARK, 14) => include_bytes!("icons/e8bb_9aa0a6_14.png"),
        (0xE8BB, ICON_DARK_DARK, 14) => include_bytes!("icons/e8bb_e8eaed_14.png"),
        (0xE70E, ICON_GRAY_DARK, 14) => include_bytes!("icons/e70e_9aa0a6_14.png"),
        (0xE70E, ICON_DARK_DARK, 14) => include_bytes!("icons/e70e_e8eaed_14.png"),
        (0xE70D, ICON_GRAY_DARK, 14) => include_bytes!("icons/e70d_9aa0a6_14.png"),
        (0xE70D, ICON_DARK_DARK, 14) => include_bytes!("icons/e70d_e8eaed_14.png"),
        (0xE8BB, ICON_GRAY_DARK, 12) => include_bytes!("icons/e8bb_9aa0a6_12.png"),
        (0xE8BB, ICON_DARK_DARK, 12) => include_bytes!("icons/e8bb_e8eaed_12.png"),
        _ => return None,
    })
}

fn icon_image(glyph: u32, color: u32, size: u32) -> Option<Image> {
    let png = icon_png(glyph, color, size)?;
    let mut img = image_create()?;
    if img.add_png(2.0, Some(png)) == 0 {
        return None;
    }
    Some(img)
}

fn set_icon<B: ImplLabelButton>(btn: &B, glyph: u32, color: u32, size: u32) {
    if let Some(mut img) = icon_image(glyph, color, size) {
        btn.set_image(ButtonState::NORMAL, Some(&mut img));
    }
}

fn set_icon_states<B: ImplLabelButton>(
    btn: &B,
    glyph: u32,
    normal: u32,
    hover: u32,
    pressed: u32,
    size: u32,
) {
    for (state, color) in [
        (ButtonState::NORMAL, normal),
        (ButtonState::HOVERED, hover),
        (ButtonState::PRESSED, pressed),
    ] {
        if let Some(mut img) = icon_image(glyph, color, size) {
            btn.set_image(state, Some(&mut img));
        }
    }
}

/// Sync the toolbar star with the active tab's URL (filled star = bookmarked).
fn update_star(ui: &UiHandles) {
    let url = ui.active_tab().map(|t| t.url.clone()).unwrap_or_default();
    let on = bookmarks::is_bookmarkable(&url) && bookmarks::contains(&ui.bookmarks, &url);
    // E735 filled star (blue) when bookmarked, E734 outline star otherwise.
    let (glyph, color) = if on {
        (0xE735u32, ICON_BLUE)
    } else {
        (0xE734u32, ICON_DARK)
    };
    set_icon_states(&ui.star_button, glyph, color, color, color, 16);
    let tip = if on {
        "Remove bookmark (Ctrl+D)"
    } else {
        "Bookmark this page (Ctrl+D)"
    };
    ui.star_button.set_tooltip_text(Some(&CefString::from(tip)));
}

fn make_bookmark_chip(profile_dir: &std::path::Path, title: &str, url: &str) -> Option<Panel> {
    let short = truncate_label(title, 20);
    let mut icon_delegate = RmbFaviconSlot::new(18, 22);
    let icon_button =
        label_button_create(Some(&mut icon_delegate), Some(&CefString::from("")))?;
    icon_button.set_tooltip_text(None);
    let bytes = favicon::bytes_for_url(profile_dir, url);
    favicon::set_icon_image(&icon_button, bytes.as_deref());

    let mut title_delegate = RmbBookmarkButton::new(url.to_string());
    let title_button =
        label_button_create(Some(&mut title_delegate), Some(&CefString::from(short.as_str())))?;
    title_button.set_tooltip_text(Some(&CefString::from(format!("{title}\n{url}").as_str())));
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        title_button.set_text_color(state, ui_theme::colors().text_active);
    }

    let mut remove_delegate = RmbBookmarkRemoveButton::new(url.to_string());
    let remove_button =
        label_button_create(Some(&mut remove_delegate), Some(&CefString::from("")))?;
    remove_button.set_tooltip_text(Some(&CefString::from("Remove bookmark")));
    set_icon_states(&remove_button, 0xE8BB, ICON_GRAY, ICON_DARK, ICON_DARK, 12);
    // The × stays out of the way until the chip is hovered (see push_hover/apply_hover_list).
    remove_button.set_visible(0);

    let chip = panel_create(None)?;
    chip.set_background_color(ui_theme::colors().bookmarks_bar);
    chip.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 6,
        inside_border_horizontal_spacing: 8,
        inside_border_vertical_spacing: 0,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut iv = View::from(&icon_button);
    chip.add_child_view(Some(&mut iv));
    let mut tv = View::from(&title_button);
    chip.add_child_view(Some(&mut tv));
    let mut rv = View::from(&remove_button);
    chip.add_child_view(Some(&mut rv));
    let chip_view = View::from(&chip);
    push_hover(
        false,
        &chip_view,
        &chip,
        ui_theme::colors().bookmarks_bar,
        ui_theme::colors().hover_neutral,
        ui_theme::colors().pressed_neutral,
        0,
        Some(remove_button.clone()),
    );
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
                if let Some(chip) = make_bookmark_chip(&ui.profile_dir, &bm.title, &bm.url) {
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
        let show = has_any && settings_now().bookmarks_bar;
        ui.bookmarks_bar.set_visible(if show { 1 } else { 0 });
    });
    schedule_main_hit_log();
}

/// Chip at the end of the bar that opens the bookmark manager (360-style editing).
fn make_manager_chip() -> Option<Panel> {
    let mut delegate = RmbManagerOpenButton::new();
    let button = label_button_create(Some(&mut delegate), Some(&CefString::from("管理收藏夹")))?;
    set_icon_states(&button, 0xE70F, ICON_GRAY, ICON_DARK, ICON_DARK, 14);
    button.set_tooltip_text(Some(&CefString::from(
        "管理收藏夹：新建 / 重命名 / 编辑网址 / 移动到文件夹 / 删除",
    )));
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        button.set_text_color(state, ui_theme::colors().text_inactive);
    }
    button.set_text_color(ButtonState::HOVERED, ui_theme::colors().text_active);
    button.set_font_list(Some(&CefString::from(UI_FONT_SMALL)));
    let chip = panel_create(None)?;
    chip.set_background_color(ui_theme::colors().bookmarks_bar);
    chip.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_horizontal_spacing: 8,
        inside_border_vertical_spacing: 0,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut bv = View::from(&button);
    chip.add_child_view(Some(&mut bv));
    let chip_view = View::from(&chip);
    register_hover(
        false,
        &chip_view,
        &chip,
        ui_theme::colors().bookmarks_bar,
        ui_theme::colors().hover_neutral,
        ui_theme::colors().pressed_neutral,
    );
    Some(chip)
}

/// Dropdown chip for a top-level Edge folder (e.g. `▾ 360收藏夹`); clicking opens a native menu
/// with the folder's subfolders and bookmarks.
fn make_folder_chip(folder: &str) -> Option<(Panel, MenuButton)> {
    let label = truncate_label(folder, 34);
    let mut delegate = RmbFolderMenuButton::new(folder.to_string());
    let button = menu_button_create(Some(&mut delegate), Some(&CefString::from(label.as_str())))?;
    set_icon_states(&button, 0xE70D, ICON_GRAY, ICON_DARK, ICON_DARK, 14);
    button.set_tooltip_text(Some(&CefString::from(
        format!("打开「{folder}」收藏夹（来自 Edge）").as_str(),
    )));
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        button.set_text_color(state, ui_theme::colors().text_inactive);
    }
    button.set_text_color(ButtonState::HOVERED, ui_theme::colors().text_active);
    button.set_font_list(Some(&CefString::from(UI_FONT_SMALL)));
    let chip = panel_create(None)?;
    chip.set_background_color(ui_theme::colors().bookmarks_bar);
    chip.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_horizontal_spacing: 8,
        inside_border_vertical_spacing: 0,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut bv = View::from(&button);
    chip.add_child_view(Some(&mut bv));
    let chip_view = View::from(&chip);
    register_hover(
        false,
        &chip_view,
        &chip,
        ui_theme::colors().bookmarks_bar,
        ui_theme::colors().hover_neutral,
        ui_theme::colors().pressed_neutral,
    );
    Some((chip, button))
}

/// Chip at the end of the bar that re-reads Edge's favourites file on demand.
fn make_sync_chip() -> Option<Panel> {
    let mut delegate = RmbSyncBookmarksButton::new();
    let button = label_button_create(Some(&mut delegate), Some(&CefString::from("同步收藏夹")))?;
    set_icon_states(&button, 0xE895, ICON_GRAY, ICON_DARK, ICON_DARK, 14);
    button.set_tooltip_text(Some(&CefString::from(
        "重新从 Edge 同步收藏夹（本浏览器里添加的书签会保留）",
    )));
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        button.set_text_color(state, ui_theme::colors().text_inactive);
    }
    button.set_text_color(ButtonState::HOVERED, ui_theme::colors().text_active);
    button.set_font_list(Some(&CefString::from(UI_FONT_SMALL)));
    let chip = panel_create(None)?;
    chip.set_background_color(ui_theme::colors().bookmarks_bar);
    chip.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_horizontal_spacing: 8,
        inside_border_vertical_spacing: 0,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut bv = View::from(&button);
    chip.add_child_view(Some(&mut bv));
    let chip_view = View::from(&chip);
    register_hover(
        false,
        &chip_view,
        &chip,
        ui_theme::colors().bookmarks_bar,
        ui_theme::colors().hover_neutral,
        ui_theme::colors().pressed_neutral,
    );
    Some(chip)
}

/// Wrap a tab-bar button in a chip panel with the given hover colours.
fn make_bar_chip(
    button: &LabelButton,
    pad_h: i32,
    pad_v: i32,
    normal: u32,
    hover: u32,
    pressed: u32,
) -> Option<Panel> {
    let chip = panel_create(None)?;
    chip.set_background_color(normal);
    chip.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_horizontal_spacing: pad_h,
        inside_border_vertical_spacing: pad_v,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut v = View::from(button);
    chip.add_child_view(Some(&mut v));
    let chip_view = View::from(&chip);
    register_hover(true, &chip_view, &chip, normal, hover, pressed);
    Some(chip)
}

/// Wrap a toolbar glyph button in a padded panel that gets a hover / pressed background.
fn make_tool_chip(button_view: View) -> Option<Panel> {
    let chip = panel_create(None)?;
    chip.set_background_color(ui_theme::colors().toolbar);
    chip.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_horizontal_spacing: 2,
        inside_border_vertical_spacing: 0,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut v = button_view;
    chip.add_child_view(Some(&mut v));
    let chip_view = View::from(&chip);
    register_hover(
        true,
        &chip_view,
        &chip,
        ui_theme::colors().toolbar,
        ui_theme::colors().hover_neutral,
        ui_theme::colors().pressed_neutral,
    );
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
    let (rows, labels): (Vec<BmRow>, Vec<(String, bool, Option<String>)>) = UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return (Vec::new(), Vec::new());
        };
        let mut folder_rows: Vec<(BmRow, (String, bool, Option<String>))> = Vec::new();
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
            folder_rows.push((BmRow::Folder(path), (label, true, None)));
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
            labels.push((label, false, Some(bm.url.clone())));
        }
        if query.is_empty() {
            // Tree view: folders first, then all bookmarks.
            let mut fr: Vec<BmRow> = Vec::with_capacity(folder_rows.len() + rows.len());
            let mut fl: Vec<(String, bool, Option<String>)> =
                Vec::with_capacity(folder_rows.len() + labels.len());
            for (r, l) in folder_rows {
                fr.push(r);
                fl.push(l);
            }
            fr.extend(rows);
            fl.extend(labels);
            (fr, fl)
        } else {
            // Search: matching bookmarks on top (visible without scrolling), matching folders after.
            for (r, l) in folder_rows {
                rows.push(r);
                labels.push(l);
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
        let profile_dir = UI.with(|c| c.borrow().as_ref().map(|u| u.profile_dir.clone()));
        clear_children(&ui.list);
        ui_kit::clear_dialog_rows_hover();
        for (i, (label, _is_folder, url)) in labels.iter().enumerate() {
            let Some(row) = rows.get(i) else { continue };
            let mut delegate = RmbBmRowButton::new(row.clone());
            let Some(btn) =
                label_button_create(Some(&mut delegate), Some(&CefString::from(label.as_str())))
            else {
                continue;
            };
            btn.set_horizontal_alignment(HorizontalAlignment::LEFT);
            if let Some(row_panel) =
                ui_kit::list_row(&btn, profile_dir.as_deref(), url.as_deref())
            {
                let mut rv = View::from(&row_panel);
                ui.list.add_child_view(Some(&mut rv));
            } else {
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

/// Add one header action to a dialog header: wrapped in the ui_kit hover plate when possible.
fn add_toolbar_chip(header: &Panel, button: &LabelButton) {
    if let Some(chip) = ui_kit::toolbar_button(button) {
        let mut v = View::from(&chip);
        header.add_child_view(Some(&mut v));
    } else {
        let mut v = View::from(button);
        header.add_child_view(Some(&mut v));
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

    // Fresh dialog: drop any hover plates / remembered surfaces from a previous manager window.
    ui_kit::clear_dialog_hover();
    ui_kit::clear_backgrounds();

    let mut filter_delegate = RmbBmFilterDelegate::new();
    let filter = textfield_create(Some(&mut filter_delegate)).expect("bm filter");
    ui_kit::search_field(&filter, "搜索书签：标题 / 网址 / 文件夹");

    let mut new_bookmark_delegate = RmbBmNewBookmarkButton::new();
    let new_bookmark_button = label_button_create(
        Some(&mut new_bookmark_delegate),
        Some(&CefString::from("新建书签")),
    )
    .expect("bm new bookmark");
    set_icon_states(&new_bookmark_button, 0xE710, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
    new_bookmark_button.set_tooltip_text(Some(&CefString::from("新建一条书签（可指定文件夹）")));

    let mut new_folder_delegate = RmbBmNewFolderButton::new();
    let new_folder_button = label_button_create(
        Some(&mut new_folder_delegate),
        Some(&CefString::from("新建文件夹")),
    )
    .expect("bm new folder");
    set_icon_states(&new_folder_button, 0xE710, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
    new_folder_button.set_tooltip_text(Some(&CefString::from("新建一个文件夹")));

    let mut import_delegate = RmbBmImportButton::new();
    let import_button = label_button_create(
        Some(&mut import_delegate),
        Some(&CefString::from("导入其它浏览器")),
    )
    .expect("bm import");
    set_icon_states(&import_button, 0xE896, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
    import_button.set_tooltip_text(Some(&CefString::from(
        "从其它浏览器导入收藏和已存密码，只在本机完成",
    )));
    let backup_button = backup_ui::make_bm_backup_button().expect("bm backup button");
    set_icon_states(&backup_button, 0xE715, ICON_GRAY, ICON_DARK, ICON_DARK, 14);

    let list = panel_create(None).expect("bm list");
    list.set_background_color(ui_theme::colors().bg);
    list.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        between_child_spacing: 2,
        inside_border_insets: Insets { top: 4, left: 6, bottom: 4, right: 6 },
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
    ui_kit::text_field(&title_field, "标题（书签标题 / 文件夹名称）");
    let mut url_delegate = RmbBmFieldDelegate::new();
    let url_field = textfield_create(Some(&mut url_delegate)).expect("bm url");
    ui_kit::text_field(&url_field, "网址（仅书签需要），如 https://example.com");
    let mut folder_delegate = RmbBmFieldDelegate::new();
    let folder_field = textfield_create(Some(&mut folder_delegate)).expect("bm folder");
    ui_kit::text_field(
        &folder_field,
        "文件夹：留空 = 收藏栏根目录；多级用 / 分隔，如 工作/项目",
    );

    let mut save_delegate = RmbBmSaveButton::new();
    let save_button = label_button_create(Some(&mut save_delegate), Some(&CefString::from("保存")))
        .expect("bm save");
    save_button.set_tooltip_text(Some(&CefString::from("保存修改 / 创建新项目（回车同效）")));
    let mut delete_delegate = RmbBmDeleteButton::new();
    let delete_button =
        label_button_create(Some(&mut delete_delegate), Some(&CefString::from("删除")))
            .expect("bm delete");
    delete_button.set_tooltip_text(Some(&CefString::from("删除选中的书签或文件夹（连同其中书签）")));

    let status = ui_kit::status_line("").expect("bm status");

    // header: search + toolbar buttons (32px plates, 8px apart)
    let header = panel_create(None).expect("bm header");
    header.set_background_color(ui_theme::colors().bg);
    let header_layout = header
        .set_to_box_layout(Some(&BoxLayoutSettings {
            horizontal: 1,
            between_child_spacing: 8,
            inside_border_insets: Insets { top: 0, left: 0, bottom: 0, right: 0 },
            cross_axis_alignment: AxisAlignment::CENTER,
            default_flex: 0,
            ..Default::default()
        }))
        .expect("bm header layout");
    let mut filter_view = View::from(&filter);
    header.add_child_view(Some(&mut filter_view));
    header_layout.set_flex_for_view(Some(&mut filter_view), 1);
    add_toolbar_chip(&header, &backup_button);
    add_toolbar_chip(&header, &import_button);
    add_toolbar_chip(&header, &new_bookmark_button);
    add_toolbar_chip(&header, &new_folder_button);

    let title_row = ui_kit::form_row("标题", &title_field, ui_theme::colors().surface_1).expect("bm title row");
    let url_row = ui_kit::form_row("网址", &url_field, ui_theme::colors().surface_1).expect("bm url row");
    let folder_row =
        ui_kit::form_row("文件夹", &folder_field, ui_theme::colors().surface_1).expect("bm folder row");

    // Form card: #F7F7F7 surface, 12px padding, fields 8px apart, primary save + danger delete.
    let card = panel_create(None).expect("bm form card");
    card.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        between_child_spacing: 8,
        inside_border_insets: Insets { top: 12, left: 12, bottom: 12, right: 12 },
        cross_axis_alignment: AxisAlignment::STRETCH,
        default_flex: 0,
        ..Default::default()
    }))
    .expect("bm form card layout");
    let card_view = View::from(&card);
    ui_kit::keep_surface(&card_view, ui_theme::colors().surface_1);
    for row in [&title_row, &url_row, &folder_row] {
        let mut v = View::from(row);
        card.add_child_view(Some(&mut v));
    }

    let actions = panel_create(None).expect("bm actions");
    actions
        .set_to_box_layout(Some(&BoxLayoutSettings {
            horizontal: 1,
            between_child_spacing: 8,
            inside_border_insets: Insets { top: 0, left: 0, bottom: 0, right: 0 },
            cross_axis_alignment: AxisAlignment::CENTER,
            default_flex: 0,
            ..Default::default()
        }))
        .expect("bm actions layout");
    let actions_view = View::from(&actions);
    ui_kit::keep_surface(&actions_view, ui_theme::colors().surface_1);
    let save_plate = ui_kit::primary_button(&save_button);
    if let Some(plate) = &save_plate {
        let mut v = View::from(plate);
        actions.add_child_view(Some(&mut v));
    } else {
        let mut v = View::from(&save_button);
        actions.add_child_view(Some(&mut v));
    }
    let delete_plate = ui_kit::danger_text_button(&delete_button, ui_theme::colors().surface_1);
    if let Some(plate) = &delete_plate {
        let mut v = View::from(plate);
        actions.add_child_view(Some(&mut v));
    } else {
        let mut v = View::from(&delete_button);
        actions.add_child_view(Some(&mut v));
    }
    let mut actions_child = View::from(&actions);
    card.add_child_view(Some(&mut actions_child));

    let root = panel_create(None).expect("bm root");
    root.set_background_color(ui_theme::colors().bg);
    let root_layout = root
        .set_to_box_layout(Some(&BoxLayoutSettings {
            horizontal: 0,
            cross_axis_alignment: AxisAlignment::STRETCH,
            between_child_spacing: 12,
            inside_border_insets: Insets { top: 12, left: 16, bottom: 12, right: 16 },
            default_flex: 0,
            ..Default::default()
        }))
        .expect("bm root layout");
    let mut header_view = View::from(&header);
    root.add_child_view(Some(&mut header_view));
    let mut scroll_view_v = View::from(&scroll);
    root.add_child_view(Some(&mut scroll_view_v));
    root_layout.set_flex_for_view(Some(&mut scroll_view_v), 1);
    let mut card_child = View::from(&card);
    root.add_child_view(Some(&mut card_child));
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

    let mut delegate = RmbBmWindowDelegate::new(RefCell::new(Some(root)), RefCell::new(0));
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
        // Native handle while the window is open: the hover poller keeps polling when the
        // manager (not the main window) is foreground.
        hwnd: RefCell<isize>,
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
            crate::apply_window_icon(window);
            window.set_title(Some(&CefString::from("收藏夹管理")));
            ui_kit::apply_dark_title_bar(window_handle_id(window));
            window.show();
            window.center_window(Some(&Size { width: 840, height: 660 }));
            ui_kit::settle_surfaces();
            let hwnd = window_handle_id(window);
            *self.hwnd.borrow_mut() = hwnd;
            ui_kit::track_dialog_window(hwnd);
            BM_UI.with(|cell| {
                if let Some(ui) = cell.borrow().as_ref() {
                    ui.filter.request_focus();
                }
            });
            bm_rebuild_rows();
        }
        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            let hwnd = *self.hwnd.borrow();
            ui_kit::untrack_dialog_window(hwnd);
            ui_kit::clear_dialog_hover();
            ui_kit::clear_backgrounds();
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
    SwitchSpace { space_id: u64 },
    Reopen { url: String },
    Visit { url: String },
}

struct HistRowView {
    title: String,
    subtitle: String,
    url: String,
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
        open_new_tab(ntp::NEWTAB_URL);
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
    list.set_background_color(ui_theme::colors().bg);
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
    root.set_background_color(ui_theme::colors().bg);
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
                    url: t.url.clone(),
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
                    url: v.url.clone(),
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
                    url: v.url.clone(),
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
            lbl.set_text_color(state, ui_theme::colors().text_inactive);
        }
        let mut v = View::from(&lbl);
        list.add_child_view(Some(&mut v));
    }
}

fn hist_add_row(list: &Panel, row: &HistRowView) {
    let Some(texts) = panel_create(None) else {
        return;
    };
    texts.set_background_color(ui_theme::colors().bg);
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
            title_btn.set_text_color(state, ui_theme::colors().text_heading);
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
            sub_btn.set_text_color(state, ui_theme::colors().text_muted);
        }
        let mut v = View::from(&sub_btn);
        texts.add_child_view(Some(&mut v));
    }

    let Some(row_panel) = panel_create(None) else {
        return;
    };
    row_panel.set_background_color(ui_theme::colors().bg);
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
    {
        let profile_dir = UI.with(|c| c.borrow().as_ref().map(|u| u.profile_dir.clone()));
        let bytes = profile_dir
            .as_ref()
            .and_then(|d| favicon::bytes_for_url(d, &row.url));
        let mut slot_delegate = RmbFaviconSlot::new(18, 24);
        if let Some(icon_btn) =
            label_button_create(Some(&mut slot_delegate), Some(&CefString::from("")))
        {
            icon_btn.set_tooltip_text(None);
            favicon::set_icon_image(&icon_btn, bytes.as_deref());
            let mut iv = View::from(&icon_btn);
            row_panel.add_child_view(Some(&mut iv));
        }
    }
    let mut texts_view = View::from(&texts);
    row_panel.add_child_view(Some(&mut texts_view));
    row_layout.set_flex_for_view(Some(&mut texts_view), 1);
    if row.closable {
        if let HistAction::OpenTab { tab_id, .. } = row.action {
            let mut close_delegate = RmbHistCloseButton::new(tab_id);
            if let Some(close_btn) =
                label_button_create(Some(&mut close_delegate), Some(&CefString::from("")))
            {
                close_btn.set_tooltip_text(Some(&CefString::from("关闭这个标签页")));
                set_icon_states(&close_btn, 0xE8BB, ICON_GRAY, ICON_DARK, ICON_DARK, 12);
                let mut v = View::from(&close_btn);
                row_panel.add_child_view(Some(&mut v));
            }
        }
    }
    let mut rv = View::from(&row_panel);
    list.add_child_view(Some(&mut rv));
}

/// Rows for the panel's 「空间」 section: every Space (name + tab count + incognito /
/// current marker) so the panel named "历史记录与空间" actually offers a Space switcher.
fn hist_space_rows(query: &str) -> Vec<HistRowView> {
    let q = query.trim().to_lowercase();
    UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return Vec::new();
        };
        let active = ui.active_space;
        let mut rows = Vec::new();
        for (si, space) in ui.spaces.iter().enumerate() {
            if !q.is_empty() && !space.name.to_lowercase().contains(&q) {
                continue;
            }
            let mut sub = format!("{} 个标签页", space.tabs.len());
            if space.incognito {
                sub.push_str(" · 无痕浏览");
            }
            if si == active {
                sub.push_str(" · 当前空间");
            }
            rows.push(HistRowView {
                title: space.name.clone(),
                subtitle: sub,
                url: space
                    .tabs
                    .iter()
                    .find(|t| Some(t.id) == space.active_id)
                    .map(|t| t.url.clone())
                    .unwrap_or_default(),
                action: HistAction::SwitchSpace { space_id: space.id },
                closable: false,
            });
        }
        rows
    })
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
    let spaces = hist_space_rows(&query);
    clear_children(&list);
    let mut any = false;
    if !spaces.is_empty() {
        hist_add_header(&list, "空间");
        for r in &spaces {
            hist_add_row(&list, r);
        }
        any = true;
    }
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
    if query.trim().is_empty() {
        // No history yet (first run / fresh profile): say so instead of silently omitting
        // the 历史记录 section, even while Spaces / open tabs are listed above.
        if hist.is_empty() {
            hist_add_header(&list, "还没有历史记录");
            hist_add_header(
                &list,
                "打开过的网页会出现在这里，也可以在上面的搜索框输入网址或关键词。",
            );
            any = true;
        }
        if !any {
            hist_add_header(&list, "还没有历史记录");
        }
    } else if !any {
        hist_add_header(&list, "没有匹配的标签页或历史记录");
        hist_add_header(&list, "按回车：按网址打开，或用 Bing 搜索。");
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
        HistAction::SwitchSpace { space_id } => {
            dbg_ui!("[rmb-hist] switch space={space_id}");
            close_history_panel();
            switch_space_now(space_id);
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
            Size { width: 32, height: 28 }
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
    struct RmbDragHandle {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 100, height: 28 }
        }
        // CEF drops every `SetBackgroundColor` on a theme change (it documents the reset on
        // this very callback). Re-apply our chrome colours on the next UI turn: that is what
        // keeps the active-tab pill #EBEBEB and the hover plates #F1F3F4 visible instead of
        // silently falling back to the theme white.
        fn on_theme_changed(&self, _view: Option<&mut View>) {
            let mut task = RmbRestyleTask::new();
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
    impl ButtonDelegate {}
}

// Re-applies the hand-painted chrome colours after CEF reset the view backgrounds.
wrap_task! {
    struct RmbRestyleTask {}
    impl Task {
        fn execute(&self) {
            ui_kit::repaint_backgrounds();
            UI.with(|cell| {
                if let Some(ui) = cell.borrow().as_ref() {
                    update_tab_styles(ui);
                }
            });
            restyle_agent_windows();
            refresh_hover_now();
        }
    }
}

wrap_task! {
    struct RmbHideBmTask {}
    impl Task {
        fn execute(&self) {
            toggle_bookmarks_bar();
        }
    }
}

wrap_task! {
    struct RmbToggleAgentPopoutTask {}
    impl Task {
        fn execute(&self) {
            toggle_agent_popout();
        }
    }
}

/// Flip the AI task pop-out setting (`/control/space?op=use` may pop the Agent window out),
/// persist it and repaint the toolbar toggle. Turning it ON also pops out Agent windows that
/// are currently hidden, since the task may already be running in the background.
fn toggle_agent_popout() {
    let on = settings_mutate(|s| s.agent_popout = !s.agent_popout).agent_popout;
    if on {
        let ids: Vec<u64> = AGENT_WINDOWS.with(|cell| {
            cell.borrow().iter().map(|w| w.space_id).collect()
        });
        for id in ids {
            focus_agent_window(id);
        }
    }
    UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            update_agent_popout_button(ui);
        }
    });
    dbg_ui!("[rmb-ui] agent popout={on}");
}

/// Flip the bookmarks bar setting (same switch as 设置 → 书签栏), persist, rebuild and update `藏/显`.
fn toggle_bookmarks_bar() {
    let shown = settings_mutate(|s| s.bookmarks_bar = !s.bookmarks_bar).bookmarks_bar;
    rebuild_bookmarks_bar_now();
    UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            update_hide_bm_button(ui);
        }
    });
    dbg_ui!("[rmb-ui] bookmarks bar visible={shown}");
}

/// Toggle the ego-style Space overview page inside the main window.
fn toggle_space_overview() {
    let open = UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|ui| ui.overview_open)
            .unwrap_or(false)
    });
    set_space_overview(!open);
}

/// Enter (true) or leave (false) the Space overview: hides the toolbar/bookmarks/page and
/// shows the card grid on the #F5F5F6 canvas, with the top bar switching to "N Space ⟳".
fn set_space_overview(open: bool) {
    let changed = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return false;
        };
        if ui.overview_open == open {
            return false;
        }
        ui.overview_open = open;
        ui.toolbar.set_visible(if open { 0 } else { 1 });
        ui.content.set_visible(if open { 0 } else { 1 });
        ui.overview_panel.set_visible(if open { 1 } else { 0 });
        if open {
            ui.find_bar.set_visible(0);
            ui.bookmarks_bar.set_visible(0);
        }
        rebuild_tab_bar(ui);
        update_tab_styles(ui);
        // 0.7.44: the main × means "back to the overview" in a Space view and "quit" on the
        // overview itself.
        ui.win_close_button.set_tooltip_text(Some(&CefString::from(if open {
            "退出浏览器"
        } else {
            "返回我的空间"
        })));
        true
    });
    if !changed {
        return;
    }
    if open {
        set_overview_notice("");
        close_space_preview();
        ensure_overview_page();
    } else {
        rebuild_bookmarks_bar_now();
        focus_active_page();
    }
    refresh_hover_now();
    dbg_ui!("[rmb-space] overview open={open}");
}

thread_local! {
    /// The embedded HTML view that renders the Space overview (built lazily on first open).
    static OVERVIEW_VIEW: RefCell<Option<BrowserView>> = const { RefCell::new(None) };
    /// One-line notice shown above the overview grid (e.g. why a close was refused).
    static OVERVIEW_NOTICE: RefCell<String> = const { RefCell::new(String::new()) };
}

fn set_overview_notice(msg: &str) {
    OVERVIEW_NOTICE.with(|cell| *cell.borrow_mut() = msg.to_string());
}

fn overview_notice() -> String {
    OVERVIEW_NOTICE.with(|cell| cell.borrow().clone())
}

/// Same protection as `/control/space?op=close` for the AI-driven case: while a task is
/// actively driving the browser, the user's close button in the overview is refused with
/// a hint to stop/take over first. After the user stopped or took over (or the task ended)
/// the human may close Spaces freely — the MCP guard still applies to AI callers.
fn overview_space_close_blocked() -> Option<String> {
    let now = control_now_ms();
    let mut st = control_state().lock().unwrap();
    tick_completed(&mut st, now);
    if (st.task_active || control_busy(&st)) && !st.stopped && !st.taken_over {
        Some("AI 正在操作，暂时不能关闭空间：先在底部任务条点「终止任务」或「接管」。".to_string())
    } else {
        None
    }
}

/// Snapshot of all Spaces for the overview page (active tab title / URL per Space).
/// 0.7.32: only Spaces with content, the live AI task Space, or a delegated (「AI 留下」)
/// Space are shown; empty ghost Spaces stay hidden. Falls back to the active Space when
/// everything would be filtered out. `index` keeps the original ui.spaces slot so the
/// overview links (space/<index> / close/<index>) still point at the right Space.
fn overview_snapshot() -> Vec<overview_page::OverviewSpace> {
    let snap = control_snapshot();
    let task_space = snap.task_space;
    let task_live = snap.task_active || snap.busy || snap.needs_user || snap.taken_over || snap.stopped;
    UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return Vec::new();
        };
        let current = ui.active_space;
        let mut visible: Vec<(usize, &SpaceState)> = ui
            .spaces
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                !s.tabs.is_empty()
                    || (s.id == task_space && task_live)
                    || s.ownership == "agentDelegatedToUser"
            })
            .collect();
        if visible.is_empty() {
            if let Some(s) = ui.spaces.get(current) {
                visible.push((current, s));
            }
        }
        visible
            .into_iter()
            .map(|(i, s)| {
                let active_tab = s
                    .active_id
                    .and_then(|id| s.tabs.iter().find(|t| t.id == id))
                    .or_else(|| s.tabs.first());
                let state = if s.id == task_space && snap.needs_user {
                    "needs_user"
                } else if s.id == task_space
                    && (snap.task_active || snap.busy)
                    && !snap.taken_over
                    && !snap.stopped
                {
                    "agent"
                } else {
                    ""
                };
                overview_page::OverviewSpace {
                    index: i,
                    name: s.name.clone(),
                    color: s.color,
                    ownership: s.ownership.clone(),
                    state: state.to_string(),
                    tabs: s.tabs.len(),
                    title: active_tab.map(|t| t.title.clone()).unwrap_or_default(),
                    url: active_tab.map(|t| t.url.clone()).unwrap_or_default(),
                    active: i == current,
                }
            })
            .collect()
    })
}

fn overview_data_url() -> String {
    let notice = overview_notice();
    // 0.7.32: no global header chip any more — each Space card carries its own state.
    let html = overview_page::render_with(&overview_snapshot(), "", &notice);
    format!(
        "data:text/html;charset=utf-8;base64,{}",
        B64.encode(html.as_bytes())
    )
}

fn focus_active_page() {
    let view = UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|ui| ui.active_tab().map(|t| t.browser_view.clone()))
    });
    if let Some(view) = view {
        View::from(&view).request_focus();
    }
}

/// Show the overview: create the embedded page view on first use, or reload it with a
/// fresh snapshot of the Spaces every time the overview opens / refreshes.
fn ensure_overview_page() {
    let url = overview_data_url();
    let existing = OVERVIEW_VIEW.with(|cell| cell.borrow().clone());
    if let Some(view) = existing {
        if let Some(frame) = view.browser().and_then(|b| b.main_frame()) {
            frame.load_url(Some(&CefString::from(url.as_str())));
            dbg_ui!("[rmb-overview] reload html data-url bytes={}", url.len());
            return;
        }
    }
    let context = UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|ui| ui.spaces.first().and_then(|s| s.context.clone()))
    });
    let Some(view) = create_browser_view(&url, context.as_ref()) else {
        dbg_ui!("[rmb-overview] create view failed");
        return;
    };
    let attached = UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return false;
        };
        let mut v = View::from(&view);
        ui.overview_panel.add_child_view(Some(&mut v));
        ui.overview_panel_layout.set_flex_for_view(Some(&mut v), 1);
        ui.overview_panel.set_background_color(ui_theme::colors().overview_bg);
        View::from(&ui.overview_panel).invalidate_layout();
        let pb = View::from(&ui.overview_panel).bounds();
        let vb = View::from(&view).bounds();
        dbg_ui!(
            "[rmb-overview] attached panel=({},{},{}x{}) view=({},{},{}x{})",
            pb.x, pb.y, pb.width, pb.height, vb.x, vb.y, vb.width, vb.height
        );
        true
    });
    if attached {
        OVERVIEW_VIEW.with(|cell| *cell.borrow_mut() = Some(view));
        dbg_ui!("[rmb-overview] built html data-url bytes={}", url.len());
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(450));
            let mut t = RmbOverviewActionTask::new("diag".to_string());
            post_task(ThreadId::UI, Some(&mut t));
        });
    }
}

fn reload_overview_page() {
    ensure_overview_page();
}

wrap_task! {
    struct RmbOverviewActionTask {
        action: String,
    }
    impl Task {
        fn execute(&self) {
            dbg_ui!("[rmb-overview] action {}", self.action);
            match self.action.as_str() {
                "refresh" => {
                    set_overview_notice("");
                    reload_overview_page();
                }
                "close" => set_space_overview(false),
                "open" => set_space_overview(true),
                "diag" => {
                    UI.with(|cell| {
                        let borrow = cell.borrow();
                        let Some(ui) = borrow.as_ref() else { return };
                        let pb = View::from(&ui.overview_panel).bounds();
                        dbg_ui!("[rmb-overview] diag panel=({},{},{}x{}) visible={}", pb.x, pb.y, pb.width, pb.height, ui.overview_panel.is_visible());
                        if let Some(v) = OVERVIEW_VIEW.with(|c| c.borrow().clone()) {
                            let vb = View::from(&v).bounds();
                            dbg_ui!("[rmb-overview] diag view=({},{},{}x{}) browser={}", vb.x, vb.y, vb.width, vb.height, v.browser().is_some());
                        }
                        for i in 0..ui.overview_panel.child_view_count() {
                            if let Some(c) = ui.overview_panel.child_view_at(i as i32) {
                                let b = c.bounds();
                                dbg_ui!("[rmb-overview] diag child {i} =({},{},{}x{}) visible={}", b.x, b.y, b.width, b.height, c.is_visible());
                            }
                        }
                        let db = View::from(&ui.drag_strip).bounds_in_screen();
                        dbg_ui!(
                            "[rmb-overview] diag drag_strip screen=({},{},{}x{}) inside(30)={}",
                            db.x,
                            db.y,
                            db.width,
                            db.height,
                            drag_strip_contains(db.x + 30, db.y + db.height / 2)
                        );
                    });
                }
                "new" => {
                    set_overview_notice("");
                    set_space_overview(false);
                    open_space_dialog();
                }
                other => {
                    if let Some(idx) = other
                        .strip_prefix("close/")
                        .and_then(|rest| rest.parse::<usize>().ok())
                    {
                        let id = UI.with(|cell| {
                            cell.borrow()
                                .as_ref()
                                .and_then(|ui| ui.spaces.get(idx).map(|s| s.id))
                        });
                        let Some(id) = id else {
                            set_overview_notice("这个空间已经不在了。");
                            reload_overview_page();
                            return;
                        };
                        if let Some(msg) = overview_space_close_blocked() {
                            set_overview_notice(&msg);
                            reload_overview_page();
                            return;
                        }
                        if close_space_now(id) {
                            set_overview_notice("");
                            dbg_ui!("[rmb-space] closed from overview idx={idx} id={id}");
                        } else {
                            set_overview_notice("至少保留一个空间，最后一个空间不能关闭。");
                            dbg_ui!("[rmb-space] overview close refused idx={idx} id={id}");
                        }
                        reload_overview_page();
                    } else if let Some(idx) = other
                        .strip_prefix("space/")
                        .and_then(|rest| rest.parse::<usize>().ok())
                    {
                        let exists = UI.with(|cell| {
                            cell.borrow()
                                .as_ref()
                                .map(|ui| idx < ui.spaces.len())
                                .unwrap_or(false)
                        });
                        if exists {
                            set_overview_notice("");
                            set_space_overview(false);
                            switch_space_index(idx);
                        }
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------- Space hover preview card
//
// 0.7.35: the card is an ego-style rounded layered window drawn by `space_preview.rs`
// (rounded white card + soft shadow + rounded real page thumbnail + name / title rows)
// instead of the 0.7.32 CEF Views strip of flat colour squares. Only the hover timing state
// machine stays here; `space_preview` owns the window, the thumbnail capture and the paint.

/// How long the cursor must rest on the ▦ Space button before the card appears.
const SPACE_PREVIEW_DELAY_MS: u128 = 110;
/// How long after leaving the button / card the card hides.
const SPACE_PREVIEW_LEAVE_MS: u128 = 130;

thread_local! {
    /// Whether the hover card is currently on screen.
    static SPACE_PREVIEW_SHOWN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Delay timer start (arm on enter / leave on exit).
    static SPACE_PREVIEW_SINCE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    /// Screen rect (DIP x, y, w, h) of the card on screen.
    static SPACE_PREVIEW_RECT: std::cell::Cell<(i32, i32, i32, i32)> = const { std::cell::Cell::new((0, 0, 0, 0)) };
}

/// Live CEF-logical → physical screen transform for the main window:
/// `((cef_x, cef_y), (client_x, client_y), scale)` measured from the tab bar's width vs the
/// Win32 client width — the same live ratio `map_screen_point_to_cef` uses, so a DPI change
/// after launch (RDP reconnect, scale switch) cannot misplace the hover card. `None` outside
/// the UI thread or before the layout exists.
#[cfg(windows)]
fn main_window_cef_transform() -> Option<((i32, i32), (i32, i32), f32)> {
    let hwnd = MAIN_WINDOW_HWND.load(Ordering::Relaxed);
    if hwnd == 0 {
        return None;
    }
    let mut origin = POINT::default();
    let mut rc = RECT::default();
    unsafe {
        if ClientToScreen(hwnd as _, &mut origin) == 0 || GetClientRect(hwnd as _, &mut rc) == 0 {
            return None;
        }
    }
    let cw = rc.right - rc.left;
    if cw <= 0 {
        return None;
    }
    UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let tb = View::from(&ui.tab_bar).bounds_in_screen();
        if tb.width <= 0 {
            return None;
        }
        Some(((tb.x, tb.y), (origin.x, origin.y), cw as f32 / tb.width as f32))
    })
}

#[cfg(not(windows))]
fn main_window_cef_transform() -> Option<((i32, i32), (i32, i32), f32)> {
    None
}

/// CEF logical (DIP) screen rect → physical-pixel screen rect for the main window.
fn cef_to_physical_rect(r: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    if let Some(((cx, cy), (ox, oy), s)) = main_window_cef_transform() {
        (
            ox + ((r.0 - cx) as f32 * s).round() as i32,
            oy + ((r.1 - cy) as f32 * s).round() as i32,
            (r.2 as f32 * s).round() as i32,
            (r.3 as f32 * s).round() as i32,
        )
    } else {
        let s = pill::dpi_scale();
        (
            (r.0 as f32 * s).round() as i32,
            (r.1 as f32 * s).round() as i32,
            (r.2 as f32 * s).round() as i32,
            (r.3 as f32 * s).round() as i32,
        )
    }
}

/// Everything the hover card shows for the active Space: its name/colour plus the active
/// tab's id, title, URL and cached favicon. `None` before the UI exists or with no Space.
fn space_preview_info() -> Option<space_preview::PreviewInfo> {
    UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let space = ui.spaces.get(ui.active_space)?;
        let tab = space
            .active_id
            .and_then(|id| space.tabs.iter().find(|t| t.id == id))
            .or_else(|| space.tabs.first());
        let (tab_id, title, url) = match tab {
            Some(t) => {
                let title = if !t.title.is_empty() {
                    t.title.clone()
                } else if !t.url.is_empty() {
                    t.url.clone()
                } else {
                    space_preview::NEWTAB_TITLE.to_string()
                };
                (t.id, title, t.url.clone())
            }
            None => (0u64, space_preview::NEWTAB_TITLE.to_string(), String::new()),
        };
        let is_ntp = url.is_empty() || ntp::is_newtab_url(&url);
        let host = favicon::host_key(&url);
        let favicon_png = if is_ntp { None } else { favicon::bytes_for_url(&ui.profile_dir, &url) };
        Some(space_preview::PreviewInfo {
            space_id: space.id,
            space_name: space.name.clone(),
            space_color: space.color,
            tab_id,
            title,
            url,
            is_ntp,
            host,
            favicon_png,
        })
    })
}

fn show_space_preview() -> bool {
    dbg_ui!("[rmb-space] preview show requested");
    let Some(info) = space_preview_info() else {
        dbg_ui!("[rmb-space] preview no info");
        return false;
    };
    let geo = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let chip = View::from(&ui.space_chip).bounds_in_screen();
        let page = View::from(&ui.content).bounds_in_screen();
        Some((chip, page))
    });
    let Some((chip, page)) = geo else {
        dbg_ui!("[rmb-space] preview no chip geo");
        return false;
    };
    // Anchor under the ▦ button, shifted right like ego, clamped to the window.
    let (win_right, win_bottom, win_left) = MAIN_WINDOW.with(|cell| {
        let borrow = cell.borrow();
        match borrow.as_ref() {
            Some(w) => {
                let r = w.client_area_bounds_in_screen();
                (r.x + r.width, r.y + r.height, r.x)
            }
            None => (chip.x + chip.width + 200, chip.y + 600, 0),
        }
    });
    let card_w = space_preview::CARD_W;
    let card_h = space_preview::CARD_H;
    let mut x = (chip.x + chip.width + 84).min(win_right - 14) - card_w;
    if x < win_left + 8 {
        x = win_left + 8;
    }
    let y = (chip.y + chip.height + 8).min(win_bottom - card_h - 8);
    SPACE_PREVIEW_RECT.with(|c| c.set((x, y, card_w, card_h)));

    let (px, py, pw, _ph) = cef_to_physical_rect((x, y, card_w, card_h));
    let scale = if card_w > 0 { pw as f32 / card_w as f32 } else { 1.0 };
    let page_phys = cef_to_physical_rect((page.x, page.y, page.width, page.height));
    let ok = space_preview::show(&info, (px, py), scale, page_phys);
    if ok {
        dbg_ui!("[rmb-space] hover preview shown at x={x} y={y} scale={scale:.2}");
    }
    ok
}

fn hide_space_preview() {
    if !SPACE_PREVIEW_SHOWN.with(|c| c.replace(false)) {
        return;
    }
    SPACE_PREVIEW_RECT.with(|c| c.set((0, 0, 0, 0)));
    space_preview::hide();
    dbg_ui!("[rmb-space] hover preview hidden");
}

/// Hide the hover card (leaving the window alive for reuse). Called when overview opens etc.
fn close_space_preview() {
    SPACE_PREVIEW_SINCE.with(|c| c.set(None));
    hide_space_preview();
}

/// Destroy the hover card window on app shutdown.
fn close_space_preview_window() {
    SPACE_PREVIEW_SINCE.with(|c| c.set(None));
    let was_shown = SPACE_PREVIEW_SHOWN.with(|c| c.replace(false));
    SPACE_PREVIEW_RECT.with(|c| c.set((0, 0, 0, 0)));
    if was_shown {
        space_preview::hide();
    }
    space_preview::destroy();
    dbg_ui!("[rmb-space] hover preview destroyed");
}

/// Delayed re-entry into the hover state machine. The cursor poller only posts a task
/// when the cursor *moves*, so with a resting cursor the show/leave delays must be
/// driven by a one-shot timer that re-evaluates the last known cursor position.
fn schedule_space_preview_tick(delay_ms: u64) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(delay_ms));
        let mut task = RmbPreviewTickTask::new(0);
        post_task(ThreadId::UI, Some(&mut task));
    });
}

wrap_task! {
    struct RmbPreviewTickTask {
        _tick: i32,
    }
    impl Task {
        fn execute(&self) {
            let (x, y, _pressed) = LAST_CURSOR.with(|c| c.get());
            let active = x > -10_000;
            update_space_preview(x, y, active);
        }
    }
}

/// Hover state machine, driven by the 40ms cursor poller on the UI thread.
fn update_space_preview(x: i32, y: i32, active: bool) {
    let chip = if active {
        UI.with(|cell| {
            let borrow = cell.borrow();
            let ui = borrow.as_ref()?;
            if ui.overview_open {
                return None;
            }
            Some(View::from(&ui.space_chip).bounds_in_screen())
        })
    } else {
        None
    };
    let Some(chip) = chip else {
        SPACE_PREVIEW_SINCE.with(|c| c.set(None));
        hide_space_preview();
        return;
    };
    let _ = (x, y, active, chip.x, chip.y, chip.width, chip.height);
    let over_chip =
        x >= chip.x && x < chip.x + chip.width && y >= chip.y && y < chip.y + chip.height;
    let shown = SPACE_PREVIEW_SHOWN.with(|c| c.get());
    let (rx, ry, rw, rh) = SPACE_PREVIEW_RECT.with(|c| c.get());
    let over_card = shown && rw > 0 && x >= rx && x < rx + rw && y >= ry && y < ry + rh;
    if over_chip && !shown {
        enum Step { Armed, Wait(u64), Ready }
        let step = SPACE_PREVIEW_SINCE.with(|c| match c.get() {
            None => {
                c.set(Some(Instant::now()));
                Step::Armed
            }
            Some(t) => {
                let e = t.elapsed().as_millis();
                if e >= SPACE_PREVIEW_DELAY_MS {
                    Step::Ready
                } else {
                    Step::Wait((SPACE_PREVIEW_DELAY_MS - e) as u64 + 8)
                }
            }
        });
        match step {
            Step::Armed => schedule_space_preview_tick(SPACE_PREVIEW_DELAY_MS as u64),
            Step::Wait(ms) => schedule_space_preview_tick(ms),
            Step::Ready => {
                SPACE_PREVIEW_SINCE.with(|c| c.set(None));
                if show_space_preview() {
                    SPACE_PREVIEW_SHOWN.with(|c| c.set(true));
                }
            }
        }
        return;
    }
    if shown {
        if over_chip || over_card {
            SPACE_PREVIEW_SINCE.with(|c| c.set(None));
            return;
        }
        enum Step { Armed, Wait(u64), Ready }
        let step = SPACE_PREVIEW_SINCE.with(|c| match c.get() {
            None => {
                c.set(Some(Instant::now()));
                Step::Armed
            }
            Some(t) => {
                let e = t.elapsed().as_millis();
                if e >= SPACE_PREVIEW_LEAVE_MS {
                    Step::Ready
                } else {
                    Step::Wait((SPACE_PREVIEW_LEAVE_MS - e) as u64 + 8)
                }
            }
        });
        match step {
            Step::Armed => schedule_space_preview_tick(SPACE_PREVIEW_LEAVE_MS as u64),
            Step::Wait(ms) => schedule_space_preview_tick(ms),
            Step::Ready => {
                SPACE_PREVIEW_SINCE.with(|c| c.set(None));
                hide_space_preview();
            }
        }
        return;
    }
    SPACE_PREVIEW_SINCE.with(|c| c.set(None));
}

wrap_button_delegate! {
    struct RmbOverviewTitleLabel {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 92, height: 28 }
        }
    }
    impl ButtonDelegate {}
}

wrap_button_delegate! {
    struct RmbOverviewSpacer {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 40, height: 28 }
        }
    }
    impl ButtonDelegate {}
}

wrap_button_delegate! {
    struct RmbOverviewRefreshButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 28, height: 28 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            let mut task = RmbOverviewActionTask::new("refresh".to_string());
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

wrap_button_delegate! {
    struct RmbOverviewUpdateButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 72, height: 28 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            start_manual_update_check();
        }
    }
}

wrap_button_delegate! {
    struct RmbHideBmButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 28, height: 28 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            let mut task = RmbHideBmTask::new();
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

wrap_button_delegate! {
    struct RmbAgentPopoutButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 28, height: 28 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            let mut task = RmbToggleAgentPopoutTask::new();
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

wrap_button_delegate! {
    struct RmbSpaceGridButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 30, height: 28 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            toggle_space_overview();
        }
    }
}

wrap_button_delegate! {
    struct RmbWinMinButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 36, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            MAIN_WINDOW.with(|cell| {
                if let Some(win) = cell.borrow().as_ref() {
                    win.minimize();
                }
            });
        }
    }
}

/// Update the maximize/restore glyph to match the current window state.
fn refresh_max_button() {
    #[cfg(windows)]
    let maximized = main_window_hwnd().map(|h| unsafe { IsZoomed(h) != 0 }).unwrap_or(false);
    #[cfg(not(windows))]
    let maximized = main_window_is_maximized();
    UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            let glyph = if maximized { 0xE923u32 } else { 0xE922u32 };
            set_icon_states(&ui.win_max_button, glyph, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
            ui.win_max_button.set_tooltip_text(Some(&CefString::from(
                if maximized { "还原" } else { "最大化" },
            )));
        }
    });
}

wrap_button_delegate! {
    struct RmbWinMaxButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 36, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            toggle_maximize_restore();
        }
    }
}

wrap_button_delegate! {
    struct RmbWinCloseButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 36, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            // 0.7.44: × in a Space view = back to 「我的空间」 overview; × on the overview
            // itself is the real "quit the browser".
            let overview = UI.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map(|ui| ui.overview_open)
                    .unwrap_or(false)
            });
            match space_close::main_close_action(overview) {
                space_close::MainCloseAction::BackToOverview => {
                    let mut task = RmbMainBackToOverviewTask::new();
                    post_task(ThreadId::UI, Some(&mut task));
                }
                space_close::MainCloseAction::Quit => {
                    MAIN_WINDOW.with(|cell| {
                        if let Some(win) = cell.borrow().as_ref() {
                            win.close();
                        }
                    });
                }
            }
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

struct SpaceDialogUi {
    window: Option<Window>,
    name: Textfield,
    preview: LabelButton,
    status: LabelButton,
    pending_color: u32,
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

fn open_space_dialog() {
    // Pre-fill values from the current state of the Spaces.
    let (name_text, color, next_name) = UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return (String::new(), SPACE_COLORS[0].0, "Space 1".to_string());
        };
        let next_name = format!("Space {}", ui.next_space_id + 1);
        let color = SPACE_COLORS[ui.spaces.len() % SPACE_COLORS.len()].0;
        (next_name.clone(), color, next_name)
    });

    let existing = SPACE_DIALOG.with(|cell| cell.borrow().as_ref().map(|u| u.window.clone()));
    if let Some(win) = existing.flatten() {
        if win.is_closed() == 0 {
            SPACE_DIALOG.with(|cell| {
                if let Some(ui) = cell.borrow_mut().as_mut() {
                    ui.name.set_text(Some(&CefString::from(name_text.as_str())));
                    ui.pending_color = color;
                    space_dialog_set_preview(ui);
                    set_label_text(&ui.status, "");
                }
            });
            win.set_title(Some(&CefString::from("新建空间")));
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
        status.set_text_color(state, ui_theme::colors().text_inactive);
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
        hint.set_text_color(state, ui_theme::colors().text_inactive);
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
        w.set_title(Some(&CefString::from("新建空间")));
        SPACE_DIALOG.with(|cell| {
            if let Some(ui) = cell.borrow_mut().as_mut() {
                ui.window = Some(w.clone());
            }
        });
        dbg_ui!("[rmb-space] dialog opened");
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

fn space_dialog_set_status(text: &str) {    SPACE_DIALOG.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            set_label_text(&ui.status, text);
        }
    });
}

fn space_dialog_save() {
    let Some((name, color)) = SPACE_DIALOG.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        Some((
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
    let mut task = RmbAddSpaceNamedTask::new(name, color);
    post_task(ThreadId::UI, Some(&mut task));
    space_dialog_close_now();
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
            crate::apply_window_icon(window);
            ui_kit::apply_dark_title_bar(window_handle_id(window));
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
            Size { width: 30, height: 32 }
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

/// 0.7.8 微信/腾讯云登录页的「本地网络访问权限」：本机回环（127.0.0.1 / localhost）默认放行。
/// 网页连本机应用（微信快捷登录、本地开发工具等）不必先撞上「未开启本地网络访问权限」，
/// 也不再弹出含糊的「其他权限」框；局域网设备（192.168.x / 10.x）仍按站点逐个询问。
fn grant_loopback_network(ctx: &RequestContext) {
    // CEF: requesting_url + top_level_url 都为空 => SetDefaultContentSetting（对所有站点生效）；
    // 传 "*" 会被当成无效 URL 直接忽略。该调用是异步派发到 UI 线程的。
    let empty = CefString::from("");
    for ty in [ContentSettingTypes::LOOPBACK_NETWORK] {
        ctx.set_content_setting(Some(&empty), Some(&empty), ty, ContentSettingValues::ALLOW);
    }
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
    if let Some(c) = &ctx {
        grant_loopback_network(c);
    }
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

/// Create the chip panel, title button and close button for one tab. `title` is already the
/// final label text (`tab_label`); pinned tabs hide the close button and use a narrower chip.
fn make_tab_widgets(
    id: u64,
    title: &str,
    pinned: bool,
) -> Option<(Panel, LabelButton, LabelButton, LabelButton, LabelButton)> {
    // 16px site icon slot (grey globe until a favicon is cached; clicking activates the tab).
    let mut icon_delegate = RmbTabIconButton::new(id);
    let icon_button = label_button_create(Some(&mut icon_delegate), Some(&CefString::from("")))?;
    icon_button.set_tooltip_text(Some(&CefString::from(title)));
    favicon::set_icon_image(&icon_button, None);

    let mut title_delegate = RmbTabTitleButton::new(id, pinned);
    let title_button =
        label_button_create(Some(&mut title_delegate), Some(&CefString::from(title)))?;
    title_button.set_tooltip_text(Some(&CefString::from(title)));

    // 14px audio indicator (speaker / muted) — hidden unless the tab plays or is muted.
    let mut audio_delegate = RmbTabAudioButton::new(id);
    let audio_button =
        label_button_create(Some(&mut audio_delegate), Some(&CefString::from("")))?;
    audio_button.set_background_color(ui_theme::colors().tab_inactive);
    set_icon_states(&audio_button, 0xE767, ICON_GRAY, ICON_DARK, ICON_DARK, 14);
    audio_button.set_tooltip_text(Some(&CefString::from("正在播放声音（点击静音）")));
    audio_button.set_visible(0);

    let mut close_delegate = RmbTabCloseButton::new(id);
    let close_button =
        label_button_create(Some(&mut close_delegate), Some(&CefString::from("")))?;
    close_button.set_tooltip_text(Some(&CefString::from("Close tab")));
    set_icon_states(&close_button, 0xE8BB, ICON_GRAY, ICON_DARK, ICON_DARK, 14);
    if pinned {
        close_button.set_visible(0);
        title_button.set_visible(0);
    }

    let tab_panel = panel_create(None)?;
    tab_panel.set_background_color(ui_theme::colors().tab_inactive);
    let _layout = tab_panel.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_horizontal_spacing: 6,
        inside_border_vertical_spacing: 3,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut icon_view = View::from(&icon_button);
    tab_panel.add_child_view(Some(&mut icon_view));
    let mut title_view = View::from(&title_button);
    tab_panel.add_child_view(Some(&mut title_view));
    let mut audio_view = View::from(&audio_button);
    tab_panel.add_child_view(Some(&mut audio_view));
    let mut close_view = View::from(&close_button);
    tab_panel.add_child_view(Some(&mut close_view));

    Some((tab_panel, icon_button, title_button, audio_button, close_button))
}

/// Register an already-created BrowserView as a new tab in the Space `space_id` (0.7.32).
/// Used by popup handling (`target=_blank` / `window.open`) so the new page stays in the
/// Space that opened it instead of landing in whichever Space the main window shows:
/// - an Agent task Space routes to its dedicated Agent window (`register_agent_tab`);
/// - the main window's active Space behaves like `register_new_tab_ex` (tab chip + activate);
/// - another user Space only gets the tab entry (its tab bar is rebuilt when switched to).
/// Returns None when the Space no longer exists.
fn register_new_tab_in_space_ex(
    space_id: u64,
    browser_view: BrowserView,
    url: &str,
    title: Option<&str>,
    activate: bool,
) -> Option<u64> {
    let is_agent = UI.with(|cell| {
        let borrow = cell.borrow();
        borrow
            .as_ref()
            .and_then(|ui| {
                ui.space_index_of(space_id)
                    .map(|i| ui.spaces[i].origin == "agent" || agent_window_exists(space_id))
            })
            .unwrap_or(false)
    });
    if is_agent {
        let _ = ensure_agent_window_for(space_id);
        return register_agent_tab(space_id, browser_view, url);
    }
    let (id, is_main_active, overview_open, insert_index, incognito) = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        let idx = ui.space_index_of(space_id)?;
        ui.next_tab_id += 1;
        let is_main_active = idx == ui.active_space;
        let overview_open = ui.overview_open;
        let space = &ui.spaces[idx];
        Some((ui.next_tab_id, is_main_active, overview_open, space.tabs.len(), space.incognito))
    })?;

    let browser_id = browser_view.browser().map(|b| b.identifier());
    let full_title = title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| title_from_url(url));
    let initial_title = tab_label(&full_title, false);
    dbg_ui!(
        "[rmb-tab] register in space={space_id} id={id} insert_index={insert_index} browser_id={browser_id:?} main_active={is_main_active}"
    );
    let (tab_panel, icon_button, title_button, audio_button, close_button) =
        make_tab_widgets(id, &initial_title, false)?;
    let mut panel_view = View::from(&tab_panel);
    let entry = TabEntry {
        id,
        browser_view,
        browser_id,
        tab_panel,
        icon_button,
        title_button,
        audio_button,
        close_button,
        title: full_title,
        url: url.to_string(),
        incognito,
        zoom: 0.0,
        pinned: false,
        audible: false,
        muted: false,
    };

    let inserted = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return false;
        };
        let Some(idx) = ui.space_index_of(space_id) else {
            return false;
        };
        if is_main_active && !overview_open {
            // Tabs go after the two leading chips and before the "+" button at the end.
            ui.tab_bar.add_child_view_at(
                Some(&mut panel_view),
                insert_index as i32 + TAB_BAR_LEADING,
            );
        }
        let space = &mut ui.spaces[idx];
        space.tabs.push(entry);
        if space.active_id.is_none() {
            space.active_id = Some(id);
        }
        if is_main_active && !overview_open {
            if let Some(t) = space.tabs.last() {
                let normal = if space.active_id == Some(t.id) {
                    ui_theme::colors().tab_active
                } else {
                    ui_theme::colors().tab_inactive
                };
                register_tab_hover(&View::from(&t.tab_panel), &t.tab_panel, t.id, normal);
            }
            layout_tab_bar(ui, false);
        }
        true
    });
    if !inserted {
        return None;
    }
    dbg_ui!("[rmb-tab] inserted in space={space_id} id={id} activate={activate}");
    favicon::apply_cached_to_tab(id);
    if activate && is_main_active && !overview_open {
        activate_tab(id);
        dbg_ui!("[rmb-tab] activated id={id} in space={space_id}");
    }
    session_save();
    Some(id)
}

/// Pure lookup for popup ownership (0.7.32): which Space owns the browser that opened a
/// popup? `spaces` is `(space_id, browser ids of that Space's tabs)` in UI order; ids <= 0
/// (unknown browser) never match.
fn resolve_popup_owner(spaces: &[(u64, Vec<i32>)], parent_browser_id: i32) -> Option<u64> {
    if parent_browser_id <= 0 {
        return None;
    }
    spaces
        .iter()
        .find(|(_, ids)| ids.iter().any(|id| *id == parent_browser_id))
        .map(|(sid, _)| *sid)
}

enum PopupLookup {
    /// The popup's opener belongs to this Space.
    Owner(u64),
    /// Opener is unknown (e.g. a popup without an opener): fall back to the active Space.
    NoOwner,
    /// The UI state is borrowed right now (re-entrant callback): defer one UI turn.
    Busy,
}

fn popup_owner_lookup(parent_browser_id: i32, parent_view: Option<&BrowserView>) -> PopupLookup {
    UI.try_with(|cell| {
        let Ok(borrow) = cell.try_borrow() else {
            return PopupLookup::Busy;
        };
        let Some(ui) = borrow.as_ref() else {
            return PopupLookup::NoOwner;
        };
        let ids: Vec<(u64, Vec<i32>)> = ui
            .spaces
            .iter()
            .map(|s| {
                (
                    s.id,
                    s.tabs
                        .iter()
                        .map(|t| {
                            t.browser_id
                                .or_else(|| t.browser_view.browser().map(|b| b.identifier()))
                                .unwrap_or(-1)
                        })
                        .collect(),
                )
            })
            .collect();
        if let Some(sid) = resolve_popup_owner(&ids, parent_browser_id) {
            return PopupLookup::Owner(sid);
        }
        // Browser ids can be unknown before the browser is created: fall back to comparing
        // the opener's BrowserView handle itself.
        if let Some(bv) = parent_view {
            if let Some((si, _)) = ui.locate(-1, Some(bv)) {
                return PopupLookup::Owner(ui.spaces[si].id);
            }
        }
        PopupLookup::NoOwner
    })
    .unwrap_or(PopupLookup::Busy)
}

/// Register a popup (`target=_blank` / `window.open`) in the Space that opened it (0.7.32).
/// Returns true when the popup became a tab (or was deferred); false lets the caller fall
/// back to a separate window (DevTools).
fn register_popup_tab(
    parent_browser_id: i32,
    parent_view: Option<BrowserView>,
    popup: BrowserView,
    url: &str,
) -> bool {
    match popup_owner_lookup(parent_browser_id, parent_view.as_ref()) {
        PopupLookup::Owner(space_id) => {
            dbg_ui!("[rmb-popup] owner space={space_id} url={url}");
            register_new_tab_in_space_ex(space_id, popup, url, None, true).is_some()
        }
        PopupLookup::NoOwner => {
            dbg_ui!("[rmb-popup] no opener space; falling back to active space url={url}");
            register_new_tab(popup, url).is_some()
        }
        PopupLookup::Busy => {
            dbg_ui!("[rmb-popup] UI busy; deferring popup registration url={url}");
            let mut task =
                RmbPopupRegisterTask::new(parent_browser_id, parent_view, popup, url.to_string());
            post_task(ThreadId::UI, Some(&mut task));
            true
        }
    }
}

wrap_task! {
    struct RmbPopupRegisterTask {
        parent_browser_id: i32,
        parent_view: Option<BrowserView>,
        popup: BrowserView,
        url: String,
    }
    impl Task {
        fn execute(&self) {
            let _ = register_popup_tab(
                self.parent_browser_id,
                self.parent_view.clone(),
                self.popup.clone(),
                &self.url,
            );
        }
    }
}

/// Register an already-created BrowserView as a new tab in the active space, and activate it.
fn register_new_tab(browser_view: BrowserView, url: &str) -> Option<u64> {
    register_new_tab_ex(browser_view, url, None, true)
}

/// Register an already-created BrowserView as a new tab in the active Space.
/// `title` overrides the URL-derived initial title (used when restoring a saved tab);
/// `activate == false` only adds the tab chip and leaves the view out of the content host,
/// so CEF does not create its browser until the tab is first shown.
fn register_new_tab_ex(
    browser_view: BrowserView,
    url: &str,
    title: Option<&str>,
    activate: bool,
) -> Option<u64> {
    let (id, insert_index, incognito) = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        ui.next_tab_id += 1;
        let space = ui.active_space_ref()?;
        Some((ui.next_tab_id, space.tabs.len(), space.incognito))
    })?;

    let browser_id = browser_view.browser().map(|b| b.identifier());
    let full_title = title
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .unwrap_or_else(|| title_from_url(url));
    let initial_title = tab_label(&full_title, false);
    dbg_ui!("[rmb-tab] register id={id} insert_index={insert_index} browser_id={browser_id:?}");
    let (tab_panel, icon_button, title_button, audio_button, close_button) =
        make_tab_widgets(id, &initial_title, false)?;
    let mut panel_view = View::from(&tab_panel);
    let entry = TabEntry {
        id,
        browser_view,
        browser_id,
        tab_panel,
        icon_button,
        title_button,
        audio_button,
        close_button,
        title: full_title,
        url: url.to_string(),
        incognito,
        zoom: 0.0,
        pinned: false,
        audible: false,
        muted: false,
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
        // New tabs join the bar without a rebuild, so register their hover pill here.
        if let Some(t) = space.tabs.last() {
            let normal = if space.active_id == Some(t.id) {
                ui_theme::colors().tab_active
            } else {
                ui_theme::colors().tab_inactive
            };
            register_tab_hover(&View::from(&t.tab_panel), &t.tab_panel, t.id, normal);
        }
        layout_tab_bar(ui, false);
        true
    });
    if !inserted {
        return None;
    }
    dbg_ui!("[rmb-tab] inserted id={id} activate={activate}");
    favicon::apply_cached_to_tab(id);

    if activate {
        activate_tab(id);
        dbg_ui!("[rmb-tab] activated id={id}");
    }
    session_save();
    dbg_ui!("[rmb-tab] session saved id={id}");
    Some(id)
}

// Open a saved group of tabs (one saved tab = url + title) in the active Space, one tab per
// UI turn, and finally activate the saved active tab.
//
// Why one tab per turn and only the active tab attached to the content host: CEF creates a
// BrowserView's browser lazily when the view is added to the views hierarchy. Creating one
// view and swapping it into the content host while the previous view's browser was still
// being created (two tabs built in the same event-loop turn) crashed libcef inside its view
// swap; building the views on separate turns and attaching only the tab that is actually
// shown avoids that path entirely (other restored tabs stay unloaded until first clicked).
wrap_task! {
    struct RmbOpenTabsTask {
        // (url, title) of each saved tab, in tab order.
        tabs: Vec<(String, String)>,
        // Next entry to create.
        index: usize,
        // Saved active tab index.
        active: usize,
        // Retries used for the current entry (request context may still be initialising).
        attempts: u32,
        // Tab ids created so far.
        ids: Vec<u64>,
    }

    impl Task {
        fn execute(&self) {
            if self.index >= self.tabs.len() {
                if let Some(&id) = self.ids.get(self.active.min(self.ids.len().saturating_sub(1))) {
                    dbg_ui!("[rmb-tab] restore batch created={} activating id={id}", self.ids.len());
                    activate_tab(id);
                    session_save();
                } else {
                    dbg_ui!("[rmb-tab] restore batch created nothing; opening a new tab page");
                    open_new_tab(ntp::NEWTAB_URL);
                }
                return;
            }
            let (url, title) = &self.tabs[self.index];
            let context = UI.with(|cell| {
                let borrow = cell.borrow();
                let ui = borrow.as_ref()?;
                let space = ui.active_space_ref()?;
                space.context.clone()
            });
            let load_url = ntp::resolve_nav_url(url);
            if let Some(browser_view) = create_browser_view(&load_url, context.as_ref()) {
                let mut ids = self.ids.clone();
                if let Some(id) = register_new_tab_ex(browser_view, url, Some(title.as_str()), false)
                {
                    ids.push(id);
                }
                let mut next = RmbOpenTabsTask::new(
                    self.tabs.clone(),
                    self.index + 1,
                    self.active,
                    0,
                    ids,
                );
                post_task(ThreadId::UI, Some(&mut next));
            } else if self.attempts < 100 {
                dbg_ui!(
                    "[rmb-tab] restore batch view not ready index={} attempt={} url={url}",
                    self.index,
                    self.attempts
                );
                let mut retry = RmbOpenTabsTask::new(
                    self.tabs.clone(),
                    self.index,
                    self.active,
                    self.attempts + 1,
                    self.ids.clone(),
                );
                match task_runner_get_for_thread(ThreadId::UI) {
                    Some(runner) => {
                        runner.post_delayed_task(Some(&mut retry), 100);
                    }
                    None => {
                        post_task(ThreadId::UI, Some(&mut retry));
                    }
                }
            }
        }
    }
}

/// Restore a saved tab list into the active Space (see `RmbOpenTabsTask`).
fn open_restored_tabs(tabs: Vec<session::Tab>, active_idx: usize) {
    let entries: Vec<(String, String)> = tabs
        .into_iter()
        .map(|t| (t.url, t.title))
        .collect();
    if entries.is_empty() {
        open_new_tab(ntp::NEWTAB_URL);
        return;
    }
    let active = active_idx.min(entries.len() - 1);
    dbg_ui!("[rmb-tab] restore batch start tabs={} active={active}", entries.len());
    let mut task = RmbOpenTabsTask::new(entries, 0, active, 0, Vec::new());
    post_task(ThreadId::UI, Some(&mut task));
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

/// Open a new tab in the Space `space_id`. AI task Spaces route to their own Agent window
/// (never touching the user's active Space); other Spaces keep the old switch-then-open path.
/// Falls back to None when the id is unknown.
fn open_new_tab_in_space(space_id: u64, url: &str) -> Option<u64> {
    let is_agent = UI.with(|cell| {
        let borrow = cell.borrow();
        borrow
            .as_ref()
            .and_then(|ui| {
                ui.space_index_of(space_id)
                    .map(|i| ui.spaces[i].origin == "agent" || agent_window_exists(space_id))
            })
            .unwrap_or(false)
    });
    if is_agent {
        return open_new_tab_in_agent_space(space_id, url, 0);
    }
    let switched = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        let idx = ui.space_index_of(space_id)?;
        if ui.active_space != idx {
            ui.active_space = idx;
            rebuild_tab_bar(ui);
            update_tab_styles(ui);
            session_save_now(ui);
        }
        Some(())
    });
    if switched.is_none() {
        dbg_ui!("[rmb-space] open in space {space_id} failed: unknown space");
        return None;
    }
    open_new_tab(url)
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
    let load_url = ntp::resolve_nav_url(url);
    match create_browser_view(&load_url, context.as_ref()) {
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

/// Open a separate top-level window with a single browser view (Ctrl+N / links in new window).
/// It shares the active Space's login context, so cookies and logins match the main window.
fn open_extra_window(url: &str) {
    let context = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let space = ui.active_space_ref()?;
        if space.incognito {
            space.incognito_ctx.clone().or_else(create_incognito_context)
        } else {
            space.context.clone()
        }
    });
    let load_url = ntp::resolve_nav_url(url);
    let Some(view) = create_browser_view(&load_url, context.as_ref()) else {
        dbg_ui!("[rmb-window] create browser view failed url={url}");
        return;
    };
    let browser_id = view.browser().map(|b| b.identifier()).unwrap_or(-1);
    let mut wd = RmbWindowDelegate::new(
        RefCell::new(Some(view.clone())),
        RefCell::new(None),
        RefCell::new(None),
        ShowState::NORMAL,
    );
    let win = window_create_top_level(Some(&mut wd));
    EXTRA_WINDOWS.with(|cell| {
        cell.borrow_mut().push(ExtraWindow {
            browser_id,
            window: win,
            _view: view,
        })
    });
    dbg_ui!("[rmb-window] extra window browser={browser_id} url={url}");
}

// ---------------------------------------------------------------- detached (torn-off) windows
//
// A tab torn out of the tab strip becomes a normal browser window: its own tab strip (single
// tab pill) + toolbar (back / forward / reload / address bar) above the live BrowserView.
// The OS frame stays (native caption: drag, resize, min/max/close), so only the page chrome is
// built here. Handles live in `DETACHED`, keyed by a monotonic `dw_id` that every delegate
// captures; page title / URL updates are routed here from `handle_title_change` /
// `handle_address_change` when the browser is not a tab of the main window.

struct DetachedWindow {
    dw_id: u64,
    browser_id: i32,
    window: Option<Window>,
    /// The live page view; None for an Agent task window created before its first tab exists.
    view: Option<BrowserView>,
    tab_panel: Panel,
    tab_icon: LabelButton,
    tab_title: LabelButton,
    tab_close: LabelButton,
    address: Textfield,
    #[allow(dead_code)]
    back: LabelButton,
    #[allow(dead_code)]
    forward: LabelButton,
    #[allow(dead_code)]
    reload: LabelButton,
    title: String,
    url: String,
    profile_dir: PathBuf,
    /// Some(space_id) when this chrome belongs to a dedicated Agent task window rather than a
    /// torn-off tab window (same tab strip + toolbar + address bar, but the window title stays
    /// the Space name and closing it ends the task).
    agent_space: Option<u64>,
}

thread_local! {
    static DETACHED: RefCell<Vec<DetachedWindow>> = const { RefCell::new(Vec::new()) };
    static NEXT_DW_ID: Cell<u64> = const { Cell::new(1) };
}

fn detached_browser(dw_id: u64) -> Option<Browser> {
    DETACHED.with(|cell| {
        cell.borrow()
            .iter()
            .find(|d| d.dw_id == dw_id)
            .and_then(|d| d.view.as_ref())
            .and_then(|v| v.browser())
    })
}

fn close_detached_window(dw_id: u64) {
    let win = DETACHED.with(|cell| {
        cell.borrow()
            .iter()
            .find(|d| d.dw_id == dw_id)
            .and_then(|d| d.window.clone())
    });
    if let Some(win) = win {
        if win.is_closed() == 0 {
            win.close();
        }
        return;
    }
    DETACHED.with(|cell| {
        if let Some(d) = cell.borrow().iter().find(|d| d.dw_id == dw_id) {
            if let Some(b) = d.view.as_ref().and_then(|v| v.browser()) {
                if let Some(h) = b.host() {
                    h.close_browser(1);
                }
            }
        }
    });
}

/// 0.7.33: the user drove the Agent window's own chrome (address bar submit / back / forward
/// / reload) while the AI owned its page. Treated as a manual takeover (mode 3) so the shield
/// cannot be bypassed through the address bar and the AI stops driving a page the user just
/// changed (calls are refused `user_takeover` until they click 「交还给 Agent」).
/// Returns true when the takeover happened. UI thread only.
fn agent_chrome_takeover(dw_id: u64) -> bool {
    let space_id = DETACHED.with(|cell| {
        cell.borrow()
            .iter()
            .find(|d| d.dw_id == dw_id)
            .and_then(|d| d.agent_space)
    });
    let Some(space_id) = space_id else {
        return false;
    };
    let snap = control_snapshot();
    if !agent_owns_input(&snap) || snap.task_space != space_id {
        return false;
    }
    {
        let now = control_now_ms();
        let mut st = control_state().lock().unwrap();
        tick_completed(&mut st, now);
        let busy = control_busy(&st);
        if !apply_takeover(&mut st, busy) {
            return false;
        }
        st.shield_hint_until_ms = None;
    }
    rmb_log!("[rmb-shield] agent chrome action -> user takeover space={space_id} dw={dw_id}");
    apply_control_ui();
    true
}

wrap_task! {
    struct RmbAgentChromeTakeoverTask {
        dw_id: u64,
    }
    impl Task {
        fn execute(&self) {
            agent_chrome_takeover(self.dw_id);
        }
    }
}

/// Posted from the Agent window's chrome delegates (never runs CEF view updates directly
/// inside a button callback).
fn post_agent_chrome_takeover(dw_id: u64) {
    let mut task = RmbAgentChromeTakeoverTask::new(dw_id);
    post_task(ThreadId::UI, Some(&mut task));
}

wrap_button_delegate! {
    struct RmbDwCloseTab {
        dw_id: u64,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 24, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            dbg_ui!("[rmb-dw] close tab dw={}", self.dw_id);
            close_detached_window(self.dw_id);
        }
    }
}

wrap_button_delegate! {
    struct RmbDwTabFocus {
        dw_id: u64,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 160, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            DETACHED.with(|cell| {
                if let Some(d) = cell.borrow().iter().find(|d| d.dw_id == self.dw_id) {
                    if let Some(v) = d.view.as_ref() {
                        View::from(v).request_focus();
                    }
                }
            });
        }
    }
}

wrap_button_delegate! {
    struct RmbDwTabIcon {
        dw_id: u64,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 20, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            DETACHED.with(|cell| {
                if let Some(d) = cell.borrow().iter().find(|d| d.dw_id == self.dw_id) {
                    if let Some(v) = d.view.as_ref() {
                        View::from(v).request_focus();
                    }
                }
            });
        }
    }
}

wrap_button_delegate! {
    struct RmbDwBack {
        dw_id: u64,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 28, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            post_agent_chrome_takeover(self.dw_id);
            if let Some(browser) = detached_browser(self.dw_id) {
                if browser.can_go_back() != 0 {
                    browser.go_back();
                }
            }
        }
    }
}

wrap_button_delegate! {
    struct RmbDwForward {
        dw_id: u64,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 28, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            post_agent_chrome_takeover(self.dw_id);
            if let Some(browser) = detached_browser(self.dw_id) {
                if browser.can_go_forward() != 0 {
                    browser.go_forward();
                }
            }
        }
    }
}

wrap_button_delegate! {
    struct RmbDwReload {
        dw_id: u64,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 28, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            post_agent_chrome_takeover(self.dw_id);
            if let Some(browser) = detached_browser(self.dw_id) {
                browser.reload();
            }
        }
    }
}

wrap_textfield_delegate! {
    struct RmbDwAddress {
        dw_id: u64,
    }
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
            if ev.type_ != KeyEventType::KEYDOWN && ev.type_ != KeyEventType::RAWKEYDOWN {
                return 0;
            }
            match ev.windows_key_code {
                13 => {
                    let text = CefString::from(&tf.text()).to_string();
                    let target = normalize_address(&text);
                    rmb_log!("[rmb-nav] dw={} input={text:?} target={target:?}", self.dw_id);
                    // 0.7.33: submitting a URL in the Agent window while the AI owns its page
                    // counts as a manual takeover (the shield cannot be bypassed this way).
                    post_agent_chrome_takeover(self.dw_id);
                    if !target.is_empty() {
                        if let Some(browser) = detached_browser(self.dw_id) {
                            if let Some(frame) = browser.main_frame() {
                                frame.load_url(Some(&CefString::from(target.as_str())));
                            }
                        }
                    }
                    1
                }
                27 => {
                    if let Some(browser) = detached_browser(self.dw_id) {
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

/// Chrome handles of a detached window (kept alive by `DETACHED`).
struct DetachedChrome {
    root: Panel,
    content: Panel,
    content_layout: BoxLayout,
    tab_panel: Panel,
    tab_icon: LabelButton,
    tab_title: LabelButton,
    tab_close: LabelButton,
    back: LabelButton,
    forward: LabelButton,
    reload: LabelButton,
    address: Textfield,
}

/// Build the page chrome of a detached window: [tab strip][toolbar][content].
fn build_detached_chrome(dw_id: u64, title: &str, url: &str) -> Option<DetachedChrome> {
    let c = ui_theme::colors();
    let short = tab_label(title, false);

    let mut ti_delegate = RmbDwTabIcon::new(dw_id);
    let tab_icon = label_button_create(Some(&mut ti_delegate), Some(&CefString::from("")))?;
    tab_icon.set_background_color(c.tab_active);
    tab_icon.set_tooltip_text(Some(&CefString::from(title)));
    favicon::set_icon_image(&tab_icon, None);

    let mut tt_delegate = RmbDwTabFocus::new(dw_id);
    let tab_title =
        label_button_create(Some(&mut tt_delegate), Some(&CefString::from(short.as_str())))?;
    tab_title.set_background_color(c.tab_active);
    tab_title.set_tooltip_text(Some(&CefString::from(title)));
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        tab_title.set_text_color(state, c.text_active);
    }

    let mut tc_delegate = RmbDwCloseTab::new(dw_id);
    let tab_close = label_button_create(Some(&mut tc_delegate), Some(&CefString::from("")))?;
    tab_close.set_background_color(c.tab_active);
    tab_close.set_tooltip_text(Some(&CefString::from("关闭标签页")));
    set_icon_states(&tab_close, 0xE8BB, ICON_DARK, ICON_RED, ICON_RED, 14);

    let tab_panel = panel_create(None)?;
    tab_panel.set_background_color(c.tab_active);
    tab_panel.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_horizontal_spacing: 6,
        inside_border_vertical_spacing: 3,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut v = View::from(&tab_icon);
    tab_panel.add_child_view(Some(&mut v));
    let mut v = View::from(&tab_title);
    tab_panel.add_child_view(Some(&mut v));
    let mut v = View::from(&tab_close);
    tab_panel.add_child_view(Some(&mut v));

    let strip = panel_create(None)?;
    strip.set_background_color(c.tab_bar);
    strip.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_insets: Insets { top: 3, left: 6, bottom: 3, right: 6 },
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut tp = View::from(&tab_panel);
    strip.add_child_view(Some(&mut tp));

    let mut bd = RmbDwBack::new(dw_id);
    let back = label_button_create(Some(&mut bd), Some(&CefString::from("")))?;
    back.set_background_color(c.toolbar);
    back.set_tooltip_text(Some(&CefString::from("后退")));
    set_icon_states(&back, 0xE72B, ICON_GRAY, ICON_DARK, ICON_DARK, 16);

    let mut fd = RmbDwForward::new(dw_id);
    let forward = label_button_create(Some(&mut fd), Some(&CefString::from("")))?;
    forward.set_background_color(c.toolbar);
    forward.set_tooltip_text(Some(&CefString::from("前进")));
    set_icon_states(&forward, 0xE72A, ICON_GRAY, ICON_DARK, ICON_DARK, 16);

    let mut rd = RmbDwReload::new(dw_id);
    let reload = label_button_create(Some(&mut rd), Some(&CefString::from("")))?;
    reload.set_background_color(c.toolbar);
    reload.set_tooltip_text(Some(&CefString::from("刷新")));
    set_icon_states(&reload, 0xE72C, ICON_GRAY, ICON_DARK, ICON_DARK, 16);

    let mut ad = RmbDwAddress::new(dw_id);
    let address = textfield_create(Some(&mut ad))?;
    address.set_placeholder_text(Some(&CefString::from("搜索或输入网址")));
    address.set_background_color(c.address_bg);
    if !visible_url(url).is_empty() {
        address.set_text(Some(&CefString::from(visible_url(url))));
    }

    let toolbar = panel_create(None)?;
    toolbar.set_background_color(c.toolbar);
    let toolbar_layout = toolbar.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_insets: Insets { top: 2, left: 6, bottom: 2, right: 6 },
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    for btn in [&back, &forward, &reload] {
        let mut v = View::from(btn);
        toolbar.add_child_view(Some(&mut v));
    }
    let mut av = View::from(&address);
    toolbar.add_child_view(Some(&mut av));
    toolbar_layout.set_flex_for_view(Some(&mut av), 1);

    let content = panel_create(None)?;
    content.set_background_color(c.bg);
    let content_layout = content.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        cross_axis_alignment: AxisAlignment::STRETCH,
        default_flex: 1,
        ..Default::default()
    }))?;

    let root = panel_create(None)?;
    root.set_background_color(c.tab_bar);
    let root_layout = root.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        cross_axis_alignment: AxisAlignment::STRETCH,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut sv = View::from(&strip);
    root.add_child_view(Some(&mut sv));
    let mut tv = View::from(&toolbar);
    root.add_child_view(Some(&mut tv));
    let mut cv = View::from(&content);
    root.add_child_view(Some(&mut cv));
    root_layout.set_flex_for_view(Some(&mut cv), 1);

    Some(DetachedChrome {
        root,
        content,
        content_layout,
        tab_panel,
        tab_icon,
        tab_title,
        tab_close,
        back,
        forward,
        reload,
        address,
    })
}

/// Which chrome entry (dw_id) drives `browser_id`: a torn-off window matched directly, or an
/// Agent task window whose tab got its browser id only after the window was built.
fn detached_dw_for_browser(browser_id: i32) -> Option<u64> {
    let hit = DETACHED.with(|cell| {
        cell.borrow()
            .iter()
            .find(|d| d.browser_id == browser_id)
            .map(|d| d.dw_id)
    });
    if hit.is_some() {
        return hit;
    }
    // The tab of an Agent Space lives in the main UI bookkeeping even though it is rendered
    // inside its own window, so looking it up there tells us which Agent window owns it.
    let sid = UI.with(|cell| {
        let borrow = cell.try_borrow().ok()?;
        let ui = borrow.as_ref()?;
        for sp in &ui.spaces {
            let owns = sp.tabs.iter().any(|t| {
                t.browser_id == Some(browser_id)
                    || t.browser_view.browser().map(|b| b.identifier()) == Some(browser_id)
            });
            if owns {
                return Some(sp.id);
            }
        }
        None
    })?;
    DETACHED.with(|cell| {
        cell.borrow_mut().iter_mut().find_map(|d| {
            if d.agent_space == Some(sid) {
                d.browser_id = browser_id;
                Some(d.dw_id)
            } else {
                None
            }
        })
    })
}

/// Title change for a torn-off / Agent window (returns true when the browser belongs to one).
fn detached_update_title(browser_id: i32, title: &str) -> bool {
    let Some(dw_id) = detached_dw_for_browser(browser_id) else {
        return false;
    };
    DETACHED.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(d) = borrow.iter_mut().find(|d| d.dw_id == dw_id) else {
            return;
        };
        let t = title.trim();
        let full = if t.is_empty() {
            title_from_url(&d.url)
        } else {
            t.to_string()
        };
        d.title = full.clone();
        let short = tab_label(&full, false);
        d.tab_title.set_text(Some(&CefString::from(short.as_str())));
        d.tab_title.set_tooltip_text(Some(&CefString::from(full.as_str())));
        d.tab_icon.set_tooltip_text(Some(&CefString::from(full.as_str())));
        if d.agent_space.is_none() {
            if let Some(w) = d.window.as_ref() {
                let caption = if full.is_empty() {
                    "RMBrowser".to_string()
                } else {
                    format!("{full} - RMBrowser")
                };
                w.set_title(Some(&CefString::from(caption.as_str())));
            }
        }
    });
    true
}

/// URL change for a torn-off / Agent window: sync the address bar + tab favicon.
fn detached_update_address(browser_id: i32, url: &str) -> bool {
    let Some(dw_id) = detached_dw_for_browser(browser_id) else {
        return false;
    };
    DETACHED.with(|cell| {
        let borrow = cell.borrow();
        let Some(d) = borrow.iter().find(|d| d.dw_id == dw_id) else {
            return;
        };
        d.address.set_text(Some(&CefString::from(visible_url(url))));
        match favicon::bytes_for_url(&d.profile_dir, url) {
            Some(bytes) => favicon::set_icon_image(&d.tab_icon, Some(&bytes)),
            None => favicon::set_icon_image(&d.tab_icon, None),
        }
    });
    true
}

/// Apply a freshly fetched favicon to any torn-off / Agent window whose page is on `host`.
pub(crate) fn update_chrome_favicon(host: &str, png: &[u8]) {
    if host.is_empty() {
        return;
    }
    DETACHED.with(|cell| {
        for d in cell.borrow().iter() {
            if favicon::host_key(&d.url) == host {
                favicon::set_icon_image(&d.tab_icon, Some(png));
            }
        }
    });
}

/// Sync an Agent window's top chrome (tab chip + address bar + favicon) with the tab it shows.
fn agent_chrome_sync(space_id: u64, tab_id: u64) {
    let info = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        for sp in &ui.spaces {
            if let Some(t) = sp.tabs.iter().find(|t| t.id == tab_id) {
                let bid = t
                    .browser_id
                    .or_else(|| t.browser_view.browser().map(|b| b.identifier()))
                    .unwrap_or(-1);
                return Some((t.title.clone(), t.url.clone(), bid, t.browser_view.clone()));
            }
        }
        None
    });
    let Some((title, url, bid, view)) = info else {
        return;
    };
    DETACHED.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(d) = borrow.iter_mut().find(|d| d.agent_space == Some(space_id)) else {
            return;
        };
        d.browser_id = bid;
        d.view = Some(view);
        d.url = url.clone();
        let full = {
            let t = title.trim();
            if t.is_empty() {
                title_from_url(&url)
            } else {
                t.to_string()
            }
        };
        d.title = full.clone();
        let short = tab_label(&full, false);
        d.tab_title.set_text(Some(&CefString::from(short.as_str())));
        d.tab_title.set_tooltip_text(Some(&CefString::from(full.as_str())));
        d.tab_icon.set_tooltip_text(Some(&CefString::from(full.as_str())));
        d.address.set_text(Some(&CefString::from(visible_url(&url))));
        match favicon::bytes_for_url(&d.profile_dir, &url) {
            Some(bytes) => favicon::set_icon_image(&d.tab_icon, Some(&bytes)),
            None => favicon::set_icon_image(&d.tab_icon, None),
        }
    });
}

/// Tear a tab out of the active window: its live BrowserView moves into a new top-level window
/// dropped at the cursor (screen px), while the Space keeps its other tabs.
fn detach_tab_now(tab_id: u64, cursor_px: i32, cursor_py: i32) {
    let plan = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        if ui.overview_open {
            return None;
        }
        let si = ui.active_space;
        let ti = ui.spaces.get(si)?.tabs.iter().position(|t| t.id == tab_id)?;
        let space_id = ui.spaces[si].id;
        let was_active = ui.spaces[si].active_id == Some(tab_id);
        let tab = ui.spaces[si].tabs.remove(ti);
        let mut pv = View::from(&tab.tab_panel);
        ui.tab_bar.remove_child_view(Some(&mut pv));
        HOVER_FIXED.with(|c| c.borrow_mut().retain(|h| h.tab != tab_id));
        if was_active || ui.shown_tab == Some(tab_id) {
            let mut bv = View::from(&tab.browser_view);
            ui.content.remove_child_view(Some(&mut bv));
            if ui.shown_tab == Some(tab_id) {
                ui.shown_tab = None;
            }
        }
        let len = ui.spaces[si].tabs.len();
        let (next_active, next_space) = if len > 0 {
            let nid = ui.spaces[si].tabs[ti.min(len - 1)].id;
            ui.spaces[si].active_id = Some(nid);
            (Some(nid), None)
        } else {
            ui.spaces[si].active_id = None;
            let other = ui
                .spaces
                .iter()
                .enumerate()
                .find(|(i, s)| *i != si && !s.tabs.is_empty())
                .map(|(_, s)| s.id);
            (None, other)
        };
        rebuild_tab_bar(ui);
        update_tab_styles(ui);
        session_save_now(ui);
        dbg_ui!("[rmb-tabdrag] detach tab={tab_id} space={space_id} next_active={next_active:?}");
        Some((tab, next_active, next_space))
    });
    let Some((tab, next_active, next_space)) = plan else {
        return;
    };
    if let Some(id) = next_active {
        activate_tab(id);
    } else if let Some(sid) = next_space {
        switch_space_now(sid);
    } else {
        open_new_tab(ntp::NEWTAB_URL);
    }
    let view = tab.browser_view.clone();
    let browser_id = view.browser().map(|b| b.identifier()).unwrap_or(-1);
    let dw_id = NEXT_DW_ID.with(|c| {
        let v = c.get();
        c.set(v + 1);
        v
    });
    let Some(chrome) = build_detached_chrome(dw_id, &tab.title, &tab.url) else {
        dbg_ui!("[rmb-tabdrag] tear-off chrome build failed; closing moved tab browser");
        if let Some(b) = view.browser() {
            if let Some(h) = b.host() {
                h.close_browser(1);
            }
        }
        return;
    };
    {
        let mut bv = View::from(&view);
        chrome.content.add_child_view(Some(&mut bv));
    }
    let profile_dir = UI.with(|c| c.borrow().as_ref().map(|u| u.profile_dir.clone()))
        .unwrap_or_else(|| PathBuf::from("."));
    DETACHED.with(|cell| {
        cell.borrow_mut().push(DetachedWindow {
            dw_id,
            browser_id,
            window: None,
            view: Some(view.clone()),
            tab_panel: chrome.tab_panel.clone(),
            tab_icon: chrome.tab_icon.clone(),
            tab_title: chrome.tab_title.clone(),
            tab_close: chrome.tab_close.clone(),
            address: chrome.address.clone(),
            back: chrome.back.clone(),
            forward: chrome.forward.clone(),
            reload: chrome.reload.clone(),
            title: tab.title.clone(),
            url: tab.url.clone(),
            profile_dir,
            agent_space: None,
        });
    });
    let mut wd = RmbWindowDelegate::new(
        RefCell::new(Some(view.clone())),
        RefCell::new(None),
        RefCell::new(Some(chrome.root)),
        ShowState::NORMAL,
    );
    let Some(win) = window_create_top_level(Some(&mut wd)) else {
        dbg_ui!("[rmb-tabdrag] tear-off window creation failed; closing moved tab browser");
        DETACHED.with(|c| c.borrow_mut().retain(|d| d.dw_id != dw_id));
        if let Some(b) = view.browser() {
            if let Some(h) = b.host() {
                h.close_browser(1);
            }
        }
        return;
    };
    DETACHED.with(|cell| {
        if let Some(d) = cell.borrow_mut().iter_mut().find(|d| d.dw_id == dw_id) {
            d.window = Some(win.clone());
        }
    });
    {
        let caption = if tab.title.trim().is_empty() {
            "RMBrowser".to_string()
        } else {
            format!("{} - RMBrowser", tab.title.trim())
        };
        win.set_title(Some(&CefString::from(caption.as_str())));
    }
    #[cfg(windows)]
    {
        // Drop the new window under the cursor so the detached tab appears where it was let go.
        let hwnd = window_handle_id(&win) as windows_sys::Win32::Foundation::HWND;
        if !hwnd.is_null() {
            use windows_sys::Win32::UI::WindowsAndMessaging::{
                GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN,
            };
            unsafe {
                let mut rc = RECT::default();
                if GetWindowRect(hwnd, &mut rc) != 0 {
                    let w = (rc.right - rc.left).max(320);
                    let h = (rc.bottom - rc.top).max(240);
                    let sw = GetSystemMetrics(SM_CXSCREEN);
                    let sh = GetSystemMetrics(SM_CYSCREEN);
                    let x = (cursor_px - w / 4).clamp(0, (sw - w).max(0));
                    let y = (cursor_py - 16).clamp(0, (sh - h).max(0));
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        x,
                        y,
                        w,
                        h,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }
    #[cfg(not(windows))]
    {
        // Drop the new window under the cursor so the detached tab appears where it was let go.
        let w = 1040;
        let h = 700;
        let (sw, sh) = x11_linux::screen_size().unwrap_or((1280, 800));
        let x = (cursor_px - w / 4).clamp(0, (sw - w).max(0));
        let y = (cursor_py - 16).clamp(0, (sh - h).max(0));
        win.set_bounds(Some(&Rect { x, y, width: w, height: h }));
        dbg_ui!("[rmb-tabdrag] detach window at ({x},{y}) size {w}x{h}");
    }
    EXTRA_WINDOWS.with(|cell| {
        cell.borrow_mut().push(ExtraWindow {
            browser_id,
            window: Some(win),
            _view: view,
        })
    });
}

/// Reopen the most recently closed tab (Ctrl+Shift+T / Space menu).
fn restore_closed_tab() {
    let url = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let dir = ui.profile_dir.clone();
        HIST_STORE.with(|hs| {
            let mut store = hs.borrow_mut();
            if store.closed.is_empty() {
                return None;
            }
            let v = store.closed.remove(0);
            history::save(&dir, &store);
            Some(v.url)
        })
    });
    match url {
        Some(u) => {
            dbg_ui!("[rmb-tab] restore closed tab url={u}");
            open_new_tab(&u);
        }
        None => dbg_ui!("[rmb-tab] restore closed tab: nothing to restore"),
    }
}

/// Zoom the active tab in / out / back to 100%, remember the level and flash a short "110%".
fn zoom_active_tab(cmd: ZoomCommand) {
    let level = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return None;
        };
        let Some(space) = ui.active_space_mut() else {
            return None;
        };
        let Some(aid) = space.active_id else {
            return None;
        };
        let Some(tab) = space.tabs.iter_mut().find(|t| t.id == aid) else {
            return None;
        };
        if let Some(host) = tab.browser_view.browser().and_then(|b| b.host()) {
            host.zoom(cmd);
            tab.zoom = host.zoom_level();
            Some(tab.zoom)
        } else {
            None
        }
    });
    if let Some(level) = level {
        show_zoom_toast(level);
    }
}

thread_local! {
    static ZOOM_TOAST_GEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Show "110%" beside the address bar for a moment (no new window, never steals focus).
fn show_zoom_toast(level: f64) {
    let percent = (100.0 * 1.2_f64.powf(level)).round() as i32;
    let text = format!("{percent}%");
    let gen = ZOOM_TOAST_GEN.with(|c| {
        let n = c.get() + 1;
        c.set(n);
        n
    });
    UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return;
        };
        ui.zoom_toast.set_text(Some(&CefString::from(text.as_str())));
        ui.zoom_toast.set_visible(1);
        View::from(&ui.zoom_toast).invalidate_layout();
    });
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let mut task = RmbZoomToastHideTask::new(gen);
        post_task(ThreadId::UI, Some(&mut task));
    });
}

wrap_task! {
    struct RmbZoomToastHideTask {
        gen: u64,
    }
    impl Task {
        fn execute(&self) {
            let cur = ZOOM_TOAST_GEN.with(|c| c.get());
            if cur != self.gen {
                return;
            }
            UI.with(|cell| {
                let borrow = cell.borrow();
                let Some(ui) = borrow.as_ref() else {
                    return;
                };
                ui.zoom_toast.set_visible(0);
                ui.zoom_toast.set_text(Some(&CefString::from("")));
                View::from(&ui.zoom_toast).invalidate_layout();
            });
        }
    }
}

/// Repaint a tab's audio indicator from its `audible` / `muted` flags.
fn refresh_tab_audio_widget(tab: &mut TabEntry) {
    let show = tab.audible || tab.muted;
    let (glyph, tip) = if tab.muted {
        (0xE74F, "已静音（点击取消静音）")
    } else {
        (0xE767, "正在播放声音（点击静音）")
    };
    set_icon_states(&tab.audio_button, glyph, ICON_GRAY, ICON_DARK, ICON_DARK, 14);
    tab.audio_button.set_tooltip_text(Some(&CefString::from(tip)));
    tab.audio_button.set_visible(if show { 1 } else { 0 });
    View::from(&tab.audio_button).invalidate_layout();
}

/// Toggle mute on one tab (right-click menu or clicking the speaker in the tab).
fn toggle_tab_mute(tab_id: u64) {
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        for space in &mut ui.spaces {
            if let Some(tab) = space.tabs.iter_mut().find(|t| t.id == tab_id) {
                let mute = !tab.muted;
                if let Some(host) = tab.browser_view.browser().and_then(|b| b.host()) {
                    host.set_audio_muted(if mute { 1 } else { 0 });
                }
                tab.muted = mute;
                refresh_tab_audio_widget(tab);
                dbg_ui!("[rmb-audio] tab={tab_id} muted={mute}");
                break;
            }
        }
    });
}

fn toggle_active_tab_mute() {
    let id = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let space = ui.active_space_ref()?;
        space.active_id
    });
    if let Some(id) = id {
        toggle_tab_mute(id);
    }
}

wrap_task! {
    struct RmbAudioStateTask {
        browser_id: i32,
        playing: bool,
    }
    impl Task {
        fn execute(&self) {
            UI.with(|cell| {
                let mut borrow = cell.borrow_mut();
                let Some(ui) = borrow.as_mut() else {
                    return;
                };
                let mut found = None;
                for space in &mut ui.spaces {
                    if let Some(tab) = space.tabs.iter_mut().find(|t| t.browser_id == Some(self.browser_id)) {
                        if tab.audible != self.playing {
                            tab.audible = self.playing;
                            refresh_tab_audio_widget(tab);
                        }
                        found = Some(tab.id);
                        break;
                    }
                }
                dbg_ui!("[rmb-audio] browser={} playing={} tab={found:?}", self.browser_id, self.playing);
            });
        }
    }
}

wrap_audio_handler! {
    struct RmbAudioHandler;

    impl AudioHandler {
        fn on_audio_stream_started(
            &self,
            browser: Option<&mut Browser>,
            _params: Option<&AudioParameters>,
            _channels: i32,
        ) {
            if let Some(id) = browser.map(|b| b.identifier()) {
                let mut task = RmbAudioStateTask::new(id, true);
                post_task(ThreadId::UI, Some(&mut task));
            }
        }

        fn on_audio_stream_stopped(&self, browser: Option<&mut Browser>) {
            if let Some(id) = browser.map(|b| b.identifier()) {
                let mut task = RmbAudioStateTask::new(id, false);
                post_task(ThreadId::UI, Some(&mut task));
            }
        }
    }
}

/// F11: toggle fullscreen for the main window.
fn toggle_fullscreen() {
    let on = !FULLSCREEN.with(|c| c.get());
    FULLSCREEN.with(|c| c.set(on));
    let win = UI.with(|ui| ui.borrow().as_ref().and_then(|h| h.any_window()));
    if let Some(w) = win {
        w.set_fullscreen(if on { 1 } else { 0 });
    }
}

fn ymd_from_unix(secs: u64) -> (i32, u32, u32) {
    // Howard Hinnant's civil_from_days: days since 1970-01-01 -> (year, month, day).
    let z = (secs / 86400) as i64 + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y as i32, m as u32, d as u32)
}

/// "导出书签为 HTML": write a Netscape-format bookmark file into the downloads folder.
fn export_bookmarks_html() {
    let bookmarks = UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|ui| ui.bookmarks.clone())
            .unwrap_or_default()
    });
    let dir = configured_downloads_dir();
    let _ = std::fs::create_dir_all(&dir);
    let (y, m, d) = ymd_from_unix(history::now_secs());
    let path = dir.join(format!("bookmarks-{y:04}{m:02}{d:02}.html"));
    let html = bookmarks::to_html(&bookmarks);
    match std::fs::write(&path, html) {
        Ok(_) => update_message(
            "导出书签",
            &format!(
                "已导出 {} 条书签到：\n{}\n\n这个 HTML 文件可以直接导入 Edge / Chrome / 其他浏览器。",
                bookmarks.len(),
                path.display()
            ),
        ),
        Err(e) => update_message("导出书签", &format!("导出失败：{e}")),
    }
}

/// "从 HTML 导入书签": read the newest .html/.htm file (bookmark export) from the downloads
/// folder and merge its bookmarks (duplicate URLs are skipped).
fn import_bookmarks_html() {
    let dir = configured_downloads_dir();
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if name.ends_with(".html") || name.ends_with(".htm") {
                if let Ok(md) = e.metadata() {
                    if let Ok(t) = md.modified() {
                        candidates.push((t, p));
                    }
                }
            }
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    dbg_ui!("[rmb-bm] import dir={} candidates={}", dir.display(), candidates.len());
    let Some((_, path)) = candidates.into_iter().next() else {
        update_message(
            "导入书签",
            &format!(
                "下载文件夹里没有找到书签 HTML 文件。\n\n请把浏览器导出的书签 HTML 文件放到：\n{}",
                dir.display()
            ),
        );
        return;
    };
    let Ok(html) = std::fs::read_to_string(&path) else {
        update_message("导入书签", &format!("读不了这个文件：\n{}", path.display()));
        return;
    };
    dbg_ui!("[rmb-bm] import file={} html_len={}", path.display(), html.len());
    let (added, total) = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return (0usize, 0usize);
        };
        let added = bookmarks::import_from_html(&mut ui.bookmarks, &html);
        dbg_ui!("[rmb-bm] import added={added} parsed_len={}", ui.bookmarks.len());
        if added > 0 {
            bookmarks::save(&ui.profile_dir, &ui.bookmarks);
            update_star(ui);
        }
        (added, ui.bookmarks.len())
    });
    if added > 0 {
        schedule_bookmarks_refresh();
    }
    update_message(
        "导入书签",
        &format!(
            "从\n{}\n导入了 {added} 条新书签（当前共 {total} 条，重复网址已跳过）。",
            path.display()
        ),
    );
}

// ---------------------------------------------------------------- tab menu ("▾" at the tab bar end)

fn open_tab_menu(menu_button: Option<&mut MenuButton>, screen_point: Option<&Point>) {
    let Some(button) = menu_button else {
        return;
    };
    let (pinned, has_others_left, has_right, has_closed) = UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return (false, false, false, false);
        };
        let Some(space) = ui.active_space_ref() else {
            return (false, false, false, false);
        };
        let Some(aid) = space.active_id else {
            return (false, false, false, false);
        };
        let Some(idx) = space.tabs.iter().position(|t| t.id == aid) else {
            return (false, false, false, false);
        };
        let pinned = space.tabs[idx].pinned;
        let has_others_left = space.tabs.iter().enumerate().any(|(i, t)| i != idx && !t.pinned);
        let has_right = idx + 1 < space.tabs.len();
        let has_closed = HIST_STORE.with(|hs| !hs.borrow().closed.is_empty());
        (pinned, has_others_left || idx > 0, has_right, has_closed)
    });
    let mut delegate = RmbTabMenuDelegate::new();
    let Some(mut model) = menu_model_create(Some(&mut delegate)) else {
        return;
    };
    model.add_item(
        TAB_MENU_PIN,
        Some(&CefString::from(if pinned {
            "取消固定当前标签页"
        } else {
            "📌 固定当前标签页"
        })),
    );
    model.add_separator();
    model.add_item(TAB_MENU_MOVE_LEFT, Some(&CefString::from("← 标签页左移")));
    model.add_item(TAB_MENU_MOVE_RIGHT, Some(&CefString::from("→ 标签页右移")));
    model.add_separator();
    model.add_item(TAB_MENU_CLOSE, Some(&CefString::from("✕ 关闭当前标签页")));
    if has_others_left {
        model.add_item(TAB_MENU_CLOSE_OTHERS, Some(&CefString::from("关闭其他标签页")));
    }
    if has_right {
        model.add_item(TAB_MENU_CLOSE_RIGHT, Some(&CefString::from("关闭右侧标签页")));
    }
    model.add_separator();
    if has_closed {
        model.add_item(TAB_MENU_RESTORE, Some(&CefString::from("↩ 恢复关闭的标签页 (Ctrl+Shift+T)")));
    }
    model.add_item(TAB_MENU_NEW_WINDOW, Some(&CefString::from("新窗口 (Ctrl+N)")));
    model.add_separator();
    model.add_item(TAB_MENU_CHECK_UPDATE, Some(&CefString::from("⟳ 检查更新…")));
    model.add_item(TAB_MENU_SETTINGS, Some(&CefString::from("⚙ 设置…")));
    MENU_KEEP.with(|cell| *cell.borrow_mut() = vec![model.clone()]);
    let bounds = View::from(&*button).bounds_in_screen();
    let anchor = screen_point
        .map(|p| Point { x: p.x, y: p.y })
        .unwrap_or(Point {
            x: bounds.x,
            y: bounds.y + bounds.height + 2,
        });
    button.show_menu(Some(&mut model), Some(&anchor), MenuAnchorPosition::TOPLEFT);
}

wrap_menu_button_delegate! {
    struct RmbTabMenuButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 24, height: 32 }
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
            open_tab_menu(menu_button, screen_point);
        }
    }
}

wrap_menu_model_delegate! {
    struct RmbTabMenuDelegate {}
    impl MenuModelDelegate {
        fn execute_command(
            &self,
            _menu_model: Option<&mut MenuModel>,
            command_id: i32,
            _event_flags: EventFlags,
        ) {
            dbg_ui!("[rmb-tab] tab menu command={command_id}");
            tab_menu_action(command_id);
        }
    }
}

fn tab_menu_action(action: i32) {
    let mut task = RmbTabActionTask::new(action);
    post_task(ThreadId::UI, Some(&mut task));
}

wrap_task! {
    struct RmbTabActionTask {
        action: i32,
    }
    impl Task {
        fn execute(&self) {
            tab_menu_do(self.action);
        }
    }
}

/// Recreate the tab chip's title/close buttons after a pin change (label prefix + width + close ×).
/// A fresh panel is built as well: swapping children inside an already-laid-out panel leaves
/// stale bounds behind (the new label stays at zero size), while a new panel is laid out by the
/// tab bar's next pass exactly like a newly opened tab.
fn refresh_tab_pin_widgets(tab: &mut TabEntry, profile_dir: Option<&std::path::Path>) {
    let label = tab_label(&tab.title, tab.pinned);
    let Some((panel, icon_button, title_button, audio_button, close_button)) =
        make_tab_widgets(tab.id, &label, tab.pinned)
    else {
        return;
    };
    title_button.set_tooltip_text(Some(&CefString::from(tab.title.as_str())));
    icon_button.set_tooltip_text(Some(&CefString::from(tab.title.as_str())));
    if let Some(dir) = profile_dir {
        favicon::apply_cached_to_tab_widget(dir, &tab.url, &icon_button);
    }
    tab.tab_panel = panel;
    tab.icon_button = icon_button;
    tab.title_button = title_button;
    tab.audio_button = audio_button;
    tab.close_button = close_button;
    refresh_tab_audio_widget(tab);
}

fn tab_menu_do(action: i32) {
    // App-wide entries work even when the space has no active tab.
    if action == TAB_MENU_CHECK_UPDATE {
        start_manual_update_check();
        return;
    }
    if action == TAB_MENU_SETTINGS {
        ui_windows::open_settings_window();
        return;
    }
    let mut rebuild = false;
    let mut after: Option<Box<dyn FnOnce()>> = None;
    // Read the profile dir before borrowing UI mutably: the pin refresh re-reads cached favicons.
    let pin_dir = UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|u| u.profile_dir.clone())
    });
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        let Some(space) = ui.active_space_mut() else {
            return;
        };
        let Some(aid) = space.active_id else {
            return;
        };
        let Some(idx) = space.tabs.iter().position(|t| t.id == aid) else {
            return;
        };
        match action {
            TAB_MENU_PIN => {
                let now = !space.tabs[idx].pinned;
                space.tabs[idx].pinned = now;
                let t = space.tabs.remove(idx);
                let pos = if now {
                    space.tabs.iter().position(|x| !x.pinned).unwrap_or(space.tabs.len())
                } else {
                    space.tabs.iter().rposition(|x| x.pinned).map(|p| p + 1).unwrap_or(0)
                };
                space.tabs.insert(pos, t);
                refresh_tab_pin_widgets(&mut space.tabs[pos], pin_dir.as_deref());
                rebuild = true;
            }
            TAB_MENU_MOVE_LEFT if idx > 0 => {
                space.tabs.swap(idx, idx - 1);
                rebuild = true;
            }
            TAB_MENU_MOVE_RIGHT if idx + 1 < space.tabs.len() => {
                space.tabs.swap(idx, idx + 1);
                rebuild = true;
            }
            TAB_MENU_CLOSE => {
                after = Some(Box::new(move || {
                    let mut task = RmbCloseTabTask::new(aid);
                    post_task(ThreadId::UI, Some(&mut task));
                }));
            }
            TAB_MENU_CLOSE_OTHERS => {
                let ids: Vec<u64> = space
                    .tabs
                    .iter()
                    .filter(|t| t.id != aid && !t.pinned)
                    .map(|t| t.id)
                    .collect();
                if !ids.is_empty() {
                    after = Some(Box::new(move || close_tabs(ids)));
                }
            }
            TAB_MENU_CLOSE_RIGHT => {
                let ids: Vec<u64> = space
                    .tabs
                    .iter()
                    .enumerate()
                    .filter(|(i, t)| *i > idx && !t.pinned)
                    .map(|(_, t)| t.id)
                    .collect();
                if !ids.is_empty() {
                    after = Some(Box::new(move || close_tabs(ids)));
                }
            }
            TAB_MENU_RESTORE => {
                after = Some(Box::new(|| restore_closed_tab()));
            }
            TAB_MENU_NEW_WINDOW => {
                after = Some(Box::new(|| open_extra_window(ntp::NEWTAB_URL)));
            }
            _ => {}
        }
        if rebuild {
            rebuild_tab_bar(ui);
            update_tab_styles(ui);
            session_save_now(ui);
        }
    });
    if let Some(f) = after {
        f();
    }
}

/// Close a batch of tabs one after another on a later UI turn.
fn close_tabs(ids: Vec<u64>) {
    let mut task = RmbCloseManyTask::new(ids);
    post_task(ThreadId::UI, Some(&mut task));
}

wrap_task! {
    struct RmbCloseManyTask {
        ids: Vec<u64>,
    }
    impl Task {
        fn execute(&self) {
            for id in &self.ids {
                close_tab_now(*id);
            }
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
    dbg_ui!("[rmb-tab] show enter id={id:?} shown={:?}", ui.shown_tab);
    if let Some(old_id) = ui.shown_tab.take() {
        if old_id != id.unwrap_or(0) {
            if let Some(old_view) = find_tab_anywhere(ui, old_id).map(|t| t.browser_view.clone()) {
                dbg_ui!(
                    "[rmb-tab] show detaching old={old_id} browser_ready={}",
                    old_view.browser().is_some()
                );
                let mut v = View::from(&old_view);
                ui.content.remove_child_view(Some(&mut v));
                dbg_ui!("[rmb-tab] show detached old={old_id}");
            }
        }
    }
    let Some(id) = id else {
        return;
    };
    let Some((new_view, stored_url, title, zoom)) = find_tab_anywhere(ui, id)
        .map(|t| (t.browser_view.clone(), t.url.clone(), t.title.clone(), t.zoom))
    else {
        return;
    };
    {
        dbg_ui!(
            "[rmb-tab] show attaching new={id} browser_ready={}",
            new_view.browser().is_some()
        );
        let mut v = View::from(&new_view);
        ui.content.add_child_view(Some(&mut v));
        ui.content_layout.set_flex_for_view(Some(&mut v), 1);
        dbg_ui!("[rmb-tab] show attached new={id}");
    }
    ui.shown_tab = Some(id);
    if let Some(host) = new_view.browser().and_then(|b| b.host()) {
        if (host.zoom_level() - zoom).abs() > 0.001 {
            host.set_zoom_level(zoom);
        }
    }
    dbg_ui!("[rmb-tab] show zoom done id={id}");

    let shown_url = new_view
        .browser()
        .and_then(|b| b.main_frame())
        .map(|f| CefString::from(&f.url()).to_string())
        .filter(|u| !u.is_empty())
        .unwrap_or(stored_url);
    dbg_ui!("[rmb-tab] show address id={id}");
    // The NTP's real frame URL is file:///<profile>/newtab.html?v=... — never echo that
    // internal path in the address bar (normal and incognito variants alike).
    // The NTP's real frame URL is file:///<profile>/newtab.html?v=... — never echo that
    // internal path in the address bar (normal and incognito variants alike).
    let shown_display = if ntp::is_ntp_file_url(&ui.profile_dir, &shown_url) {
        ""
    } else {
        visible_url(&shown_url)
    };
    ui.address
        .set_text(Some(&CefString::from(shown_display)));
    update_star(ui);
    dbg_ui!("[rmb-tab] show star done id={id}");
    if let Some(window) = ui.any_window() {
        if !title.is_empty() {
            window.set_title(Some(&CefString::from(title.as_str())));
        }
    }
    dbg_ui!("[rmb-tab] show focus id={id}");
    if new_view.browser().is_some() {
        View::from(&new_view).request_focus();
    }
    dbg_ui!("[rmb-tab] show exit id={id}");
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
    // AI task Spaces live in their own Agent window: choosing one brings that window forward
    // instead of loading its tabs into the user's main window.
    if focus_agent_window(id) {
        dbg_ui!("[rmb-space] space {id} has an agent window: focused it instead of switching main");
        return;
    }
    let (need_tab, pending): (bool, Option<(u64, Vec<session::Tab>, usize)>) = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return (false, None);
        };
        let Some(idx) = ui.space_index_of(id) else {
            return (false, None);
        };
        if ui.active_space == idx && ui.shown_tab.is_some() {
            return (false, None);
        }
        ui.active_space = idx;
        // A Space whose tabs exist but whose active id was never set (restored session /
        // leftover from a closed tab) still has pages: show the first one instead of an
        // empty content area.
        if let Some(space) = ui.active_space_mut() {
            if space.active_id.is_none() {
                space.active_id = space.tabs.first().map(|t| t.id);
            }
        }
        rebuild_tab_bar(ui);
        update_tab_styles(ui);
        let active = ui.active_space_ref().and_then(|s| s.active_id);
        show_tab_in_content(ui, active);
        let pending = PENDING_TABS.with(|p| {
            let mut p = p.borrow_mut();
            p.iter().position(|(sid, _, _)| *sid == id).map(|pos| p.remove(pos))
        });
        session_save_now(ui);
        (active.is_none(), pending)
    });
    dbg_ui!("[rmb-space] switched to {id} need_tab={need_tab}");
    if let Some((_sid, tabs, active_idx)) = pending {
        // Tabs restored from the last session for a Space that was not active at startup.
        open_restored_tabs(tabs, active_idx);
        return;
    }
    if need_tab {
        // Switching into an empty Space: give it a fresh new tab page.
        open_new_tab(ntp::NEWTAB_URL);
    }
}

/// Called once from `on_context_initialized`: open the first tab(s) according to an explicit
/// command-line URL or the "启动时" setting (new tab / restore last session / homepage).
fn open_startup_tabs(cmd_url: &str) {
    if !cmd_url.is_empty() {
        open_new_tab(cmd_url);
        return;
    }
    let st = settings_now();
    match st.startup.as_str() {
        "restore" => {
            let dir = UI.with(|ui| ui.borrow().as_ref().map(|h| h.profile_dir.clone()));
            let Some(dir) = dir else {
                open_new_tab(ntp::NEWTAB_URL);
                return;
            };
            let Some(sess) = session::load(&dir) else {
                open_new_tab(ntp::NEWTAB_URL);
                return;
            };
            let active_space_id = UI.with(|ui| {
                ui.borrow()
                    .as_ref()
                    .and_then(|h| h.spaces.get(h.active_space).map(|s| s.id))
            })
            .unwrap_or(1);
            let mut active_tabs: Vec<session::Tab> = Vec::new();
            let mut active_idx = 0usize;
            let mut pending: Vec<(u64, Vec<session::Tab>, usize)> = Vec::new();
            for sp in &sess.spaces {
                if sp.tabs.is_empty() {
                    continue;
                }
                if sp.id == active_space_id {
                    active_idx = sp.active.min(sp.tabs.len() - 1);
                    active_tabs = sp.tabs.clone();
                } else {
                    pending.push((sp.id, sp.tabs.clone(), sp.active));
                }
            }
            PENDING_TABS.with(|p| *p.borrow_mut() = pending);
            dbg_ui!(
                "[rmb-session] restore active_tabs={} active_idx={} pending_spaces={}",
                active_tabs.len(),
                active_idx,
                PENDING_TABS.with(|p| p.borrow().len())
            );
            if active_tabs.is_empty() {
                open_new_tab(ntp::NEWTAB_URL);
                return;
            }
            open_restored_tabs(active_tabs, active_idx);
        }
        "homepage" => {
            let h = st.homepage.trim();
            let url = if h.is_empty() {
                ntp::NEWTAB_URL.to_string()
            } else {
                normalize_address(h)
            };
            open_new_tab(&url);
        }
        _ => {
            open_new_tab(ntp::NEWTAB_URL);
        }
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
        dbg_ui!("[rmb-space] add space id={id} name={name} color={color:08x}");
        ui.spaces.push(SpaceState {
            id,
            name,
            origin: "user".to_string(),
            ownership: "user".to_string(),
            color,
            tabs: Vec::new(),
            active_id: None,
            context: None,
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
        open_new_tab(ntp::NEWTAB_URL);
    }
}

/// Clamp a Space name the same way the 新建空间 dialog does (1..=24 chars).
fn clamp_space_name(name: &str, fallback: &str) -> String {
    let n: String = name.trim().chars().take(24).collect();
    if n.is_empty() {
        fallback.chars().take(24).collect()
    } else {
        n
    }
}

/// Create the AI task Space (ego-style TaskSpace, 0.7.28): a fresh Space with its own name
/// (the AI task title), accent colour and isolated request context, **plus its own top-level
/// Agent window** — the user's main window / active Space is never switched or disturbed.
/// No new-tab page is opened: the first `/control/open?space=<id>` fills it right away.
/// UI thread only.
fn create_ai_space_now(name: &str) -> Option<(u64, String)> {
    // 0.7.32: never fall back to the old "Agent 任务" name — use a timestamped default.
    let fallback = format!("AI 任务 {}", backup::local_hhmm());
    let title = clamp_space_name(name, &fallback);
    let made = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        ui.next_space_id += 1;
        let id = ui.next_space_id;
        let color = SPACE_COLORS[ui.spaces.len() % SPACE_COLORS.len()].0;
        dbg_ui!("[rmb-space] ai task space created id={id} name={title} (dedicated agent window)");
        ui.spaces.push(SpaceState {
            id,
            name: title.clone(),
            origin: "agent".to_string(),
            ownership: "agent".to_string(),
            color,
            tabs: Vec::new(),
            active_id: None,
            context: None,
            incognito: false,
            incognito_ctx: None,
        });
        // Deliberately NOT switching ui.active_space / touching the main window's content.
        save_spaces(ui);
        update_space_button(ui);
        Some((id, title))
    })?;
    {
        let now = control_now_ms();
        let mut st = control_state().lock().unwrap();
        tick_completed(&mut st, now);
        st.task_space = made.0;
        // An implicitly created task Space (first AI call without browser_task start) is still
        // an AI task: mark it active so the Agent window's ownership bar persists instead of
        // vanishing when the activity lease expires while the window is still there.
        if !st.stopped && !st.taken_over {
            st.task_active = true;
            st.completed_until_ms = None;
            st.last_activity_ms = Some(now);
            st.tool = "browser_task".to_string();
            if st.task_title.trim().is_empty() {
                st.task_title = made.1.clone();
            }
        }
    }
    if !create_agent_window_now(made.0, &made.1) {
        dbg_ui!("[rmb-agent] create agent window failed space={}", made.0);
    }
    // A new task replaces any stale AI-owned task Space/window from a previous task that was
    // never finished (single global control state; only one AI task can be driven at a time).
    let stale: Vec<u64> = UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|ui| {
                ui.spaces
                    .iter()
                    .filter(|s| {
                        s.id != made.0
                            && s.origin == "agent"
                            && s.ownership == "agent"
                            && agent_window_exists(s.id)
                    })
                    .map(|s| s.id)
                    .collect()
            })
            .unwrap_or_default()
    });
    for sid in stale {
        let _ = close_space_now(sid);
    }
    Some(made)
}

/// Finish helper: remove an AI task Space after its task ended (ego-style `finish({keep: []})`).
/// Tabs in any Space are closed in place (no active-Space switching), its dedicated Agent
/// window is destroyed and the Space entry is dropped; the user's main window is untouched.
/// Refuses when `id` is missing or is the only Space left. UI thread only.
fn close_space_now(id: u64) -> bool {
    let plan = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        if ui.spaces.len() <= 1 {
            return None;
        }
        let idx = ui.space_index_of(id)?;
        let tabs: Vec<u64> = ui.spaces[idx].tabs.iter().map(|t| t.id).collect();
        let origin = ui.spaces[idx].origin.clone();
        Some((idx, tabs, origin))
    });
    let Some((_idx, tabs, origin)) = plan else {
        return false;
    };
    // 1) Destroy the dedicated Agent window first (if any) so its bar stops reacting and the
    //    tab views detach cleanly; popping the entry means on_window_destroyed is a no-op.
    let win = AGENT_WINDOWS.with(|cell| {
        let mut guard = cell.borrow_mut();
        guard
            .iter()
            .position(|w| w.space_id == id)
            .map(|pos| guard.remove(pos).window)
            .flatten()
    });
    if let Some(w) = win {
        if w.is_closed() == 0 {
            w.close();
        }
    }
    // 2) Close every tab in this Space (remove_tab works for any Space now).
    for tid in &tabs {
        close_tab_now(*tid);
    }
    // 3) Drop the now-empty Space entry (never the last one).
    let removed = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return None;
        };
        let Some(idx) = ui.space_index_of(id) else {
            return None;
        };
        if ui.spaces.len() <= 1 || !ui.spaces[idx].tabs.is_empty() {
            return None;
        }
        let was_active = idx == ui.active_space;
        ui.spaces.remove(idx);
        if idx < ui.active_space {
            ui.active_space -= 1;
        }
        if ui.active_space >= ui.spaces.len() {
            ui.active_space = ui.spaces.len().saturating_sub(1);
        }
        save_spaces(ui);
        if was_active {
            // Only a main-window Space can be active there; show the surviving one's tab.
            let active = ui.active_space_ref().and_then(|s| s.active_id);
            rebuild_tab_bar(ui);
            update_tab_styles(ui);
            show_tab_in_content(ui, active);
        }
        session_save_now(ui);
        dbg_ui!("[rmb-space] removed finished AI task space id={id} origin={origin}");
        Some(was_active)
    });
    let Some(was_active) = removed else {
        return false;
    };
    if was_active {
        let next_id = UI.with(|cell| {
            cell.borrow()
                .as_ref()
                .and_then(|ui| ui.spaces.get(ui.active_space).map(|s| s.id))
        });
        if let Some(next_id) = next_id {
            switch_space_now(next_id);
        }
    }
    {
        let mut st = control_state().lock().unwrap();
        if st.task_space == id {
            st.task_space = 0;
            st.needs_user = false;
        }
    }
    apply_control_ui();
    true
}

/// Rename Space `id` (used when an AI task announces its title). UI thread only.
fn rename_space_now(id: u64, name: &str) -> Option<String> {
    let title = clamp_space_name(name, "");
    if title.is_empty() {
        return None;
    }
    let renamed = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        let idx = ui.space_index_of(id)?;
        ui.spaces[idx].name = title.clone();
        save_spaces(ui);
        rebuild_tab_bar(ui);
        update_tab_styles(ui);
        session_save_now(ui);
        dbg_ui!("[rmb-space] renamed space id={id} name={title}");
        Some(title)
    });
    sync_agent_windows();
    renamed
}

struct RemovePlan {
    // Keep the view handle alive until the browser close has been initiated.
    _browser_view: BrowserView,
    browser: Option<Browser>,
    next_active: Option<u64>,
    next_space: Option<u64>,
    /// Any other Space id (even one without tabs yet): switching to it opens a New Tab page
    /// rather than ever closing the window.
    fallback_space: Option<u64>,
    window: Option<Window>,
    all_empty: bool,
    /// Tab removed from a non-active (Agent) Space: (space_id, next tab id to show).
    agent_next: Option<(u64, u64)>,
    /// 0.7.32: a non-agent, non-active Space lost its last tab and should be recycled.
    recycle_space: Option<u64>,
}

/// 0.7.32: recycle a Space when its last tab closes — only a non-active, non-agent Space
/// (Agent Spaces close via finish/close window; the active main Space switches away first).
fn should_recycle_space(
    tabs_empty: bool,
    is_main_active: bool,
    space_count: usize,
    origin: &str,
) -> bool {
    tabs_empty && !is_main_active && space_count > 1 && origin != "agent"
}

fn remove_tab(id: u64) -> Option<RemovePlan> {
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        let profile_dir = ui.profile_dir.clone();
        // Tabs can live in ANY Space (AI task tabs sit in their own Space/Agent window), so
        // look the tab up across all Spaces instead of assuming the main active one.
        let (si, ti) = {
            let mut found = None;
            for (sidx, s) in ui.spaces.iter().enumerate() {
                if let Some(tidx) = s.tabs.iter().position(|t| t.id == id) {
                    found = Some((sidx, tidx));
                    break;
                }
            }
            found?
        };
        let si_is_main = si == ui.active_space;
        let space_id = ui.spaces[si].id;
        let was_active = ui.spaces[si].active_id == Some(id);
        let tab = {
            let space = ui.spaces.get_mut(si)?;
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

        if si_is_main {
            let mut pv = View::from(&tab.tab_panel);
            ui.tab_bar.remove_child_view(Some(&mut pv));
            // The closed tab's pill is gone: drop its hover target with it.
            HOVER_FIXED.with(|cell| cell.borrow_mut().retain(|h| h.tab != id));
            if was_active || ui.shown_tab == Some(id) {
                let mut bv = View::from(&tab.browser_view);
                ui.content.remove_child_view(Some(&mut bv));
                if ui.shown_tab == Some(id) {
                    ui.shown_tab = None;
                }
            }
        } else if was_active {
            // Agent window: detach this tab's view from that window's content host (if shown).
            AGENT_WINDOWS.with(|cell| {
                let mut guard = cell.borrow_mut();
                if let Some(w) = guard.iter_mut().find(|w| w.space_id == space_id) {
                    if w.shown_tab == Some(id) {
                        let mut bv = View::from(&tab.browser_view);
                        w.content.remove_child_view(Some(&mut bv));
                        w.shown_tab = None;
                    }
                }
            });
        }
        let (next_active, next_space, fallback_space, all_empty, agent_next) = if si_is_main {
            let len = ui.active_space_ref().map(|s| s.tabs.len()).unwrap_or(0);
            let next_active = if was_active && len > 0 {
                match ui.active_space_ref() {
                    Some(space) => Some(space.tabs[ti.min(len - 1)].id),
                    None => None,
                }
            } else {
                None
            };
            // Another Space with pages wins; if every other Space is empty, fall back to any
            // other Space so the window stays alive with a fresh New Tab page.
            let next_space = if len == 0 {
                ui.spaces
                    .iter()
                    .enumerate()
                    .find(|(i, s)| *i != si && !s.tabs.is_empty())
                    .map(|(_, s)| s.id)
            } else {
                None
            };
            let fallback_space = if len == 0 {
                ui.spaces
                    .iter()
                    .enumerate()
                    .find(|(i, _)| *i != si)
                    .map(|(_, s)| s.id)
            } else {
                None
            };
            let all_empty = ui.spaces.iter().all(|s| s.tabs.is_empty());
            (next_active, next_space, fallback_space, all_empty, None)
        } else {
            // Agent Space: pick the next tab to show inside its own window.
            let agent_next = if was_active {
                let space = ui.spaces.get_mut(si)?;
                if space.tabs.is_empty() {
                    space.active_id = None;
                    None
                } else {
                    let nid = space.tabs[ti.min(space.tabs.len() - 1)].id;
                    space.active_id = Some(nid);
                    Some((space_id, nid))
                }
            } else {
                None
            };
            (None, None, None, false, agent_next)
        };
        if was_active && si_is_main && next_active.is_none() {
            if let Some(space) = ui.active_space_mut() {
                space.active_id = None;
            }
        }
        let recycle_space = if should_recycle_space(
            ui.spaces[si].tabs.is_empty(),
            si_is_main,
            ui.spaces.len(),
            &ui.spaces[si].origin,
        ) {
            Some(space_id)
        } else {
            None
        };
        if si_is_main {
            update_tab_styles(ui);
        }
        session_save_now(ui);
        Some(RemovePlan {
            _browser_view: tab.browser_view,
            browser,
            next_active,
            next_space,
            fallback_space,
            window,
            all_empty,
            agent_next,
            recycle_space,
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
    if let Some((sid, tid)) = plan.agent_next {
        // Agent Space tab closed: show its next tab in the same Agent window.
        activate_agent_tab(sid, tid);
        return;
    }
    if let Some(sid) = plan.recycle_space {
        // 0.7.32: a non-active user Space lost its last tab: recycle it right away so the
        // overview never shows empty ghost Spaces.
        if close_space_now(sid) {
            dbg_ui!("[rmb-space] recycled empty space id={sid}");
        }
    }
    if let Some(next) = plan.next_active {
        activate_tab(next);
    } else if let Some(space_id) = plan.next_space {
        // Active space ran out of tabs but other spaces still have pages: hop to the next one.
        switch_space_now(space_id);
    } else if let Some(space_id) = plan.fallback_space {
        // Another Space exists but has no tab right now: switch to it — `switch_space_now`
        // opens a fresh New Tab page there. Tearing down a task Space must never close the
        // window (that was the "browser flashed and vanished" bug after finishing a task).
        dbg_ui!("[rmb-tab] active space empty; switching to other space {space_id}");
        switch_space_now(space_id);
    } else if plan.all_empty {
        // Only one Space and its last tab was closed: this is the user's own "close window".
        if let Some(window) = plan.window.as_ref() {
            if window.is_closed() == 0 {
                // 0.7.44: closing the last tab is an explicit quit, not the "back to
                // overview" close rule.
                #[cfg(windows)]
                crate::space_close::win::allow_main_close();
                window.close();
            }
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
        let (full, window) = {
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
            let pinned = tab.pinned;
            let short = tab_label(&full, pinned);
            tab.title_button.set_text(Some(&CefString::from(short.as_str())));
            tab.title_button.set_tooltip_text(Some(&CefString::from(full.as_str())));
            tab.icon_button.set_tooltip_text(Some(&CefString::from(full.as_str())));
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
            (full, window)
        };
        session_save_now(ui);
        window.map(|w| (full, w))
    });
    if let Some((full, window)) = info {
        window.set_title(Some(&CefString::from(full.as_str())));
        return true;
    }
    // Not a tab of the main window: a torn-off (detached) window first, then Ctrl+N popups.
    if detached_update_title(browser_id, title) {
        return true;
    }
    EXTRA_WINDOWS.with(|cell| {
        for ew in cell.borrow().iter() {
            if ew.browser_id == browser_id {
                if let Some(w) = ew.window.as_ref() {
                    let t = title.trim();
                    let label = if t.is_empty() { "RMBrowser".to_string() } else { format!("{t} - RMBrowser") };
                    w.set_title(Some(&CefString::from(label.as_str())));
                }
            }
        }
    });
    true
}

/// Load-end twin of `handle_address_change`: sync the active tab's stored URL + address bar
/// (and the NTP mapping) without touching history again — `OnAddressChange` already recorded
/// the visit for the navigations that fire it.
fn sync_address_bar_from_frame(browser: &mut Browser, frame_url: &str) {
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
        let stored_url = if ntp::is_ntp_file_url(&ui.profile_dir, frame_url) {
            ntp::NEWTAB_URL.to_string()
        } else {
            frame_url.to_string()
        };
        let Some((si, ti)) = ui.locate(browser_id, browser_view.as_ref()) else {
            return;
        };
        let active_space = ui.active_space;
        let active_id = ui.spaces[si].active_id;
        let is_active = {
            let tab = &mut ui.spaces[si].tabs[ti];
            tab.browser_id = Some(browser_id);
            tab.url = stored_url.clone();
            si == active_space && active_id == Some(tab.id)
        };
        session_save_now(ui);
        if is_active {
            ui.address
                .set_text(Some(&CefString::from(visible_url(&stored_url))));
            update_star(ui);
        }
    });
}

fn handle_address_change(browser: &mut Browser, url: &str) {
    let browser_id = browser.identifier();
    let browser_view = {
        let mut b = browser.clone();
        browser_view_get_for_browser(Some(&mut b))
    };
    let stored_url = UI
        .with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|ui| {
                    if ntp::is_ntp_file_url(&ui.profile_dir, url) {
                        ntp::NEWTAB_URL.to_string()
                    } else {
                        url.to_string()
                    }
                })
                .unwrap_or_else(|| url.to_string())
        });
    let url = stored_url.as_str();
    let mut main_active = false;
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        let Some((si, ti)) = ui.locate(browser_id, browser_view.as_ref()) else {
            // Not a tab of the main window (e.g. a torn-off window): handled after this block.
            return;
        };
        let profile_dir = ui.profile_dir.clone();
        let active_space = ui.active_space;
        let active_id = ui.spaces[si].active_id;
        let is_active = {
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
            si == active_space && active_id == Some(tab.id)
        };
        main_active = is_active;
        session_save_now(ui);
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
    if !main_active {
        // Torn-off window or an Agent task window (own window, its own address bar).
        detached_update_address(browser_id, url);
    }
    // Site icon: immediately apply cached bytes (or reset to the globe) and start one
    // deduplicated fetch for this host when nothing is cached yet.
    let canonical = if ntp::is_newtab_url(url) { "" } else { url };
    let _ = favicon::ensure_for_browser(browser, canonical);
    favicon::apply_cached_to_browser(browser_id, canonical);
}

// ---------------------------------------------------------------- toolbar / tab delegates

wrap_button_delegate! {
    struct RmbBackButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 28, height: 32 }
        }
    }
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
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 28, height: 32 }
        }
    }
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
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 28, height: 32 }
        }
    }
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
            Size { width: 28, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            open_new_tab(ntp::NEWTAB_URL);
        }
    }
}

wrap_button_delegate! {
    struct RmbTabIconButton {
        tab_id: u64,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 20, height: 32 }
        }
        // Never let a crowded tab bar shrink the 16px favicon slot: CEF's box layout
        // clips the image into a thin strip when the button goes below 16px.
        fn minimum_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 20, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            activate_tab(self.tab_id);
        }
    }
}

wrap_button_delegate! {
    struct RmbZoomToastLabel {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 64, height: 24 }
        }
    }
    impl ButtonDelegate {}
}

/// Text label of the bottom download bar (not clickable).
wrap_button_delegate! {
    struct RmbDlBarText {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 120, height: 24 }
        }
    }
    impl ButtonDelegate {}
}

/// Download-bar buttons: 1 = 打开 file, 2 = 文件夹, 3 = 关闭下载栏.
wrap_button_delegate! {
    struct RmbDlBarBtn {
        action: i32,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: if self.action == 3 { 24 } else { 52 },
                height: 24,
            }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            download_bar_action(self.action);
        }
    }
}

wrap_button_delegate! {
    struct RmbTabAudioButton {
        tab_id: u64,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 18, height: 32 }
        }
        fn minimum_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 18, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            toggle_tab_mute(self.tab_id);
        }
    }
}

wrap_button_delegate! {
    struct RmbFaviconSlot {
        width: i32,
        height: i32,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: self.width, height: self.height }
        }
    }
    impl ButtonDelegate {}
}

wrap_button_delegate! {
    struct RmbTabTitleButton {
        tab_id: u64,
        pinned: bool,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            let w = if self.pinned {
                104
            } else {
                TAB_TITLE_W
                    .with(|m| m.borrow().get(&self.tab_id).copied())
                    .unwrap_or(160)
            };
            Size { width: w, height: 32 }
        }
        fn minimum_size(&self, _view: Option<&mut View>) -> Size {
            // The title is the part that gives way when tabs get narrow.
            Size {
                width: if self.pinned { 104 } else { TAB_TITLE_MIN_W },
                height: 32,
            }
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
            Size { width: 24, height: 32 }
        }
        fn minimum_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 24, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            dbg_ui!("[rmb-tab] close button pressed tab={}", self.tab_id);
            let pinned = UI.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map(|ui| find_tab_anywhere(ui, self.tab_id).map(|t| t.pinned).unwrap_or(false))
                    .unwrap_or(false)
            });
            if pinned {
                // Pinned tabs stay put: the × is hidden, and even a stray click must not close it.
                activate_tab(self.tab_id);
                return;
            }
            close_tab(self.tab_id);
        }
    }
}

wrap_button_delegate! {
    struct RmbDownloadsButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 30, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            ui_windows::open_downloads_window();
        }
    }
}

wrap_button_delegate! {
    struct RmbCheckUpdateButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 30, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            start_manual_update_check();
        }
    }
}

fn push_candidate(out: &mut Vec<String>, url: &str) {
    if out.len() >= 6 || url.trim().is_empty() {
        return;
    }
    if out.iter().any(|x| x == url) {
        return;
    }
    out.push(url.to_string());
}

/// History + bookmark URLs matching what was typed in the address bar (newest history first).
fn addr_candidates(input: &str) -> Vec<String> {
    let q = input.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut out: Vec<String> = Vec::new();
    HIST_STORE.with(|cell| {
        for v in cell.borrow().history.iter() {
            if out.len() >= 6 {
                break;
            }
            if v.url.to_ascii_lowercase().contains(&q) || v.title.to_ascii_lowercase().contains(&q) {
                push_candidate(&mut out, &v.url);
            }
        }
    });
    UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            for bm in ui.bookmarks.iter() {
                if out.len() >= 6 {
                    break;
                }
                if bm.url.to_ascii_lowercase().contains(&q) || bm.title.to_ascii_lowercase().contains(&q) {
                    push_candidate(&mut out, &bm.url);
                }
            }
        }
    });
    out
}

fn addr_ac_reset() {
    ADDR_AC.with(|cell| *cell.borrow_mut() = (String::new(), Vec::new(), 0));
}

/// Up/Down in the address bar: cycle through the typed text and up to 6 history/bookmark hits.
fn addr_ac_step(cur: &str, down: bool) -> Option<String> {
    ADDR_AC.with(|cell| {
        let mut st = cell.borrow_mut();
        let display = if st.2 == 0 {
            st.0.clone()
        } else {
            st.1.get(st.2 - 1).cloned().unwrap_or_default()
        };
        if cur != display {
            st.0 = cur.to_string();
            st.1 = addr_candidates(cur);
            st.2 = 0;
        }
        let n = st.1.len();
        if n == 0 {
            return None;
        }
        if down {
            st.2 = if st.2 >= n { 0 } else { st.2 + 1 };
        } else {
            st.2 = if st.2 == 0 { n } else { st.2 - 1 };
        }
        Some(if st.2 == 0 {
            st.0.clone()
        } else {
            st.1[st.2 - 1].clone()
        })
    })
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
                0x26 | 0x28 => {
                    // Up / Down: cycle through address-bar history / bookmark completion.
                    let cur = CefString::from(&tf.text()).to_string();
                    let down = ev.windows_key_code == 0x28;
                    match addr_ac_step(&cur, down) {
                        Some(v) => {
                            tf.set_text(Some(&CefString::from(v.as_str())));
                            1
                        }
                        None => 0,
                    }
                }
                13 => {
                    // VK_RETURN: navigate to what was typed.
                    let text = CefString::from(&tf.text()).to_string();
                    addr_ac_reset();
                    navigate_to(&text);
                    1
                }
                27 => {
                    // VK_ESCAPE: restore the current page URL in the address bar.
                    addr_ac_reset();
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
    format!("{n} 条登录")
}

fn make_vault_row(idx: usize, title: &str) -> Option<Panel> {
    let mut title_delegate = RmbVaultRowButton::new(idx);
    let title_button =
        label_button_create(Some(&mut title_delegate), Some(&CefString::from(title)))?;
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        title_button.set_text_color(state, ui_theme::colors().text_active);
    }
    let mut fill_delegate = RmbVaultFillButton::new(idx);
    let fill_button =
        label_button_create(Some(&mut fill_delegate), Some(&CefString::from("填入")))?;
    fill_button.set_tooltip_text(Some(&CefString::from(
        "把这条登录填入当前标签页",
    )));
    let mut del_delegate = RmbVaultDeleteButton::new(idx);
    let del_button =
        label_button_create(Some(&mut del_delegate), Some(&CefString::from("删除")))?;
    del_button.set_tooltip_text(Some(&CefString::from("删除这条登录")));

    let row = panel_create(None)?;
    row.set_background_color(ui_theme::colors().bg);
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
            format!("匹配 {shown} / {total} 条")
        } else if total > shown {
            format!("显示 {shown} / {total} 条 — 输入关键词筛选")
        } else {
            format!("共 {total} 条登录")
        };
        ui.status.set_text(Some(&CefString::from(status.as_str())));
        if let Some(w) = ui.window.as_ref() {
            w.set_title(Some(&CefString::from(
                format!("RM浏览器 密码库 — {}", logins_label(total)).as_str(),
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
        let msg = format!("正在编辑 {} — 点「保存」更新，点「新建」另加一条。", c.site);
        ui.status.set_text(Some(&CefString::from(msg.as_str())));
    });
    dbg_ui!("[rmb-vault] select idx={idx}");
}

fn vault_fill(idx: usize) {
    let Some(c) = vault_entry(idx) else {
        return;
    };
    let Some(browser) = main_browser() else {
        set_vault_status("没有可填入的标签页。");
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
        set_vault_status("当前标签页还没加载出页面。");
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
    set_vault_status(&format!("已填入 {} 到当前标签页。", c.site));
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
        set_vault_status("请填写网站（如 example.com 或 https://example.com）。");
        return;
    }
    if password.is_empty() {
        set_vault_status("请填写密码。");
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
        set_vault_status("密码库尚未加载。");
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
        format!("已保存 {site}（共 {count} 条）。")
    } else {
        "写入 vault.json 失败！".to_string()
    };
    set_vault_status(&msg);
    dbg_ui!("[rmb-vault] save idx={idx} ok={ok} count={count}");
}

fn vault_new_form() {
    VAULT_UI.with(|cell| {
        if let Some(ui) = cell.borrow_mut().as_mut() {
            vault_clear_form(ui);
            ui.status
                .set_text(Some(&CefString::from("新建登录 — 填好网站、用户名、密码后点「保存」。")));
            ui.site.request_focus();
        }
    });
}

fn vault_delete_selected() {
    let selected = VAULT_UI.with(|cell| cell.borrow().as_ref().and_then(|ui| ui.selected));
    match selected {
        Some(idx) => vault_delete_idx(idx),
        None => set_vault_status("请先选中一行，或直接点该行的「删除」。"),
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
        label_button.set_text_color(state, ui_theme::colors().text_active);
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
    open_vault_window_with(None);
}

/// Open (or focus) the vault window. `prefill` puts text into the filter box, e.g. the
/// current site's host when opened from the account chooser's 「管理」 button.
fn open_vault_window_with(prefill: Option<&str>) {
    let existing = VAULT_UI.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if let Some(win) = existing {
        win.show();
        if let Some(p) = prefill {
            VAULT_UI.with(|cell| {
                if let Some(ui) = cell.borrow_mut().as_mut() {
                    ui.filter.set_text(Some(&CefString::from(p)));
                }
            });
            vault_refresh_list();
        }
        return;
    }
    if !ensure_vault_data() {
        return;
    }

    let mut filter_delegate = RmbVaultFilterDelegate::new();
    let filter = textfield_create(Some(&mut filter_delegate)).expect("vault filter");
    filter.set_placeholder_text(Some(&CefString::from("按网站或用户名筛选")));
    if let Some(p) = prefill {
        filter.set_text(Some(&CefString::from(p)));
    }

    let mut new_delegate = RmbVaultNewButton::new();
    let new_button = label_button_create(Some(&mut new_delegate), Some(&CefString::from("新建")))
        .expect("vault new button");
    new_button.set_tooltip_text(Some(&CefString::from("新增一条登录")));

    let mut import_delegate = RmbVaultImportButton::new();
    let import_button =
        label_button_create(Some(&mut import_delegate), Some(&CefString::from("导入")))
            .expect("vault import button");
    import_button.set_tooltip_text(Some(&CefString::from(
        "从本机 Edge / Chrome / 360 / 夸克等浏览器导入收藏夹和已保存的密码（只在本机处理，不上传）",
    )));
    let backup_button = backup_ui::make_vault_backup_button().expect("vault backup button");

    let list = panel_create(None).expect("vault list panel");
    list.set_background_color(ui_theme::colors().list_bg);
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
    site.set_placeholder_text(Some(&CefString::from("example.com 或 https://example.com")));
    let username = textfield_create(Some(&mut RmbVaultFieldDelegate::new())).expect("vault user");
    username.set_placeholder_text(Some(&CefString::from("用户名 / 邮箱")));
    let password = textfield_create(Some(&mut RmbVaultFieldDelegate::new())).expect("vault pass");
    password.set_placeholder_text(Some(&CefString::from("密码")));
    password.set_password_input(1);

    let mut save_delegate = RmbVaultSaveButton::new();
    let save_button = label_button_create(Some(&mut save_delegate), Some(&CefString::from("保存")))
        .expect("vault save button");
    save_button.set_tooltip_text(Some(&CefString::from("保存表单（新增或更新）")));
    let mut new_form_delegate = RmbVaultNewButton::new();
    let new_form_button =
        label_button_create(Some(&mut new_form_delegate), Some(&CefString::from("新建")))
            .expect("vault new form button");
    let mut del_delegate = RmbVaultDeleteSelectedButton::new();
    let delete_button =
        label_button_create(Some(&mut del_delegate), Some(&CefString::from("删除所选")))
            .expect("vault delete button");
    let mut gen_delegate = RmbVaultGenButton::new();
    let gen_button =
        label_button_create(Some(&mut gen_delegate), Some(&CefString::from("生成随机密码")))
            .expect("vault gen button");
    gen_button.set_tooltip_text(Some(&CefString::from("在密码框填入 16 位随机密码")));

    let mut status_delegate = RmbNoopLabelButton::new();
    let status = label_button_create(Some(&mut status_delegate), Some(&CefString::from("")))
        .expect("vault status label");
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        status.set_text_color(state, ui_theme::colors().text_inactive);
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
    let site_row = make_form_row("网站", &site);
    let user_row = make_form_row("用户名", &username);
    let pass_row = make_form_row("密码", &password);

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
    for button in [&save_button, &new_form_button, &delete_button, &gen_button] {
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
/// `top_url` (the main-frame URL) picks the credentials; `frame` may be a same-site login
/// iframe (Aliyun's account.aliyun.com embeds passport.aliyun.com/havanaone/login). The
/// password script itself waits for SPA-rendered fields, so injecting at `load_end` is safe.
///
/// One matching account → fill it straight away (0.5.1 behaviour). Several accounts → show
/// the in-page account chooser instead of guessing: in the main frame when the form is in
/// the main document, or in the top-level page (portal, never clipped by a small iframe)
/// when the form lives in a login iframe; the iframe script reports its field position and
/// fills the chosen account when the top page posts it back. `top_frame` is the main frame
/// handle when `is_main` is false.
fn autofill_for_frame(
    top_url: &str,
    frame: &mut Frame,
    is_main: bool,
    top_frame: Option<&mut Frame>,
) -> bool {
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
    let frame_host: Option<String> = if is_main {
        None
    } else {
        match vault::host_of(&frame_url) {
            Some(h) => Some(h),
            None => return false,
        }
    };
    if !ensure_vault_data() {
        return false;
    }
    let (cands, allowed): (Vec<vault::Credential>, Vec<usize>) = VAULT_DATA.with(|d| {
        let b = d.borrow();
        let Some(v) = b.as_ref() else {
            return (Vec::new(), Vec::new());
        };
        let cands = vault::candidates_for_url(&v.entries, top_url);
        let allowed: Vec<usize> = cands
            .iter()
            .enumerate()
            .filter(|(_, c)| match &frame_host {
                Some(h) => vault::same_site_for_frame(c, h),
                None => true,
            })
            .map(|(i, _)| i)
            .collect();
        (cands.into_iter().cloned().collect(), allowed)
    });
    if allowed.is_empty() {
        return false;
    }
    // One saved account for this frame → fill it straight away (0.5.1 behaviour).
    if allowed.len() == 1 {
        let c = &cands[allowed[0]];
        let script = vault::autofill_script(&c.username, &c.password);
        frame.execute_java_script(Some(&CefString::from(script.as_str())), None, 0);
        dbg_ui!(
            "[rmb-vault] autofill top={top_url} frame={frame_url} -> {}",
            c.site
        );
        return true;
    }
    // Several accounts → chooser. Main frame: the script handles both a form in this
    // document and portal duty for login iframes. Iframe: child agent (reports geometry,
    // fills on demand); the top-level page runs the same chooser script as the portal.
    let script = vault::autofill_pick_script(&cands, if is_main { None } else { Some(&allowed) });
    frame.execute_java_script(Some(&CefString::from(script.as_str())), None, 0);
    if !is_main {
        if let Some(top) = top_frame {
            let portal = vault::autofill_pick_script(&cands, None);
            top.execute_java_script(Some(&CefString::from(portal.as_str())), None, 0);
        }
    }
    dbg_ui!(
        "[rmb-vault] autofill chooser top={top_url} frame={frame_url} -> {} of {} accounts",
        allowed.len(),
        cands.len()
    );
    true
}

// ---------------------------------------------------------------- save-password prompt

/// Credentials submitted on a login form, kept until the main frame actually navigates to a
/// different page (evidence that the login went through). A failed login stays on the same
/// page (maybe with an error message) and therefore never triggers the "save password?" prompt.
struct PendingLogin {
    source: String,
    url_key: String,
    username: String,
    password: String,
    at: std::time::Instant,
}

thread_local! {
    static PENDING_LOGINS: RefCell<Vec<(i32, PendingLogin)>> = const { RefCell::new(Vec::new()) };
}

/// Scheme + host + path of a URL without query/fragment (lower-case), used to tell a real
/// post-login navigation from a failed login reloading/redirecting the same page.
fn page_key(url: &str) -> String {
    let u = url.trim();
    let no_frag = u.split('#').next().unwrap_or("");
    let no_query = no_frag.split('?').next().unwrap_or("");
    no_query.trim_end_matches('/').to_ascii_lowercase()
}

/// Remember the credentials a login form just submitted for this tab (replaces older ones).
/// `key_url` is the top-level page URL (a submit inside a cross-origin login iframe still
/// navigates the top page after a successful login), used for the "did it really move?" test.
fn record_pending_login(
    browser_id: i32,
    source: &str,
    key_url: &str,
    username: &str,
    password: &str,
) {
    if password.is_empty() {
        return;
    }
    let now = std::time::Instant::now();
    PENDING_LOGINS.with(|c| {
        let mut v = c.borrow_mut();
        v.retain(|(id, p)| {
            *id != browser_id && now.duration_since(p.at) < std::time::Duration::from_secs(300)
        });
        v.push((
            browser_id,
            PendingLogin {
                source: source.to_string(),
                url_key: page_key(key_url),
                username: username.to_string(),
                password: password.to_string(),
                at: now,
            },
        ));
    });
}

/// After the main frame moved to `url`: if that page differs from where a login form was
/// submitted in this tab, ask whether to save/update that password.
fn maybe_prompt_pending_login(browser_id: i32, url: &str, why: &str) {
    let key = page_key(url);
    if key.is_empty() || key == "about:blank" {
        return;
    }
    let now = std::time::Instant::now();
    let hit = PENDING_LOGINS.with(|c| {
        let mut v = c.borrow_mut();
        v.retain(|(_, p)| now.duration_since(p.at) < std::time::Duration::from_secs(300));
        let pos = v
            .iter()
            .position(|(id, p)| *id == browser_id && p.url_key != key);
        pos.map(|i| v.remove(i).1)
    });
    let Some(p) = hit else {
        return;
    };
    dbg_ui!(
        "[rmb-vault] login navigation ({why}) url={url} -> prompt save host={}",
        p.source
    );
    let mut task = RmbPwPromptTask::new(browser_id, p.source, p.username, p.password);
    post_task(ThreadId::UI, Some(&mut task));
}

wrap_task! {
    struct RmbPwPromptTask {
        browser_id: i32,
        source: String,
        username: String,
        password: String,
    }
    impl Task {
        fn execute(&self) {
            prompt_save_password(self.browser_id, &self.source, &self.username, &self.password);
        }
    }
}

wrap_task! {
    // The in-page account chooser's 「管理」 button: open the vault window (pre-filtered to
    // the current site) where accounts can be edited or deleted.
    struct RmbOpenVaultTask {
        host: String,
    }
    impl Task {
        fn execute(&self) {
            let h = self.host.trim();
            if h.is_empty() {
                open_vault_window();
            } else {
                open_vault_window_with(Some(h));
            }
        }
    }
}

/// Runs on the UI thread after a page reported a submitted login form (`RMB_PW_CAPTURE:`
/// console line). Offers to save / update the credential, or to never ask for this site.
fn prompt_save_password(browser_id: i32, source: &str, username: &str, password: &str) {
    if password.is_empty() || !settings_now().save_passwords {
        return;
    }
    let Some(dir) = UI.with(|ui| ui.borrow().as_ref().map(|h| h.profile_dir.clone())) else {
        return;
    };
    let incognito = UI.with(|ui| {
        ui.borrow()
            .as_ref()
            .map(|h| {
                h.spaces
                    .iter()
                    .flat_map(|s| s.tabs.iter())
                    .find(|t| t.browser_id == Some(browser_id))
                    .map(|t| t.incognito)
                    .unwrap_or(false)
            })
            .unwrap_or(false)
    });
    if incognito {
        dbg_ui!("[rmb-vault] save prompt skipped: incognito");
        return;
    }
    let Some(host) = vault::host_of(source) else {
        return;
    };
    if vault::is_never(&dir, &host) {
        dbg_ui!("[rmb-vault] save prompt skipped: never-save list has {host}");
        return;
    }
    if !ensure_vault_data() {
        return;
    }
    let (already_same, can_update) = VAULT_DATA.with(|d| {
        let b = d.borrow();
        let Some(v) = b.as_ref() else {
            return (false, false);
        };
        let same_host: Vec<&vault::Credential> = v
            .entries
            .iter()
            .filter(|c| vault::score_for_url(c, source) > 0)
            .collect();
        let same = same_host
            .iter()
            .any(|c| c.username == username && c.password == password);
        let upd = same_host
            .iter()
            .any(|c| c.username == username && c.password != password);
        (same, upd)
    });
    if already_same {
        dbg_ui!("[rmb-vault] save prompt skipped: already saved ({host})");
        return;
    }
    let user_shown = if username.is_empty() {
        "（没有用户名）".to_string()
    } else {
        username.to_string()
    };
    let text = if can_update {
        format!(
            "更新 {host} 保存的密码？\n\n用户名：{user_shown}\n\n「是」用新密码更新\n「否」这次不保存\n「取消」从不保存此站"
        )
    } else {
        format!(
            "保存 {host} 的登录密码？\n\n用户名：{user_shown}\n\n「是」保存\n「否」这次不保存\n「取消」从不保存此站"
        )
    };
    let answer = update_confirm3("RMBrowser 保存密码", &text);
    if answer == IDNO {
        return;
    }
    if answer == IDCANCEL {
        vault::add_never(&dir, &host);
        rmb_log!("[rmb-vault] never save passwords for {host}");
        return;
    }
    if answer != IDYES {
        return;
    }
    let mut changed = false;
    VAULT_DATA.with(|d| {
        let mut b = d.borrow_mut();
        if let Some(v) = b.as_mut() {
            if let Some(c) = v
                .entries
                .iter_mut()
                .find(|c| vault::score_for_url(c, source) > 0 && c.username == username)
            {
                c.password = password.to_string();
                c.url = source.to_string();
                changed = true;
            } else {
                v.entries.push(vault::Credential {
                    site: host.clone(),
                    url: source.to_string(),
                    username: username.to_string(),
                    password: password.to_string(),
                    note: String::new(),
                });
                changed = true;
            }
        }
    });
    if changed {
        persist_vault();
        rmb_log!(
            "[rmb-vault] saved password host={host} action={}",
            if can_update { "update" } else { "add" }
        );
        if VAULT_UI.with(|c| c.borrow().is_some()) {
            vault_refresh_list();
        }
    }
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
            dbg_ui!("[rmb-display] load_end main={} url={:?}", frame.is_main(), frame_url);
            if frame.is_main() != 0 {
                autofill_for_frame(&frame_url, frame, true, None);
                if frame_url.starts_with("http://") || frame_url.starts_with("https://") {
                    let script = vault::capture_script();
                    frame.execute_java_script(
                        Some(&CefString::from(script.as_str())),
                        Some(&CefString::from(frame_url.as_str())),
                        0,
                    );
                }
                if let Some(b) = browser {
                    // Keep the address bar / tab URL in step with the committed main-frame URL.
                    // `OnAddressChange` is not raised for every navigation (e.g. an external CDP
                    // `Page.navigate` onto an error page), which used to leave the address bar
                    // stuck on its placeholder while the page had already moved on.
                    sync_address_bar_from_frame(b, &frame_url);
                    maybe_prompt_pending_login(b.identifier(), &frame_url, "load");
                }
                return;
            }
            let Some(browser) = browser else {
                return;
            };
            let Some(main) = browser.main_frame() else {
                return;
            };
            let top_url = CefString::from(&main.url()).to_string();
            if (frame_url.starts_with("http://") || frame_url.starts_with("https://"))
                && vault::frame_may_host_login(&frame_url)
            {
                let script = vault::capture_script();
                frame.execute_java_script(
                    Some(&CefString::from(script.as_str())),
                    Some(&CefString::from(frame_url.as_str())),
                    0,
                );
            }
            autofill_for_frame(&top_url, frame, false, browser.main_frame().as_mut());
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
    struct RmbVaultGenButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 120, height: 30 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            let pw = vault::gen_password(16);
            VAULT_UI.with(|cell| {
                if let Some(ui) = cell.borrow().as_ref() {
                    ui.password.set_text(Some(&CefString::from(pw.as_str())));
                    ui.status.set_text(Some(&CefString::from("已生成 16 位随机密码（点「保存」）")));
                }
            });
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
            crate::apply_window_icon(window);
            window.set_title(Some(&CefString::from("RM浏览器 密码库")));
            ui_kit::apply_dark_title_bar(window_handle_id(window));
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
        // Chrome container of a torn-off (detached) tab window: not the main window, but the
        // BrowserView lives inside this root instead of being the window's only child.
        detached_root: RefCell<Option<Panel>>,
        initial_show_state: ShowState,
    }

    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            // A torn-off tab window opens slightly smaller than the main window so it fits the
            // screen when dropped near its edge.
            if self.detached_root.borrow().is_some() {
                Size { width: 1040, height: 700 }
            } else {
                Size { width: 1280, height: 800 }
            }
        }
    }

    impl PanelDelegate {}

    impl WindowDelegate {
        fn on_window_bounds_changed(
            &self,
            _window: Option<&mut Window>,
            _new_bounds: Option<&Rect>,
        ) {
            if self.root.borrow().is_some() {
                schedule_tab_widths();
            }
        }
        fn on_window_created(&self, window: Option<&mut Window>) {
            let Some(window) = window else {
                return;
            };
            let is_main = self.root.borrow().is_some();
            crate::apply_window_icon(window);
            if is_main {
                MAIN_WINDOW.with(|cell| {
                    *cell.borrow_mut() = Some(window.clone());
                });
                let root = self.root.borrow();
                if let Some(root) = root.as_ref() {
                    let mut view = View::from(root);
                    window.add_child_view(Some(&mut view));
                }
                drop(root);
                init_control_ui(window);
                schedule_tab_widths();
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
            } else if let Some(detached) = self.detached_root.borrow().as_ref() {
                // Torn-off tab window: our own tab strip + toolbar + content, native OS frame.
                let mut view = View::from(detached);
                window.add_child_view(Some(&mut view));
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
                    if !hidden_launch() {
                        View::from(&view).request_focus();
                    }
                }
            } else if let Some(browser_view) = self.browser_view.borrow().as_ref() {
                let view = View::from(browser_view);
                view.request_focus();
            }

            if self.initial_show_state != ShowState::HIDDEN {
                window.show();
            } else if is_main {
                // Quiet launch: let CEF create the browser + compositor (a never-shown window
                // stops producing frames, so CDP screenshots would hang), then hide it again
                // in the same turn. WS_EX_TOOLWINDOW keeps it out of the taskbar and
                // WS_EX_NOACTIVATE keeps focus where it was; hiding happens before the message
                // loop paints anything.
                let hwnd = window_handle_id(window);
                #[cfg(windows)]
                prepare_hidden_window_style(hwnd);
                window.show();
                #[cfg(windows)]
                hide_main_window_native(hwnd);
                rmb_log!("[rmb-shell] hidden launch: main window kept hidden (hwnd={hwnd})");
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

        // Main window is frameless (ego-style): tabs and window buttons share one white row,
        // which removes the native title bar row. Popups keep the normal OS frame.
        fn is_frameless(&self, _window: Option<&mut Window>) -> i32 {
            if self.root.borrow().is_some() { 1 } else { 0 }
        }

        fn with_standard_window_buttons(&self, _window: Option<&mut Window>) -> i32 {
            if self.root.borrow().is_some() { 0 } else { 1 }
        }

        fn on_window_closing(&self, _window: Option<&mut Window>) {
            dbg_ui!("[rmb-window] on_window_closing main={}", self.root.borrow().is_some());
            if self.root.borrow().is_some() {
                // 0.7.44: a real close of the main window is in progress — never let the
                // Agent-window close hook turn a quitting teardown into "hide".
                #[cfg(windows)]
                crate::space_close::win::set_quitting();
                // Main window is going away; close helper windows and stop tab bookkeeping
                // before CEF tears browsers down.
                close_vault_window();
                close_bookmark_manager();
                close_space_dialog();
                close_space_preview_window();
                close_history_panel();
                ui_windows::close_all_helper_windows();
                EXTRA_WINDOWS.with(|cell| {
                    for w in cell.borrow().iter() {
                        if let Some(win) = w.window.as_ref() {
                            if win.is_closed() == 0 {
                                win.close();
                            }
                        }
                    }
                });
                DETACHED.with(|cell| cell.borrow_mut().clear());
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
                    let r = browser_host.try_close_browser();
                    if r == 0 {
                        // A browser view that was moved into this window (tab tear-off) refuses
                        // the polite close; force it so the window's X still works.
                        dbg_ui!("[rmb-window] popup can_close try=0 -> force close_browser");
                        browser_host.close_browser(1);
                    }
                    return 1;
                }
            }
            dbg_ui!("[rmb-window] popup can_close no browser");
            1
        }

        fn on_accelerator(&self, _window: Option<&mut Window>, command_id: i32) -> i32 {
            if self.root.borrow().is_none() {
                return 0;
            }
            match command_id {
                CMD_NEW_TAB => {
                    open_new_tab(ntp::NEWTAB_URL);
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

/// Bookkeeping once a tab's browser really exists: remember its browser id (the tab may have
/// been registered before the browser existed) and focus it if it is the tab being shown.
fn browser_created_now(ui: &mut UiHandles, browser_id: i32, view: &BrowserView) {
    let Some((si, ti)) = ui.locate(browser_id, Some(view)) else {
        return;
    };
    let active_space = ui.active_space;
    let active_id = ui.spaces[si].active_id;
    let tab_id = ui.spaces[si].tabs[ti].id;
    let space_id = ui.spaces[si].id;
    let mut in_agent = false;
    if !(si == active_space && active_id == Some(tab_id) && ui.shown_tab == Some(tab_id)) {
        // Agent task window: the new BrowserView is the active tab shown in its own window.
        // May run synchronously from inside `show_tab_in_agent_window` while AGENT_WINDOWS
        // is mutably borrowed: a failed try_borrow simply means "not detected here" and the
        // caller already knows which tab it is attaching.
        in_agent = AGENT_WINDOWS.with(|c| {
            c.try_borrow()
                .map(|g| g.iter().any(|w| w.space_id == space_id && w.shown_tab == Some(tab_id)))
                .unwrap_or(false)
        });
    }
    let tab = &mut ui.spaces[si].tabs[ti];
    tab.browser_id = Some(browser_id);
    let shown = in_agent
        || (si == active_space && active_id == Some(tab_id) && ui.shown_tab == Some(tab_id));
    dbg_ui!("[rmb-tab] browser_created tab={} shown={shown}", tab.id);
    if shown && !hidden_launch() {
        View::from(&tab.browser_view).request_focus();
    }
}

wrap_task! {
    struct RmbBrowserCreatedTask {
        browser_id: i32,
        view: BrowserView,
    }

    impl Task {
        fn execute(&self) {
            UI.with(|cell| {
                let mut borrow = cell.borrow_mut();
                let Some(ui) = borrow.as_mut() else {
                    return;
                };
                browser_created_now(ui, self.browser_id, &self.view);
            });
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

        /// Fired when the view's underlying browser has really been created (after the view was
        /// added to the content host). If this is the tab currently shown, hand it keyboard
        /// focus and remember the browser id. Note: CEF can call this synchronously from inside
        /// `add_child_view` while the UI state is already borrowed, so fall back to a task.
        fn on_browser_created(
            &self,
            browser_view: Option<&mut BrowserView>,
            browser: Option<&mut Browser>,
        ) {
            let (Some(view), Some(browser)) = (browser_view, browser) else {
                return;
            };
            let browser_id = browser.identifier();
            let view = view.clone();
            let handled = UI
                .try_with(|cell| {
                    let Ok(mut borrow) = cell.try_borrow_mut() else {
                        return false;
                    };
                    let Some(ui) = borrow.as_mut() else {
                        return true;
                    };
                    browser_created_now(ui, browser_id, &view);
                    true
                })
                .unwrap_or(false);
            if !handled {
                let mut task = RmbBrowserCreatedTask::new(browser_id, view);
                post_task(ThreadId::UI, Some(&mut task));
            }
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
            browser_view: Option<&mut BrowserView>,
            popup_browser_view: Option<&mut BrowserView>,
            is_devtools: i32,
        ) -> i32 {
            dbg_ui!("[rmb-popup] on_popup_browser_view_created called is_devtools={is_devtools}");
            let Some(popup) = popup_browser_view.cloned() else {
                return 0;
            };
            // target=_blank / window.open from a tab opens as a new tab in the SAME Space as
            // its opener (0.7.32): an Agent Space popup goes to that Space's Agent window, a
            // user Space popup to that Space — never into the main window's active Space.
            if is_devtools == 0 {
                let url = popup
                    .browser()
                    .and_then(|b| b.main_frame())
                    .map(|f| CefString::from(&f.url()).to_string())
                    .unwrap_or_default();
                let parent_browser_id = browser_view
                    .as_ref()
                    .and_then(|v| v.browser())
                    .map(|b| b.identifier())
                    .unwrap_or(-1);
                let parent_view = browser_view.map(|v| (*v).clone());
                if register_popup_tab(parent_browser_id, parent_view, popup.clone(), &url) {
                    return 1;
                }
            }
            // DevTools or fallback: separate top-level window.
            let mut window_delegate = RmbWindowDelegate::new(
                RefCell::new(Some(popup)),
                RefCell::new(None),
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
            EXTRA_WINDOWS.with(|cell| cell.borrow_mut().retain(|w| w.browser_id != browser_id));
            DETACHED.with(|cell| {
                cell.borrow_mut().retain(|d| d.agent_space.is_some() || d.browser_id != browser_id)
            });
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
            dbg_ui!("[rmb-display] title_change id={} title={:?}", browser.identifier(), title.to_string());
            handle_title_change(browser, &title.to_string());
            dbg_ui!("[rmb-display] title_change done");
        }

        fn on_favicon_urlchange(
            &self,
            browser: Option<&mut Browser>,
            icon_urls: Option<&mut CefStringList>,
        ) {
            let (Some(browser), Some(urls)) = (browser, icon_urls) else {
                return;
            };
            let page_url = browser
                .main_frame()
                .map(|f| CefString::from(&f.url()).to_string())
                .unwrap_or_default();
            let list: Vec<String> = std::mem::take(urls).into_iter().collect();
            dbg_ui!(
                "[rmb-fav] urlchange browser={} page={page_url} icons={}",
                browser.identifier(),
                list.len()
            );
            favicon::on_favicon_urlchange(browser, &page_url, &list);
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
            #[cfg(windows)]
            wx_login::close_if_callback(&url.to_string());
            dbg_ui!("[rmb-display] address_change id={} url={:?}", browser.identifier(), url.to_string());
            handle_address_change(browser, &url.to_string());
            maybe_prompt_pending_login(browser.identifier(), &url.to_string(), "address");
            dbg_ui!("[rmb-display] address_change done");
        }

        fn on_console_message(
            &self,
            browser: Option<&mut Browser>,
            _level: LogSeverity,
            message: Option<&CefString>,
            source: Option<&CefString>,
            _line: i32,
        ) -> i32 {
            let (Some(browser), Some(message)) = (browser, message) else {
                return 0;
            };
            let msg = message.to_string();
            if let Some(rest) = msg.strip_prefix("RMB_VAULT_MANAGE:") {
                let host = settings::percent_decode(rest.trim());
                dbg_ui!("[rmb-vault] manage requested for host={host}");
                let mut task = RmbOpenVaultTask::new(host);
                post_task(ThreadId::UI, Some(&mut task));
                return 1;
            }
            let Some(rest) = msg.strip_prefix("RMB_PW_CAPTURE:") else {
                return 0;
            };
            let src = source.map(|s| s.to_string()).unwrap_or_default();
            let json = settings::percent_decode(rest.trim());
            #[derive(serde::Deserialize)]
            struct Cap {
                #[serde(default)]
                u: String,
                #[serde(default)]
                p: String,
                #[serde(default)]
                loc: String,
            }
            if let Ok(cap) = serde_json::from_str::<Cap>(&json) {
                if !cap.p.is_empty() {
                    // Prefer the URL reported by the script; `source` is empty for injected code.
                    let source = if cap.loc.is_empty() { src } else { cap.loc };
                    dbg_ui!(
                        "[rmb-vault] capture host={} user_len={} pass_len={}",
                        source,
                        cap.u.len(),
                        cap.p.len()
                    );
                    // Do not prompt yet: only remember the submission. The prompt fires when
                    // the main frame moves to a different page (login likely succeeded).
                    let top_url = browser
                        .main_frame()
                        .map(|f| CefString::from(&f.url()).to_string())
                        .unwrap_or_default();
                    let key_url = if top_url.starts_with("http://")
                        || top_url.starts_with("https://")
                    {
                        top_url.as_str()
                    } else {
                        source.as_str()
                    };
                    record_pending_login(
                        browser.identifier(),
                        &source,
                        key_url,
                        &cap.u,
                        &cap.p,
                    );
                }
            }
            1
        }
    }
}

/// Bottom download bar buttons: 1 = open the downloaded file, 2 = show it in Explorer,
/// 3 = hide the bar (the toolbar 下载内容 button / Ctrl+J still opens the full list).
fn download_bar_action(action: i32) {
    if action == 3 {
        UI.with(|cell| {
            if let Some(ui) = cell.borrow().as_ref() {
                ui.download_bar.set_visible(0);
            }
        });
        return;
    }
    let path = UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|u| u.download_bar_path.clone())
            .unwrap_or_default()
    });
    if path.is_empty() {
        return;
    }
    if action == 1 {
        let _ = shell_open(&path);
    } else {
        let _ = platform::reveal_in_explorer(&path);
    }
}

/// Post a UI task that repaints the download bar from the record `id` (0.7.40).
/// `show` also un-hides the bar — set on download start so the click is never silent.
fn schedule_download_bar(id: u32, show: bool) {
    let mut task = RmbDownloadBarTask::new(id, show);
    post_task(ThreadId::UI, Some(&mut task));
}

wrap_task! {
    struct RmbDownloadBarTask {
        id: u32,
        show: bool,
    }
    impl Task {
        fn execute(&self) {
            let item = DOWNLOADS.with(|cell| {
                cell.borrow()
                    .iter()
                    .find(|x| x.id == self.id)
                    .cloned()
            });
            let Some(it) = item else {
                return;
            };
            UI.with(|cell| {
                let mut borrow = cell.borrow_mut();
                let Some(ui) = borrow.as_mut() else {
                    return;
                };
                let text = truncate_label(&downloads::bar_text(&it), 72);
                ui.download_label.set_text(Some(&CefString::from(text.as_str())));
                ui.download_bar_path = it.path.clone();
                let done = it.state == "done";
                ui.download_open_btn.set_visible(if done { 1 } else { 0 });
                ui.download_reveal_btn.set_visible(1);
                if self.show {
                    ui.download_bar.set_visible(1);
                }
                View::from(&ui.download_bar).invalidate_layout();
            });
            // 0.7.41: toolbar download button state + 360-style bottom-right toast.
            match it.state.as_str() {
                "downloading" | "paused" => {
                    DL_BUSY.store(true, Ordering::Relaxed);
                }
                "done" => {
                    DL_BUSY.store(false, Ordering::Relaxed);
                    DL_UNREAD.store(true, Ordering::Relaxed);
                }
                _ => {
                    DL_BUSY.store(false, Ordering::Relaxed);
                }
            }
            update_download_button();
            dl_toast::notify(&it);
        }
    }
}

/// 0.7.41: download button state — blue while a download is running, and blue again with an
/// unread "new download" until the user opens the downloads window (`clear_download_unread`).
static DL_BUSY: AtomicBool = AtomicBool::new(false);
static DL_UNREAD: AtomicBool = AtomicBool::new(false);

fn update_download_button() {
    UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return;
        };
        if DL_BUSY.load(Ordering::Relaxed) || DL_UNREAD.load(Ordering::Relaxed) {
            let color = if ui_theme::is_dark() { ICON_BLUE_SOFT } else { ICON_BLUE };
            set_icon_states(&ui.download_button, 0xE896, color, color, color, 16);
        } else {
            set_icon_states(&ui.download_button, 0xE896, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
        }
    });
}

/// Called when the downloads window opens: the finished downloads have been seen.
pub(crate) fn clear_download_unread() {
    DL_UNREAD.store(false, Ordering::Relaxed);
    update_download_button();
}

/// Avoid silently overwriting an existing file in the download folder (Chrome/Edge
/// behaviour): `模板.xlsx` → `模板 (1).xlsx`, `模板 (2).xlsx`, …
fn unique_download_path(dir: &std::path::Path, name: &str) -> PathBuf {
    let first = dir.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for n in 1..10_000u32 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    first
}

/// Actions on a download row: 3 pause, 4 resume, 5 cancel, 6 retry (re-download from URL).
pub(crate) fn download_action(id: u32, action: i32) {
    match action {
        3 | 4 | 5 => {
            let cb = DOWNLOAD_CTRL.with(|cell| cell.borrow().get(&id).cloned());
            match cb {
                Some(cb) => {
                    match action {
                        3 => cb.pause(),
                        4 => cb.resume(),
                        _ => cb.cancel(),
                    }
                    dbg_ui!("[rmb-download] action={action} id={id}");
                }
                None => dbg_ui!("[rmb-download] action={action} id={id} ignored (no live callback)"),
            }
        }
        6 => {
            let old = DOWNLOADS.with(|cell| {
                cell.borrow()
                    .iter()
                    .find(|x| x.id == id)
                    .cloned()
            });
            if let Some(old) = old {
                if !old.url.is_empty() {
                    // Retry re-downloads into the same name: drop the leftover partial file
                    // first, otherwise `unique_download_path` would pick "name (1)".
                    if matches!(old.state.as_str(), "interrupted" | "canceled") && !old.path.is_empty() {
                        let _ = std::fs::remove_file(&old.path);
                    }
                    if let Some(host) = main_browser().and_then(|b| b.host()) {
                        host.start_download(Some(&CefString::from(old.url.as_str())));
                        dbg_ui!("[rmb-download] retry id={id} url={}", old.url);
                    }
                }
            }
        }
        _ => {}
    }
    ui_windows::schedule_downloads_refresh();
}

wrap_task! {
    struct RmbDownloadActionTask {
        id: u32,
        action: i32,
    }
    impl Task {
        fn execute(&self) {
            download_action(self.id, self.action);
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
            download_item: Option<&mut DownloadItem>,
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
            let dir = configured_downloads_dir();
            let _ = std::fs::create_dir_all(&dir);
            let path = unique_download_path(&dir, &safe_download_name(&suggested));
            let file_name = path
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| safe_download_name(&suggested));
            dbg_ui!(
                "[rmb-download] before name={suggested} path={}",
                path.display()
            );
            // Chromium's download target handling expects native separators on Windows.
            let path_string = normalized_dir(&path);
            if let Some(item) = download_item {
                let id = item.id();
                let url = CefString::from(&item.url()).to_string();
                DOWNLOADS.with(|cell| {
                    downloads::upsert(
                        &mut cell.borrow_mut(),
                        downloads::Item {
                            id,
                            name: file_name,
                            path: path_string.clone(),
                            url,
                            received: item.received_bytes(),
                            total: item.total_bytes(),
                            percent: item.percent_complete(),
                            state: "downloading".to_string(),
                        },
                    );
                });
                ui_windows::schedule_downloads_refresh();
                schedule_download_bar(id, true);
            }
            callback.cont(Some(&CefString::from(path_string.as_str())), 0);
            1
        }

        fn on_download_updated(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            callback: Option<&mut DownloadItemCallback>,
        ) {
            let Some(item) = download_item else {
                return;
            };
            let id = item.id();
            let path = CefString::from(&item.full_path()).to_string();
            let name = CefString::from(&item.suggested_file_name()).to_string();
            let url = CefString::from(&item.url()).to_string();
            let state = if item.is_complete() != 0 {
                "done"
            } else if item.is_canceled() != 0 {
                "canceled"
            } else if item.is_interrupted() != 0 {
                "interrupted"
            } else if item.is_paused() != 0 {
                "paused"
            } else {
                "downloading"
            };
            dbg_ui!(
                "[rmb-download] updated path={path} received={} total={} percent={} state={state} valid={} in_progress={} complete={}",
                item.received_bytes(),
                item.total_bytes(),
                item.percent_complete(),
                item.is_valid(),
                item.is_in_progress(),
                item.is_complete()
            );
            if let Some(cb) = callback {
                DOWNLOAD_CTRL.with(|cell| {
                    let mut map = cell.borrow_mut();
                    if state == "downloading" || state == "paused" {
                        map.insert(id, cb.clone());
                    } else {
                        map.remove(&id);
                    }
                });
            }
            DOWNLOADS.with(|cell| {
                let mut list = cell.borrow_mut();
                let prev = list.iter().find(|x| x.id == id).cloned().unwrap_or_default();
                let path = if path.is_empty() { prev.path.clone() } else { path };
                let name = std::path::Path::new(&path)
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| {
                        if name.is_empty() {
                            prev.name.clone()
                        } else {
                            safe_download_name(&name)
                        }
                    });
                let url = if url.is_empty() { prev.url.clone() } else { url };
                downloads::upsert(
                    &mut list,
                    downloads::Item {
                        id,
                        name,
                        path,
                        url,
                        received: item.received_bytes(),
                        total: item.total_bytes(),
                        percent: item.percent_complete(),
                        state: state.to_string(),
                    },
                );
            });
            ui_windows::schedule_downloads_refresh();
            schedule_download_bar(id, false);
        }
    }
}

wrap_request_handler! {
    struct RmbRequestHandler;

    impl RequestHandler {
        /// Links inside the built-in Space overview page use `rmb-overview://…`; cancel the
        /// navigation and run the matching UI action instead.
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _user_gesture: i32,
            _is_redirect: i32,
        ) -> i32 {
            let Some(req) = request else {
                return 0;
            };
            let url = CefString::from(&req.url()).to_string();
            if let Some(rest) = url.strip_prefix("rmb-overview://") {
                let action = rest.trim_end_matches('/').to_string();
                let mut task = RmbOverviewActionTask::new(action);
                post_task(ThreadId::UI, Some(&mut task));
                return 1;
            }
            0
        }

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

        /// WeChat's login iframe (`open.weixin.qq.com/connect/qrconnect`) cannot show the
        /// "微信快捷登录" card inside CEF (WeChat cuts off non-WebView2 clients), so open the
        /// same URL in a WebView2 window while letting the page keep its QR code.
        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            is_navigation: i32,
            _is_download: i32,
            _request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut i32>,
        ) -> Option<ResourceRequestHandler> {
            #[cfg(windows)]
            if is_navigation != 0 {
                if let Some(req) = request {
                    let url = CefString::from(&req.url()).to_string();
                    if wx_login::is_wechat_qrconnect_url(&url) {
                        wx_login::schedule_open(url);
                    }
                }
            }
            None
        }
    }
}

// ---------------------------------------------------------------- page context menu

fn print_active_page() {
    if let Some(browser) = main_browser() {
        if let Some(host) = browser.host() {
            host.print();
        }
    }
}

wrap_context_menu_handler! {
    struct RmbContextMenuHandler;

    impl ContextMenuHandler {
        fn on_before_context_menu(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>,
        ) {
            let (Some(params), Some(model)) = (params, model) else {
                return;
            };
            use cef::sys::cef_context_menu_type_flags_t as TF;
            let tf: TF = params.type_flags().into();
            let has = |f: TF| (tf & f) == f;
            let link = CefString::from(&params.link_url()).to_string();
            let is_link = has(TF::CM_TYPEFLAG_LINK) && !link.is_empty();
            let media_image = {
                let mt: cef::sys::cef_context_menu_media_type_t = params.media_type().into();
                mt == cef::sys::cef_context_menu_media_type_t::CM_MEDIATYPE_IMAGE
            };
            let image = CefString::from(&params.source_url()).to_string();
            let is_image = media_image && !image.is_empty();
            let selection = CefString::from(&params.selection_text()).to_string();
            let has_selection = has(TF::CM_TYPEFLAG_SELECTION) && !selection.is_empty();
            let is_editable = has(TF::CM_TYPEFLAG_EDITABLE) || params.is_editable() != 0;
            let page = CefString::from(&params.page_url()).to_string();
            dbg_ui!(
                "[rmb-ctx] before menu link={} image={} sel={} editable={} x={} y={}",
                is_link,
                is_image,
                has_selection,
                is_editable,
                params.xcoord(),
                params.ycoord()
            );
            CTX_MENU.with(|cell| {
                *cell.borrow_mut() = CtxInfo {
                    link: link.clone(),
                    image: image.clone(),
                    selection: selection.clone(),
                    page: page.clone(),
                };
            });
            model.clear();
            let mut added = false;
            if is_link {
                model.add_item(CM_NEW_TAB, Some(&CefString::from("在新标签页中打开链接")));
                model.add_item(CM_NEW_WINDOW, Some(&CefString::from("在新窗口中打开链接")));
                model.add_item(CM_COPY_LINK, Some(&CefString::from("复制链接地址")));
                added = true;
            }
            if is_image {
                if added {
                    model.add_separator();
                }
                model.add_item(CM_SAVE_IMAGE, Some(&CefString::from("图片另存为…")));
                model.add_item(CM_COPY_IMAGE, Some(&CefString::from("复制图片地址")));
                added = true;
            }
            if has_selection && !is_editable {
                if added {
                    model.add_separator();
                }
                let short: String = selection.chars().take(12).collect();
                let label = if short.trim().is_empty() {
                    "在网页中搜索".to_string()
                } else {
                    format!("在网页中搜索「{}」", short.replace('\n', " "))
                };
                model.add_item(CM_COPY_SELECTION, Some(&CefString::from("复制")));
                model.add_item(CM_SEARCH_SELECTION, Some(&CefString::from(label.as_str())));
                added = true;
            }
            if is_editable {
                if added {
                    model.add_separator();
                }
                model.add_item(CM_UNDO, Some(&CefString::from("撤销")));
                model.add_item(CM_REDO, Some(&CefString::from("重做")));
                model.add_separator();
                model.add_item(CM_CUT, Some(&CefString::from("剪切")));
                model.add_item(CM_COPY_SELECTION, Some(&CefString::from("复制")));
                model.add_item(CM_PASTE, Some(&CefString::from("粘贴")));
                model.add_separator();
                model.add_item(CM_SELECT_ALL, Some(&CefString::from("全选")));
                added = true;
            }
            if added {
                model.add_separator();
            }
            model.add_item(CM_BACK, Some(&CefString::from("← 后退")));
            model.add_item(CM_FORWARD, Some(&CefString::from("前进 →")));
            model.add_item(CM_RELOAD, Some(&CefString::from("↻ 重新加载")));
            model.add_separator();
            model.add_item(CM_FIND, Some(&CefString::from("🔍 在页面中查找…")));
            model.add_item(CM_ZOOM_IN, Some(&CefString::from("➕ 放大")));
            model.add_item(CM_ZOOM_OUT, Some(&CefString::from("➖ 缩小")));
            model.add_item(CM_ZOOM_RESET, Some(&CefString::from("重置缩放 (100%)")));
            {
                let muted = UI.with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .and_then(|ui| ui.active_space_ref())
                        .and_then(|sp| sp.active_id.and_then(|aid| sp.tabs.iter().find(|t| t.id == aid)))
                        .map(|t| t.muted)
                        .unwrap_or(false)
                });
                let label = if muted {
                    "🔊 取消此标签页静音"
                } else {
                    "🔇 将此标签页静音"
                };
                model.add_item(CM_MUTE_TAB, Some(&CefString::from(label)));
            }
            model.add_separator();
            model.add_item(CM_PRINT, Some(&CefString::from("🖨 打印…")));
            model.add_item(CM_SAVE_PAGE, Some(&CefString::from("💾 网页另存为…")));
            model.add_item(CM_VIEW_SOURCE, Some(&CefString::from("查看网页源代码")));
            model.add_item(CM_DEVTOOLS, Some(&CefString::from("检查 (开发者工具)")));
        }

        fn on_context_menu_command(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>,
            command_id: i32,
            _event_flags: EventFlags,
        ) -> i32 {
            let info = CTX_MENU.with(|c| c.borrow().clone());
            dbg_ui!("[rmb-ctx] command {}", command_id);
            match command_id {
                CM_NEW_TAB => {
                    if !info.link.is_empty() {
                        open_new_tab(&info.link);
                    }
                }
                CM_NEW_WINDOW => {
                    if !info.link.is_empty() {
                        open_extra_window(&info.link);
                    }
                }
                CM_COPY_LINK => {
                    platform::clipboard_set(&info.link);
                }
                CM_COPY_IMAGE => {
                    platform::clipboard_set(&info.image);
                }
                CM_SAVE_IMAGE => {
                    if let Some(host) = browser.and_then(|b| b.host()) {
                        host.start_download(Some(&CefString::from(info.image.as_str())));
                    }
                }
                CM_COPY_SELECTION => {
                    platform::clipboard_set(&info.selection);
                }
                CM_SEARCH_SELECTION => {
                    if !info.selection.trim().is_empty() {
                        let u = settings::search_url(&settings_now().search_engine, &info.selection);
                        open_new_tab(&u);
                    }
                }
                CM_UNDO => {
                    if let Some(f) = frame {
                        f.undo();
                    }
                }
                CM_REDO => {
                    if let Some(f) = frame {
                        f.redo();
                    }
                }
                CM_CUT => {
                    if let Some(f) = frame {
                        f.cut();
                    }
                }
                CM_PASTE => {
                    if let Some(f) = frame {
                        f.paste();
                    }
                }
                CM_SELECT_ALL => {
                    if let Some(f) = frame {
                        f.select_all();
                    }
                }
                CM_BACK => {
                    if let Some(b) = browser {
                        if b.can_go_back() != 0 {
                            b.go_back();
                        }
                    }
                }
                CM_FORWARD => {
                    if let Some(b) = browser {
                        if b.can_go_forward() != 0 {
                            b.go_forward();
                        }
                    }
                }
                CM_RELOAD => {
                    if let Some(b) = browser {
                        b.reload();
                    }
                }
                CM_SAVE_PAGE => {
                    if let Some(host) = browser.and_then(|b| b.host()) {
                        let page = if info.page.is_empty() {
                            "about:blank".to_string()
                        } else {
                            info.page.clone()
                        };
                        host.start_download(Some(&CefString::from(page.as_str())));
                    }
                }
                CM_PRINT => {
                    if let Some(host) = browser.and_then(|b| b.host()) {
                        host.print();
                    }
                }
                CM_FIND => ui_windows::open_find_bar(),
                CM_ZOOM_IN => zoom_active_tab(ZoomCommand::IN),
                CM_ZOOM_OUT => zoom_active_tab(ZoomCommand::OUT),
                CM_ZOOM_RESET => zoom_active_tab(ZoomCommand::RESET),
                CM_MUTE_TAB => toggle_active_tab_mute(),
                CM_VIEW_SOURCE => {
                    if let Some(f) = frame {
                        f.view_source();
                    }
                }
                CM_DEVTOOLS => {
                    if let Some(host) = browser.and_then(|b| b.host()) {
                        host.show_dev_tools(None, None, None, None);
                    }
                }
                _ => return 0,
            }
            1
        }
    }
}

// ---------------------------------------------------------------- keyboard shortcuts (page area)

#[cfg(windows)]
type OsKeyEvent = cef::sys::MSG;
#[cfg(not(windows))]
type OsKeyEvent = cef::sys::XEvent;

wrap_keyboard_handler! {
    struct RmbKeyboardHandler;

    impl KeyboardHandler {
        fn on_pre_key_event(
            &self,
            browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            os_event: Option<&mut OsKeyEvent>,
            _is_keyboard_shortcut: Option<&mut i32>,
        ) -> i32 {
            let Some(ev) = event else {
                return 0;
            };
            // 0.7.37: `os_event` is the native Windows MSG for keys that came from the real
            // keyboard / IME (Some), and None for CDP-injected key events (`Input.dispatchKeyEvent`
            // from the AI). The 0.7.33/0.7.36 page lock must only swallow *human* OS input — the
            // AI's own CDP keys (browser_key: Enter / Tab / arrows / text) have to reach the
            // locked Agent page, otherwise every `browser_key` call on a running task is dropped.
            let from_os = os_event.is_some();
            if ev.type_ != KeyEventType::KEYDOWN && ev.type_ != KeyEventType::RAWKEYDOWN {
                // 0.7.36: a CHAR (Windows WM_CHAR / IME result) carries no shell shortcut, so
                // there is nothing to handle first — it is simply swallowed while the page is
                // locked. 0.7.33 returned 0 here, which is why text still reached the locked
                // Agent page (`keydown` count K stayed, `input.value` grew).
                return match browser.map(|b| b.identifier()) {
                    Some(bid) if from_os && page_key_locked(bid) => 1,
                    _ => 0,
                };
            }
            if ev.windows_key_code == 0x1B {
                let overview = UI.with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .map(|ui| ui.overview_open)
                        .unwrap_or(false)
                });
                if overview {
                    let mut task = RmbOverviewActionTask::new("close".to_string());
                    post_task(ThreadId::UI, Some(&mut task));
                    return 1;
                }
            }
            let mods = ev.modifiers;
            let ctrl = mods & 4 != 0;
            let shift = mods & 2 != 0;
            let alt = mods & 8 != 0;
            let vk = ev.windows_key_code;
            if alt {
                return 0;
            }
            if ctrl {
                match vk {
                    0x46 if !shift => {
                        // Ctrl+F: find in page
                        ui_windows::open_find_bar();
                        return 1;
                    }
                    0x48 if !shift => {
                        // Ctrl+H: history page
                        ui_windows::open_history_window();
                        return 1;
                    }
                    0x4A if !shift => {
                        // Ctrl+J: downloads
                        ui_windows::open_downloads_window();
                        return 1;
                    }
                    0x50 if !shift => {
                        // Ctrl+P: print
                        print_active_page();
                        return 1;
                    }
                    0x4E if !shift => {
                        // Ctrl+N: new window (Ctrl+Shift+N stays on the new-space accelerator)
                        open_extra_window(ntp::NEWTAB_URL);
                        return 1;
                    }
                    0x54 if shift => {
                        // Ctrl+Shift+T: reopen the last closed tab
                        restore_closed_tab();
                        return 1;
                    }
                    0xBB | 0x6B => {
                        // Ctrl+= / Ctrl+plus: zoom in
                        zoom_active_tab(ZoomCommand::IN);
                        return 1;
                    }
                    0xBD | 0x6D => {
                        // Ctrl+- / Ctrl+numpad-minus: zoom out
                        zoom_active_tab(ZoomCommand::OUT);
                        return 1;
                    }
                    0x30 | 0x60 => {
                        // Ctrl+0 / Ctrl+numpad-0: reset zoom
                        zoom_active_tab(ZoomCommand::RESET);
                        return 1;
                    }
                    _ => {}
                }
            }
            if vk == 0x7A && !ctrl {
                // F11: fullscreen
                toggle_fullscreen();
                return 1;
            }
            // 0.7.33: while the AI owns input, keys aimed at a page of the locked Agent task
            // window are swallowed (this page-scoped handler only: the address bar, tab bar
            // and bottom-bar buttons are CEF Views controls and keep working, and the user's
            // main-window pages are never swallowed). This also swallows F5 / Ctrl+R / F12 /
            // Ctrl+Shift+I on the locked page so a stray refresh cannot wipe a form the AI is
            // filling; the shell shortcuts above (Ctrl+F/H/J/P/N, Ctrl+Shift+T, zoom, F11)
            // still run first. 0.7.37: only OS input is swallowed — CDP-injected key events
            // (os_event None) pass through so the AI's `browser_key` works on its own page.
            if from_os {
                if let Some(bid) = browser.map(|b| b.identifier()) {
                    if page_key_locked(bid) {
                        return 1;
                    }
                }
            }
            0
        }
    }
}

// ---------------------------------------------------------------- unified input handler (0.7.36)

wrap_input_handler! {
    struct RmbInputHandler;

    impl InputHandler {
        /// 0.7.36: CEF's unified input handler runs BEFORE `RmbKeyboardHandler` and is the one
        /// callback that is also offered the character events (a `KEYUP` after its `KEYDOWN`,
        /// and `CHAR` — the event that inserts text into the page). While the AI owns input,
        /// a `CHAR` aimed at a page of the locked Agent task Space is consumed here, so
        /// nothing is inserted into a form the AI is filling. Everything else returns 0, which
        /// keeps `RmbKeyboardHandler` (shell shortcuts first, then the 0.7.33 keydown lock)
        /// exactly as it was; the address bar / tab strip / pill are CEF Views controls that
        /// are never offered to the renderer, so they are untouched.
        fn on_pre_keyboard_event(
            &self,
            browser: Option<&mut Browser>,
            event: Option<&KeyboardInputEvent>,
            _context: Option<&InputEventContext>,
            _is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            let (Some(b), Some(ev)) = (browser, event) else {
                return 0;
            };
            if ev.type_ == KeyEventType::KEYDOWN || ev.type_ == KeyEventType::RAWKEYDOWN {
                // Keydown (and the shell shortcuts that hang off it) stay in
                // `RmbKeyboardHandler` so the 0.7.33 order — shortcuts, then the lock — holds.
                return 0;
            }
            if page_key_locked(b.identifier()) {
                return 1;
            }
            0
        }
    }
}

// ---------------------------------------------------------------- find in page

wrap_find_handler! {
    struct RmbFindHandler;

    impl FindHandler {
        fn on_find_result(
            &self,
            _browser: Option<&mut Browser>,
            _identifier: i32,
            count: i32,
            _selection_rect: Option<&Rect>,
            active_match_ordinal: i32,
            final_update: i32,
        ) {
            if final_update == 0 && count == 0 {
                return;
            }
            ui_windows::find_result(count, active_match_ordinal);
        }
    }
}

// ---------------------------------------------------------------- site permissions

fn profile_dir_now() -> Option<PathBuf> {
    UI.with(|ui| ui.borrow().as_ref().map(|h| h.profile_dir.clone()))
}

wrap_permission_handler! {
    struct RmbPermissionHandler;

    impl PermissionHandler {
        fn on_request_media_access_permission(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut MediaAccessCallback>,
        ) -> i32 {
            let Some(cb) = callback else {
                return 0;
            };
            let Some(dir) = profile_dir_now() else {
                cb.cancel();
                return 1;
            };
            let origin = requesting_origin.map(|o| o.to_string()).unwrap_or_default();
            let allowed = perms::allow_media(&dir, &origin, requested_permissions);
            if allowed != 0 {
                cb.cont(allowed);
            } else {
                cb.cancel();
            }
            1
        }

        fn on_show_permission_prompt(
            &self,
            _browser: Option<&mut Browser>,
            _prompt_id: u64,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut PermissionPromptCallback>,
        ) -> i32 {
            let Some(cb) = callback else {
                return 0;
            };
            let Some(dir) = profile_dir_now() else {
                cb.cont(PermissionRequestResult::DENY);
                return 1;
            };
            let origin = requesting_origin.map(|o| o.to_string()).unwrap_or_default();
            // Camera / microphone arrive here as CAMERA_STREAM (4) and MIC_STREAM (4096).
            let media_bits = 4u32 | 4096u32 | 2u32;
            let allow = if requested_permissions != 0 && requested_permissions & !media_bits == 0 {
                let mut req = 0u32;
                if requested_permissions & (4 | 2) != 0 {
                    req |= 2; // CEF_MEDIA_PERMISSION_DEVICE_VIDEO_CAPTURE
                }
                if requested_permissions & 4096 != 0 {
                    req |= 1; // CEF_MEDIA_PERMISSION_DEVICE_AUDIO_CAPTURE
                }
                perms::allow_media(&dir, &origin, req) == req && req != 0
            } else {
                perms::allow_permission(&dir, &origin, requested_permissions)
            };
            cb.cont(if allow {
                PermissionRequestResult::ACCEPT
            } else {
                PermissionRequestResult::DENY
            });
            1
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

        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(RmbContextMenuHandler::new())
        }

        fn keyboard_handler(&self) -> Option<KeyboardHandler> {
            Some(RmbKeyboardHandler::new())
        }

        // 0.7.36: the unified input handler (runs before `keyboard_handler`) so a CHAR aimed at
        // a locked Agent page is consumed where the legacy keyboard handler never saw it.
        fn input_handler(&self) -> Option<InputHandler> {
            Some(RmbInputHandler::new())
        }

        fn find_handler(&self) -> Option<FindHandler> {
            Some(RmbFindHandler::new())
        }

        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(RmbPermissionHandler::new())
        }

        fn audio_handler(&self) -> Option<AudioHandler> {
            Some(RmbAudioHandler::new())
        }
    }
}

wrap_browser_process_handler! {
    struct RmbBrowserProcessHandler;

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            debug_assert_ne!(currently_on(ThreadId::UI), 0);

            let command_line = command_line_get_global().expect("Failed to get command line");
            // Explicit URL from the command line / default-browser handoff; empty when the
            // browser was started normally (then the "启动时" setting decides what to open).
            let cmd_url = startup_url_from(&command_line);

            // --- toolbar widgets: back / forward / reload + address bar (ego-style outline icons) ---
            let mut back_delegate = RmbBackButton::new();
            let back = label_button_create(
                Some(&mut back_delegate),
                Some(&CefString::from("")),
            )
            .expect("create back button");
            back.set_tooltip_text(Some(&CefString::from("后退")));
            set_icon_states(&back, 0xE72B, ICON_GRAY, ICON_DARK, ICON_DARK, 16);

            let mut forward_delegate = RmbForwardButton::new();
            let forward = label_button_create(
                Some(&mut forward_delegate),
                Some(&CefString::from("")),
            )
            .expect("create forward button");
            forward.set_tooltip_text(Some(&CefString::from("前进")));
            set_icon_states(&forward, 0xE72A, ICON_GRAY, ICON_DARK, ICON_DARK, 16);

            let mut reload_delegate = RmbReloadButton::new();
            let reload = label_button_create(
                Some(&mut reload_delegate),
                Some(&CefString::from("")),
            )
            .expect("create reload button");
            reload.set_tooltip_text(Some(&CefString::from("刷新")));
            set_icon_states(&reload, 0xE72C, ICON_GRAY, ICON_DARK, ICON_DARK, 16);

            let mut address_delegate = RmbAddressDelegate::new();
            let address =
                textfield_create(Some(&mut address_delegate)).expect("create address bar");
            address.set_placeholder_text(Some(&CefString::from("搜索或输入网址")));
            address.set_background_color(ui_theme::colors().address_bg);

            let mut star_delegate = RmbBookmarkStarButton::new();
            let star_button =
                label_button_create(Some(&mut star_delegate), Some(&CefString::from("")))
                    .expect("create bookmark star");
            star_button.set_tooltip_text(Some(&CefString::from("收藏此页 (Ctrl+D)")));
            set_icon_states(&star_button, 0xE734, ICON_DARK, ICON_DARK, ICON_DARK, 16);

            let mut key_delegate = RmbVaultOpenButton::new();
            let key_button =
                label_button_create(Some(&mut key_delegate), Some(&CefString::from("")))
                    .expect("create password vault button");
            key_button.set_tooltip_text(Some(&CefString::from("密码库")));
            set_icon_states(&key_button, 0xE8D7, ICON_GRAY, ICON_DARK, ICON_DARK, 16);

            let mut dl_delegate = RmbDownloadsButton::new();
            let download_button =
                label_button_create(Some(&mut dl_delegate), Some(&CefString::from("")))
                    .expect("create downloads button");
            download_button.set_tooltip_text(Some(&CefString::from("下载内容 (Ctrl+J)")));
            set_icon_states(&download_button, 0xE896, ICON_GRAY, ICON_DARK, ICON_DARK, 16);

            let mut update_delegate = RmbCheckUpdateButton::new();
            // Icon-only like the other toolbar tools (☆ / key / download): the labelled
            // "检查更新" text was elided to "检查…" at 1280px width; the tooltip and the
            // ▾ tab menu carry the wording instead.
            let update_button = label_button_create(
                Some(&mut update_delegate),
                Some(&CefString::from("")),
            )
            .expect("create check update button");
            update_button.set_tooltip_text(Some(&CefString::from(
                "检查更新（也可在标签栏 ▾ 菜单或设置里找到）",
            )));
            update_button.set_font_list(Some(&CefString::from(UI_FONT)));
            set_icon_states(&update_button, 0xE777, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
            for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
                update_button.set_text_color(state, ui_theme::colors().icon);
            }
            update_button.set_text_color(ButtonState::HOVERED, ui_theme::colors().text_active);

            let mut zoom_delegate = RmbZoomToastLabel::new();
            let zoom_toast =
                label_button_create(Some(&mut zoom_delegate), Some(&CefString::from("")))
                    .expect("create zoom toast");
            zoom_toast.set_font_list(Some(&CefString::from(UI_FONT)));
            zoom_toast.set_background_color(ui_theme::colors().toolbar);
            zoom_toast.set_text_color(ButtonState::NORMAL, ui_theme::colors().text_inactive);
            zoom_toast.set_tooltip_text(Some(&CefString::from("当前页面缩放比例")));
            zoom_toast.set_visible(0);
            let toolbar = panel_create(None).expect("create toolbar panel");
            toolbar.set_background_color(ui_theme::colors().toolbar);
            let toolbar_layout = toolbar
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 1,
                    between_child_spacing: 0,
                    // CEF 158's CefBoxLayoutImpl overwrites the *_spacing fields with
                    // inside_border_insets (default 0), so vertical padding only works
                    // here: 2 + 32px controls + 2 = 36px toolbar.
                    inside_border_insets: Insets { top: 2, left: 0, bottom: 2, right: 0 },
                    cross_axis_alignment: AxisAlignment::CENTER,
                    default_flex: 0,
                    ..Default::default()
                }))
                .expect("toolbar box layout");
            toolbar.set_background_color(ui_theme::colors().toolbar);
            for button in [&back, &forward, &reload] {
                if let Some(chip) = make_tool_chip(View::from(button)) {
                    let mut cv = View::from(&chip);
                    toolbar.add_child_view(Some(&mut cv));
                }
            }
            let mut address_view = View::from(&address);
            toolbar.add_child_view(Some(&mut address_view));
            toolbar_layout.set_flex_for_view(Some(&mut address_view), 1);
            let mut zoom_view = View::from(&zoom_toast);
            toolbar.add_child_view(Some(&mut zoom_view));
            if let Some(chip) = make_tool_chip(View::from(&star_button)) {
                let mut cv = View::from(&chip);
                toolbar.add_child_view(Some(&mut cv));
            }
            if let Some(chip) = make_tool_chip(View::from(&key_button)) {
                let mut cv = View::from(&chip);
                toolbar.add_child_view(Some(&mut cv));
            }
            if let Some(chip) = make_tool_chip(View::from(&download_button)) {
                let mut cv = View::from(&chip);
                toolbar.add_child_view(Some(&mut cv));
            }
            if let Some(chip) = make_tool_chip(View::from(&update_button)) {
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
            SETTINGS.with(|cell| {
                *cell.borrow_mut() = settings::load(&profile_dir);
            });

            // 0.7.32: normal Spaces share CEF's global request context (one cookie jar for the
            // whole profile); allow loopback access for it too (WeChat quick login etc.).
            if let Some(global_ctx) = request_context_get_global_context() {
                grant_loopback_network(&global_ctx);
            }
            // 0.7.32 startup migration: legacy per-Space Chromium profiles are moved aside
            // into spaces.bak-<stamp>/ (0.7.38: only the newest backup is kept, older ones are
            // pruned below); spaces.json is backed up first.
            let startup_stamp = backup::local_stamp();
            let mut spaces_backed_up = false;
            let mut fresh_backup: Option<String> = None;
            if !legacy_space_dirs(&profile_dir).is_empty() {
                if let Some(bak) = backup_spaces_json(&profile_dir, &startup_stamp) {
                    rmb_log!("[rmb-migrate] backed up spaces.json -> {}", bak.display());
                    spaces_backed_up = true;
                }
                let _ = migrate_space_dirs(&profile_dir, &startup_stamp);
                fresh_backup = Some(format!("spaces.bak-{startup_stamp}"));
            }
            // 0.7.38: old `spaces.bak-*` backups (each a full old-profile copy, hundreds of
            // MB) are pruned on startup in the background; only a backup created by this
            // very startup's migration is kept (one launch cycle as a safety net).
            {
                let p = profile_dir.clone();
                std::thread::spawn(move || {
                    let (removed, freed) = prune_spaces_backups(&p, fresh_backup.as_deref());
                    if removed > 0 {
                        rmb_log!(
                            "[rmb-migrate] pruned {} old backup(s), {} MB freed",
                            removed,
                            freed / (1024 * 1024)
                        );
                    }
                });
            }

            // --- tab-bar controls (ego layout) ---
            // Left: [mode ▾] tabs… [+]   Right: [tab ▾][drag][藏][▦][—][□][×]
            let mut mode_delegate = RmbModeButton::new();
            let mode_button =
                label_button_create(Some(&mut mode_delegate), Some(&CefString::from("")))
                    .expect("create mode button");
            set_icon_states(&mode_button, 0xE70D, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
            let mode_chip = panel_create(None).expect("create mode chip");
            mode_chip.set_background_color(ui_theme::colors().tab_bar);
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

            let mut hide_bm_delegate = RmbHideBmButton::new();
            let hide_bm_button =
                label_button_create(Some(&mut hide_bm_delegate), Some(&CefString::from("")))
                    .expect("create hide bookmarks button");
            // 图标随状态在 update_hide_bm_button() 里设置（眼睛 / 划线眼）
            set_icon_states(&hide_bm_button, 0xED1A, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
            let hide_bm_chip = make_bar_chip(
                &hide_bm_button,
                2,
                2,
                ui_theme::colors().tab_bar,
                ui_theme::colors().hover_neutral,
                ui_theme::colors().pressed_neutral,
            )
            .expect("create hide bookmarks chip");

            let mut agent_popout_delegate = RmbAgentPopoutButton::new();
            let agent_popout_button =
                label_button_create(Some(&mut agent_popout_delegate), Some(&CefString::from("")))
                    .expect("create agent popout button");
            set_icon_states(&agent_popout_button, 0xE8A7, ICON_BLUE, ICON_BLUE, ICON_BLUE, 16);
            let agent_popout_chip = make_bar_chip(
                &agent_popout_button,
                2,
                2,
                ui_theme::colors().tab_bar,
                ui_theme::colors().hover_neutral,
                ui_theme::colors().pressed_neutral,
            )
            .expect("create agent popout chip");

            let mut space_button_delegate = RmbSpaceGridButton::new();
            let space_button =
                label_button_create(Some(&mut space_button_delegate), Some(&CefString::from("")))
                    .expect("create space grid button");
            set_icon_states(&space_button, 0xE8A9, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
            let space_chip = make_bar_chip(
                &space_button,
                2,
                2,
                ui_theme::colors().tab_bar,
                ui_theme::colors().hover_neutral,
                ui_theme::colors().pressed_neutral,
            )
            .expect("create space chip");

            let mut wmin_delegate = RmbWinMinButton::new();
            let win_min_button =
                label_button_create(Some(&mut wmin_delegate), Some(&CefString::from("")))
                    .expect("create minimize button");
            win_min_button.set_tooltip_text(Some(&CefString::from("最小化")));
            set_icon_states(&win_min_button, 0xE921, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
            let win_min_chip = make_bar_chip(
                &win_min_button,
                0,
                0,
                ui_theme::colors().tab_bar,
                ui_theme::colors().hover_neutral,
                ui_theme::colors().pressed_neutral,
            )
            .expect("create minimize chip");

            let mut wmax_delegate = RmbWinMaxButton::new();
            let win_max_button =
                label_button_create(Some(&mut wmax_delegate), Some(&CefString::from("")))
                    .expect("create maximize button");
            win_max_button.set_tooltip_text(Some(&CefString::from("最大化")));
            set_icon_states(&win_max_button, 0xE922, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
            let win_max_chip = make_bar_chip(
                &win_max_button,
                0,
                0,
                ui_theme::colors().tab_bar,
                ui_theme::colors().hover_neutral,
                ui_theme::colors().pressed_neutral,
            )
            .expect("create maximize chip");

            let mut wclose_delegate = RmbWinCloseButton::new();
            let win_close_button =
                label_button_create(Some(&mut wclose_delegate), Some(&CefString::from("")))
                    .expect("create close button");
            win_close_button.set_tooltip_text(Some(&CefString::from("返回我的空间")));
            set_icon_states(&win_close_button, 0xE8BB, ICON_GRAY, ICON_WHITE, ICON_WHITE, 16);
            let win_close_chip = make_bar_chip(
                &win_close_button,
                0,
                0,
                ui_theme::colors().tab_bar,
                ui_theme::colors().win_close_hover,
                ui_theme::colors().win_close_pressed,
            )
            .expect("create close chip");

            let mut drag_delegate = RmbDragHandle::new();
            let drag_strip = label_button_create(
                Some(&mut drag_delegate),
                Some(&CefString::from("")),
            )
            .expect("create drag strip");
            drag_strip.set_background_color(ui_theme::colors().tab_bar);
            drag_strip.set_tooltip_text(None);

            // --- Space overview (click the grid button): light-grey page with space cards ---
            let mut ov_title_delegate = RmbOverviewTitleLabel::new();
            let overview_title =
                label_button_create(Some(&mut ov_title_delegate), Some(&CefString::from("1 Space")))
                    .expect("create overview title");
            overview_title.set_font_list(Some(&CefString::from(UI_FONT_SECTION)));
            overview_title.set_background_color(ui_theme::colors().tab_bar);
            for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
                overview_title.set_text_color(state, ui_theme::colors().text_active);
            }

            let mut ov_refresh_delegate = RmbOverviewRefreshButton::new();
            let overview_refresh = label_button_create(
                Some(&mut ov_refresh_delegate),
                Some(&CefString::from("")),
            )
            .expect("create overview refresh");
            overview_refresh.set_tooltip_text(Some(&CefString::from("刷新空间总览")));
            set_icon_states(&overview_refresh, 0xE72C, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
            let overview_refresh_chip = make_bar_chip(
                &overview_refresh,
                2,
                2,
                ui_theme::colors().tab_bar,
                ui_theme::colors().hover_neutral,
                ui_theme::colors().pressed_neutral,
            )
            .expect("create overview refresh chip");

            let mut ov_update_delegate = RmbOverviewUpdateButton::new();
            let overview_update = label_button_create(
                Some(&mut ov_update_delegate),
                Some(&CefString::from("检查更新")),
            )
            .expect("create overview update");
            overview_update.set_tooltip_text(Some(&CefString::from("检查更新（不用退出空间总览）")));
            overview_update.set_font_list(Some(&CefString::from(UI_FONT)));
            set_icon_states(&overview_update, 0xE777, ICON_GRAY, ICON_DARK, ICON_DARK, 14);
            for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
                overview_update.set_text_color(state, ui_theme::colors().icon);
            }
            overview_update.set_text_color(ButtonState::HOVERED, ui_theme::colors().text_active);
            let overview_update_chip = make_bar_chip(
                &overview_update,
                6,
                2,
                ui_theme::colors().tab_bar,
                ui_theme::colors().hover_neutral,
                ui_theme::colors().pressed_neutral,
            )
            .expect("create overview update chip");

            let mut ov_spacer_delegate = RmbOverviewSpacer::new();
            let overview_spacer =
                label_button_create(Some(&mut ov_spacer_delegate), Some(&CefString::from("")))
                    .expect("create overview spacer");
            overview_spacer.set_background_color(ui_theme::colors().tab_bar);

            let overview_panel = panel_create(None).expect("create space overview panel");
            overview_panel.set_background_color(ui_theme::colors().overview_bg);
            let overview_panel_layout = overview_panel
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 1,
                    between_child_spacing: 0,
                    inside_border_horizontal_spacing: 0,
                    inside_border_vertical_spacing: 0,
                    cross_axis_alignment: AxisAlignment::STRETCH,
                    default_flex: 1,
                    ..Default::default()
                }))
                .expect("overview panel layout");
            overview_panel.set_visible(0);

            {
                let mode_chip_view = View::from(&mode_chip);
                register_mode_hover(&mode_chip_view, &mode_chip);
            }

            // --- tab bar ---
            // The tab bar is laid out by hand (`layout_tab_bar`): explicit child bounds let
            // tabs glide to their new slot while dragging instead of snapping. The delegate
            // only supplies the strip's fixed height (3 + 32px pill + 3 = 38px).
            let mut tab_bar_delegate = RmbTabBarPanel::new();
            let tab_bar = panel_create(Some(&mut tab_bar_delegate)).expect("create tab bar panel");
            tab_bar.set_background_color(ui_theme::colors().tab_bar);
            let mut new_tab_delegate = RmbNewTabButton::new();
            let new_tab_button = label_button_create(
                Some(&mut new_tab_delegate),
                Some(&CefString::from("")),
            )
            .expect("create new tab button");
            new_tab_button.set_tooltip_text(Some(&CefString::from("新建标签页 (Ctrl+T)")));
            set_icon_states(&new_tab_button, 0xE710, ICON_GRAY, ICON_DARK, ICON_DARK, 16);

            // --- bookmarks bar: one chip per bookmark, hidden while empty ---
            let bookmarks_bar = panel_create(None).expect("create bookmarks bar");
            bookmarks_bar.set_background_color(ui_theme::colors().bookmarks_bar);
            bookmarks_bar
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 1,
                    between_child_spacing: 2,
                    // CEF 158 overwrites *_spacing with inside_border_insets (default 0):
                    // 2 + 26px chips + 2 = 30px bookmarks bar.
                    inside_border_insets: Insets { top: 2, left: 0, bottom: 2, right: 0 },
                    cross_axis_alignment: AxisAlignment::CENTER,
                    default_flex: 0,
                    ..Default::default()
                }))
                .expect("bookmarks bar layout");
            bookmarks_bar.set_visible(0);
            let (find_bar, find_field, find_label) =
                ui_windows::build_find_bar().expect("create find bar");

            // --- 0.7.40 bottom download bar: hidden until a page download starts ---
            let download_bar = panel_create(None).expect("create download bar");
            download_bar.set_background_color(ui_theme::colors().toolbar);
            let download_bar_layout = download_bar
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 1,
                    between_child_spacing: 6,
                    inside_border_insets: Insets { top: 4, left: 12, bottom: 4, right: 12 },
                    cross_axis_alignment: AxisAlignment::CENTER,
                    default_flex: 0,
                    ..Default::default()
                }))
                .expect("download bar layout");
            let mut dl_text_delegate = RmbDlBarText::new();
            let download_label =
                label_button_create(Some(&mut dl_text_delegate), Some(&CefString::from("")))
                    .expect("create download bar label");
            download_label.set_font_list(Some(&CefString::from(UI_FONT)));
            download_label.set_background_color(ui_theme::colors().toolbar);
            for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
                download_label.set_text_color(state, ui_theme::colors().text_active);
            }
            download_label.set_horizontal_alignment(HorizontalAlignment::LEFT);
            let mut dl_open_delegate = RmbDlBarBtn::new(1);
            let download_open_btn = label_button_create(
                Some(&mut dl_open_delegate),
                Some(&CefString::from("打开")),
            )
            .expect("create download open button");
            let mut dl_reveal_delegate = RmbDlBarBtn::new(2);
            let download_reveal_btn = label_button_create(
                Some(&mut dl_reveal_delegate),
                Some(&CefString::from("文件夹")),
            )
            .expect("create download reveal button");
            let mut dl_close_delegate = RmbDlBarBtn::new(3);
            let download_close_btn = label_button_create(
                Some(&mut dl_close_delegate),
                Some(&CefString::from("✕")),
            )
            .expect("create download close button");
            for b in [&download_open_btn, &download_reveal_btn, &download_close_btn] {
                b.set_font_list(Some(&CefString::from(UI_FONT)));
                for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
                    b.set_text_color(state, ui_theme::colors().text_active);
                }
            }
            let download_open_chip = make_bar_chip(
                &download_open_btn,
                8,
                2,
                ui_theme::colors().toolbar,
                ui_theme::colors().hover_neutral,
                ui_theme::colors().pressed_neutral,
            )
            .expect("create download open chip");
            let download_reveal_chip = make_bar_chip(
                &download_reveal_btn,
                8,
                2,
                ui_theme::colors().toolbar,
                ui_theme::colors().hover_neutral,
                ui_theme::colors().pressed_neutral,
            )
            .expect("create download reveal chip");
            let download_close_chip = make_bar_chip(
                &download_close_btn,
                4,
                2,
                ui_theme::colors().toolbar,
                ui_theme::colors().hover_neutral,
                ui_theme::colors().pressed_neutral,
            )
            .expect("create download close chip");
            let mut dl_label_view = View::from(&download_label);
            download_bar.add_child_view(Some(&mut dl_label_view));
            download_bar_layout.set_flex_for_view(Some(&mut dl_label_view), 1);
            let mut dl_open_view = View::from(&download_open_chip);
            download_bar.add_child_view(Some(&mut dl_open_view));
            let mut dl_reveal_view = View::from(&download_reveal_chip);
            download_bar.add_child_view(Some(&mut dl_reveal_view));
            let mut dl_close_view = View::from(&download_close_chip);
            download_bar.add_child_view(Some(&mut dl_close_view));
            download_bar.set_visible(0);
            let mut tab_menu_delegate = RmbTabMenuButton::new();
            let tab_menu_button = menu_button_create(
                Some(&mut tab_menu_delegate),
                Some(&CefString::from("")),
            )
            .expect("create tab menu button");
            tab_menu_button.set_tooltip_text(Some(&CefString::from(
                "标签页操作：固定 / 关闭其他 / 关闭右侧 / 移动",
            )));
            set_icon_states(&tab_menu_button, 0xE70D, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
            // "+" and "▾" get the same hover plate as the other tab-bar buttons.
            let plus_chip = make_bar_chip(
                &new_tab_button,
                2,
                2,
                ui_theme::colors().tab_bar,
                ui_theme::colors().hover_neutral,
                ui_theme::colors().pressed_neutral,
            )
            .expect("create new tab chip");
            let tab_menu_chip = make_bar_chip(
                &LabelButton::from(&tab_menu_button),
                2,
                2,
                ui_theme::colors().tab_bar,
                ui_theme::colors().hover_neutral,
                ui_theme::colors().pressed_neutral,
            )
            .expect("create tab menu chip");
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
            // 0.7.32: drop historical empty Spaces once (backing up spaces.json first).
            let saved_spaces = {
                let raw = load_saved_spaces(&profile_dir);
                let counts = session_tab_counts(&profile_dir);
                let active = session_active_space(&profile_dir);
                let (kept, removed) = filter_saved_spaces(raw.clone(), &counts, active);
                if !removed.is_empty() {
                    if !spaces_backed_up {
                        if let Some(bak) = backup_spaces_json(&profile_dir, &startup_stamp) {
                            rmb_log!("[rmb-migrate] backed up spaces.json -> {}", bak.display());
                        }
                    }
                    if let Ok(json) = serde_json::to_string_pretty(&kept) {
                        let _ = std::fs::write(profile_dir.join("spaces.json"), json);
                    }
                    let listed: Vec<String> = removed
                        .iter()
                        .map(|(id, name)| format!("{id}:{name}"))
                        .collect();
                    rmb_log!(
                        "[rmb-migrate] dropped {} empty Space(s): {}",
                        removed.len(),
                        listed.join(", ")
                    );
                }
                kept
            };
            let mut spaces: Vec<SpaceState> = Vec::new();
            let mut next_space_id = 1u64;
            for s in &saved_spaces {
                next_space_id = next_space_id.max(s.id);
                let origin = s.origin.clone().unwrap_or_else(|| "user".to_string());
                let ownership = s.ownership.clone().unwrap_or_else(|| "user".to_string());
                // AI-owned task Spaces are runtime-only (their tabs live in an Agent window
                // that does not survive a restart / crash): drop stale ones instead of
                // leaving empty ghost cards in the user's Space overview. A Space finished
                // with keep() has ownership agentDelegatedToUser and is kept as a user Space.
                if origin == "agent" && ownership == "agent" {
                    continue;
                }
                spaces.push(SpaceState {
                    id: s.id,
                    name: s.name.clone(),
                    origin,
                    ownership,
                    color: s.color,
                    tabs: Vec::new(),
                    active_id: None,
                    context: None,
                    incognito: false,
                    incognito_ctx: None,
                });
            }
            if spaces.is_empty() {
                spaces.push(SpaceState {
                    id: 1,
                    name: "Space 1".to_string(),
                    origin: "user".to_string(),
                    ownership: "user".to_string(),
                    color: SPACE_COLORS[0].0,
                    tabs: Vec::new(),
                    active_id: None,
                    context: None,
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
                    hide_bm_button: hide_bm_button.clone(),
                    hide_bm_chip: hide_bm_chip.clone(),
                    agent_popout_button: agent_popout_button.clone(),
                    agent_popout_chip: agent_popout_chip.clone(),
                    win_min_button: win_min_button.clone(),
                    win_max_button: win_max_button.clone(),
                    win_close_button: win_close_button.clone(),
                    win_min_chip: win_min_chip.clone(),
                    win_max_chip: win_max_chip.clone(),
                    win_close_chip: win_close_chip.clone(),
                    drag_strip: drag_strip.clone(),
                    overview_open: false,
                    toolbar: toolbar.clone(),
                    overview_panel: overview_panel.clone(),
                    overview_panel_layout,
                    overview_title: overview_title.clone(),
                    overview_refresh: overview_refresh.clone(),
                    overview_refresh_chip: overview_refresh_chip.clone(),
                    overview_update_chip: overview_update_chip.clone(),
                    overview_spacer: overview_spacer.clone(),
                    panel_open: false,
                    tab_bar: tab_bar.clone(),
                    content: content.clone(),
                    content_layout,
                    address: address.clone(),
                    zoom_toast: zoom_toast.clone(),
                    star_button: star_button.clone(),
                    key_button: key_button.clone(),
                    download_button: download_button.clone(),
                    bookmarks_bar: bookmarks_bar.clone(),
                    bookmarks: initial_bookmarks,
                    bookmarks_meta: initial_meta,
                    plus_chip: plus_chip.clone(),
                    tab_menu_chip: tab_menu_chip.clone(),
                    find_bar: find_bar.clone(),
                    find_field: find_field.clone(),
                    find_label: find_label.clone(),
                    find_open: false,
                    download_bar: download_bar.clone(),
                    download_label: download_label.clone(),
                    download_open_btn: download_open_btn.clone(),
                    download_reveal_btn: download_reveal_btn.clone(),
                    download_bar_path: String::new(),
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

            // First tab(s) — explicit URL, else the configured startup mode.
            open_startup_tabs(&cmd_url);

            // --- root layout: tab bar, toolbar, find bar, bookmarks, content ---
            // No rule between the bars: the three strips are all #FFFFFF and the hierarchy is
            // carried by the light-grey pills inside them (ego model). The page still runs
            // edge-to-edge without a window frame.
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
            let mut find_bar_view = View::from(&find_bar);
            root.add_child_view(Some(&mut find_bar_view));
            let mut bookmarks_view = View::from(&bookmarks_bar);
            root.add_child_view(Some(&mut bookmarks_view));
            let mut overview_view = View::from(&overview_panel);
            root.add_child_view(Some(&mut overview_view));
            let mut content_view = View::from(&content);
            root.add_child_view(Some(&mut content_view));
            root_layout.set_flex_for_view(Some(&mut content_view), 1);
            let mut overview_flex = View::from(&overview_panel);
            root_layout.set_flex_for_view(Some(&mut overview_flex), 1);
            let mut download_bar_view = View::from(&download_bar);
            root.add_child_view(Some(&mut download_bar_view));

            let mut window_delegate = RmbWindowDelegate::new(
                RefCell::new(None),
                RefCell::new(Some(root)),
                RefCell::new(None),
                if hidden_launch() { ShowState::HIDDEN } else { ShowState::NORMAL },
            );
            window_create_top_level(Some(&mut window_delegate));
            // No silent network/disk reads at startup: update checks and importing other
            // browsers' bookmarks/passwords only run when the user asks for them (toolbar
            // 「检查更新」 / import buttons / browser_import).
        }
    }
}

/// Chromium features that silently rewrite an `http://` navigation to `https://`
/// (HTTPS-First Mode / HTTPS-Upgrades). RM浏览器 keeps the scheme the user (or the
/// site) asked for: intranet panels, NAS boxes, routers and plain-IP download entries
/// often have no HTTPS listener at all, and upgrading them turns a working page into
/// a 404 / certificate error. Disabled unconditionally, not only for local hosts.
const NO_HTTPS_UPGRADE_FEATURES: &[&str] = &[
    "HttpsUpgrades",
    "HttpsFirstMode",
    "HttpsFirstModeV2ForEngagedSites",
    "HttpsFirstModeV2ForTypicallySecureUsers",
    "HttpsFirstBalancedMode",
    "HttpsFirstBalancedModeAutoEnable",
    "HttpsFirstModeWithEngagementHeuristic",
    "HttpsFirstModeWithEsbPairing",
    "HttpsOnlyMode",
];

/// Merge our `--disable-features` entries with any value already on the command line
/// (deduplicated, existing entries kept first). `hidden` also turns off native window
/// occlusion so a hidden automation window keeps painting frames for CDP screenshots.
fn disable_features_value(existing: &str, _hidden: bool) -> String {
    let mut out: Vec<String> = existing
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    for feat in NO_HTTPS_UPGRADE_FEATURES {
        if !out.iter().any(|x| x == feat) {
            out.push((*feat).to_string());
        }
    }
    // 0.7.37: always off — Windows' native occlusion tracking stops painting frames for
    // covered / minimized / hidden windows, which makes `Page.captureScreenshot`
    // (`captureBeyondViewport: true`, full_page) stall waiting for a new frame. Agent windows
    // now also start hidden (silent background tasks), so every window keeps painting.
    if !out.iter().any(|x| x == "CalculateNativeWinOcclusion") {
        out.push("CalculateNativeWinOcclusion".to_string());
    }
    out.join(",")
}

/// Switches merged into the real process command line before Chromium parses it:
/// - `--hide-crash-restore-bubble`: never show Chromium's "要恢复页面吗？Chromium 未正确关闭"
///   bubble. RMB keeps its own tabs/spaces session (session.json); forced exits (installer
///   `taskkill` during an upgrade, killed automation runs) would otherwise pop that bubble on
///   the next launch.
/// - `--test-type`: suppresses the "您使用的是不受支持的命令行标记：--no-sandbox" info bar
///   Chromium shows because CEF runs with `no_sandbox` (the sandbox helper is not linked).
const STARTUP_EXTRA_SWITCHES: &[&str] = &["--hide-crash-restore-bubble", "--test-type"];

fn has_cmdline_switch(cmdline: &str, sw: &str) -> bool {
    let with_eq = format!("{sw}=");
    cmdline
        .split_whitespace()
        .any(|tok| tok == sw || tok == with_eq || tok.starts_with(&with_eq))
}

/// Append any of `switches` that are not already present as whitespace-separated tokens.
fn append_missing_switches(mut cmdline: String, switches: &[&str]) -> String {
    for sw in switches {
        if !has_cmdline_switch(&cmdline, sw) {
            cmdline.push(' ');
            cmdline.push_str(sw);
        }
    }
    cmdline
}

/// Rewrite this process's command line (in the PEB) so the no-HTTPS-upgrade features and the
/// startup switches above are present before Chromium's browser process parses it. CEF's
/// `on_before_command_line_processing` runs after that point: switches appended there only
/// reach helper processes, and the browser process still upgraded `http://` navigations.
/// Doing it on the real command line behaves exactly like the user passing the flags.
#[cfg(target_os = "windows")]
fn ensure_no_https_upgrade_flags_on_command_line() {
    const PREFIX: &str = "--disable-features=";
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCommandLineW() -> *const u16;
    }
    fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack.windows(needle.len()).position(|w| w == needle)
    }
    let raw = unsafe { GetCommandLineW() };
    if raw.is_null() {
        return;
    }
    let mut len = 0usize;
    while unsafe { *raw.add(len) } != 0 {
        len += 1;
    }
    let wide = unsafe { std::slice::from_raw_parts(raw, len) };
    let Ok(text) = String::from_utf16(wide) else {
        return;
    };
    let bytes = text.as_bytes();
    let with_features = if let Some(pos) = find_bytes(bytes, PREFIX.as_bytes()) {
        let vstart = pos + PREFIX.len();
        let vend = bytes[vstart..]
            .iter()
            .position(|b| *b == b' ' || *b == b'"')
            .map(|i| vstart + i)
            .unwrap_or(bytes.len());
        let existing = &text[vstart..vend];
        let mut list: Vec<String> = existing
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string())
            .collect();
        let mut changed = false;
        for feat in NO_HTTPS_UPGRADE_FEATURES {
            if !list.iter().any(|x| x == feat) {
                list.push((*feat).to_string());
                changed = true;
            }
        }
        if !changed {
            text.clone()
        } else {
            let mut s = String::with_capacity(text.len() + 160);
            s.push_str(&text[..vstart]);
            s.push_str(&list.join(","));
            s.push_str(&text[vend..]);
            s
        }
    } else {
        format!("{text} {PREFIX}{}", NO_HTTPS_UPGRADE_FEATURES.join(","))
    };
    let patched = append_missing_switches(with_features, STARTUP_EXTRA_SWITCHES);
    if patched == text {
        return;
    }
    let mut new_wide: Vec<u16> = patched.encode_utf16().collect();
    new_wide.push(0);
    let byte_len = (new_wide.len() - 1) * 2;
    let max_len = new_wide.len() * 2;
    let leaked: &'static mut [u16] = Box::leak(new_wide.into_boxed_slice());
    let buf = leaked.as_ptr() as *mut u16;
    unsafe {
        let peb: *mut u8;
        std::arch::asm!("mov {}, gs:[0x60]", out(reg) peb, options(nostack, readonly));
        // PEB.ProcessParameters → RTL_USER_PROCESS_PARAMETERS.CommandLine (UNICODE_STRING).
        let params = *(peb.add(0x20) as *const *mut u8);
        if params.is_null() {
            return;
        }
        let cmd = params.add(0x70);
        *(cmd as *mut u16) = byte_len.min(u16::MAX as usize) as u16;
        *(cmd.add(2) as *mut u16) = max_len.min(u16::MAX as usize) as u16;
        *(cmd.add(8) as *mut *mut u16) = buf;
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
        /// Batch 3: the dark theme flips this to `force-dark-mode` when `ui_theme::is_dark()`.
        ///
        /// Software rendering is the default: on Windows boxes reached over remote desktop
        /// or carrying virtual display drivers, Chromium's GPU process dies on startup with
        /// a breakpoint (0x80000003), which Windows surfaces as an "应用程序错误" dialog and
        /// leaves the page blank. Without a GPU process the browser paints the same in
        /// software and starts cleanly everywhere; `RMB_ENABLE_GPU=1` opts back in.
        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            if let Some(cmd) = command_line {
                let switch = if ui_theme::is_dark() {
                    CefString::from("force-dark-mode")
                } else {
                    CefString::from("force-light-mode")
                };
                if cmd.has_switch(Some(&switch)) == 0 {
                    cmd.append_switch(Some(&switch));
                }
                if !gpu_enabled_by_env() {
                    let no_gpu = CefString::from("disable-gpu");
                    if cmd.has_switch(Some(&no_gpu)) == 0 {
                        cmd.append_switch(Some(&no_gpu));
                    }
                }
                // 0.7.37: always keep occluded / hidden windows painting (full-page CDP
                // screenshots stall when Chromium stops producing frames for them); Agent
                // windows now also start hidden by default.
                for name in [
                    "disable-background-timer-throttling",
                    "disable-backgrounding-occluded-windows",
                    "disable-renderer-backgrounding",
                ] {
                    let s = CefString::from(name);
                    if cmd.has_switch(Some(&s)) == 0 {
                        cmd.append_switch(Some(&s));
                    }
                }
                // Keep the user's `http://` addresses on http (no HTTPS-First / HTTPS-Upgrades
                // rewrite) and, for a hidden automation window, stop Chromium from throttling /
                // occluding renderers so CDP screenshots keep working. Merge with any
                // `--disable-features` value passed by the caller instead of clobbering it.
                let feat = CefString::from("disable-features");
                let has_feat = cmd.has_switch(Some(&feat)) != 0;
                let existing = if has_feat {
                    let sw = cmd.switch_value(Some(&feat));
                    let s: CefString = (&sw).into();
                    s.to_string()
                } else {
                    String::new()
                };
                let merged = disable_features_value(&existing, hidden_launch());
                if !merged.is_empty() && merged != existing {
                    let val = CefString::from(merged.as_str());
                    if has_feat {
                        cmd.remove_switch(Some(&feat));
                    }
                    cmd.append_switch_with_value(Some(&feat), Some(&val));
                }
                // Note (Batch 3): CEF 158's Views scrollbar keeps its light palette under
                // `--force-dark-mode`; DISABLING FluentScrollbar / enabling OverlayScrollbar
                // or WebUIDarkMode were all measured without effect (2026-12-26), so no
                // extra feature switches are passed here. The secondary-window caption bar
                // is darkened separately via DWM (`ui_kit::apply_dark_title_bar`).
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
                    "RMBrowser 更新",
                    &format!("检查更新失败，连不上更新服务。\n\n打开下载页手动下载？\n{guide}"),
                ) {
                    if open_new_tab(&guide).is_none() {
                        navigate_active_tab(&guide);
                    }
                }
            } else {
                update_message(
                    "RMBrowser 更新",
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

/// Linux skeleton: hand the path to the desktop opener when one is installed.
#[cfg(not(windows))]
fn shell_open(path: &str) -> bool {
    std::process::Command::new("xdg-open")
        .arg(path)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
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

/// Linux skeleton: there is no native message box; write the message to the log instead.
#[cfg(not(windows))]
fn update_message(title: &str, text: &str) {
    rmb_log!("[rmb-msg] {title}: {text}");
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

/// Yes / No / Cancel prompt (IDYES = confirm, IDNO = decline, IDCANCEL = "never / don't ask").
#[cfg(windows)]
fn update_confirm3(title: &str, text: &str) -> i32 {
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let wt = wide(text);
    let wc = wide(title);
    let hwnd: windows_sys::Win32::Foundation::HWND = MAIN_WINDOW_HWND.load(Ordering::Relaxed) as _;
    unsafe {
        MessageBoxW(
            hwnd,
            wt.as_ptr(),
            wc.as_ptr(),
            MB_YESNOCANCEL | MB_ICONINFORMATION | MB_TOPMOST | MB_SETFOREGROUND,
        )
    }
}

#[cfg(not(windows))]
fn update_confirm3(_title: &str, _text: &str) -> i32 {
    2 // IDCANCEL
}

#[cfg(windows)]
fn update_installer_name(version: &str, url: &str) -> String {
    let from_url = url.split(['?', '#']).next().unwrap_or(url).rsplit(['/', '\\']).next().unwrap_or("");
    if from_url.to_ascii_lowercase().ends_with(".exe") && from_url.len() < 80 {
        from_url.to_string()
    } else {
        format!("RMBrowser-Setup-{version}.exe")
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
                    .unwrap_or_else(|| std::ffi::OsString::from(format!("RMBrowser-Setup-{version}.exe")));
                let dest = tmp_dir.join(name);
                let copied = std::fs::copy(&src, &dest).is_ok();
                if copied && !sha.is_empty() {
                    if let Err(e) = update::verify_file_sha256(&dest, &sha) {
                        let _ = std::fs::remove_file(&dest);
                        rmb_log!("[rmb-update] sha256 mismatch (file): {e}");
                        update_message(
                            "RMBrowser 更新",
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
                        "RMBrowser 更新",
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
                                "RMBrowser 更新",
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
                            "RMBrowser 更新",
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
                        "RMBrowser 更新",
                        &format!("下载安装包失败：{e}\n\n已给你打开下载页，也可以稍后重试：\n{guide_t}"),
                    );
                    post_open_guide(guide_t);
                }
            }
        });
        update_message(
            "RMBrowser 更新",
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
    let wcap = wide("RMBrowser 更新");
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

/// Manual check from the toolbar 「检查更新」 button, the tab menu, the overview top bar or
/// the settings window: no 24h suppression, reports the result. There is no automatic
/// check at startup (that used to contact the update server silently).
fn start_manual_update_check() {
    spawn_update_check(true);
}

fn spawn_update_check(manual: bool) {
    let urls = update_manifest_urls();
    if urls.is_empty() {
        if manual {
            update_message("RMBrowser 更新", "没有配置更新地址，无法检查更新。");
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
    // The vault button imports saved passwords only — bookmarks are a separate consent.
    let report = run_import_now("vault-button", false, true);
    vault_refresh_list();
    set_vault_status(&report.summary());
    dbg_ui!("[rmb-import] vault button {}", report.describe());
}

/// "⇣ 导入其它浏览器" button in the bookmark manager.
fn bm_import_now() {
    // The bookmark manager button imports bookmarks only — saved passwords stay untouched.
    let report = run_import_now("bookmark-manager", true, false);
    bm_rebuild_rows();
    bm_status(&report.summary());
    dbg_ui!("[rmb-import] bookmark manager {}", report.describe());
}

/// Explicit opt-in for the GPU process (`RMB_ENABLE_GPU=1`). Default is software rendering
/// (see `RmbApp::on_before_command_line_processing`).
fn gpu_enabled_by_env() -> bool {
    matches!(
        std::env::var("RMB_ENABLE_GPU").ok().as_deref(),
        Some("1") | Some("true") | Some("TRUE") | Some("yes")
    )
}

/// A crash anywhere in this executable (browser process or a CEF helper) must never pop the
/// Windows "应用程序错误" box or leave a frozen window around. Three layers, applied at the very
/// top of `main` in every process:
///   1. `SetErrorMode` turns off hard-error / GP-fault boxes (inherited by CEF's child processes).
///   2. A vectored exception handler runs before any SEH / top-level filter, so it still sees
///      crashes after CEF installs its own crash handler. Chromium ends fatal errors with
///      `STATUS_BREAKPOINT` (0x80000003): log one line to `<data dir>/crash.log`, then end the
///      process on the spot so Windows has no chance to raise its dialog.
///   3. `SetUnhandledExceptionFilter` covers anything raised before CEF initialises.
#[cfg(windows)]
mod crash_guard {
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, SetErrorMode, SetUnhandledExceptionFilter,
        EXCEPTION_CONTINUE_SEARCH, EXCEPTION_EXECUTE_HANDLER, EXCEPTION_POINTERS,
        SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
    };

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> *mut std::ffi::c_void;
        fn TerminateProcess(handle: *mut std::ffi::c_void, exit_code: u32) -> i32;
        fn IsDebuggerPresent() -> i32;
    }

    /// `STATUS_BREAKPOINT`: what Chromium's `CHECK` / `LOG(FATAL)` / `__debugbreak` raise.
    const STATUS_BREAKPOINT: u32 = 0x8000_0003;

    static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
    /// Access violations etc. can be raised several times in a crashing process; one line is enough.
    static LOGGED_ONCE: AtomicBool = AtomicBool::new(false);

    unsafe fn log_crash(info: *const EXCEPTION_POINTERS) {
        let Some(path) = LOG_PATH.get() else {
            return;
        };
        let (code, addr) = if info.is_null() || (*info).ExceptionRecord.is_null() {
            (0u32, 0usize)
        } else {
            let rec = &*(*info).ExceptionRecord;
            (rec.ExceptionCode as u32, rec.ExceptionAddress as usize)
        };
        let mut module = String::from("?");
        let mut hmod: HMODULE = std::ptr::null_mut();
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
            addr as *const u16,
            &mut hmod,
        ) != 0
        {
            let mut buf = [0u16; 520];
            let n = GetModuleFileNameW(hmod, buf.as_mut_ptr(), buf.len() as u32) as usize;
            if n > 0 && n < buf.len() {
                let full = String::from_utf16_lossy(&buf[..n]);
                let base = full
                    .rsplit(['\\', '/'])
                    .next()
                    .unwrap_or(full.as_str())
                    .to_ascii_lowercase();
                let offset = addr.wrapping_sub(hmod as usize);
                module = format!("{base}+0x{offset:x}");
            }
        }
        let ptype = std::env::args()
            .find_map(|a| a.strip_prefix("--type=").map(|s| s.to_string()))
            .unwrap_or_else(|| "browser".to_string());
        let line = format!(
            "[rmb-crash] pid={} type={} code=0x{:08x} addr=0x{:x} module={}\n",
            std::process::id(),
            ptype,
            code,
            addr,
            module
        );
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = f.write_all(line.as_bytes());
        }
    }

    unsafe extern "system" fn vectored(info: *mut EXCEPTION_POINTERS) -> i32 {
        let code = if info.is_null() || (*info).ExceptionRecord.is_null() {
            0
        } else {
            (*(*info).ExceptionRecord).ExceptionCode as u32
        };
        if code == STATUS_BREAKPOINT {
            // Under a debugger the breakpoint belongs to the debugger; leave it alone.
            if IsDebuggerPresent() == 0 {
                log_crash(info);
                TerminateProcess(GetCurrentProcess(), code);
            }
        } else if matches!(
            code,
            0xc000_0005 | 0xc000_0409 | 0xc000_001d | 0xc000_00fd
        ) && !LOGGED_ONCE.swap(true, Ordering::SeqCst)
        {
            // Access violation / fail-fast / illegal instruction / stack overflow: record it,
            // then let normal handling continue (some modules use guard pages on purpose).
            log_crash(info);
        }
        EXCEPTION_CONTINUE_SEARCH
    }

    unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
        log_crash(info);
        EXCEPTION_EXECUTE_HANDLER
    }

    pub fn install(data_dir: &std::path::Path) {
        let _ = LOG_PATH.set(data_dir.join("crash.log"));
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX);
            AddVectoredExceptionHandler(1, Some(vectored));
            SetUnhandledExceptionFilter(Some(filter));
        }
    }
}

/// Chromium writes `"profile": {"exit_type": "Crashed"}` into every profile's Preferences while
/// running and only rewrites it to `"Normal"` on a clean shutdown. Forced exits (the installer's
/// `taskkill /F` during an upgrade, killed automation instances) leave it `"Crashed"`, and the
/// next launch then shows Chromium's "要恢复页面吗？Chromium 未正确关闭" bubble on top of RMB's
/// own session restore. Reset the flag (main profile + every `space-<id>` profile) before CEF
/// reads it; the `--hide-crash-restore-bubble` switch guards the rest.
fn sanitize_crash_exit_state(data_dir: &std::path::Path) {
    let mut prefs = vec![data_dir.join("Default").join("Preferences")];
    if let Ok(entries) = std::fs::read_dir(data_dir) {
        for e in entries.flatten() {
            let name = e.file_name();
            if name.to_string_lossy().starts_with("space-") {
                prefs.push(e.path().join("Preferences"));
            }
        }
    }
    for p in prefs {
        let Ok(raw) = std::fs::read_to_string(&p) else {
            continue;
        };
        let Ok(mut v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let Some(profile) = v.get_mut("profile").and_then(|x| x.as_object_mut()) else {
            continue;
        };
        if profile.get("exit_type").and_then(|x| x.as_str()) != Some("Crashed") {
            continue;
        }
        profile.insert(
            "exit_type".to_string(),
            serde_json::Value::String("Normal".to_string()),
        );
        if let Ok(out) = serde_json::to_string(&v) {
            if std::fs::write(&p, out).is_ok() {
                rmb_log!("[rmb-shell] cleared Chromium crash flag {}", p.display());
            }
        }
    }
}

/// Remove proxy variables an MCP host / dev shell injected into this process. Chromium's
/// network stack honours `HTTP(S)_PROXY` / `ALL_PROXY` env vars on Windows too, and the
/// WorkBuddy tool sandbox exports an unreachable local proxy: every https page then dies
/// with `SSL handshake failed net_error -101` and renders as a blank white tab. A desktop
/// browser should follow the Windows system proxy (WinINET) instead. `RMB_KEEP_PROXY_ENV=1`
/// opts back in for anyone who really wants env proxies.
fn sanitize_proxy_env() {
    if std::env::var_os("RMB_KEEP_PROXY_ENV").is_some() {
        return;
    }
    for key in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
    ] {
        std::env::remove_var(key);
    }
}

fn main() {
    // Utility CLI actions (`--write-mcp-config`, `--version`, `--help`) exit before any
    // CEF/browser startup: the installer calls `--write-mcp-config` right after copying
    // files and must not open a window or touch the browser profile.
    let argv: Vec<String> = std::env::args().skip(1).collect();
    if let Some(code) = mcp_config::handle_cli(&argv, APP_VERSION) {
        std::process::exit(code);
    }
    // Never inherit the tool host's dead proxy env (white pages, net_error -101).
    sanitize_proxy_env();
    // Keep `http://` addresses on http: must run before CEF starts (see the function docs).
    #[cfg(target_os = "windows")]
    ensure_no_https_upgrade_flags_on_command_line();
    // CEF API version must be registered before any other CEF call.
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);

    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."));
    let data_dir = std::env::var("RMB_USER_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| exe_dir.join("rmb-shell-data"));
    // Forced exits (installer taskkill / killed automation) leave Chromium's crash flag set,
    // which pops its own "Restore pages?" bubble on the next launch. Clear it before CEF reads it.
    sanitize_crash_exit_state(&data_dir);
    // Appearance: settings.json `theme` (light / dark / auto), `RMB_THEME` overrides it,
    // `auto` follows the Windows app colour mode. Resolved once here so every helper process
    // and the browser process agree on `ui_theme::is_dark()`; changing it needs a restart.
    {
        let theme_setting = settings::load(&data_dir).theme;
        let theme_env = std::env::var(ui_theme::THEME_ENV).ok();
        ui_theme::set_dark(ui_theme::resolve_dark(
            &theme_setting,
            theme_env.as_deref(),
            ui_theme::system_prefers_dark(),
        ));
    }
    // Dark theme: opt native Win32 controls (classic scrollbars, menus) into dark mode
    // before any window exists (no-op in light mode / where uxtheme lacks the ordinals).
    ui_kit::enable_dark_controls_early();
    // 0.7.44: Win32 close hooks (main window × -> overview; Agent task window × -> hide).
    install_space_close_callbacks();
    // Applies to every process (also the CEF helpers that re-enter this main).
    #[cfg(windows)]
    crash_guard::install(&data_dir);

    let args = args::Args::new();
    let Some(cmd_line) = args.as_cmd_line() else {
        rmb_log!("rmb-shell: failed to parse command line");
        std::process::exit(1);
    };
    // Quiet launch is opt-in only (0.7.20): `--hidden` (or RMB_HIDDEN=1) still hides the
    // main window out of the taskbar, but automation / AI launches (`--remote-debugging-port`,
    // `--user-data-dir`, RMB_REMOTE_DEBUG_PORT, RMB_CONTROL_PORT) stay visible: the AI works
    // in a brand-new Space instead of an invisible window. `--show` / RMB_SHOW_WINDOW=1
    // overrides `--hidden`.
    let hidden_switch = cmd_line.has_switch(Some(&CefString::from("hidden"))) != 0;
    let show_switch = cmd_line.has_switch(Some(&CefString::from("show"))) != 0;
    let hidden = resolve_hidden_launch(
        hidden_switch,
        show_switch,
        env_flag("RMB_HIDDEN"),
        env_flag("RMB_SHOW_WINDOW"),
    );
    HIDDEN_LAUNCH.store(hidden, Ordering::Relaxed);

    // Sub-processes spawned by CEF re-enter main; execute_process handles them and tells us
    // whether this is the browser process (ret == -1) or a helper process (ret >= 0).
    let is_browser_process = cmd_line.has_switch(Some(&CefString::from("type"))) != 1;
    let ret = execute_process(Some(args.as_main_args()), None::<&mut App>, std::ptr::null_mut());
    if !is_browser_process {
        std::process::exit(if ret >= 0 { 0 } else { 1 });
    }
    assert_eq!(ret, -1, "CEF browser process initialization failed");

    // Off-screen (headless) one-shot screenshot mode: never forwards to a running instance,
    // never starts the control/CDP servers or the hover poller, creates no window.
    if headless::requested() {
        let code = headless::run(args.as_main_args());
        std::process::exit(code);
    }

    let debug_port = std::env::var("RMB_REMOTE_DEBUG_PORT")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(DEFAULT_DEBUG_PORT);

    let _ = DATA_DIR.set(normalized_dir(&data_dir));
    // Single-instance handoff: launching `rmb-shell.exe <url>` while another RMB Shell with
    // the same profile is already running passes the URL to that instance and exits.
    let launch_url = startup_url_from(&cmd_line);
    if !launch_url.is_empty() && forward_open_url(&launch_url, &data_dir) {
        rmb_log!("[rmb-shell] forwarded {launch_url} to the running instance; exiting");
        std::process::exit(0);
    }
    // The global request context uses `data_dir`; per-Space contexts use direct children of it.
    let cache = CefString::from(normalized_dir(&data_dir).as_str());

    let cef_log = CefString::from(normalized_dir(&data_dir.join("cef.log")).as_str());
    let mut app = RmbApp::new();
    let settings = Settings {
        no_sandbox: 1,
        // Localize every Chromium-native surface (views text-field context menus such as
        // the address bar's 撤销/剪切/复制/粘贴/全选, JS dialogs, error pages) to Simplified
        // Chinese. Without this CEF defaults to en-US even though the app ships zh-CN.pak.
        locale: CefString::from("zh-CN"),
        accept_language_list: CefString::from("zh-CN,zh,en-US,en"),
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
    fn screen_point_maps_to_live_cef_space() {
        // Same scale on both sides (normal 96 DPI): identity apart from the window origin.
        assert_eq!(
            map_screen_point_to_cef((120, 100), 1280, (120, 100), 1280, 1100, 118),
            Some((1100, 118))
        );
        // Stale cached DPI 1.5x vs CEF layout 1.0x: cursor physical 1000 must stay 1000 in CEF
        // space (not be divided to 667 and miss the drag strip 914..1104).
        assert_eq!(
            map_screen_point_to_cef((0, 0), 1280, (0, 0), 1280, 1000, 20),
            Some((1000, 20))
        );
        // CEF logical layout narrower than the physical client (853 logical over 1280 px).
        let (x, y) = map_screen_point_to_cef((0, 0), 853, (0, 0), 1280, 1000, 20).unwrap();
        assert!((x - 667).abs() <= 1 && y == 13);
        assert_eq!(map_screen_point_to_cef((0, 0), 0, (0, 0), 1280, 1, 1), None);
        assert_eq!(map_screen_point_to_cef((0, 0), 1280, (0, 0), 0, 1, 1), None);
    }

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
    fn explicit_http_addresses_are_never_upgraded() {
        assert_eq!(
            normalize_address("http://rmb.supay.tech/rmb/"),
            "http://rmb.supay.tech/rmb/"
        );
        assert_eq!(
            normalize_address("http://118.25.58.17/rmb/"),
            "http://118.25.58.17/rmb/"
        );
    }

    #[test]
    fn chromium_https_upgrades_are_disabled() {
        let v = disable_features_value("", false);
        let list: Vec<&str> = v.split(',').collect();
        for f in ["HttpsUpgrades", "HttpsFirstMode", "HttpsOnlyMode"] {
            assert!(list.contains(&f), "{f} missing from {v}");
        }
        // 0.7.37: occlusion tracking is off in every launch (hidden / occluded windows must
        // keep painting frames for CDP full-page screenshots).
        assert!(list.contains(&"CalculateNativeWinOcclusion"));
        let merged = disable_features_value("Foo, HttpsUpgrades", true);
        let list2: Vec<&str> = merged.split(',').collect();
        assert_eq!(list2[0], "Foo");
        assert_eq!(list2.iter().filter(|x| **x == "HttpsUpgrades").count(), 1);
        assert!(list2.contains(&"CalculateNativeWinOcclusion"));
        assert_eq!(
            list2.iter().filter(|x| **x == "CalculateNativeWinOcclusion").count(),
            1
        );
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
        assert!(is_installer_url("https://rmb.supay.tech/RMBrowser-Setup-0.2.0.exe"));
        assert!(is_installer_url("https://example.com/a/setup.EXE?x=1"));
        assert!(!is_installer_url("https://github.com/landline909/rust-mcp-browser/releases"));
        assert!(!is_installer_url("https://example.com/download?file=setup.exe"));
        // The installer file name helper is Windows-only (`update_apply` is the only caller).
        #[cfg(windows)]
        {
            assert_eq!(
                update_installer_name("0.3.0", "https://rmb.supay.tech/RMBrowser-Setup-0.3.0.exe"),
                "RMBrowser-Setup-0.3.0.exe"
            );
            assert_eq!(update_installer_name("0.3.0", ""), "RMBrowser-Setup-0.3.0.exe");
        }
    }

    #[test]
    fn only_explicit_hidden_hides_the_window() {
        // args: (hidden_switch, show_switch, hidden_env, show_window_env)
        // Plain launch: visible.
        assert!(!resolve_hidden_launch(false, false, false, false));
        // Explicit --hidden / RMB_HIDDEN=1 still hides.
        assert!(resolve_hidden_launch(true, false, false, false));
        assert!(resolve_hidden_launch(false, false, true, false));
        // --show / RMB_SHOW_WINDOW=1 always wins.
        assert!(!resolve_hidden_launch(true, true, true, false));
        assert!(!resolve_hidden_launch(true, false, true, true));
        // Automation launches (`--remote-debugging-port` / RMB_REMOTE_DEBUG_PORT /
        // RMB_CONTROL_PORT) are visible too: `resolve_hidden_launch` no longer takes them.
    }

    #[test]
    fn crashed_profile_flag_is_reset_for_default_and_spaces() {
        let dir = std::env::temp_dir().join(format!(
            "rmb-crash-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let mk = |rel: &str, exit_type: &str| {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(
                &p,
                format!("{{\"profile\":{{\"exit_type\":\"{exit_type}\"}},\"x\":1}}"),
            )
            .unwrap();
            p
        };
        let default_pref = mk("Default/Preferences", "Crashed");
        let space_pref = mk("space-3/Preferences", "Crashed");
        let clean_pref = mk("space-4/Preferences", "Normal");
        sanitize_crash_exit_state(&dir);
        let read = |p: &std::path::Path| {
            serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(p).unwrap()).unwrap()
        };
        assert_eq!(read(&default_pref)["profile"]["exit_type"], "Normal");
        assert_eq!(read(&space_pref)["profile"]["exit_type"], "Normal");
        assert_eq!(read(&clean_pref)["profile"]["exit_type"], "Normal");
        assert_eq!(read(&default_pref)["x"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_extra_switches_are_appended_once() {
        let cmd = "rmb-shell.exe --url=https://example.com/";
        let once = append_missing_switches(cmd.to_string(), STARTUP_EXTRA_SWITCHES);
        assert!(once.contains("--hide-crash-restore-bubble"));
        assert!(once.ends_with("--test-type"));
        let twice = append_missing_switches(once.clone(), STARTUP_EXTRA_SWITCHES);
        assert_eq!(once, twice);
        assert!(has_cmdline_switch(&once, "--test-type"));
        assert!(!has_cmdline_switch(&once, "--test"));
        assert!(has_cmdline_switch("x --test-type=1", "--test-type"));
    }

    #[test]
    fn popup_owner_resolves_by_opener_browser_id() {
        let spaces = vec![(1u64, vec![10i32, 11]), (13, vec![20])];
        assert_eq!(resolve_popup_owner(&spaces, 10), Some(1));
        assert_eq!(resolve_popup_owner(&spaces, 11), Some(1));
        assert_eq!(resolve_popup_owner(&spaces, 20), Some(13));
        assert_eq!(resolve_popup_owner(&spaces, 99), None);
        assert_eq!(resolve_popup_owner(&spaces, -1), None);
        assert_eq!(resolve_popup_owner(&spaces, 0), None);
        assert_eq!(resolve_popup_owner(&[], 10), None);
    }

    #[test]
    fn startup_filter_drops_historical_empty_spaces() {
        // Real profile sample from 2026-12-28 (ICP备案 run): Space 1 has the console tab,
        // ids 2..7 are empty user Spaces (4..7 are historical "Agent 任务"), 13 is the agent
        // task Space.
        let spaces_json = r#"[
          {"id":1,"name":"Space 1","color":4279923688,"origin":"user","ownership":"user"},
          {"id":2,"name":"S-1 找对标 · RMB浏览器赛道","color":4279795768,"origin":"user","ownership":"user"},
          {"id":3,"name":"视频法-采集边界实测","color":4293096448,"origin":"user","ownership":"user"},
          {"id":4,"name":"Agent 任务","color":4286267364,"origin":"user","ownership":"user"},
          {"id":5,"name":"Agent 任务","color":4292423717,"origin":"user","ownership":"user"},
          {"id":6,"name":"Agent 任务","color":4278228616,"origin":"user","ownership":"user"},
          {"id":7,"name":"Agent 任务","color":4279923688,"origin":"user","ownership":"user"},
          {"id":13,"name":"Agent 任务","color":4293096448,"origin":"agent","ownership":"agent"}
        ]"#;
        let session_json = r#"{"active_space":1,"spaces":[
          {"id":1,"tabs":[{"url":"https://console.cloud.tencent.com/beian/manage/process/30179817194725301/website","title":"我的备案 - ICP备案 - 控制台"}],"active":0},
          {"id":2,"tabs":[],"active":0},{"id":3,"tabs":[],"active":0},
          {"id":4,"tabs":[],"active":0},{"id":5,"tabs":[],"active":0},
          {"id":6,"tabs":[],"active":0},{"id":7,"tabs":[],"active":0},
          {"id":13,"tabs":[],"active":0}
        ]}"#;
        let dir = std::env::temp_dir().join(format!(
            "rmb-space-filter-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("spaces.json"), spaces_json).unwrap();
        std::fs::write(dir.join("session.json"), session_json).unwrap();
        let saved: Vec<SavedSpace> = serde_json::from_str(spaces_json).unwrap();
        let counts = session_tab_counts(&dir);
        assert_eq!(counts.get(&1), Some(&1));
        assert_eq!(counts.get(&2), Some(&0));
        let active = session_active_space(&dir);
        assert_eq!(active, Some(1));
        let (kept, removed) = filter_saved_spaces(saved, &counts, active);
        let kept_ids: Vec<u64> = kept.iter().map(|s| s.id).collect();
        let removed_ids: Vec<u64> = removed.iter().map(|(id, _)| *id).collect();
        // Space 1 (active, has a tab) and Space 13 (agent) stay in the saved list; the six
        // empty user Spaces (2..7) are dropped. The restore loop still drops agent&&agent.
        assert_eq!(kept_ids, vec![1, 13]);
        assert_eq!(removed_ids, vec![2, 3, 4, 5, 6, 7]);
        // Never drop the last Space: an all-empty list still keeps one.
        let only_empty: Vec<SavedSpace> = serde_json::from_str(
            r#"[{"id":9,"name":"Space 9","color":4279923688,"origin":"user","ownership":"user"}]"#,
        )
        .unwrap();
        let (kept1, removed1) = filter_saved_spaces(only_empty, &counts, Some(9));
        assert_eq!(kept1.len(), 1);
        assert!(removed1.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migration_moves_legacy_space_dirs_and_backs_up_spaces() {
        let dir = std::env::temp_dir().join(format!(
            "rmb-space-migrate-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(dir.join("Default")).unwrap();
        std::fs::write(dir.join("Default").join("Cookies"), b"main-profile-cookie").unwrap();
        std::fs::write(dir.join("spaces.json"), b"[{\"id\":1}]").unwrap();
        std::fs::create_dir_all(dir.join("space-1")).unwrap();
        std::fs::write(dir.join("space-1").join("Preferences"), b"{}").unwrap();
        std::fs::create_dir_all(dir.join("space-16")).unwrap();
        std::fs::write(dir.join("space-16").join("Cache"), vec![0u8; 2048]).unwrap();
        std::fs::create_dir_all(dir.join("spaces").join("space-2")).unwrap();
        let legacy = legacy_space_dirs(&dir);
        assert_eq!(legacy.len(), 3, "space-1, space-16 and spaces/ are legacy");
        let stamp = "20261228-120000";
        let bak = backup_spaces_json(&dir, stamp).expect("spaces.json backup");
        assert!(bak.exists());
        assert!(dir.join(format!("spaces.json.bak-{stamp}")).exists());
        let report = migrate_space_dirs(&dir, stamp);
        assert_eq!(report.dirs, 3);
        assert!(report.bytes >= 2048);
        let backup_dir = dir.join(format!("spaces.bak-{stamp}"));
        assert!(backup_dir.join("space-1").join("Preferences").exists());
        assert!(backup_dir.join("space-16").join("Cache").exists());
        assert!(backup_dir.join("spaces").join("space-2").exists());
        assert!(!dir.join("space-1").exists());
        assert!(!dir.join("space-16").exists());
        assert!(!dir.join("spaces").exists());
        // Main profile data is never touched.
        assert!(dir.join("Default").join("Cookies").exists());
        assert!(legacy_space_dirs(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_spaces_backups_keeps_only_the_fresh_backup() {
        let dir = std::env::temp_dir().join(format!(
            "rmb-space-prune-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let old = dir.join("spaces.bak-20261228-100000");
        let fresh = dir.join("spaces.bak-20261229-095040");
        std::fs::create_dir_all(old.join("space-1")).unwrap();
        std::fs::write(old.join("space-1").join("Cache"), vec![0u8; 4096]).unwrap();
        std::fs::create_dir_all(fresh.join("space-2")).unwrap();
        std::fs::write(fresh.join("space-2").join("Preferences"), b"{}").unwrap();
        std::fs::create_dir_all(dir.join("Default")).unwrap();
        std::fs::create_dir_all(dir.join("not-a-backup")).unwrap();
        std::fs::create_dir_all(dir.join("space-3")).unwrap();

        // A migration this startup: the fresh backup is kept, the older one is removed.
        let (removed, freed) = prune_spaces_backups(&dir, Some("spaces.bak-20261229-095040"));
        assert_eq!(removed, 1);
        assert!(freed >= 4096);
        assert!(!old.exists(), "older backup must be removed");
        assert!(fresh.join("space-2").join("Preferences").exists());
        assert!(dir.join("Default").exists());
        assert!(dir.join("not-a-backup").exists());
        assert!(dir.join("space-3").exists(), "live profile dirs are untouched");

        // Next startup without a migration: the leftover backup goes too.
        let (removed2, freed2) = prune_spaces_backups(&dir, None);
        assert_eq!(removed2, 1);
        assert!(freed2 > 0);
        assert!(!fresh.exists(), "no-migration startup removes leftover backups");
        let (removed3, _) = prune_spaces_backups(&dir, None);
        assert_eq!(removed3, 0, "idempotent when no backup is left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_task_handoff_resume_transitions() {
        let fresh = || ControlState {
            last_activity_ms: None,
            taken_over: false,
            stopped: false,
            tool: String::new(),
            task_title: String::new(),
            pointer: None,
            pointer_seq: 0,
            task_active: false,
            completed_until_ms: None,
            task_space: 0,
            needs_user: false,
            shield_hint_until_ms: None,
        };
        let mut st = fresh();
        apply_control_task_op(&mut st, "start", Some("ICP备案".to_string()), 100);
        assert!(st.task_active && !st.needs_user);
        assert_eq!(st.task_title, "ICP备案");
        // handoff: task stays active, needs_user set, activity refreshed.
        apply_control_task_op(&mut st, "handoff", None, 200);
        assert!(st.needs_user && st.task_active);
        assert_eq!(st.last_activity_ms, Some(200));
        // resume: back to busy with the same title.
        apply_control_task_op(&mut st, "resume", None, 300);
        assert!(!st.needs_user && st.task_active);
        assert_eq!(st.last_activity_ms, Some(300));
        // Same-title start resumes after handoff (clears needs_user, keeps title).
        apply_control_task_op(&mut st, "handoff", None, 400);
        assert!(st.needs_user);
        apply_control_task_op(&mut st, "start", Some("ICP备案".to_string()), 500);
        assert!(!st.needs_user && st.task_active);
        // end clears needs_user and starts the completion flash.
        apply_control_task_op(&mut st, "handoff", None, 600);
        apply_control_task_op(&mut st, "end", None, 700);
        assert!(!st.needs_user && !st.task_active);
        assert_eq!(st.completed_until_ms, Some(700 + COMPLETED_FLASH_MS));
        // A stopped task cannot hand off.
        let mut stopped = fresh();
        apply_control_task_op(&mut stopped, "start", Some("x".to_string()), 10);
        stopped.stopped = true;
        apply_control_task_op(&mut stopped, "handoff", None, 20);
        assert!(!stopped.needs_user);
    }

    #[test]
    fn empty_space_recycle_rules() {
        assert!(should_recycle_space(true, false, 2, "user"));
        assert!(should_recycle_space(true, false, 3, "agentDelegatedToUser"));
        // Active main Space, last Space, still has tabs, or an Agent task Space: keep.
        assert!(!should_recycle_space(true, true, 2, "user"));
        assert!(!should_recycle_space(true, false, 1, "user"));
        assert!(!should_recycle_space(false, false, 2, "user"));
        assert!(!should_recycle_space(true, false, 2, "agent"));
    }

    #[test]
    fn dragged_slot_follows_the_tabs_left_of_the_cursor() {
        // Two pinned tabs (0, 1) then three normal tabs (2, 3, 4).
        let same = [2usize, 3, 4];
        // Dragging tab 2: no other normal tab left of the cursor -> stays at its own slot.
        assert_eq!(dragged_slot(&same, 2, |_| false), 2);
        // Past tab 3's centre -> lands in tab 3's slot (after it).
        assert_eq!(dragged_slot(&same, 2, |i| i == 3), 3);
        // Past both 3 and 4 -> lands at the end.
        assert_eq!(dragged_slot(&same, 2, |_| true), 4);
        // Dragging the last tab to the far left -> first normal slot (pinned stay in front).
        assert_eq!(dragged_slot(&same, 4, |_| false), 2);
    }

    // ------------------------------------------------ 0.7.33 human / AI mutual exclusion

    fn snap_of(
        task_space: u64,
        task_active: bool,
        busy: bool,
        taken_over: bool,
        stopped: bool,
        needs_user: bool,
        completed: bool,
    ) -> ControlSnap {
        ControlSnap {
            busy,
            taken_over,
            stopped,
            title: String::new(),
            tool: String::new(),
            task_active,
            completed,
            task_space,
            needs_user,
            shield_hint: false,
        }
    }

    fn fresh_control() -> ControlState {
        ControlState {
            last_activity_ms: None,
            taken_over: false,
            stopped: false,
            tool: String::new(),
            task_title: String::new(),
            pointer: None,
            pointer_seq: 0,
            task_active: false,
            completed_until_ms: None,
            task_space: 0,
            needs_user: false,
            shield_hint_until_ms: None,
        }
    }

    #[test]
    fn agent_owns_input_matrix() {
        // Mode 1 Busy of an Agent task Space: the only locked state.
        let busy_task = snap_of(7, true, false, false, false, false, false);
        assert!(agent_owns_input(&busy_task));
        assert_eq!(agent_mode(&busy_task), 1);
        let lease_only = snap_of(7, false, true, false, false, false, false);
        assert!(agent_owns_input(&lease_only));
        assert_eq!(agent_mode(&lease_only), 1);
        // Mode 3 Taken: user is in control, page unlocked.
        let taken = snap_of(7, true, false, true, false, false, false);
        assert!(!agent_owns_input(&taken));
        assert_eq!(agent_mode(&taken), 3);
        // Mode 2 Stopped: unlocked.
        let stopped = snap_of(7, true, false, false, true, false, false);
        assert!(!agent_owns_input(&stopped));
        assert_eq!(agent_mode(&stopped), 2);
        // Mode 5 NeedsUser (handoff): page must stay clickable for scanning / typing.
        let needs = snap_of(7, true, true, false, false, true, false);
        assert!(!agent_owns_input(&needs));
        assert_eq!(agent_mode(&needs), 5);
        // Mode 4 Completed flash: unlocked.
        let done = snap_of(7, false, false, false, false, false, true);
        assert!(!agent_owns_input(&done));
        assert_eq!(agent_mode(&done), 4);
        // No Agent task Space: nothing is ever locked, even with a warm lease.
        let no_space = snap_of(0, true, true, false, false, false, false);
        assert!(!agent_owns_input(&no_space));
        // Idle (nothing active): unlocked.
        let idle = snap_of(7, false, false, false, false, false, false);
        assert!(!agent_owns_input(&idle));
    }

    #[test]
    fn primary_button_state_matrix() {
        let now = 1_000u64;
        // Mode 1 Busy → 接管: user takes control (mode 3), AI refused user_takeover.
        let mut st = fresh_control();
        apply_control_task_op(&mut st, "start", Some("t".to_string()), now);
        st.task_space = 7;
        assert_eq!(apply_primary_action(&mut st, false, now), 3);
        assert!(st.taken_over && !st.needs_user && st.task_active);
        assert!(st.last_activity_ms.is_some());
        // Mode 3 Taken → 交还给 Agent: back to Busy (mode 1), task still active.
        assert_eq!(apply_primary_action(&mut st, false, now + 10), 1);
        assert!(!st.taken_over && !st.needs_user && st.task_active);
        assert_eq!(st.last_activity_ms, Some(now + 10));
        // Mode 5 NeedsUser → 接管: mode 3 (你正在控制), NOT back to Busy (0.7.32 bug).
        apply_control_task_op(&mut st, "handoff", None, now + 20);
        assert!(st.needs_user && st.task_active);
        assert_eq!(apply_primary_action(&mut st, true, now + 30), 3);
        assert!(st.taken_over && !st.needs_user && st.task_active);
        // Handback again → mode 1, AI can continue.
        assert_eq!(apply_primary_action(&mut st, false, now + 40), 1);
        assert!(!st.taken_over && !st.needs_user);
        // Mode 2 Stopped → 恢复 AI: clears stopped, resumes the same task.
        st.stopped = true;
        st.last_activity_ms = None;
        assert_eq!(apply_primary_action(&mut st, false, now + 50), 1);
        assert!(!st.stopped && st.task_active);
        assert_eq!(st.last_activity_ms, Some(now + 50));
        // Mode 2 with no task behind it: clears the bar state instead.
        let mut stopped_idle = fresh_control();
        stopped_idle.stopped = true;
        stopped_idle.task_title = "x".to_string();
        assert_eq!(apply_primary_action(&mut stopped_idle, false, now), 1);
        assert!(!stopped_idle.stopped);
        assert!(stopped_idle.last_activity_ms.is_none());
        assert!(stopped_idle.task_title.is_empty());
        // Mode 4 Completed: no primary button, clicking changes nothing.
        let mut done = fresh_control();
        done.completed_until_ms = Some(now + 5_000);
        done.task_title = "t".to_string();
        assert_eq!(apply_primary_action(&mut done, false, now), 4);
        assert!(!done.taken_over && !done.needs_user && !done.stopped);
        assert_eq!(done.completed_until_ms, Some(now + 5_000));
        // Busy with nothing running: 接管 does nothing.
        let mut idle = fresh_control();
        assert_eq!(apply_primary_action(&mut idle, false, now), 1);
        assert!(!idle.taken_over);
    }

    #[test]
    fn shield_blocks_point_rules() {
        use crate::shield::blocks_point;
        let rect = (100, 200, 800, 600); // physical screen px of the Agent page content
        let owner = 0x1234isize; // the Agent window's top-level HWND
        // Inside the page rect, on the owned Agent window's page class: blocked.
        assert!(blocks_point((100, 200), rect, owner, owner, "Chrome_RenderWidgetHostHWND"));
        assert!(blocks_point((899, 799), rect, owner, owner, "Chrome_WidgetWin_0"));
        assert!(blocks_point((400, 400), rect, owner, owner, "Chrome_WidgetWin_1"));
        assert!(blocks_point((400, 400), rect, owner, owner, "Intermediate D3D Window"));
        // Outside the rect: above = tab strip / toolbar, below = bottom bar, sides: pass.
        assert!(!blocks_point((99, 200), rect, owner, owner, "Chrome_RenderWidgetHostHWND"));
        assert!(!blocks_point((100, 199), rect, owner, owner, "Chrome_WidgetWin_1"));
        assert!(!blocks_point((900, 200), rect, owner, owner, "Chrome_RenderWidgetHostHWND"));
        assert!(!blocks_point((100, 800), rect, owner, owner, "Chrome_RenderWidgetHostHWND"));
        // Hit belongs to another top-level window (the user's main window): never blocked.
        assert!(!blocks_point((200, 300), rect, owner, 0x9999, "Chrome_RenderWidgetHostHWND"));
        // Owned window but not a page class (e.g. the pill): pass.
        assert!(!blocks_point((200, 300), rect, owner, owner, "RmbControlPill"));
        // 0.7.34: the pill, the action bubble and the aura are never blocked either.
        assert!(!blocks_point((200, 300), rect, owner, owner, "RmbAgentBubble"));
        assert!(!blocks_point((200, 300), rect, owner, owner, "RmbAuraWindow"));
        // A top-level popup (hint / action bubble) never belongs to the Agent window.
        assert!(!blocks_point((200, 300), rect, owner, 0x7777, "RmbAgentHint"));
        assert!(!blocks_point((200, 300), rect, owner, owner, ""));
        // Degenerate rect / missing owner: pass.
        assert!(!blocks_point((0, 0), (0, 0, 0, 0), owner, owner, "Chrome_RenderWidgetHostHWND"));
        assert!(!blocks_point((200, 300), rect, 0, 0, "Chrome_RenderWidgetHostHWND"));
    }

    // ------------------------------------------------ 0.7.34 native pill task bar + aura

    #[test]
    fn agent_pill_view_matrix() {
        // Idle: nothing to show.
        assert!(!agent_pill_view(&snap_of(7, false, false, false, false, false, false)).0);
        // Busy (mode 1): blue status, empty title falls back to 「Agent 任务」.
        let busy = snap_of(7, true, true, false, false, false, false);
        let (vis, mode, title, status) = agent_pill_view(&busy);
        assert!(vis);
        assert_eq!(mode, pill::PillMode::Busy);
        assert_eq!(title, pill::TITLE_BUSY);
        assert_eq!(status, pill::STATUS_BUSY);
        assert_eq!(pill::primary_label(mode), "接管");
        // 0.7.33 blocked-click hint replaces the Busy status line (the pill reserves its width).
        let mut hinted = busy.clone();
        hinted.shield_hint = true;
        let (vis, mode, _, status) = agent_pill_view(&hinted);
        assert!(vis);
        assert_eq!(mode, pill::PillMode::Busy);
        assert_eq!(status, pill::STATUS_SHIELD_HINT);
        // A real task title is shown as-is.
        let mut titled = busy.clone();
        titled.title = "ICP备案".to_string();
        assert_eq!(agent_pill_view(&titled).2, "ICP备案");
        // Taken (mode 3).
        let (vis, mode, _, status) = agent_pill_view(&snap_of(7, true, false, true, false, false, false));
        assert!(vis && mode == pill::PillMode::Taken && status == pill::STATUS_TAKEN);
        assert_eq!(pill::primary_label(mode), "交还给 Agent");
        // Stopped (mode 2).
        let (vis, mode, _, status) = agent_pill_view(&snap_of(7, true, false, false, true, false, false));
        assert!(vis && mode == pill::PillMode::Stopped && status == pill::STATUS_STOPPED);
        assert_eq!(pill::primary_label(mode), "恢复 AI");
        // NeedsUser (mode 5, 0.7.34): amber 「需要你处理」, the primary button is 接管 again.
        let (vis, mode, _, status) = agent_pill_view(&snap_of(7, true, true, false, false, true, false));
        assert!(vis && mode == pill::PillMode::NeedsUser && status == pill::STATUS_NEEDS_USER);
        assert_eq!(pill::primary_label(mode), "接管");
        assert!(!pill::primary_accent(mode));
        // Completed (mode 4) only once the task is over: a warm lease keeps it Busy.
        let (vis, mode, _, status) = agent_pill_view(&snap_of(7, false, false, false, false, false, true));
        assert!(vis && mode == pill::PillMode::Completed && status == pill::STATUS_COMPLETED);
        assert_eq!(pill::primary_label(mode), "");
        let (_, mode, _, _) = agent_pill_view(&snap_of(7, true, true, false, false, false, true));
        assert_eq!(mode, pill::PillMode::Busy);
        // No Agent task Space → hidden (the pill only ever lives on the task window).
        assert!(!agent_pill_view(&snap_of(0, true, true, false, false, false, false)).0);
    }

    #[test]
    fn aura_state_matrix() {
        // Idle / no Agent task Space: no aura.
        assert!(aura_state(&snap_of(7, false, false, false, false, false, false)).is_none());
        assert!(aura_state(&snap_of(0, true, true, false, false, false, false)).is_none());
        // Busy: blue, breathing + flowing.
        let busy = aura_state(&snap_of(7, true, true, false, false, false, false)).unwrap();
        assert_eq!(busy.base, aura::COLOR_BUSY);
        assert!(aura::is_animated(&busy) && busy.period_ms > 0);
        // Taken: dim cold grey-blue, static and quieter than Busy.
        let taken = aura_state(&snap_of(7, true, false, true, false, false, false)).unwrap();
        assert_eq!(taken.base, aura::COLOR_TAKEN);
        assert!(!aura::is_animated(&taken));
        assert!(taken.peak < busy.peak);
        // Stopped: red, static.
        let stopped = aura_state(&snap_of(7, true, false, false, true, false, false)).unwrap();
        assert_eq!(stopped.base, aura::COLOR_STOPPED);
        assert!(!aura::is_animated(&stopped));
        // NeedsUser: amber, slow breath (shorter loop than Busy).
        let needs = aura_state(&snap_of(7, true, true, false, false, true, false)).unwrap();
        assert_eq!(needs.base, aura::COLOR_NEEDS);
        assert!(aura::is_animated(&needs) && needs.period_ms > 0 && needs.period_ms < busy.period_ms);
        // Completed: green, static (shown for the completion flash).
        let done = aura_state(&snap_of(7, false, false, false, false, false, true)).unwrap();
        assert_eq!(done.base, aura::COLOR_COMPLETED);
        assert!(!aura::is_animated(&done));
        // The hint flash does not change the aura (still Busy blue).
        let mut hinted = snap_of(7, true, true, false, false, false, false);
        hinted.shield_hint = true;
        assert_eq!(aura_state(&hinted).unwrap().base, aura::COLOR_BUSY);
    }

    #[test]
    fn unique_download_path_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("rmb-uniq-dl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Missing file keeps the plain name.
        assert_eq!(unique_download_path(&dir, "模板.xlsx"), dir.join("模板.xlsx"));
        std::fs::write(dir.join("模板.xlsx"), b"a").unwrap();
        assert_eq!(unique_download_path(&dir, "模板.xlsx"), dir.join("模板 (1).xlsx"));
        std::fs::write(dir.join("模板 (1).xlsx"), b"b").unwrap();
        std::fs::write(dir.join("模板 (2).xlsx"), b"c").unwrap();
        assert_eq!(unique_download_path(&dir, "模板.xlsx"), dir.join("模板 (3).xlsx"));
        // Names without an extension still get a numbered suffix.
        std::fs::write(dir.join("README"), b"r").unwrap();
        assert_eq!(unique_download_path(&dir, "README"), dir.join("README (1)"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
