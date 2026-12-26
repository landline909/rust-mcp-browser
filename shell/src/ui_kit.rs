//! Shared widget kit for the secondary windows (Batch 2 of the polish work).
//!
//! Every helper here only touches colour / size / spacing / hover state. Click handling stays
//! in the window that owns the button (its own `wrap_button_delegate!`), so a window can swap
//! its containers for these helpers without moving a single line of business logic.
//!
//! CEF 158 limits that shape these helpers (measured in Batch 1, do not fight them):
//!   * no corner radius: plates are rectangles, `r8`/`r12` are recorded as gaps;
//!   * no border API on buttons: `secondary_button` uses a flat white plate, the `#DADCE0`
//!     outline is left for the follow-up (only the `TextField` draws its own 1px border);
//!   * CEF resets every `SetBackgroundColor` on a theme change, so non-white surfaces are
//!     remembered in `KEPT_BG` and repainted from `RmbRestyleTask` / the hover poller;
//!   * hover plates reuse the main window's hover list machinery via two dialog-local lists.

use super::*;
use cef::*;
use std::cell::RefCell;
use std::path::Path;
use std::sync::Mutex;

// ---------------------------------------------------------------- dialog hover scopes

/// Hover entry for a button that sits inside an action row (text + several buttons):
/// the row paints the whole row `#F5F6F8`, then this entry gives the button its own hover
/// colour, or matches the row colour when the row is hovered but the button is not.
struct RowActionHover {
    view: View,
    row: View,
    normal: u32,
    hover: u32,
    pressed: u32,
    painted: u32,
}

thread_local! {
    /// Hover plates of the open secondary window: toolbar plates, buttons, card surfaces.
    static DIALOG_HOVER: RefCell<Vec<HoverTarget>> = const { RefCell::new(Vec::new()) };
    /// Hover plates of the dialog's list rows; rebuilt on every list refresh.
    static DIALOG_ROW_HOVER: RefCell<Vec<HoverTarget>> = const { RefCell::new(Vec::new()) };
    /// Buttons inside action rows (history `打开`/`删除`, download row actions).
    static DIALOG_ROW_ACTIONS: RefCell<Vec<RowActionHover>> = const { RefCell::new(Vec::new()) };
    /// Backgrounds that must survive CEF's theme-change reset (card surface, form labels).
    static KEPT_BG: RefCell<Vec<(View, u32)>> = const { RefCell::new(Vec::new()) };
}

/// Top-level window handles of open secondary windows. The hover poller runs on a worker
/// thread, so this is a process-wide list rather than thread-local.
static DIALOG_HWNDS: Mutex<Vec<isize>> = Mutex::new(Vec::new());

pub(crate) fn track_dialog_window(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    apply_dark_title_bar(hwnd);
    if let Ok(mut list) = DIALOG_HWNDS.lock() {
        if !list.contains(&hwnd) {
            list.push(hwnd);
        }
    }
}

/// Dark theme: ask DWM to paint the native caption bar of the secondary windows dark
/// (`DWMWA_USE_IMMERSIVE_DARK_MODE` = 20 on current Windows, 19 on early 1809/1909 builds).
/// The title bar is drawn by Windows, not by CEF, so `--force-dark-mode` does not reach it.
/// No-op in light mode or when DWM refuses the attribute (the caption simply stays light).
/// Also opts the HWND into uxtheme's dark classic-control theme (scrollbars) and the
/// dark-mode app policy — both undocumented but stable since Windows 10 1903 and no-ops
/// when the ordinals are missing.
#[cfg(windows)]
pub(crate) fn apply_dark_title_bar(hwnd: isize) {
    if !ui_theme::is_dark() {
        return;
    }
    #[link(name = "dwmapi")]
    extern "system" {
        fn DwmSetWindowAttribute(
            hwnd: isize,
            attr: u32,
            pv: *const core::ffi::c_void,
            cb: u32,
        ) -> i32;
    }
    let on: i32 = 1;
    let pv = (&on as *const i32).cast();
    let cb = std::mem::size_of::<i32>() as u32;
    let hr = unsafe { DwmSetWindowAttribute(hwnd, 20, pv, cb) };
    if hr != 0 {
        unsafe { DwmSetWindowAttribute(hwnd, 19, pv, cb) };
    }
    unsafe { dark_classic_controls(hwnd) };
}

