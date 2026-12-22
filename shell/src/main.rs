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
struct UiHandles {
    tab_bar: Panel,
    content: Panel,
    content_layout: BoxLayout,
    address: Textfield,
    tabs: Vec<TabEntry>,
    active_id: Option<u64>,
    next_tab_id: u64,
}

impl UiHandles {
    fn index_of(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    fn active_tab(&self) -> Option<&TabEntry> {
        self.index_of(self.active_id?)
            .and_then(|i| self.tabs.get(i))
    }

    fn active_browser(&self) -> Option<Browser> {
        self.active_tab().and_then(|t| t.browser_view.browser())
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
    for t in &ui.tabs {
        let active = ui.active_id == Some(t.id);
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

fn create_browser_view(url: &str) -> Option<BrowserView> {
    let url = CefString::from(url);
    let settings = BrowserSettings::default();
    let mut client = RmbClient::new();
    let mut delegate = RmbBrowserViewDelegate::new();
    browser_view_create(
        Some(&mut client),
        Some(&url),
        Some(&settings),
        None,
        None,
        Some(&mut delegate),
    )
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

/// Register an already-created BrowserView as a new tab in the main window, and activate it.
fn register_new_tab(browser_view: BrowserView, url: &str) -> Option<u64> {
    let (id, insert_index) = UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        ui.next_tab_id += 1;
        Some((ui.next_tab_id, ui.tabs.len()))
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
        ui.tabs.push(entry);
        true
    });
    if !inserted {
        return None;
    }

    activate_tab(id);
    Some(id)
}

fn open_new_tab(url: &str) -> Option<u64> {
    let browser_view = create_browser_view(url)?;
    register_new_tab(browser_view, url)
}

fn activate_tab(id: u64) {
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ui) = borrow.as_mut() else {
            return;
        };
        let Some(idx) = ui.index_of(id) else {
            return;
        };
        if ui.active_id == Some(id) {
            let view = ui.tabs[idx].browser_view.clone();
            View::from(&view).request_focus();
            return;
        }
        let old_view = ui
            .active_id
            .and_then(|oid| ui.index_of(oid))
            .map(|i| ui.tabs[i].browser_view.clone());
        let new_view = ui.tabs[idx].browser_view.clone();
        let stored_url = ui.tabs[idx].url.clone();
        let window = ui.tabs.iter().find_map(|t| t.browser_view.window());
        ui.active_id = Some(id);

        if let Some(old) = old_view {
            let mut v = View::from(&old);
            ui.content.remove_child_view(Some(&mut v));
        }
        {
            let mut v = View::from(&new_view);
            ui.content.add_child_view(Some(&mut v));
            ui.content_layout.set_flex_for_view(Some(&mut v), 1);
        }
        update_tab_styles(ui);

        let shown_url = new_view
            .browser()
            .and_then(|b| b.main_frame())
            .map(|f| CefString::from(&f.url()).to_string())
            .filter(|u| !u.is_empty())
            .unwrap_or(stored_url);
        ui.address
            .set_text(Some(&CefString::from(visible_url(&shown_url))));
        if let Some(window) = window {
            let title = ui.tabs[idx].title.clone();
            if !title.is_empty() {
                window.set_title(Some(&CefString::from(title.as_str())));
            }
        }
        View::from(&new_view).request_focus();
    });
}

struct RemovePlan {
    // Keep the view handle alive until the browser close has been initiated.
    _browser_view: BrowserView,
    browser: Option<Browser>,
    next_active: Option<u64>,
    window: Option<Window>,
    now_empty: bool,
}

