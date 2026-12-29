//! Secondary windows of the RMB Shell: Settings (设置), Downloads (下载内容), History
//! (历史记录) and the find-in-page bar. All widgets follow the same CEF Views style as the
//! vault / bookmark manager windows in `main.rs`.

use super::*;
use cef::*;
use std::cell::RefCell;

// ---------------------------------------------------------------- shared widgets

wrap_button_delegate! {
    pub struct RmbWinText {
        pub w: i32,
        pub h: i32,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: self.w, height: self.h }
        }
    }
    impl ButtonDelegate {}
}

wrap_button_delegate! {
    struct RmbWinBtn {
        action: i32,
        w: i32,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: self.w, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            window_action(self.action);
        }
    }
}

fn text_label(text: &str, w: i32, h: i32, color: u32, align_left: bool) -> Option<LabelButton> {
    let mut d = RmbWinText::new(w, h);
    let b = label_button_create(Some(&mut d), Some(&CefString::from(text)))?;
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        b.set_text_color(state, color);
    }
    if align_left {
        b.set_horizontal_alignment(HorizontalAlignment::LEFT);
    }
    Some(b)
}

fn action_btn(text: &str, action: i32, w: i32) -> Option<LabelButton> {
    let mut d = RmbWinBtn::new(action, w);
    label_button_create(Some(&mut d), Some(&CefString::from(text)))
}

/// Like `row_with`, but the widget keeps its natural width: hover plates for toggle buttons
/// hug the button (110 DIP) instead of stretching across the remaining row.
fn chip_row(label: &str, widget: View, label_w: i32) -> Option<Panel> {
    let row = panel_create(None)?;
    row.set_background_color(ui_theme::colors().bg);
    row.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 8,
        inside_border_insets: Insets { top: 0, left: 0, bottom: 0, right: 0 },
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let lbl = text_label(label, label_w, 30, ui_theme::colors().text_active, true)?;
    lbl.set_font_list(Some(&CefString::from(UI_FONT)));
    lbl.set_background_color(ui_theme::colors().bg);
    let mut lv = View::from(&lbl);
    row.add_child_view(Some(&mut lv));
    let mut wv = widget;
    row.add_child_view(Some(&mut wv));
    Some(row)
}

/// A labelled row: fixed-width label on the left, flex widget on the right.
fn row_with(label: &str, widget: View, label_w: i32) -> Option<Panel> {
    let row = panel_create(None)?;
    row.set_background_color(ui_theme::colors().bg);
    let layout = row.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 8,
        inside_border_insets: Insets { top: 0, left: 0, bottom: 0, right: 0 },
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let lbl = text_label(label, label_w, 30, ui_theme::colors().text_active, true)?;
    lbl.set_font_list(Some(&CefString::from(UI_FONT)));
    lbl.set_background_color(ui_theme::colors().bg);
    let mut lv = View::from(&lbl);
    row.add_child_view(Some(&mut lv));
    let mut wv = widget;
    row.add_child_view(Some(&mut wv));
    layout.set_flex_for_view(Some(&mut wv), 1);
    Some(row)
}

fn buttons_row(buttons: &[View]) -> Option<Panel> {
    let row = panel_create(None)?;
    row.set_background_color(ui_theme::colors().bg);
    row.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 8,
        inside_border_insets: Insets { top: 0, left: 0, bottom: 0, right: 0 },
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    for view in buttons {
        let mut v = View::clone(view);
        row.add_child_view(Some(&mut v));
    }
    Some(row)
}

fn section_label(text: &str) -> Option<LabelButton> {
    let b = text_label(text, 560, 22, ui_theme::colors().text_active, true)?;
    b.set_font_list(Some(&CefString::from(UI_FONT_SECTION)));
    b.set_background_color(ui_theme::colors().bg);
    Some(b)
}

fn vertical_panel(spacing: i32, hpad: i32, vpad: i32) -> Option<(Panel, BoxLayout)> {
    let p = panel_create(None)?;
    let layout = p.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        cross_axis_alignment: AxisAlignment::STRETCH,
        between_child_spacing: spacing,
        inside_border_insets: Insets {
            top: vpad,
            left: hpad,
            bottom: vpad,
            right: hpad,
        },
        default_flex: 0,
        ..Default::default()
    }))?;
    Some((p, layout))
}

fn add(panel: &Panel, view: View) {
    let mut v = view;
    panel.add_child_view(Some(&mut v));
}

/// Wrap a button in its ui_kit hover plate when the plate could be created, else bare view.
fn plate_view(button: &LabelButton, plate: Option<Panel>) -> View {
    match plate {
        Some(p) => View::from(&p),
        None => View::from(button),
    }
}

fn muted_label(text: &str, w: i32, h: i32) -> Option<LabelButton> {
    let b = text_label(text, w, h, ui_theme::colors().text_muted, true)?;
    b.set_font_list(Some(&CefString::from(UI_FONT_SMALL)));
    b.set_background_color(ui_theme::colors().bg);
    Some(b)
}

/// Wrap a list panel in a vertical scroll view and return (scroll_view, handle).
fn scroll_wrap(list: &Panel) -> Option<ScrollView> {
    let mut delegate = RmbScrollHostDelegate::new();
    let scroll = scroll_view_create(Some(&mut delegate))?;
    let mut lv = View::from(list);
    scroll.set_content_view(Some(&mut lv));
    Some(scroll)
}

fn focus_existing(win: &Option<Window>) -> bool {
    if let Some(w) = win {
        if w.is_closed() == 0 {
            w.show();
            w.activate();
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------- settings window

const SA_SAVE_HOME_DL: i32 = 1;
const SA_TOGGLE_BOOKMARKS_BAR: i32 = 2;
const SA_TOGGLE_SAVE_PW: i32 = 3;
const SA_DEFAULT_OPEN: i32 = 4;
const SA_DEFAULT_REFRESH: i32 = 5;
const SA_CLEAR_HISTORY: i32 = 6;
const SA_CLEAR_COOKIES: i32 = 7;
const SA_CLEAR_CACHE: i32 = 8;
const SA_CLEAR_ALL: i32 = 9;
const SA_CLEAR_NEVER: i32 = 10;
const SA_CHECK_UPDATE: i32 = 11;
const SA_OPEN_GUIDE: i32 = 12;
const SA_CLOSE: i32 = 13;
const SA_CLEAR_PERMS: i32 = 14;
/// 外观: light / dark / auto (index into `settings::THEMES`, same order as the buttons).
const SA_THEME_LIGHT: i32 = 15;
const SA_THEME_DARK: i32 = 16;
const SA_THEME_AUTO: i32 = 17;

const ENGINE_CMD_BASE: i32 = 81000;
const STARTUP_CMD_BASE: i32 = 82000;

struct SettingsUi {
    window: Option<Window>,
    homepage: Textfield,
    download_dir: Textfield,
    engine_btn: MenuButton,
    startup_btn: MenuButton,
    bar_btn: LabelButton,
    savepw_btn: LabelButton,
    theme_btns: [LabelButton; 3],
    default_label: LabelButton,
    never_label: LabelButton,
    status: LabelButton,
}

thread_local! {
    static SETTINGS_UI: RefCell<Option<SettingsUi>> = const { RefCell::new(None) };
}

wrap_textfield_delegate! {
    struct RmbSettingFieldDelegate {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 360, height: 32 }
        }
    }
    impl TextfieldDelegate {}
}

wrap_menu_button_delegate! {
    struct RmbSetMenuButton {
        kind: i32,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 220, height: 32 }
        }
    }
    impl ButtonDelegate {}
    impl MenuButtonDelegate {
        fn on_menu_button_pressed(
            &self,
            menu_button: Option<&mut MenuButton>,
            _screen_point: Option<&Point>,
            _button_pressed_lock: Option<&mut MenuButtonPressedLock>,
        ) {
            settings_open_menu(self.kind, menu_button);
        }
    }
}

