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

use cef::*;
use std::cell::RefCell;
use std::path::PathBuf;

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

// Window accelerator command ids (main window only).
const CMD_NEW_TAB: i32 = 1001;
const CMD_CLOSE_TAB: i32 = 1002;
const CMD_NEXT_TAB: i32 = 1003;
const CMD_PREV_TAB: i32 = 1004;
const CMD_FOCUS_ADDRESS: i32 = 1005;
const CMD_RELOAD: i32 = 1006;
const CMD_NEW_SPACE: i32 = 1007;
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
                // Keyboard shortcuts (main window only).
                window.set_accelerator(CMD_NEW_TAB, 0x54, 0, 1, 0, 1); // Ctrl+T
                window.set_accelerator(CMD_CLOSE_TAB, 0x57, 0, 1, 0, 1); // Ctrl+W
                window.set_accelerator(CMD_NEXT_TAB, 0x09, 0, 1, 0, 1); // Ctrl+Tab
                window.set_accelerator(CMD_PREV_TAB, 0x09, 1, 1, 0, 1); // Ctrl+Shift+Tab
                window.set_accelerator(CMD_FOCUS_ADDRESS, 0x4C, 0, 1, 0, 1); // Ctrl+L
                window.set_accelerator(CMD_RELOAD, 0x52, 0, 1, 0, 1); // Ctrl+R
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

        fn on_window_closing(&self, _window: Option<&mut Window>) {
            if self.root.borrow().is_some() {
                // Main window is going away; stop tab bookkeeping before CEF tears browsers down.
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
            let _ = browser;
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

wrap_client! {
    struct RmbClient;

    impl Client {
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(RmbDisplayHandler::new())
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(RmbLifeSpanHandler::new())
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

    run_message_loop();
    // Drop UI-thread CEF handles before shutting CEF down.
    UI.with(|ui| {
        ui.borrow_mut().take();
    });
    shutdown();
}
