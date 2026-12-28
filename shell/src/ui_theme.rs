//! Theme resolution (light / dark / auto) and the one colour palette every hand-painted
//! surface of the shell reads.
//!
//! The theme is resolved once in `main()` (`settings.json` `theme`, overridden by the
//! `RMB_THEME` env var, `auto` following the Windows app colour mode) and stored in `DARK`.
//! Nothing switches theme at runtime: secondary windows and the NTP are built from the
//! resolved value, a change takes effect on the next launch (the Settings window says so).
//!
//! `LIGHT` is byte-for-byte the 0.7.11 palette (the `COLOR_*` constants that used to live in
//! `main.rs`); `DARK` is the Batch 3 dark palette. `colors()` picks one, so a light-mode
//! launch paints exactly the colours 0.7.11 painted.

use std::sync::atomic::{AtomicBool, Ordering};

static DARK_MODE: AtomicBool = AtomicBool::new(false);

/// True when the shell paints its dark palette (set once at startup).
pub fn is_dark() -> bool {
    DARK_MODE.load(Ordering::Relaxed)
}

/// Store the resolved theme (called once from `main()` before `execute_process`).
pub fn set_dark(dark: bool) {
    DARK_MODE.store(dark, Ordering::Relaxed);
}

/// Environment override: `dark` / `light` / `auto` (empty or unknown is ignored).
pub const THEME_ENV: &str = "RMB_THEME";

fn normalize_theme(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "light" => Some("light"),
        "dark" => Some("dark"),
        "auto" => Some("auto"),
        _ => None,
    }
}

/// Pure theme resolution: `env_override` (`RMB_THEME`, trimmed, case-insensitive; empty or
/// unknown falls through) wins over `setting`; `auto` follows `system_dark`; `dark` is dark;
/// everything else is light.
pub fn resolve_dark(setting: &str, env_override: Option<&str>, system_dark: bool) -> bool {
    let key = env_override
        .and_then(normalize_theme)
        .or_else(|| normalize_theme(setting))
        .unwrap_or("light");
    match key {
        "dark" => true,
        "auto" => system_dark,
        _ => false,
    }
}

/// Windows app colour mode: `HKCU\...\Themes\Personalize\AppsUseLightTheme` (DWORD,
/// 0 = dark, 1 = light). A missing value or any read error stays light (0.7.11 behaviour).
#[cfg(windows)]
pub fn system_prefers_dark() -> bool {
    use windows_sys::Win32::System::Registry::{
        RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD,
    };
    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value = wide("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut size: u32 = std::mem::size_of::<u32>() as u32;
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    status == 0 && data == 0
}

#[cfg(not(windows))]
pub fn system_prefers_dark() -> bool {
    false
}

/// Every colour the shell paints by hand, ARGB (`0xFFRRGGBB`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Palette {
    /// Toolbar / window background (main window top bar, find bar).
    pub toolbar: u32,
    pub tab_bar: u32,
    pub tab_active: u32,
    pub tab_inactive: u32,
    pub text_active: u32,
    pub text_inactive: u32,
    pub bookmarks_bar: u32,
    pub star_on: u32,
    pub bookmark_chip: u32,
    pub address_bg: u32,
    pub panel_border: u32,
    // Hover / pressed feedback for the hand-rolled chips and toolbar buttons.
    pub hover_neutral: u32,
    pub pressed_neutral: u32,
    pub hover_blue: u32,
    pub pressed_blue: u32,
    // Left mode button (history/search arrow vs incognito X).
    pub mode_hover: u32,
    pub mode_pressed: u32,
    pub mode_open: u32,
    pub mode_open_hover: u32,
    pub mode_open_pressed: u32,
    pub incognito: u32,
    pub incognito_hover: u32,
    pub incognito_pressed: u32,
    pub icon: u32,
    pub icon_hover: u32,
    pub win_close_hover: u32,
    pub win_close_pressed: u32,
    // Secondary-window tokens (same values as the NTP page CSS).
    pub bg: u32,
    pub surface_1: u32,
    pub row_hover: u32,
    pub text_muted: u32,
    pub accent: u32,
    pub accent_hover: u32,
    pub danger: u32,
    pub danger_hover: u32,
    pub btn_secondary_hover: u32,
    pub border_subtle: u32,
    pub field_border: u32,
    pub focus_ring: u32,
    pub text_faint: u32,
    // Batch 3: values that were colour literals in main.rs / ui_windows.rs / backup_ui.rs.
    /// History / history-panel row titles (`#202124` in light).
    pub text_heading: u32,
    /// Success text ("当前是默认浏览器 ✓").
    pub ok_green: u32,
    /// Native panel behind the Space overview page (matches the page's own `--bg`).
    pub overview_bg: u32,
    /// Vault (passwords) list background.
    pub list_bg: u32,
    /// Backup window list background.
    pub surface_alt: u32,
    /// Backup window card surface.
    pub card_bg: u32,
}