wrap_menu_model_delegate! {
    struct RmbSetMenuDelegate {
        kind: i32,
    }
    impl MenuModelDelegate {
        fn execute_command(
            &self,
            _menu_model: Option<&mut MenuModel>,
            command_id: i32,
            _event_flags: EventFlags,
        ) {
            settings_menu_pick(self.kind, command_id);
        }
    }
}

fn settings_open_menu(kind: i32, menu_button: Option<&mut MenuButton>) {
    let Some(button) = menu_button else {
        return;
    };
    let mut delegate = RmbSetMenuDelegate::new(kind);
    let Some(mut model) = menu_model_create(Some(&mut delegate)) else {
        return;
    };
    let st = settings_now();
    if kind == 1 {
        for (i, (key, name, _)) in settings::ENGINES.iter().enumerate() {
            let label = if *key == st.search_engine {
                format!("✓  {name}")
            } else {
                format!("     {name}")
            };
            model.add_item(
                ENGINE_CMD_BASE + i as i32,
                Some(&CefString::from(label.as_str())),
            );
        }
    } else {
        for (i, (key, name)) in settings::STARTUP_MODES.iter().enumerate() {
            let label = if *key == st.startup {
                format!("✓  {name}")
            } else {
                format!("     {name}")
            };
            model.add_item(
                STARTUP_CMD_BASE + i as i32,
                Some(&CefString::from(label.as_str())),
            );
        }
    }
    MENU_KEEP.with(|cell| *cell.borrow_mut() = vec![model.clone()]);
    let bounds = View::from(&*button).bounds_in_screen();
    let anchor = Point {
        x: bounds.x,
        y: bounds.y + bounds.height + 2,
    };
    button.show_menu(Some(&mut model), Some(&anchor), MenuAnchorPosition::TOPLEFT);
}

fn settings_menu_pick(kind: i32, command_id: i32) {
    if kind == 1 {
        let idx = (command_id - ENGINE_CMD_BASE).max(0) as usize;
        let Some((key, name, _)) = settings::ENGINES.get(idx) else {
            return;
        };
        let key = key.to_string();
        let name = name.to_string();
        settings_mutate(|s| s.search_engine = key);
        settings_status(&format!("搜索引擎已改为 {name}：地址栏输入的词会用它在网上搜索"));
    } else {
        let idx = (command_id - STARTUP_CMD_BASE).max(0) as usize;
        let Some((key, name)) = settings::STARTUP_MODES.get(idx) else {
            return;
        };
        let key = key.to_string();
        let name = name.to_string();
        settings_mutate(|s| s.startup = key);
        settings_status(&format!("启动时：{name}（下次启动生效）"));
    }
    settings_refresh();
}

fn settings_status(text: &str) {
    SETTINGS_UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            ui.status.set_text(Some(&CefString::from(text)));
        }
    });
}

fn each_space_context(f: impl Fn(&RequestContext)) {
    UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            for sp in &ui.spaces {
                if let Some(ctx) = sp.context.as_ref() {
                    f(ctx);
                }
                if let Some(ctx) = sp.incognito_ctx.as_ref() {
                    f(ctx);
                }
            }
        }
    });
}

fn clear_cookies_all() {
    each_space_context(|ctx| {
        if let Some(cm) = ctx.cookie_manager(None) {
            cm.delete_cookies(None, None, None);
        }
    });
}

fn clear_cache_all() {
    each_space_context(|ctx| {
        ctx.clear_http_cache(None);
    });
}

fn clear_history_all() {
    let dir = UI.with(|ui| ui.borrow().as_ref().map(|h| h.profile_dir.clone()));
    HIST_STORE.with(|cell| {
        let mut store = cell.borrow_mut();
        store.history.clear();
        if let Some(dir) = dir.as_ref() {
            history::save(dir, &store);
        }
    });
    hist_rebuild_rows();
    history_window_refresh();
}