/// Process-wide half of uxtheme's dark-mode app policy: call once in `main()` before any
/// window exists. `SetPreferredAppMode(ForceDark)` (ordinal 135) plus `FlushMenuThemes`
/// (136); silently skipped on builds without those ordinals or in light mode.
#[cfg(windows)]
pub(crate) fn enable_dark_controls_early() {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    if !ui_theme::is_dark() {
        return;
    }
    let name: Vec<u16> = "uxtheme.dll\0".encode_utf16().collect();
    let h = unsafe { LoadLibraryW(name.as_ptr()) };
    if h.is_null() {
        return;
    }
    unsafe {
        if let Some(p) = GetProcAddress(h, 135 as *const u8) {
            let set_preferred_app_mode: unsafe extern "system" fn(i32) -> i32 =
                std::mem::transmute(p);
            set_preferred_app_mode(2); // PreferredAppMode::ForceDark
        }
        if let Some(p) = GetProcAddress(h, 136 as *const u8) {
            let flush_menu_themes: unsafe extern "system" fn() = std::mem::transmute(p);
            flush_menu_themes();
        }
    }
}

/// Per-window half: `AllowDarkModeForWindow` (ordinal 133) and the `DarkMode_Explorer`
/// control theme, so classic Win32 children (scrollbar) follow the dark shell.
#[cfg(windows)]
unsafe fn dark_classic_controls(hwnd: isize) {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    #[link(name = "uxtheme")]
    extern "system" {
        fn SetWindowTheme(hwnd: isize, pszsubappname: *const u16, pszsubidlist: *const u16) -> i32;
    }
    let name: Vec<u16> = "uxtheme.dll\0".encode_utf16().collect();
    let h = LoadLibraryW(name.as_ptr());
    if !h.is_null() {
        if let Some(p) = GetProcAddress(h, 133 as *const u8) {
            let allow_dark_mode_for_window: unsafe extern "system" fn(isize, i32) -> i32 =
                std::mem::transmute(p);
            allow_dark_mode_for_window(hwnd, 1);
        }
    }
    let theme: Vec<u16> = "DarkMode_Explorer\0".encode_utf16().collect();
    SetWindowTheme(hwnd, theme.as_ptr(), std::ptr::null());
}

#[cfg(not(windows))]
pub(crate) fn enable_dark_controls_early() {}

#[cfg(not(windows))]
pub(crate) fn apply_dark_title_bar(_hwnd: isize) {}

pub(crate) fn untrack_dialog_window(hwnd: isize) {
    if let Ok(mut list) = DIALOG_HWNDS.lock() {
        list.retain(|h| *h != hwnd);
    }
}

/// True when `hwnd` is one of our secondary windows (the poller then keeps polling so dialog
/// rows and buttons get hover feedback while the dialog, not the main window, is foreground).
pub(crate) fn is_dialog_window(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    DIALOG_HWNDS
        .lock()
        .map(|list| list.contains(&hwnd))
        .unwrap_or(false)
}

fn push_dialog_hover(rows: bool, view: &View, panel: &Panel, normal: u32, hover: u32, pressed: u32) {
    let target = HoverTarget {
        view: view.clone(),
        panel: panel.clone(),
        normal,
        hover,
        pressed,
        state: 0,
        dynamic: 0,
        tab: 0,
        reveal: None,
    };
    if rows {
        DIALOG_ROW_HOVER.with(|cell| cell.borrow_mut().push(target));
    } else {
        DIALOG_HOVER.with(|cell| cell.borrow_mut().push(target));
    }
}

