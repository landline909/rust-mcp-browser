//! Last-session tabs (`<profile>/session.json`) for "继续上次的标签页".
//!
//! Written whenever a tab is opened / closed / navigated (small JSON), read once at startup
//! when the startup setting is "restore".

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub url: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Space {
    pub id: u64,
    #[serde(default)]
    pub tabs: Vec<Tab>,
    #[serde(default)]
    pub active: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Session {
    #[serde(default)]
    pub active_space: u64,
    #[serde(default)]
    pub spaces: Vec<Space>,
}

fn path(dir: &Path) -> std::path::PathBuf {
    dir.join("session.json")
}

pub fn load(dir: &Path) -> Option<Session> {
    let text = std::fs::read_to_string(path(dir)).ok()?;
    let s: Session = serde_json::from_str(&text).ok()?;
    if s.spaces.iter().all(|sp| sp.tabs.is_empty()) {
        return None;
    }
    Some(s)
}

pub fn save(dir: &Path, s: &Session) {
    if let Ok(json) = serde_json::to_string(s) {
        let tmp = dir.join("session.json.tmp");
        if std::fs::write(&tmp, json).is_ok() {
            let _ = std::fs::rename(&tmp, path(dir));
        }
    }
}

/// Drop non-web URLs (about:blank, chrome://, …) that are not worth restoring.
pub fn restorable(url: &str) -> bool {
    let u = url.trim();
    (u.starts_with("http://")
        || u.starts_with("https://")
        || u.starts_with("file://")
        || u == "rmb://newtab/")
        && u.len() > 8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_empty() {
        let dir = std::env::temp_dir().join(format!("rmb-session-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        assert!(load(&dir).is_none());
        let s = Session {
            active_space: 2,
            spaces: vec![Space {
                id: 2,
                tabs: vec![Tab { url: "https://a.com/".into(), title: "A".into() }],
                active: 0,
            }],
        };
        save(&dir, &s);
        assert_eq!(load(&dir).unwrap(), s);
        save(&dir, &Session::default());
        assert!(load(&dir).is_none());
        assert!(restorable("https://a.com/x"));
        assert!(!restorable("about:blank"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