fn settings_action(action: i32) {
    match action {
        SA_SAVE_HOME_DL => {
            let (home, dl) = SETTINGS_UI.with(|cell| {
                cell.borrow()
                    .as_ref()
                    .map(|ui| {
                        (
                            CefString::from(&ui.homepage.text()).to_string(),
                            CefString::from(&ui.download_dir.text()).to_string(),
                        )
                    })
                    .unwrap_or_default()
            });
            let home = home.trim().to_string();
            let dl = dl.trim().to_string();
            if !dl.is_empty() {
                let p = PathBuf::from(&dl);
                if let Err(e) = std::fs::create_dir_all(&p) {
                    settings_status(&format!("下载位置无法创建：{e}"));
                    return;
                }
            }
            settings_mutate(|s| {
                s.homepage = home;
                s.download_dir = dl;
            });
            settings_status("已保存");
        }
        SA_TOGGLE_BOOKMARKS_BAR => {
            let on = settings_mutate(|s| s.bookmarks_bar = !s.bookmarks_bar).bookmarks_bar;
            rebuild_bookmarks_bar_now();
            settings_status(if on {
                "书签栏已显示"
            } else {
                "书签栏已隐藏"
            });
        }
        SA_TOGGLE_SAVE_PW => {
            let on = settings_mutate(|s| s.save_passwords = !s.save_passwords).save_passwords;
            settings_status(if on {
                "保存密码提示已开启"
            } else {
                "保存密码提示已关闭：登录后不会询问是否保存（密码库仍可手动添加）"
            });
        }
        SA_DEFAULT_OPEN => {
            let ok = platform::open_default_apps_settings();
            settings_status(if ok {
                "已打开 Windows「默认应用」：找到 RMBrowser 点「设为默认值」，回来点「刷新状态」"
            } else {
                "打不开系统设置，请手动打开 设置 → 应用 → 默认应用"
            });
        }
        SA_DEFAULT_REFRESH => {
            settings_refresh();
            settings_status(if platform::is_default_browser() {
                "当前已是默认浏览器"
            } else {
                "当前还不是默认浏览器：点「设为默认…」到系统设置里确认"
            });
        }
        SA_CLEAR_HISTORY => {
            if !update_confirm("RMBrowser 设置", "清除全部浏览记录？\n\n此操作不能撤销。") {
                return;
            }
            clear_history_all();
            settings_status("浏览记录已清除");
        }
        SA_CLEAR_COOKIES => {
            if !update_confirm(
                "RMBrowser 设置",
                "清除所有空间的 Cookie 和网站数据？\n\n已登录的网站需要重新登录。",
            ) {
                return;
            }
            clear_cookies_all();
            settings_status("Cookie 已清除，已打开的网站刷新后生效");
        }
        SA_CLEAR_CACHE => {
            if !update_confirm(
                "RMBrowser 设置",
                "清除网页缓存？\n\n不影响书签、历史、密码和登录状态。",
            ) {
                return;
            }
            clear_cache_all();
            settings_status("缓存已清除");
        }
        SA_CLEAR_ALL => {
            if !update_confirm(
                "RMBrowser 设置",
                "清除全部浏览数据：历史记录、Cookie、网站数据、网页缓存？\n\n书签和密码库不受影响；已登录的网站需要重新登录。",
            ) {
                return;
            }
            clear_history_all();
            clear_cookies_all();
            clear_cache_all();
            settings_status("浏览数据已清除");
        }
        SA_CLEAR_NEVER => {
            if let Some(dir) = UI.with(|ui| ui.borrow().as_ref().map(|h| h.profile_dir.clone())) {
                vault::save_never(&dir, &[]);
            }
            settings_status("已清除「从不保存」名单，之后登录会重新询问");
        }
        SA_CHECK_UPDATE => {
            start_manual_update_check();
            settings_status("正在检查更新…");
        }
        SA_OPEN_GUIDE => {
            let url = download_guide_url("");
            open_new_tab(&url);
            settings_status("已在新标签页打开下载页");
        }
        SA_CLOSE => {
            let win = SETTINGS_UI.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
            if let Some(w) = win {
                if w.is_closed() == 0 {
                    w.close();
                }
            }
        }
        SA_CLEAR_PERMS => {
            if let Some(dir) = UI.with(|ui| ui.borrow().as_ref().map(|h| h.profile_dir.clone())) {
                perms::clear(&dir);
            }
            settings_status("已清除网站权限记录，之后网站再请求权限时会重新询问");
        }
        SA_THEME_LIGHT | SA_THEME_DARK | SA_THEME_AUTO => {
            let idx = (action - SA_THEME_LIGHT) as usize;
            let Some((key, _)) = settings::THEMES.get(idx) else {
                return;
            };
            let key = key.to_string();
            settings_mutate(|s| s.theme = key);
            // The palette is resolved once at startup (main()), so this needs a relaunch.
            settings_status("外观已保存，重启浏览器后生效");
        }
        _ => {}
    }
    settings_refresh();
}

fn settings_refresh() {
    let st = settings_now();
    let never_count = UI.with(|ui| {
        ui.borrow()
            .as_ref()
            .map(|h| vault::load_never(&h.profile_dir).len())
    })
    .unwrap_or(0);
    let is_default = platform::is_default_browser();
    SETTINGS_UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return;
        };
        ui.engine_btn.set_text(Some(&CefString::from(
            format!("{} ▾", settings::engine_label(&st.search_engine)).as_str(),
        )));
        ui.startup_btn.set_text(Some(&CefString::from(
            format!("{} ▾", settings::startup_label(&st.startup)).as_str(),
        )));
        ui.bar_btn.set_text(Some(&CefString::from(if st.bookmarks_bar {
            "显示中 ✓"
        } else {
            "已隐藏"
        })));
        ui.savepw_btn.set_text(Some(&CefString::from(if st.save_passwords {
            "开启 ✓"
        } else {
            "已关闭"
        })));
        for (i, (key, name)) in settings::THEMES.iter().enumerate() {
            let label = if *key == st.theme {
                format!("{name} ✓")
            } else {
                (*name).to_string()
            };
            ui.theme_btns[i].set_text(Some(&CefString::from(label.as_str())));
        }
        ui.default_label.set_text(Some(&CefString::from(if is_default {
            "当前是默认浏览器 ✓"
        } else {
            "当前不是默认浏览器"
        })));
        let color = if is_default {
            ui_theme::colors().ok_green
        } else {
            ui_theme::colors().text_muted
        };
        for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
            ui.default_label.set_text_color(state, color);
        }
        ui.never_label.set_text(Some(&CefString::from(
            format!("从不保存的网站：{never_count} 个").as_str(),
        )));
    });
}

wrap_window_delegate! {
    struct RmbSettingsWindowDelegate {
        root: RefCell<Option<Panel>>,
        // Native handle of this dialog; registered for the hover poller while open.
        hwnd: RefCell<isize>,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 640, height: 720 }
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
            window.set_title(Some(&CefString::from("RMBrowser 设置")));
            // DWM only takes the dark caption attribute before the window is first shown
            // (measured on Windows 10 19044), so apply it ahead of `show`.
            ui_kit::apply_dark_title_bar(window.window_handle().0 as isize);
            window.show();
            ui_kit::settle_surfaces();
            let hwnd = window.window_handle().0 as isize;
            *self.hwnd.borrow_mut() = hwnd;
            ui_kit::track_dialog_window(hwnd);
            settings_refresh();
        }
        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            let hwnd = *self.hwnd.borrow();
            ui_kit::untrack_dialog_window(hwnd);
            ui_kit::clear_dialog_hover();
            ui_kit::clear_backgrounds();
            SETTINGS_UI.with(|cell| {
                cell.borrow_mut().take();
            });
            self.root.borrow_mut().take();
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

