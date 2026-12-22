//! Browsing history + recently-closed tabs for the RMB Shell.
//!
//! Persisted as JSON in `<profile>/history.json`. Incognito tabs are never recorded here.

use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const MAX_HISTORY: usize = 800;
const MAX_CLOSED: usize = 30;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Visit {
    pub url: String,
    #[serde(default)]
    pub title: String,
    pub time: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Store {
    #[serde(default)]
    pub history: Vec<Visit>,
    #[serde(default)]
    pub closed: Vec<Visit>,
}

pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn store_path(profile_dir: &Path) -> std::path::PathBuf {
    profile_dir.join("history.json")
}

pub fn load(profile_dir: &Path) -> Store {
    std::fs::read_to_string(store_path(profile_dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(profile_dir: &Path, store: &Store) {
    if let Ok(json) = serde_json::to_string(store) {
        let _ = std::fs::write(store_path(profile_dir), json);
    }
}

/// Only real web pages are recorded (about:blank, chrome://, file:// are skipped).
pub fn is_recordable(url: &str) -> bool {
    let u = url.trim();
    (u.starts_with("http://") || u.starts_with("https://")) && u.len() > 8
}

pub fn domain_of(url: &str) -> String {
    let s = url.trim();
    let Some((_, rest)) = s.split_once("://") else {
        return s.to_string();
    };
    let host = rest
        .split(|c| c == '/' || c == '?' || c == '#')
        .next()
        .unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    let host = host.split(':').next().unwrap_or(host);
    let host = host.strip_prefix("www.").unwrap_or(host);
    if host.is_empty() {
        s.to_string()
    } else {
        host.to_string()
    }
}

/// Record a visit: if the newest entry is the same URL just bump its time, otherwise move it
/// (or insert it) to the front.
pub fn record_visit(store: &mut Store, url: &str, title: &str) {
    if !is_recordable(url) {
        return;
    }
    let now = now_secs();
    let t = title.trim();
    if let Some(first) = store.history.first_mut() {
        if first.url == url {
            first.time = now;
            if !t.is_empty() && t != url {
                first.title = t.to_string();
            }
            return;
        }
    }
    store.history.retain(|v| v.url != url);
    store.history.insert(
        0,
        Visit {
            url: url.to_string(),
            title: if t == url { String::new() } else { t.to_string() },
            time: now,
        },
    );
    store.history.truncate(MAX_HISTORY);
}

pub fn update_title(store: &mut Store, url: &str, title: &str) {
    let t = title.trim();
    if t.is_empty() || t == url {
        return;
    }
    for v in store.history.iter_mut().take(16) {
        if v.url == url {
            v.title = t.to_string();
        }
    }
}

pub fn push_closed(store: &mut Store, url: &str, title: &str) {
    if !is_recordable(url) {
        return;
    }
    let t = title.trim();
    store.closed.retain(|v| v.url != url);
    store.closed.insert(
        0,
        Visit {
            url: url.to_string(),
            title: if t == url { String::new() } else { t.to_string() },
            time: now_secs(),
        },
    );
    store.closed.truncate(MAX_CLOSED);
}

pub fn take_closed(store: &mut Store, url: &str) -> Option<Visit> {
    let idx = store.closed.iter().position(|v| v.url == url)?;
    Some(store.closed.remove(idx))
}

/// Relative Chinese timestamp: 刚刚 / N 分钟前 / N 小时前 / N 天前 / N 个月前.
pub fn time_ago(time: u64, now: u64) -> String {
    let d = now.saturating_sub(time);
    if d < 60 {
        "刚刚".to_string()
    } else if d < 3600 {
        format!("{} 分钟前", d / 60)
    } else if d < 86400 {
        format!("{} 小时前", d / 3600)
    } else if d < 86400 * 30 {
        format!("{} 天前", d / 86400)
    } else if d < 86400 * 365 {
        format!("{} 个月前", d / (86400 * 30))
    } else {
        format!("{} 年前", d / (86400 * 365))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_of_extracts_host() {
        assert_eq!(domain_of("https://www.example.com/a/b?x=1"), "example.com");
        assert_eq!(domain_of("http://gkl.supay.tech:8080/app/"), "gkl.supay.tech");
        assert_eq!(domain_of("about:blank"), "about:blank");
    }

    #[test]
    fn record_visit_moves_duplicate_to_front() {
        let mut s = Store::default();
        record_visit(&mut s, "https://a.com/", "A");
        record_visit(&mut s, "https://b.com/", "B");
        record_visit(&mut s, "https://a.com/", "A2");
        assert_eq!(s.history.len(), 2);
        assert_eq!(s.history[0].url, "https://a.com/");
        assert_eq!(s.history[0].title, "A2");
        record_visit(&mut s, "about:blank", "x");
        record_visit(&mut s, "chrome://settings", "x");
        assert_eq!(s.history.len(), 2);
    }

    #[test]
    fn record_visit_bumps_newest_without_duplicating() {
        let mut s = Store::default();
        record_visit(&mut s, "https://a.com/", "A");
        record_visit(&mut s, "https://b.com/", "B");
        record_visit(&mut s, "https://b.com/", "B");
        assert_eq!(s.history.len(), 2);
        assert_eq!(s.history[0].url, "https://b.com/");
        update_title(&mut s, "https://b.com/", "Bee");
        assert_eq!(s.history[0].title, "Bee");
    }

    #[test]
    fn closed_tabs_stack_and_can_be_taken() {
        let mut s = Store::default();
        push_closed(&mut s, "https://a.com/", "A");
        push_closed(&mut s, "https://b.com/", "B");
        push_closed(&mut s, "https://a.com/", "A");
        assert_eq!(s.closed.len(), 2);
        assert_eq!(s.closed[0].url, "https://a.com/");
        let v = take_closed(&mut s, "https://a.com/").unwrap();
        assert_eq!(v.title, "A");
        assert_eq!(s.closed.len(), 1);
        assert!(take_closed(&mut s, "https://a.com/").is_none());
    }

    #[test]
    fn time_ago_buckets() {
        let now = 1_000_000u64;
        assert_eq!(time_ago(now - 10, now), "刚刚");
        assert_eq!(time_ago(now - 180, now), "3 分钟前");
        assert_eq!(time_ago(now - 7200, now), "2 小时前");
        assert_eq!(time_ago(now - 86400 * 3, now), "3 天前");
    }
}