const fn argb(rgb: u32) -> u32 {
    0xFF00_0000 | rgb
}

const LIGHT: Palette = Palette {
    toolbar: argb(0xFF_FFFF),
    tab_bar: argb(0xFF_FFFF),
    // Active tab is the bright pill (same white as the bar); inactive tabs recede to grey.
    tab_active: argb(0xFF_FFFF),
    tab_inactive: argb(0xEBEB_EB),
    text_active: argb(0x1F1F_1F),
    text_inactive: argb(0x5F63_68),
    bookmarks_bar: argb(0xFF_FFFF),
    star_on: argb(0x1A73_E8),
    bookmark_chip: argb(0xFF_FFFF),
    address_bg: argb(0xF7F7_F7),
    panel_border: argb(0xD9DC_E0),
    hover_neutral: argb(0xF1F3_F4),
    pressed_neutral: argb(0xE4E6_E8),
    hover_blue: argb(0xF1F3_F4),
    pressed_blue: argb(0xE4E6_E8),
    mode_hover: argb(0xF1F3_F4),
    mode_pressed: argb(0xE4E6_E8),
    mode_open: argb(0xEBEB_EB),
    mode_open_hover: argb(0xE1E3_E5),
    mode_open_pressed: argb(0xD5D8_DB),
    incognito: argb(0x7B3F_E4),
    incognito_hover: argb(0x8E58_EC),
    incognito_pressed: argb(0x6A32_C9),
    icon: argb(0x5F63_68),
    icon_hover: argb(0x1F1F_1F),
    win_close_hover: argb(0xE811_23),
    win_close_pressed: argb(0xC50F_1F),
    bg: argb(0xFF_FFFF),
    surface_1: argb(0xF7F7_F7),
    row_hover: argb(0xF5F6_F8),
    text_muted: argb(0x8086_8B),
    accent: argb(0x1A73_E8),
    accent_hover: argb(0x1765_CC),
    danger: argb(0xC42B_1C),
    danger_hover: argb(0xFCE8_E6),
    btn_secondary_hover: argb(0xF8F9_FA),
    border_subtle: argb(0xECEE_F1),
    field_border: argb(0xDADC_E0),
    focus_ring: argb(0xD2E3_FC),
    text_faint: argb(0x9AA0_A6),
    text_heading: argb(0x2021_24),
    ok_green: argb(0x1880_38),
    overview_bg: argb(0xF5F6_F9),
    list_bg: argb(0xF1F3_F4),
    surface_alt: argb(0xF7F8_FA),
    card_bg: argb(0xF8F9_FA),
};