pub fn open_settings_window() {
    let existing = SETTINGS_UI.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if focus_existing(&existing) {
        settings_refresh();
        return;
    }
    // Fresh dialog: drop stale hover plates / remembered surfaces from a previous window.
    ui_kit::clear_dialog_hover();
    ui_kit::clear_backgrounds();
    let st = settings_now();

    let homepage = textfield_create(Some(&mut RmbSettingFieldDelegate::new())).expect("settings homepage");
    ui_kit::text_field(&homepage, "例如 https://www.bing.com");
    homepage.set_text(Some(&CefString::from(st.homepage.as_str())));
    let download_dir = textfield_create(Some(&mut RmbSettingFieldDelegate::new())).expect("settings dl");
    ui_kit::text_field(&download_dir, "留空 = 系统「下载」文件夹");
    download_dir.set_text(Some(&CefString::from(st.download_dir.as_str())));

    let mut engine_del = RmbSetMenuButton::new(1);
    let engine_btn = menu_button_create(Some(&mut engine_del), Some(&CefString::from("Bing ▾")))
        .expect("settings engine");
    let mut startup_del = RmbSetMenuButton::new(2);
    let startup_btn = menu_button_create(Some(&mut startup_del), Some(&CefString::from("打开新标签页 ▾")))
        .expect("settings startup");

    let save_btn = action_btn("保存主页与下载位置", SA_SAVE_HOME_DL, 170).expect("settings save");
    let bar_btn = action_btn("显示中 ✓", SA_TOGGLE_BOOKMARKS_BAR, 110).expect("settings bar");
    let savepw_btn = action_btn("开启 ✓", SA_TOGGLE_SAVE_PW, 110).expect("settings savepw");
    let theme_light_btn = action_btn("浅色 ✓", SA_THEME_LIGHT, 76).expect("settings theme light");
    let theme_dark_btn = action_btn("深色", SA_THEME_DARK, 76).expect("settings theme dark");
    let theme_auto_btn = action_btn("跟随系统", SA_THEME_AUTO, 104).expect("settings theme auto");
    let default_btn = action_btn("设为默认…", SA_DEFAULT_OPEN, 110).expect("settings default");
    let default_refresh_btn = action_btn("刷新状态", SA_DEFAULT_REFRESH, 96).expect("settings default refresh");
    let default_label = muted_label("当前不是默认浏览器", 200, 32).expect("default label");
    let never_label = muted_label("从不保存的网站：0 个", 220, 32).expect("never label");
    let clear_never_btn = action_btn("清除名单", SA_CLEAR_NEVER, 96).expect("clear never");
    let clear_hist_btn = action_btn("清除浏览记录", SA_CLEAR_HISTORY, 118).expect("clear hist");
    let clear_cookie_btn = action_btn("清除 Cookie", SA_CLEAR_COOKIES, 118).expect("clear cookies");
    let clear_cache_btn = action_btn("清除缓存", SA_CLEAR_CACHE, 104).expect("clear cache");
    let clear_all_btn = action_btn("清除全部", SA_CLEAR_ALL, 96).expect("clear all");
    let clear_perms_btn = action_btn("清除网站权限记录", SA_CLEAR_PERMS, 140).expect("clear perms");
    let about_label = muted_label(
        &format!("RMBrowser v{APP_VERSION} · CEF 158 · 数据默认只存在本机"),
        360,
        32,
    )
    .expect("about label");
    let update_btn = action_btn("检查更新", SA_CHECK_UPDATE, 100).expect("settings update");
    let guide_btn = action_btn("打开下载页", SA_OPEN_GUIDE, 104).expect("settings guide");
    let close_btn = action_btn("完成", SA_CLOSE, 84).expect("settings close");
    let status = ui_kit::status_line("").expect("settings status");

    // One blue primary action (save); everything else is secondary/toolbar/danger text.
    let save_view = plate_view(&save_btn, ui_kit::primary_button(&save_btn));
    let bar_view = plate_view(&bar_btn, ui_kit::toolbar_button(&bar_btn));
    let savepw_view = plate_view(&savepw_btn, ui_kit::toolbar_button(&savepw_btn));
    let theme_light_view = plate_view(&theme_light_btn, ui_kit::toolbar_button(&theme_light_btn));
    let theme_dark_view = plate_view(&theme_dark_btn, ui_kit::toolbar_button(&theme_dark_btn));
    let theme_auto_view = plate_view(&theme_auto_btn, ui_kit::toolbar_button(&theme_auto_btn));
    let default_view = plate_view(&default_btn, ui_kit::secondary_button(&default_btn));
    let refresh_view =
        plate_view(&default_refresh_btn, ui_kit::secondary_button(&default_refresh_btn));
    let clear_never_view = plate_view(
        &clear_never_btn,
        ui_kit::danger_text_button(&clear_never_btn, ui_theme::colors().bg),
    );
    let clear_hist_view = plate_view(
        &clear_hist_btn,
        ui_kit::danger_text_button(&clear_hist_btn, ui_theme::colors().bg),
    );
    let clear_cookie_view = plate_view(
        &clear_cookie_btn,
        ui_kit::danger_text_button(&clear_cookie_btn, ui_theme::colors().bg),
    );
    let clear_cache_view = plate_view(
        &clear_cache_btn,
        ui_kit::danger_text_button(&clear_cache_btn, ui_theme::colors().bg),
    );
    let clear_all_view = plate_view(
        &clear_all_btn,
        ui_kit::danger_text_button(&clear_all_btn, ui_theme::colors().bg),
    );
    let clear_perms_view = plate_view(
        &clear_perms_btn,
        ui_kit::danger_text_button(&clear_perms_btn, ui_theme::colors().bg),
    );
    let update_view = plate_view(&update_btn, ui_kit::secondary_button(&update_btn));
    let guide_view = plate_view(&guide_btn, ui_kit::secondary_button(&guide_btn));
    let close_view = plate_view(&close_btn, ui_kit::secondary_button(&close_btn));

    let (list, _list_layout) = vertical_panel(16, 4, 4).expect("settings list");
    list.set_background_color(ui_theme::colors().bg);
    // --- 搜索与启动 ---
    {
        let (g, _) = vertical_panel(8, 0, 0).expect("settings group");
        add(&g, View::from(&section_label("搜索与启动").unwrap()));
        add(&g, View::from(&row_with("搜索引擎", View::from(&engine_btn), 150).unwrap()));
        add(&g, View::from(&row_with("启动时", View::from(&startup_btn), 150).unwrap()));
        add(&g, View::from(&row_with("主页", View::from(&homepage), 150).unwrap()));
        add(&g, View::from(&row_with("下载位置", View::from(&download_dir), 150).unwrap()));
        add(&g, View::from(&buttons_row(&[save_view]).unwrap()));
        add(&list, View::from(&g));
    }
    // --- 界面与密码 ---
    {
        let (g, _) = vertical_panel(8, 0, 0).expect("settings group");
        add(&g, View::from(&section_label("界面与密码").unwrap()));
        let theme_row =
            buttons_row(&[theme_light_view, theme_dark_view, theme_auto_view]).expect("theme row");
        add(&g, View::from(&chip_row("外观", View::from(&theme_row), 150).unwrap()));
        add(&g, View::from(&chip_row("书签栏", bar_view, 150).unwrap()));
        add(&g, View::from(&chip_row("登录后询问保存密码", savepw_view, 150).unwrap()));
        let inline = panel_create(None).expect("never inline");
        inline.set_background_color(ui_theme::colors().bg);
        inline
            .set_to_box_layout(Some(&BoxLayoutSettings {
                horizontal: 1,
                between_child_spacing: 8,
                inside_border_insets: Insets { top: 0, left: 0, bottom: 0, right: 0 },
                cross_axis_alignment: AxisAlignment::CENTER,
                default_flex: 0,
                ..Default::default()
            }))
            .expect("never inline layout");
        add(&inline, View::from(&never_label));
        add(&inline, clear_never_view);
        add(&g, View::from(&row_with("从不保存密码", View::from(&inline), 150).unwrap()));
        add(&list, View::from(&g));
    }
    // --- 默认浏览器 ---
    {
        let (g, _) = vertical_panel(8, 0, 0).expect("settings group");
        add(&g, View::from(&section_label("默认浏览器").unwrap()));
        add(&g, View::from(&row_with("状态", View::from(&default_label), 150).unwrap()));
        add(&g, View::from(&buttons_row(&[default_view, refresh_view]).unwrap()));
        add(&list, View::from(&g));
    }
    // --- 隐私与数据 ---
    {
        let (g, _) = vertical_panel(8, 0, 0).expect("settings group");
        add(&g, View::from(&section_label("隐私与数据").unwrap()));
        add(
            &g,
            View::from(
                &buttons_row(&[
                    clear_hist_view,
                    clear_cookie_view,
                    clear_cache_view,
                    clear_all_view,
                ])
                .unwrap(),
            ),
        );
        add(&g, View::from(&buttons_row(&[clear_perms_view]).unwrap()));
        add(&list, View::from(&g));
    }
    // --- 关于 ---
    {
        let (g, _) = vertical_panel(8, 0, 0).expect("settings group");
        add(&g, View::from(&section_label("关于").unwrap()));
        add(&g, View::from(&row_with("版本", View::from(&about_label), 150).unwrap()));
        add(&g, View::from(&buttons_row(&[update_view, guide_view]).unwrap()));
        add(&list, View::from(&g));
    }

    let scroll = scroll_wrap(&list).expect("settings scroll");
    let (root, root_layout) = vertical_panel(12, 16, 12).expect("settings root");
    root.set_background_color(ui_theme::colors().bg);
    let mut sv = View::from(&scroll);
    root.add_child_view(Some(&mut sv));
    root_layout.set_flex_for_view(Some(&mut sv), 1);
    add(&root, View::from(&buttons_row(&[close_view]).unwrap()));
    add(&root, View::from(&status));

    SETTINGS_UI.with(|cell| {
        *cell.borrow_mut() = Some(SettingsUi {
            window: None,
            homepage: homepage.clone(),
            download_dir: download_dir.clone(),
            engine_btn: engine_btn.clone(),
            startup_btn: startup_btn.clone(),
            bar_btn: bar_btn.clone(),
            savepw_btn: savepw_btn.clone(),
            theme_btns: [
                theme_light_btn.clone(),
                theme_dark_btn.clone(),
                theme_auto_btn.clone(),
            ],
            default_label: default_label.clone(),
            never_label: never_label.clone(),
            status: status.clone(),
        });
    });
    let mut delegate = RmbSettingsWindowDelegate::new(RefCell::new(Some(root)), RefCell::new(0));
    let win = window_create_top_level(Some(&mut delegate));
    if let Some(w) = win {
        SETTINGS_UI.with(|cell| {
            if let Some(ui) = cell.borrow_mut().as_mut() {
                ui.window = Some(w);
            }
        });
        settings_refresh();
        dbg_ui!("[rmb-settings] window opened");
    }
}