fn remove_tab(id: u64) -> Option<RemovePlan> {
    UI.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ui = borrow.as_mut()?;
        let idx = ui.index_of(id)?;
        let was_active = ui.active_id == Some(id);
        let tab = ui.tabs.remove(idx);
        let browser = tab.browser_view.browser();
        let window = tab.browser_view.window();

        {
            let mut pv = View::from(&tab.tab_panel);
            ui.tab_bar.remove_child_view(Some(&mut pv));
        }
        if was_active {
            let mut bv = View::from(&tab.browser_view);
            ui.content.remove_child_view(Some(&mut bv));
            ui.active_id = None;
        }
        let next_active = if was_active && !ui.tabs.is_empty() {
            let new_idx = idx.min(ui.tabs.len() - 1);
            Some(ui.tabs[new_idx].id)
        } else {
            None
        };
        update_tab_styles(ui);
        Some(RemovePlan {
            _browser_view: tab.browser_view,
            browser,
            next_active,
            window,
            now_empty: ui.tabs.is_empty(),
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
    } else if plan.now_empty {
        if let Some(window) = plan.window.as_ref() {
            if window.is_closed() == 0 {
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
    let active = UI.with(|ui| ui.borrow().as_ref().and_then(|h| h.active_id));
    if let Some(id) = active {
        close_tab(id);
    }
}

fn cycle_tab(delta: isize) {
    let next = UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        let active_id = ui.active_id?;
        let idx = ui.index_of(active_id)?;
        let n = ui.tabs.len();
        if n == 0 {
            return None;
        }
        let nxt = (idx as isize + delta).rem_euclid(n as isize) as usize;
        Some(ui.tabs[nxt].id)
    });
    if let Some(id) = next {
        activate_tab(id);
    }
}

/// Find the tab owning a browser; falls back to view identity when the browser id was not
/// recorded at creation time.
fn locate_tab(ui: &UiHandles, browser_id: i32, browser_view: Option<&BrowserView>) -> Option<usize> {
    if let Some(i) = ui.tabs.iter().position(|t| t.browser_id == Some(browser_id)) {
        return Some(i);
    }
    let bv = browser_view?;
    ui.tabs.iter().position(|t| {
        let a = View::from(&t.browser_view);
        let mut b = View::from(bv);
        a.is_same(Some(&mut b)) != 0
    })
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
        let idx = locate_tab(ui, browser_id, browser_view.as_ref())?;
        let tab = &mut ui.tabs[idx];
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
        let active = ui.active_id == Some(tab.id);
        let window = if active {
            tab.browser_view.window()
        } else {
            None
        };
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
        let Some(idx) = locate_tab(ui, browser_id, browser_view.as_ref()) else {
            return;
        };
        let tab = &mut ui.tabs[idx];
        tab.browser_id = Some(browser_id);
        tab.url = url.to_string();
        if ui.active_id == Some(tab.id) {
            ui.address
                .set_text(Some(&CefString::from(visible_url(url))));
        }
        if std::env::var_os("RMB_DEBUG_UI").is_some() {
            let fmt = |r: Rect| format!("({},{},{}x{})", r.x, r.y, r.width, r.height);
            eprintln!(
                "[rmb-geom] tab_bar={} content={} children={}",
                fmt(ui.tab_bar.bounds()),
                fmt(ui.content.bounds()),
                ui.tab_bar.child_view_count()
            );
            for i in 0..ui.tab_bar.child_view_count() {
                if let Some(v) = ui.tab_bar.child_view_at(i as i32) {
                    dbg_ui!("[rmb-geom] child {i} {}", fmt(v.bounds()));
                }
            }
            for t in &ui.tabs {
                eprintln!(
                    "[rmb-geom] tab {} panel={} title={} close={}",
                    t.id,
                    fmt(t.tab_panel.bounds()),
                    fmt(t.title_button.bounds()),
                    fmt(t.close_button.bounds())
                );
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
        locate_tab(ui, browser_id, browser_view).map(|i| ui.tabs[i].id)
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

            // --- tab bar ---
            let tab_bar = panel_create(None).expect("create tab bar panel");
            tab_bar.set_background_color(COLOR_TAB_BAR);
            let tab_bar_layout = tab_bar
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
            let _ = tab_bar_layout;
            let mut new_tab_delegate = RmbNewTabButton::new();
            let new_tab_button = label_button_create(
                Some(&mut new_tab_delegate),
                Some(&CefString::from("+")),
            )
            .expect("create new tab button");
            new_tab_button.set_tooltip_text(Some(&CefString::from("New tab (Ctrl+T)")));
            {
                let mut plus_view = View::from(&new_tab_button);
                tab_bar.add_child_view(Some(&mut plus_view));
            }
            let _ = tab_bar_layout;

            // --- content host: only the active tab's BrowserView lives here ---
            let content = panel_create(None).expect("create content host");
            let content_layout = content
                .set_to_box_layout(Some(&BoxLayoutSettings {
                    horizontal: 0,
                    default_flex: 1,
                    ..Default::default()
                }))
                .expect("content box layout");

            // Publish handles before the first tab is created.
            UI.with(|cell| {
                *cell.borrow_mut() = Some(UiHandles {
                    tab_bar: tab_bar.clone(),
                    content: content.clone(),
                    content_layout,
                    address: address.clone(),
                    tabs: Vec::new(),
                    active_id: None,
                    next_tab_id: 0,
                });
            });

            // First tab.
            open_new_tab(&start_url);

            // --- root layout: tab bar, toolbar, content (fills the rest) ---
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
    let cache = CefString::from(data_dir.to_string_lossy().as_ref());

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