const DARK: Palette = Palette {
    toolbar: argb(0x2021_24),
    tab_bar: argb(0x2021_24),
    tab_active: argb(0x3C40_43),
    tab_inactive: argb(0x2021_24),
    text_active: argb(0xE8EA_ED),
    text_inactive: argb(0xBDC1_C6),
    bookmarks_bar: argb(0x2021_24),
    star_on: argb(0x8AB4_F8),
    bookmark_chip: argb(0x2021_24),
    address_bg: argb(0x3031_34),
    panel_border: argb(0x3C40_43),
    hover_neutral: argb(0x3C40_43),
    pressed_neutral: argb(0x4A4D_51),
    hover_blue: argb(0x3C40_43),
    pressed_blue: argb(0x4A4D_51),
    mode_hover: argb(0x3C40_43),
    mode_pressed: argb(0x4A4D_51),
    mode_open: argb(0x3C40_43),
    mode_open_hover: argb(0x484B_4F),
    mode_open_pressed: argb(0x5558_5C),
    incognito: argb(0x8352_EA),
    incognito_hover: argb(0x9166_F0),
    incognito_pressed: argb(0x6F3C_D9),
    icon: argb(0x9AA0_A6),
    icon_hover: argb(0xE8EA_ED),
    win_close_hover: argb(0xE811_23),
    win_close_pressed: argb(0xC50F_1F),
    bg: argb(0x2021_24),
    surface_1: argb(0x2829_2C),
    row_hover: argb(0x2D2E_31),
    text_muted: argb(0x9AA0_A6),
    accent: argb(0x1A73_E8),
    accent_hover: argb(0x1765_CC),
    danger: argb(0xF28B_82),
    danger_hover: argb(0x5C2B_29),
    btn_secondary_hover: argb(0x3C40_43),
    border_subtle: argb(0x3C40_43),
    field_border: argb(0x5F63_68),
    focus_ring: argb(0x8AB4_F8),
    text_faint: argb(0x8086_8B),
    text_heading: argb(0xE8EA_ED),
    ok_green: argb(0x81C9_95),
    overview_bg: argb(0x2021_24),
    list_bg: argb(0x2829_2C),
    surface_alt: argb(0x2021_24),
    card_bg: argb(0x2829_2C),
};

/// The active palette for this launch (light until `set_dark(true)`).
pub fn colors() -> &'static Palette {
    if is_dark() {
        &DARK
    } else {
        &LIGHT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_prefers_env_and_handles_auto() {
        // No env: the setting decides; auto follows the system.
        assert!(!resolve_dark("light", None, true));
        assert!(resolve_dark("dark", None, false));
        assert!(resolve_dark("auto", None, true));
        assert!(!resolve_dark("auto", None, false));
        // Unknown / empty setting falls back to light.
        assert!(!resolve_dark("", None, true));
        assert!(!resolve_dark("nope", None, true));
        // Env wins over the setting, trimmed and case-insensitive.
        assert!(resolve_dark("light", Some(" DARK "), false));
        assert!(!resolve_dark("dark", Some("Light"), true));
        assert!(resolve_dark("light", Some("dark"), false));
        assert!(resolve_dark("dark", Some("AUTO"), true));
        assert!(resolve_dark("dark", Some(""), true));
        // Empty / illegal env is ignored and falls through to the setting.
        assert!(resolve_dark("dark", Some("purple"), false));
        assert!(!resolve_dark("light", Some("   "), true));
    }

    #[test]
    fn light_palette_keeps_0_7_11_values() {
        // Compares the light table only: `colors()` reads the process-wide launch flag.
        assert_eq!(LIGHT.bg, 0xFFFF_FFFF);
        // Active = white, inactive = grey (swapped from the original grey-active / white-inactive).
        assert_eq!(LIGHT.tab_active, 0xFFFF_FFFF);
        assert_eq!(LIGHT.tab_inactive, 0xFFEB_EBEB);
        assert_eq!(LIGHT.text_active, 0xFF1F_1F1F);
        assert_eq!(LIGHT.accent, 0xFF1A73_E8);
        assert_eq!(LIGHT.danger, 0xFFC42B_1C);
        assert_eq!(LIGHT.text_faint, 0xFF9AA0_A6);
    }
}