fn close_settings_window_now() {
    let win = SETTINGS_UI.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if let Some(w) = win {
        if w.is_closed() == 0 {
            w.close();
        }
    }
}

// ---------------------------------------------------------------- downloads window

struct DownloadsUi {
    window: Option<Window>,
    list: Panel,
    status: LabelButton,
}

thread_local! {
    static DOWNLOADS_UI: RefCell<Option<DownloadsUi>> = const { RefCell::new(None) };
}

wrap_button_delegate! {
    struct RmbDlRowBtn {
        idx: usize,
        action: i32,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size {
                width: if self.action >= 3 { 52 } else { 76 },
                height: 32,
            }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            if self.action >= 3 {
                let id = DOWNLOADS.with(|cell| cell.borrow().get(self.idx).map(|d| d.id));
                if let Some(id) = id {
                    crate::download_action(id, self.action);
                }
                return;
            }
            let path = DOWNLOADS.with(|cell| cell.borrow().get(self.idx).map(|d| d.path.clone()));
            let Some(path) = path else {
                return;
            };
            if self.action == 1 {
                if !path.is_empty() {
                    shell_open(&path);
                }
            } else {
                platform::reveal_in_explorer(&path);
            }
        }
    }
}

fn dl_row_button(idx: usize, action: i32, label: &str, row: &Panel, danger: bool) {
    let mut d = RmbDlRowBtn::new(idx, action);
    if let Some(b) = label_button_create(Some(&mut d), Some(&CefString::from(label))) {
        if danger {
            ui_kit::row_danger_button(&b, row);
        } else {
            ui_kit::row_action_button(&b, row);
        }
        add(row, View::from(&b));
    }
}

fn downloads_refresh() {
    let items: Vec<downloads::Item> = DOWNLOADS.with(|cell| cell.borrow().clone());
    DOWNLOADS_UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return;
        };
        clear_children(&ui.list);
        ui_kit::clear_dialog_rows_hover();
        if items.is_empty() {
            if let Some(l) = ui_kit::empty_hint(
                "还没有下载记录。网页里的下载会出现在这里，可以打开文件或所在文件夹。",
                580,
            ) {
                add(&ui.list, View::from(&l));
            }
            set_label_text(&ui.status, "没有下载记录");
            return;
        }
        for (idx, it) in items.iter().enumerate() {
            let (line, layout) = ui_kit::action_row().expect("dl row");
            let text = format!("{}  ·  {}", truncate_label(&it.name, 44), downloads::status_text(it));
            if let Some(l) = text_label(&text, 400, 28, ui_theme::colors().text_active, true) {
                l.set_font_list(Some(&CefString::from(UI_FONT)));
                l.set_background_color(ui_theme::colors().bg);
                l.set_tooltip_text(Some(&CefString::from(it.path.as_str())));
                let mut v = View::from(&l);
                line.add_child_view(Some(&mut v));
                layout.set_flex_for_view(Some(&mut v), 1);
            }
            match it.state.as_str() {
                "done" => {
                    dl_row_button(idx, 1, "打开", &line, false);
                    dl_row_button(idx, 2, "文件夹", &line, false);
                }
                "downloading" => {
                    dl_row_button(idx, 3, "暂停", &line, false);
                    dl_row_button(idx, 5, "取消", &line, true);
                }
                "paused" => {
                    dl_row_button(idx, 4, "继续", &line, false);
                    dl_row_button(idx, 5, "取消", &line, true);
                }
                "interrupted" | "canceled" => {
                    dl_row_button(idx, 6, "重试", &line, false);
                }
                _ => {}
            }
            add(&ui.list, View::from(&line));
        }
        set_label_text(&ui.status, &format!("共 {} 条下载记录", items.len()));
    });
}