/// Called from `apply_hover` on the UI thread.
pub(crate) fn apply_dialog_hover(x: i32, y: i32, pressed: bool, force: bool) {
    DIALOG_HOVER.with(|cell| apply_hover_list(&mut cell.borrow_mut(), x, y, pressed, force));
    DIALOG_ROW_HOVER.with(|cell| apply_hover_list(&mut cell.borrow_mut(), x, y, pressed, force));
    DIALOG_ROW_ACTIONS.with(|cell| {
        let mut actions = cell.borrow_mut();
        for t in actions.iter_mut() {
            let inside = {
                let b = t.view.bounds();
                match view_screen_to_local(&t.view, x, y) {
                    Some((lx, ly)) => lx >= 0 && ly >= 0 && lx < b.width && ly < b.height,
                    None => false,
                }
            };
            let inside_row = {
                let b = t.row.bounds();
                match view_screen_to_local(&t.row, x, y) {
                    Some((lx, ly)) => lx >= 0 && ly >= 0 && lx < b.width && ly < b.height,
                    None => false,
                }
            };
            let color = if inside {
                if pressed {
                    t.pressed
                } else {
                    t.hover
                }
            } else if inside_row {
                ui_theme::colors().row_hover
            } else {
                t.normal
            };
            if color != t.painted || force {
                t.painted = color;
                t.view.set_background_color(color);
                t.view.invalidate_layout();
            }
        }
    });
}

/// Drop the rebuilt rows' hover plates (called before the list is rebuilt).
pub(crate) fn clear_dialog_rows_hover() {
    DIALOG_ROW_HOVER.with(|cell| cell.borrow_mut().clear());
    DIALOG_ROW_ACTIONS.with(|cell| cell.borrow_mut().clear());
}

/// Drop every hover plate of the dialog (called when the window is destroyed).
pub(crate) fn clear_dialog_hover() {
    DIALOG_HOVER.with(|cell| cell.borrow_mut().clear());
    DIALOG_ROW_HOVER.with(|cell| cell.borrow_mut().clear());
    DIALOG_ROW_ACTIONS.with(|cell| cell.borrow_mut().clear());
}

// ---------------------------------------------------------------- theme-reset guard

/// Paint `view` with `color` and remember it so `repaint_backgrounds` can restore it after
/// CEF wipes every background on a theme change.
pub(crate) fn keep_surface(view: &View, color: u32) {
    view.set_background_color(color);
    KEPT_BG.with(|cell| cell.borrow_mut().push((view.clone(), color)));
}

/// Call right after `window.show()` on a secondary window. CEF resets every painted background
/// when the new window receives its first theme (card surface, primary plate, hover plates go
/// white); the main window's restyle task is not triggered by secondary windows, so repaint now
/// and once more after the theme settles.
pub(crate) fn settle_surfaces() {
    repaint_backgrounds();
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(300));
        let mut task = RmbRestyleTask::new();
        post_task(ThreadId::UI, Some(&mut task));
    });
}

pub(crate) fn repaint_backgrounds() {
    KEPT_BG.with(|cell| {
        for (view, color) in cell.borrow().iter() {
            view.set_background_color(*color);
        }
    });
}

/// Forget the remembered surfaces (the dialog owning them is going away).
pub(crate) fn clear_backgrounds() {
    KEPT_BG.with(|cell| cell.borrow_mut().clear());
}

// ---------------------------------------------------------------- primitives

wrap_button_delegate! {
    struct RmbKitText {
        w: i32,
        h: i32,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: self.w, height: self.h }
        }
    }
    impl ButtonDelegate {}
}

fn set_label_colors(button: &LabelButton, normal: u32, hover: u32, pressed: u32) {
    for (state, color) in [
        (ButtonState::NORMAL, normal),
        (ButtonState::HOVERED, hover),
        (ButtonState::PRESSED, pressed),
    ] {
        button.set_text_color(state, color);
    }
}

