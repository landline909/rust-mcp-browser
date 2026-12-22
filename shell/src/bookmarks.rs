//! Bookmark storage for rmb-shell.
//!
//! Bookmarks are a simple ordered list persisted as JSON at `<profile>/bookmarks.json`
//! and shared by every Space.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
}

fn file(profile_dir: &Path) -> PathBuf {
    profile_dir.join("bookmarks.json")
}

/// URLs that make no sense as bookmarks (blank tabs, internal pages).
pub fn is_bookmarkable(url: &str) -> bool {
    let u = url.trim();
    !u.is_empty() && u != "about:blank" && !u.starts_with("chrome://") && !u.starts_with("devtools://")
}

fn normalize(url: &str) -> &str {
    url.trim().trim_end_matches('/')
}

pub fn load(profile_dir: &Path) -> Vec<Bookmark> {
    std::fs::read_to_string(file(profile_dir))
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<Bookmark>>(&s).ok())
        .unwrap_or_default()
}

pub fn save(profile_dir: &Path, list: &[Bookmark]) {
    let _ = std::fs::create_dir_all(profile_dir);
    if let Ok(json) = serde_json::to_string_pretty(list) {
        let _ = std::fs::write(file(profile_dir), json);
    }
}

pub fn position(list: &[Bookmark], url: &str) -> Option<usize> {
    let target = normalize(url);
    list.iter().position(|b| normalize(&b.url) == target)
}

pub fn contains(list: &[Bookmark], url: &str) -> bool {
    position(list, url).is_some()
}

/// Add the URL if absent, remove it if present. Returns `true` when the URL is bookmarked
/// afterwards.
pub fn toggle(list: &mut Vec<Bookmark>, title: &str, url: &str) -> bool {
    if let Some(i) = position(list, url) {
        list.remove(i);
        false
    } else {
        let title = if title.trim().is_empty() {
            url.to_string()
        } else {
            title.trim().to_string()
        };
        list.push(Bookmark {
            title,
            url: url.trim().to_string(),
        });
        true
    }
}

pub fn remove(list: &mut Vec<Bookmark>, url: &str) -> bool {
    if let Some(i) = position(list, url) {
        list.remove(i);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toggle_and_persist() {
        let mut list = Vec::new();
        assert!(toggle(&mut list, "Example", "https://example.com/"));
        assert!(contains(&list, "https://example.com"));
        let mut again = list.clone();
        assert!(!toggle(&mut again, "Example", "https://example.com"));
        assert!(again.is_empty());
        assert!(remove(&mut list, "https://example.com/"));
        assert!(!is_bookmarkable("about:blank"));
        assert!(is_bookmarkable("https://example.com"));
    }
}