wrap_task! {
    struct RmbDlRefreshTask {}
    impl Task {
        fn execute(&self) {
            downloads_refresh();
        }
    }
}

/// Rebuild the downloads window (if open) on the next UI turn.
pub fn schedule_downloads_refresh() {
    let mut task = RmbDlRefreshTask::new();
    post_task(ThreadId::UI, Some(&mut task));
}

wrap_window_delegate! {
    struct RmbDownloadsWindowDelegate {
        root: RefCell<Option<Panel>>,
        // Native handle of this dialog; registered for the hover poller while open.
        hwnd: RefCell<isize>,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 660, height: 520 }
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
            window.set_title(Some(&CefString::from("RMBrowser 下载内容")));
            ui_kit::apply_dark_title_bar(window.window_handle().0 as isize);
            window.show();
            ui_kit::settle_surfaces();
            let hwnd = window.window_handle().0 as isize;
            *self.hwnd.borrow_mut() = hwnd;
            ui_kit::track_dialog_window(hwnd);
            downloads_refresh();
        }
        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            let hwnd = *self.hwnd.borrow();
            ui_kit::untrack_dialog_window(hwnd);
            ui_kit::clear_dialog_hover();
            ui_kit::clear_backgrounds();
            DOWNLOADS_UI.with(|cell| {
                cell.borrow_mut().take();
            });
            self.root.borrow_mut().take();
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

pub fn open_downloads_window() {
    crate::clear_download_unread();
    let existing = DOWNLOADS_UI.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if focus_existing(&existing) {
        downloads_refresh();
        return;
    }
    ui_kit::clear_dialog_hover();
    ui_kit::clear_backgrounds();
    let (list, _list_layout) = vertical_panel(2, 6, 4).expect("dl list");
    list.set_background_color(ui_theme::colors().bg);
    let scroll = scroll_wrap(&list).expect("dl scroll");
    let status = ui_kit::status_line("").expect("dl status");
    let clear_btn = action_btn("清除记录", 101, 96).expect("dl clear");
    let close_btn = action_btn("关闭", 102, 84).expect("dl close");
    let clear_view = plate_view(&clear_btn, ui_kit::danger_text_button(&clear_btn, ui_theme::colors().bg));
    let close_view = plate_view(&close_btn, ui_kit::secondary_button(&close_btn));

    let (root, root_layout) = vertical_panel(12, 16, 12).expect("dl root");
    root.set_background_color(ui_theme::colors().bg);
    let mut sv = View::from(&scroll);
    root.add_child_view(Some(&mut sv));
    root_layout.set_flex_for_view(Some(&mut sv), 1);
    add(&root, View::from(&buttons_row(&[clear_view, close_view]).unwrap()));
    add(&root, View::from(&status));

    DOWNLOADS_UI.with(|cell| {
        *cell.borrow_mut() = Some(DownloadsUi {
            window: None,
            list: list.clone(),
            status: status.clone(),
        });
    });
    let mut delegate = RmbDownloadsWindowDelegate::new(RefCell::new(Some(root)), RefCell::new(0));
    let win = window_create_top_level(Some(&mut delegate));
    if let Some(w) = win {
        DOWNLOADS_UI.with(|cell| {
            if let Some(ui) = cell.borrow_mut().as_mut() {
                ui.window = Some(w);
            }
        });
        downloads_refresh();
        dbg_ui!("[rmb-download] window opened");
    }
}

fn close_downloads_window_now() {
    let win = DOWNLOADS_UI.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if let Some(w) = win {
        if w.is_closed() == 0 {
            w.close();
        }
    }
}

// ---------------------------------------------------------------- history manager window

struct HistWinUi {
    window: Option<Window>,
    filter: Textfield,
    list: Panel,
    status: LabelButton,
}

thread_local! {
    static HISTWIN_UI: RefCell<Option<HistWinUi>> = const { RefCell::new(None) };
    static HISTWIN_ROWS: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

wrap_textfield_delegate! {
    struct RmbHistWinFilterDelegate {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 400, height: 32 }
        }
    }
    impl TextfieldDelegate {
        fn on_after_user_action(&self, _textfield: Option<&mut Textfield>) {
            history_window_refresh();
        }
        fn on_key_event(&self, textfield: Option<&mut Textfield>, event: Option<&KeyEvent>) -> i32 {
            if let Some(ev) = event {
                let down = ev.type_ == KeyEventType::KEYDOWN || ev.type_ == KeyEventType::RAWKEYDOWN;
                if down && ev.windows_key_code == 27 {
                    if let Some(tf) = textfield {
                        tf.set_text(Some(&CefString::from("")));
                    }
                    history_window_refresh();
                    return 1;
                }
            }
            0
        }
    }
}

wrap_button_delegate! {
    struct RmbHistWinRowBtn {
        idx: usize,
        action: i32,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 64, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            let visit = HISTWIN_ROWS.with(|rows| {
                let rows = rows.borrow();
                let pos = rows.get(self.idx)?;
                HIST_STORE.with(|cell| cell.borrow().history.get(*pos).cloned())
            });
            let Some(v) = visit else {
                return;
            };
            if self.action == 1 {
                open_new_tab(&v.url);
            } else if self.action == 2 {
                let orig = HISTWIN_ROWS.with(|rows| rows.borrow().get(self.idx).copied());
                if let Some(orig) = orig {
                    let dir = UI.with(|ui| ui.borrow().as_ref().map(|h| h.profile_dir.clone()));
                    HIST_STORE.with(|cell| {
                        let mut store = cell.borrow_mut();
                        if orig < store.history.len() {
                            store.history.remove(orig);
                        }
                        if let Some(dir) = dir.as_ref() {
                            history::save(dir, &store);
                        }
                    });
                    hist_rebuild_rows();
                    // Never rebuild the list from inside one of its own row buttons: the refresh
                    // destroys the pressed button view while its callback is still on the stack.
                    schedule_history_window_refresh();
                }
            }
        }
    }
}

wrap_task! {
    struct RmbHistWinRefreshTask {}
    impl Task {
        fn execute(&self) {
            history_window_refresh();
        }
    }
}

fn schedule_history_window_refresh() {
    let mut task = RmbHistWinRefreshTask::new();
    post_task(ThreadId::UI, Some(&mut task));
}

/// Rebuild the history window rows (when it is open) so freshly cached favicons appear live.
pub(crate) fn refresh_history_window_if_open() {
    let open = HISTWIN_UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .and_then(|u| u.window.clone())
            .map(|w| w.is_closed() == 0)
            .unwrap_or(false)
    });
    if open {
        history_window_refresh();
    }
}