/// Zero-padding plate around one button: paints the hover / pressed colour over the plate and
/// its button child. `normal` doubles as the surface behind the control, because CEF Views has
/// no transparent background.
fn plate(button: &LabelButton, normal: u32, hover: u32, pressed: u32) -> Option<Panel> {
    let chip = panel_create(None)?;
    chip.set_background_color(normal);
    chip.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 0,
        inside_border_insets: Insets { top: 0, left: 0, bottom: 0, right: 0 },
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    button.set_background_color(normal);
    let mut v = View::from(button);
    chip.add_child_view(Some(&mut v));
    let chip_view = View::from(&chip);
    push_dialog_hover(false, &chip_view, &chip, normal, hover, pressed);
    Some(chip)
}

// ---------------------------------------------------------------- window chrome

/// 15/600 `#1F1F1F` window title. Kept for the Batch 2B windows (history / downloads / settings).
#[allow(dead_code)]
pub(crate) fn window_title(text: &str) -> Option<LabelButton> {
    let mut d = RmbKitText::new(320, 24);
    let b = label_button_create(Some(&mut d), Some(&CefString::from(text)))?;
    b.set_font_list(Some(&CefString::from(UI_FONT_TITLE)));
    set_label_colors(
        &b,
        ui_theme::colors().text_active,
        ui_theme::colors().text_active,
        ui_theme::colors().text_active,
    );
    b.set_horizontal_alignment(HorizontalAlignment::LEFT);
    Some(b)
}

/// 12px `#80868B` status line (sits on the window background, 12px above the bottom edge via
/// the root inset).
pub(crate) fn status_line(text: &str) -> Option<LabelButton> {
    let mut d = RmbKitText::new(320, 20);
    let b = label_button_create(Some(&mut d), Some(&CefString::from(text)))?;
    b.set_background_color(ui_theme::colors().bg);
    b.set_font_list(Some(&CefString::from(UI_FONT_SMALL)));
    set_label_colors(
        &b,
        ui_theme::colors().text_muted,
        ui_theme::colors().text_muted,
        ui_theme::colors().text_muted,
    );
    b.set_horizontal_alignment(HorizontalAlignment::LEFT);
    Some(b)
}

// ---------------------------------------------------------------- buttons

/// Header action button: 32px high, icon + 13px label, hover `#F1F3F4`, pressed `#E4E6E8`.
/// The caller creates the `LabelButton` (it owns the click delegate) and sets its V4 icon.
pub(crate) fn toolbar_button(button: &LabelButton) -> Option<Panel> {
    button.set_font_list(Some(&CefString::from(UI_FONT)));
    set_label_colors(
        button,
        ui_theme::colors().text_active,
        ui_theme::colors().text_active,
        ui_theme::colors().text_active,
    );
    plate(button, ui_theme::colors().bg, ui_theme::colors().hover_neutral, ui_theme::colors().pressed_neutral)
}

/// Primary action: `#1A73E8` plate, white 13px label, hover `#1765CC`.
pub(crate) fn primary_button(button: &LabelButton) -> Option<Panel> {
    button.set_font_list(Some(&CefString::from(UI_FONT)));
    set_label_colors(button, 0xFFFF_FFFF, 0xFFFF_FFFF, 0xFFFF_FFFF);
    plate(button, ui_theme::colors().accent, ui_theme::colors().accent_hover, ui_theme::colors().accent_hover)
}

/// Secondary action: white plate, `#1F1F1F` 13px label, hover `#F8F9FA`. The `#DADCE0` 1px
/// outline from the spec cannot be drawn by CEF Views (no border API) - recorded as a gap.
#[allow(dead_code)]
pub(crate) fn secondary_button(button: &LabelButton) -> Option<Panel> {
    button.set_font_list(Some(&CefString::from(UI_FONT)));
    set_label_colors(
        button,
        ui_theme::colors().text_active,
        ui_theme::colors().text_active,
        ui_theme::colors().text_active,
    );
    plate(
        button,
        ui_theme::colors().bg,
        ui_theme::colors().btn_secondary_hover,
        ui_theme::colors().pressed_neutral,
    )
}

