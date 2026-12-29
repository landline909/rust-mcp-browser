//! User settings for the RMB Shell (`<profile>/settings.json`).
//!
//! Every field has a default so older or hand-edited files still load. Keep the defaults
//! equal to 0.5.x behaviour: Bing search, new tab page on start, system Downloads folder,
//! bookmarks bar shown when there are bookmarks, save-password prompt on.

use serde::{Deserialize, Serialize};
use std::path::Path;

pub const ENGINES: [(&str, &str, &str); 5] = [
    ("bing", "Bing", "https://www.bing.com/search?q="),
    ("baidu", "百度", "https://www.baidu.com/s?wd="),
    ("google", "Google", "https://www.google.com/search?q="),
    ("sogou", "搜狗", "https://www.sogou.com/web?query="),
    ("duckduckgo", "DuckDuckGo", "https://duckduckgo.com/?q="),
];

pub const STARTUP_MODES: [(&str, &str); 3] = [
    ("newtab", "打开新标签页"),
    ("restore", "继续上次的标签页"),
    ("homepage", "打开主页"),
];

/// Appearance choices (Settings → 外观). `auto` follows the Windows app colour mode.
pub const THEMES: [(&str, &str); 3] = [("light", "浅色"), ("dark", "深色"), ("auto", "跟随系统")];

fn default_engine() -> String {
    "bing".to_string()
}
fn default_startup() -> String {
    "newtab".to_string()
}
fn default_theme() -> String {
    "light".to_string()
}
fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_engine")]
    pub search_engine: String,
    #[serde(default = "default_startup")]
    pub startup: String,
    #[serde(default)]
    pub homepage: String,
    /// Empty = system Downloads folder.
    #[serde(default)]
    pub download_dir: String,
    #[serde(default = "default_true")]
    pub bookmarks_bar: bool,
    #[serde(default = "default_true")]
    pub save_passwords: bool,
    /// "light" (default) / "dark" / "auto"; unknown values normalise to "light" on load.
    #[serde(default = "default_theme")]
    pub theme: String,
    /// 0.7.39: allow `/control/space?op=use` to pop the Agent task window out (toolbar toggle
    /// between the bookmarks-bar button and the Space button). `true` = op=use shows/focuses
    /// the Agent window; `false` = silent, op=use never shows it and tasks stay in their Space.
    #[serde(default = "default_true")]
    pub agent_popout: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            search_engine: default_engine(),
            startup: default_startup(),
            homepage: String::new(),
            download_dir: String::new(),
            bookmarks_bar: true,
            save_passwords: true,
            theme: default_theme(),
            agent_popout: true,
        }
    }
}

pub fn settings_path(dir: &Path) -> std::path::PathBuf {
    dir.join("settings.json")
}

pub fn load(dir: &Path) -> Settings {
    let mut s: Settings = std::fs::read_to_string(settings_path(dir))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default();
    if engine_by_key(&s.search_engine).is_none() {
        s.search_engine = default_engine();
    }
    if !STARTUP_MODES.iter().any(|(k, _)| *k == s.startup) {
        s.startup = default_startup();
    }
    if !THEMES.iter().any(|(k, _)| *k == s.theme) {
        s.theme = default_theme();
    }
    s
}

pub fn save(dir: &Path, s: &Settings) -> bool {
    let Ok(json) = serde_json::to_string_pretty(s) else {
        return false;
    };
    let _ = std::fs::create_dir_all(dir);
    std::fs::write(settings_path(dir), json).is_ok()
}

pub fn engine_by_key(key: &str) -> Option<(&'static str, &'static str, &'static str)> {
    ENGINES.iter().find(|(k, _, _)| *k == key).copied()
}

pub fn engine_label(key: &str) -> &'static str {
    engine_by_key(key).map(|(_, n, _)| n).unwrap_or("Bing")
}

pub fn startup_label(key: &str) -> &'static str {
    STARTUP_MODES
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, n)| *n)
        .unwrap_or("打开新标签页")
}

pub fn encode_query(s: &str) -> String {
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

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decode `%XX` escapes (used for the URL passed to the single-instance control endpoint).
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Search URL for `query` using the chosen engine (unknown keys fall back to Bing).
pub fn search_url(engine: &str, query: &str) -> String {
    let prefix = engine_by_key(engine)
        .map(|(_, _, p)| p)
        .unwrap_or(ENGINES[0].2);
    format!("{prefix}{}", encode_query(query))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_unknown_values() {
        let s = Settings::default();
        assert_eq!(s.search_engine, "bing");
        assert_eq!(s.startup, "newtab");
        assert!(s.bookmarks_bar);
        assert!(s.save_passwords);
        assert!(s.agent_popout);
        assert_eq!(s.theme, "light");
        let tmp = std::env::temp_dir().join(format!("rmb-settings-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&tmp);
        std::fs::write(tmp.join("settings.json"), r#"{"search_engine":"nope","startup":"weird","extra":1}"#).unwrap();
        let loaded = load(&tmp);
        assert_eq!(loaded.search_engine, "bing");
        assert_eq!(loaded.startup, "newtab");
        assert_eq!(loaded.theme, "light");
        let mut changed = loaded.clone();
        changed.search_engine = "baidu".into();
        changed.download_dir = "D:/dl".into();
        changed.bookmarks_bar = false;
        changed.theme = "dark".into();
        assert!(save(&tmp, &changed));
        assert_eq!(load(&tmp), changed);
        // An unknown appearance in a hand-edited file falls back to light; `auto` survives.
        std::fs::write(tmp.join("settings.json"), r#"{"theme":"neon"}"#).unwrap();
        assert_eq!(load(&tmp).theme, "light");
        std::fs::write(tmp.join("settings.json"), r#"{"theme":"auto"}"#).unwrap();
        assert_eq!(load(&tmp).theme, "auto");
        std::fs::write(tmp.join("settings.json"), r#"{"theme":"dark"}"#).unwrap();
        assert_eq!(load(&tmp).theme, "dark");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn search_urls_follow_engine_choice() {
        assert_eq!(
            search_url("bing", "hello world"),
            "https://www.bing.com/search?q=hello%20world"
        );
        assert_eq!(
            search_url("baidu", "天气 北京"),
            format!("https://www.baidu.com/s?wd={}", encode_query("天气 北京"))
        );
        assert!(search_url("unknown", "x").starts_with("https://www.bing.com/search?q=x"));
    }
}