fn history_window_refresh() {
    let query = HISTWIN_UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|ui| CefString::from(&ui.filter.text()).to_string().trim().to_lowercase())
            .unwrap_or_default()
    });
    let now = history::now_secs();
    let (rows, total): (Vec<(usize, history::Visit)>, usize) = HIST_STORE.with(|cell| {
        let store = cell.borrow();
        let total = store.history.len();
        let rows = store
            .history
            .iter()
            .enumerate()
            .filter(|(_, v)| {
                if query.is_empty() {
                    return true;
                }
                let hay = format!("{} {} {}", v.title, v.url, history::domain_of(&v.url)).to_lowercase();
                hay.contains(&query)
            })
            .map(|(i, v)| (i, v.clone()))
            .collect();
        (rows, total)
    });
    HISTWIN_ROWS.with(|cell| *cell.borrow_mut() = rows.iter().map(|(i, _)| *i).collect());
    HISTWIN_UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return;
        };
        clear_children(&ui.list);
        ui_kit::clear_dialog_rows_hover();
        if rows.is_empty() {
            let msg = if total == 0 {
                "还没有浏览记录。打开过的网页会出现在这里。"
            } else {
                "没有匹配的记录，换个关键词试试。"
            };
            if let Some(l) = ui_kit::empty_hint(msg, 600) {
                add(&ui.list, View::from(&l));
            }
        }
        for (idx, (_, v)) in rows.iter().enumerate() {
            let (line, layout) = ui_kit::action_row().expect("hist row");
            let title = if v.title.trim().is_empty() {
                v.url.clone()
            } else {
                v.title.clone()
            };
            // 16px site favicon (cached PNG, globe fallback), same as tab / bookmarks bar.
            {
                let bytes = favicon::current_profile_dir()
                    .and_then(|d| favicon::bytes_for_url(&d, &v.url));
                let mut slot = RmbFaviconSlot::new(16, 16);
                if let Some(icon_btn) =
                    label_button_create(Some(&mut slot), Some(&CefString::from("")))
                {
                    icon_btn.set_tooltip_text(None);
                    icon_btn.set_background_color(ui_theme::colors().bg);
                    favicon::set_icon_image(&icon_btn, bytes.as_deref());
                    add(&line, View::from(&icon_btn));
                }
            }
            let text = format!(
                "{}  ·  {}  ·  {}",
                truncate_label(&title, 46),
                history::domain_of(&v.url),
                history::time_ago(v.time, now)
            );
            if let Some(l) = text_label(&text, 420, 28, ui_theme::colors().text_active, true) {
                l.set_font_list(Some(&CefString::from(UI_FONT)));
                l.set_background_color(ui_theme::colors().bg);
                l.set_tooltip_text(Some(&CefString::from(v.url.as_str())));
                let mut vv = View::from(&l);
                line.add_child_view(Some(&mut vv));
                layout.set_flex_for_view(Some(&mut vv), 1);
            }
            {
                let mut d = RmbHistWinRowBtn::new(idx, 1);
                if let Some(b) = label_button_create(Some(&mut d), Some(&CefString::from("打开"))) {
                    ui_kit::row_action_button(&b, &line);
                    add(&line, View::from(&b));
                }
            }
            {
                let mut d = RmbHistWinRowBtn::new(idx, 2);
                if let Some(b) = label_button_create(Some(&mut d), Some(&CefString::from("删除"))) {
                    ui_kit::row_danger_button(&b, &line);
                    add(&line, View::from(&b));
                }
            }
            add(&ui.list, View::from(&line));
        }
        let msg = if query.is_empty() {
            format!("共 {total} 条浏览记录")
        } else {
            format!("共 {total} 条，匹配 {} 条", rows.len())
        };
        set_label_text(&ui.status, &msg);
    });
}

wrap_window_delegate! {
    struct RmbHistWinWindowDelegate {
        root: RefCell<Option<Panel>>,
        // Native handle of this dialog; registered for the hover poller while open.
        hwnd: RefCell<isize>,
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
            window.set_title(Some(&CefString::from("RMBrowser 历史记录")));
            ui_kit::apply_dark_title_bar(window.window_handle().0 as isize);
            window.show();
            ui_kit::settle_surfaces();
            let hwnd = window.window_handle().0 as isize;
            *self.hwnd.borrow_mut() = hwnd;
            ui_kit::track_dialog_window(hwnd);
            history_window_refresh();
        }
        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            let hwnd = *self.hwnd.borrow();
            ui_kit::untrack_dialog_window(hwnd);
            ui_kit::clear_dialog_hover();
            ui_kit::clear_backgrounds();
            HISTWIN_UI.with(|cell| {
                cell.borrow_mut().take();
            });
            self.root.borrow_mut().take();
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

pub fn open_history_window() {
    let existing = HISTWIN_UI.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if focus_existing(&existing) {
        history_window_refresh();
        return;
    }
    ui_kit::clear_dialog_hover();
    ui_kit::clear_backgrounds();
    let mut filter_delegate = RmbHistWinFilterDelegate::new();
    let filter = textfield_create(Some(&mut filter_delegate)).expect("hist filter");
    ui_kit::search_field(&filter, "搜索历史记录：标题 / 网址");
    let clear_btn = action_btn("清除全部记录", 111, 130).expect("hist clear");
    let clear_view = plate_view(&clear_btn, ui_kit::danger_text_button(&clear_btn, ui_theme::colors().bg));
    let (list, _list_layout) = vertical_panel(2, 6, 4).expect("hist list");
    list.set_background_color(ui_theme::colors().bg);
    let scroll = scroll_wrap(&list).expect("hist scroll");
    let status = ui_kit::status_line("").expect("hist status");

    let header = panel_create(None).expect("hist header");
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
        .expect("hist header layout");
    let mut fv = View::from(&filter);
    header.add_child_view(Some(&mut fv));
    header_layout.set_flex_for_view(Some(&mut fv), 1);
    add(&header, clear_view);

    let (root, root_layout) = vertical_panel(12, 16, 12).expect("hist root");
    root.set_background_color(ui_theme::colors().bg);
    add(&root, View::from(&header));
    let mut sv = View::from(&scroll);
    root.add_child_view(Some(&mut sv));
    root_layout.set_flex_for_view(Some(&mut sv), 1);
    add(&root, View::from(&status));

    HISTWIN_UI.with(|cell| {
        *cell.borrow_mut() = Some(HistWinUi {
            window: None,
            filter: filter.clone(),
            list: list.clone(),
            status: status.clone(),
        });
    });
    let mut delegate = RmbHistWinWindowDelegate::new(RefCell::new(Some(root)), RefCell::new(0));
    let win = window_create_top_level(Some(&mut delegate));
    if let Some(w) = win {
        HISTWIN_UI.with(|cell| {
            if let Some(ui) = cell.borrow_mut().as_mut() {
                ui.window = Some(w);
            }
        });
        history_window_refresh();
        dbg_ui!("[rmb-history] window opened");
    }
}

fn close_history_window_now() {
    let win = HISTWIN_UI.with(|cell| cell.borrow().as_ref().and_then(|u| u.window.clone()));
    if let Some(w) = win {
        if w.is_closed() == 0 {
            w.close();
        }
    }
}

// ---------------------------------------------------------------- actions from downloads / history windows

fn window_action(action: i32) {
    if (1..=SA_THEME_AUTO).contains(&action) {
        settings_action(action);
        return;
    }
    match action {
        101 => {
            DOWNLOADS.with(|cell| cell.borrow_mut().clear());
            downloads_refresh();
        }
        102 => close_downloads_window_now(),
        111 => {
            if update_confirm("RMBrowser 历史记录", "清除全部浏览记录？\n\n此操作不能撤销。") {
                clear_history_all();
            }
        }
        _ => {}
    }
}

/// Close every secondary window (called when the main window goes away).
pub fn close_all_helper_windows() {
    close_settings_window_now();
    close_downloads_window_now();
    close_history_window_now();
}

// ---------------------------------------------------------------- find bar

wrap_textfield_delegate! {
    struct RmbFindFieldDelegate {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 360, height: 28 }
        }
    }
    impl TextfieldDelegate {
        fn on_after_user_action(&self, _textfield: Option<&mut Textfield>) {
            find_apply(true, false);
        }
        fn on_key_event(&self, textfield: Option<&mut Textfield>, event: Option<&KeyEvent>) -> i32 {
            let (Some(tf), Some(ev)) = (textfield, event) else {
                return 0;
            };
            let down = ev.type_ == KeyEventType::KEYDOWN || ev.type_ == KeyEventType::RAWKEYDOWN;
            if !down {
                return 0;
            }
            match ev.windows_key_code {
                13 => {
                    let shift = ev.modifiers & 2 != 0;
                    let _ = CefString::from(&tf.text());
                    find_apply(!shift, true);
                    1
                }
                27 => {
                    close_find_bar();
                    1
                }
                _ => 0,
            }
        }
    }
}