/// Destructive action as a text button: `#C42B1C` 13px label, hover `#FCE8E6`.
/// `surface` is the colour behind the button (the card it sits on): CEF has no transparent
/// background, so the resting plate has to match that surface.
pub(crate) fn danger_text_button(button: &LabelButton, surface: u32) -> Option<Panel> {
    button.set_font_list(Some(&CefString::from(UI_FONT)));
    set_label_colors(
        button,
        ui_theme::colors().danger,
        ui_theme::colors().danger,
        ui_theme::colors().danger,
    );
    plate(button, surface, ui_theme::colors().danger_hover, ui_theme::colors().danger_hover)
}

// ---------------------------------------------------------------- inputs

fn style_field(field: &Textfield, placeholder: &str) {
    field.set_placeholder_text(Some(&CefString::from(placeholder)));
    // White on the `#F7F7F7` card; CEF still draws its own 1px `#DADCE0` outline and focus ring.
    field.set_background_color(ui_theme::colors().bg);
}

/// 32px search box (height comes from the caller's `TextfieldDelegate::preferred_size`).
pub(crate) fn search_field(field: &Textfield, placeholder: &str) {
    style_field(field, placeholder);
}

/// 32px form field (same, kept as its own name so call sites read clearly).
pub(crate) fn text_field(field: &Textfield, placeholder: &str) {
    style_field(field, placeholder);
}

// ---------------------------------------------------------------- list & form rows

/// One list row: 36px high (28px control + 4px top/bottom), 10px side padding, 16px favicon
/// with 8px gap, hover `#F5F6F8`. `url = None` builds an icon-less row (folders).
pub(crate) fn list_row(
    button: &LabelButton,
    profile_dir: Option<&Path>,
    url: Option<&str>,
) -> Option<Panel> {
    button.set_font_list(Some(&CefString::from(UI_FONT)));
    set_label_colors(
        button,
        ui_theme::colors().text_active,
        ui_theme::colors().text_active,
        ui_theme::colors().text_active,
    );
    let row = panel_create(None)?;
    row.set_background_color(ui_theme::colors().bg);
    let layout = row.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 8,
        inside_border_insets: Insets { top: 4, left: 10, bottom: 4, right: 10 },
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    if let (Some(dir), Some(url)) = (profile_dir, url) {
        let mut slot_delegate = RmbFaviconSlot::new(16, 16);
        if let Some(icon_button) =
            label_button_create(Some(&mut slot_delegate), Some(&CefString::from("")))
        {
            icon_button.set_tooltip_text(None);
            icon_button.set_background_color(ui_theme::colors().bg);
            let bytes = favicon::bytes_for_url(dir, url);
            favicon::set_icon_image(&icon_button, bytes.as_deref());
            let mut iv = View::from(&icon_button);
            row.add_child_view(Some(&mut iv));
        }
    }
    button.set_background_color(ui_theme::colors().bg);
    let mut bv = View::from(button);
    row.add_child_view(Some(&mut bv));
    layout.set_flex_for_view(Some(&mut bv), 1);
    let row_view = View::from(&row);
    push_dialog_hover(
        true,
        &row_view,
        &row,
        ui_theme::colors().bg,
        ui_theme::colors().row_hover,
        ui_theme::colors().row_hover,
    );
    Some(row)
}