wrap_button_delegate! {
    struct RmbFindBtn {
        action: i32,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 34, height: 28 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            match self.action {
                1 => find_apply(false, true),
                2 => find_apply(true, true),
                3 => close_find_bar(),
                _ => {}
            }
        }
    }
}

/// Build the hidden find bar: [query field][count][↑][↓][✕].
pub fn build_find_bar() -> Option<(Panel, Textfield, LabelButton)> {
    let mut fd = RmbFindFieldDelegate::new();
    let field = textfield_create(Some(&mut fd))?;
    field.set_placeholder_text(Some(&CefString::from("在页面中查找")));
    let count = text_label("", 76, 28, ui_theme::colors().text_inactive, false)?;
    let mut prev_d = RmbFindBtn::new(1);
    let prev = label_button_create(Some(&mut prev_d), Some(&CefString::from("")))?;
    set_icon_states(&prev, 0xE70E, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
    prev.set_tooltip_text(Some(&CefString::from("上一个 (Shift+Enter)")));
    let mut next_d = RmbFindBtn::new(2);
    let next = label_button_create(Some(&mut next_d), Some(&CefString::from("")))?;
    set_icon_states(&next, 0xE70D, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
    next.set_tooltip_text(Some(&CefString::from("下一个 (Enter)")));
    let mut close_d = RmbFindBtn::new(3);
    let close = label_button_create(Some(&mut close_d), Some(&CefString::from("")))?;
    set_icon_states(&close, 0xE8BB, ICON_GRAY, ICON_DARK, ICON_DARK, 16);
    close.set_tooltip_text(Some(&CefString::from("关闭查找 (Esc)")));

    let bar = panel_create(None)?;
    bar.set_background_color(ui_theme::colors().toolbar);
    let layout = bar.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 4,
        inside_border_horizontal_spacing: 10,
        inside_border_vertical_spacing: 4,
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let mut fv = View::from(&field);
    bar.add_child_view(Some(&mut fv));
    layout.set_flex_for_view(Some(&mut fv), 1);
    add(&bar, View::from(&count));
    add(&bar, View::from(&prev));
    add(&bar, View::from(&next));
    add(&bar, View::from(&close));
    bar.set_visible(0);
    Some((bar, field, count))
}

pub fn open_find_bar() {
    UI.with(|cell| {
        if let Some(ui) = cell.borrow_mut().as_mut() {
            ui.find_open = true;
            ui.find_bar.set_visible(1);
            ui.find_field.request_focus();
            ui.find_field.select_all(1);
        }
    });
}

pub fn close_find_bar() {
    if let Some(browser) = main_browser() {
        if let Some(host) = browser.host() {
            host.stop_finding(1);
        }
    }
    FIND_STATE.with(|cell| *cell.borrow_mut() = (String::new(), 0, 0));
    UI.with(|cell| {
        if let Some(ui) = cell.borrow_mut().as_mut() {
            ui.find_open = false;
            ui.find_bar.set_visible(0);
            ui.find_label.set_text(Some(&CefString::from("")));
            if let Some(t) = ui.active_tab() {
                let view = t.browser_view.clone();
                View::from(&view).request_focus();
            }
        }
    });
}

/// Run the page find for the text in the find field. `next` continues from the current match.
pub fn find_apply(forward: bool, next: bool) {
    let query = UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|ui| CefString::from(&ui.find_field.text()).to_string())
            .unwrap_or_default()
    });
    if query.is_empty() {
        if let Some(browser) = main_browser() {
            if let Some(host) = browser.host() {
                host.stop_finding(1);
            }
        }
        FIND_STATE.with(|cell| *cell.borrow_mut() = (String::new(), 0, 0));
        UI.with(|cell| {
            if let Some(ui) = cell.borrow().as_ref() {
                ui.find_label.set_text(Some(&CefString::from("")));
            }
        });
        return;
    }
    let changed = FIND_STATE.with(|cell| cell.borrow().0 != query);
    if changed {
        FIND_STATE.with(|cell| cell.borrow_mut().0 = query.clone());
    }
    let find_next = next && !changed;
    dbg_ui!(
        "[rmb-find] apply query={:?} forward={} next={} changed={} find_next={}",
        query,
        forward,
        next,
        changed,
        find_next
    );
    if let Some(browser) = main_browser() {
        if let Some(host) = browser.host() {
            host.find(
                Some(&CefString::from(query.as_str())),
                if forward { 1 } else { 0 },
                0,
                if find_next { 1 } else { 0 },
            );
        }
    }
}

/// Called from FindHandler::on_find_result.
pub fn find_result(count: i32, active: i32) {
    dbg_ui!("[rmb-find] result count={} active={}", count, active);
    FIND_STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        st.1 = count;
        st.2 = active;
    });
    let text = if count <= 0 {
        "无结果".to_string()
    } else {
        format!("{}/{}", active.max(1), count)
    };
    UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            if ui.find_open {
                ui.find_label.set_text(Some(&CefString::from(text.as_str())));
            }
        }
    });
}