/// 36px list row that hosts a text label plus several action buttons (history / downloads).
/// The row itself gets the `#F5F6F8` hover; buttons are added directly as children and
/// registered with `row_action_button` / `row_danger_button`.
pub(crate) fn action_row() -> Option<(Panel, BoxLayout)> {
    let row = panel_create(None)?;
    row.set_background_color(ui_theme::colors().bg);
    let layout = row.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 8,
        inside_border_insets: Insets { top: 2, left: 10, bottom: 2, right: 10 },
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let row_view = View::from(&row);
    push_dialog_hover(
        true,
        &row_view,
        &row,
        ui_theme::colors().bg,
        ui_theme::colors().row_hover,
        ui_theme::colors().row_hover,
    );
    Some((row, layout))
}

fn config_row_action(
    button: &LabelButton,
    row: &Panel,
    text: u32,
    normal: u32,
    hover: u32,
    pressed: u32,
) {
    button.set_font_list(Some(&CefString::from(UI_FONT)));
    set_label_colors(button, text, text, text);
    button.set_background_color(normal);
    let row_view = View::from(row);
    DIALOG_ROW_ACTIONS.with(|cell| {
        cell.borrow_mut().push(RowActionHover {
            view: View::from(button),
            row: row_view,
            normal,
            hover,
            pressed,
            painted: normal,
        });
    });
}

/// Action button inside an `action_row`: 13px `#1F1F1F`, hover `#F1F3F4`, pressed `#E4E6E8`.
pub(crate) fn row_action_button(button: &LabelButton, row: &Panel) {
    config_row_action(
        button,
        row,
        ui_theme::colors().text_active,
        ui_theme::colors().bg,
        ui_theme::colors().hover_neutral,
        ui_theme::colors().pressed_neutral,
    );
}

/// Destructive action inside an `action_row`: `#C42B1C`, hover `#FCE8E6`.
pub(crate) fn row_danger_button(button: &LabelButton, row: &Panel) {
    config_row_action(
        button,
        row,
        ui_theme::colors().danger,
        ui_theme::colors().bg,
        ui_theme::colors().danger_hover,
        ui_theme::colors().danger_hover,
    );
}

/// 13px `#80868B` centred empty-state hint, 48px tall for breathing room.
pub(crate) fn empty_hint(text: &str, width: i32) -> Option<LabelButton> {
    let mut d = RmbKitText::new(width, 48);
    let b = label_button_create(Some(&mut d), Some(&CefString::from(text)))?;
    b.set_background_color(ui_theme::colors().bg);
    b.set_font_list(Some(&CefString::from(UI_FONT)));
    set_label_colors(
        &b,
        ui_theme::colors().text_muted,
        ui_theme::colors().text_muted,
        ui_theme::colors().text_muted,
    );
    b.set_horizontal_alignment(HorizontalAlignment::CENTER);
    Some(b)
}

/// Form row on a card: 13px label button (its theme background is painted with the card
/// surface so it does not show as a white block) + flexed field.
pub(crate) fn form_row(label: &str, field: &Textfield, surface: u32) -> Option<Panel> {
    let mut d = RmbKitText::new(78, 28);
    let lbl = label_button_create(Some(&mut d), Some(&CefString::from(label)))?;
    lbl.set_font_list(Some(&CefString::from(UI_FONT)));
    set_label_colors(
        &lbl,
        ui_theme::colors().text_active,
        ui_theme::colors().text_active,
        ui_theme::colors().text_active,
    );
    lbl.set_horizontal_alignment(HorizontalAlignment::LEFT);
    let row = panel_create(None)?;
    let layout = row.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: 8,
        inside_border_insets: Insets { top: 0, left: 0, bottom: 0, right: 0 },
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    let lv = View::from(&lbl);
    let mut lv_add = View::from(&lbl);
    row.add_child_view(Some(&mut lv_add));
    keep_surface(&lv, surface);
    let mut fv = View::from(field);
    row.add_child_view(Some(&mut fv));
    layout.set_flex_for_view(Some(&mut fv), 1);
    let row_view = View::from(&row);
    keep_surface(&row_view, surface);
    Some(row)
}
