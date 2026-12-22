//! Bookmark storage for rmb-shell.
//!
//! Bookmarks are an ordered list persisted as JSON at `<profile>/bookmarks.json` and shared by
//! every Space. Two kinds of entries live in the list:
//!
//! * local bookmarks added with the star / Ctrl+D or removed with `×`: `folder = None`;
//! * entries synced from Microsoft Edge's favourites (`Bookmarks` file): `folder = Some(path)`
//!   where `path` is the folder path inside Edge, segments joined by `/` (e.g. `360收藏夹/易分钱`).
//!   An entry sitting directly on Edge's favourites bar has `folder = Some("")`.
//!
//! `sync_from_edge` replaces every `folder = Some(_)` entry with the current contents of Edge's
//! favourites bar, leaving local (`None`) bookmarks untouched.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
    /// `None` = added locally in rmb-shell; `Some(path)` = synced from Edge (see module docs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
}

impl Bookmark {
    /// True for bookmarks added locally in rmb-shell (shown as removable chips).
    pub fn is_local(&self) -> bool {
        self.folder.is_none()
    }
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

/// Position of a locally added bookmark (star / Ctrl+D) with this URL.
pub fn local_position(list: &[Bookmark], url: &str) -> Option<usize> {
    let target = normalize(url);
    list.iter()
        .position(|b| b.is_local() && normalize(&b.url) == target)
}

/// Toggle a *local* bookmark for the URL: add it if absent, remove it if present. Edge-synced
/// entries are never touched (they are managed by `sync_from_edge`). Returns `true` when a local
/// bookmark for the URL exists afterwards.
pub fn toggle(list: &mut Vec<Bookmark>, title: &str, url: &str) -> bool {
    if let Some(i) = local_position(list, url) {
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
            folder: None,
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

// ---------------------------------------------------------------- Edge favourites sync

/// `%LOCALAPPDATA%\Microsoft\Edge\User Data\Default\Bookmarks` on Windows.
pub fn edge_bookmarks_file() -> Option<PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    let p = PathBuf::from(local)
        .join("Microsoft")
        .join("Edge")
        .join("User Data")
        .join("Default")
        .join("Bookmarks");
    p.is_file().then_some(p)
}

fn edge_url_ok(url: &str) -> bool {
    let u = url.trim();
    (u.starts_with("http://")
        || u.starts_with("https://")
        || u.starts_with("ftp://")
        || u.starts_with("file://"))
        && is_bookmarkable(u)
}

fn collect_edge_children(node: &serde_json::Value, path: &str, out: &mut Vec<Bookmark>) {
    let Some(children) = node.get("children").and_then(|c| c.as_array()) else {
        return;
    };
    for child in children {
        let kind = child.get("type").and_then(|t| t.as_str()).unwrap_or("");
        let name = child
            .get("name")
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if kind == "url" {
            let Some(url) = child.get("url").and_then(|u| u.as_str()) else {
                continue;
            };
            let url = url.trim();
            if !edge_url_ok(url) {
                continue;
            }
            let title = if name.is_empty() { url.to_string() } else { name };
            out.push(Bookmark {
                title,
                url: url.to_string(),
                folder: Some(path.to_string()),
            });
        } else if kind == "folder" {
            // Skip nameless folders rather than collapsing their children into the parent.
            if name.is_empty() {
                continue;
            }
            let child_path = if path.is_empty() {
                name
            } else {
                format!("{path}/{name}")
            };
            collect_edge_children(child, &child_path, out);
        }
    }
}

/// Parse Edge's `Bookmarks` JSON and replace all Edge-synced entries in `list` with its contents.
/// Returns `None` when the JSON is unusable; otherwise the number of Edge entries now present.
pub fn sync_from_edge_json(list: &mut Vec<Bookmark>, json: &str) -> Option<usize> {
    let root: serde_json::Value = serde_json::from_str(json).ok()?;
    let roots = root.get("roots")?;
    let mut synced: Vec<Bookmark> = Vec::new();
    // Edge keeps favourites bar items in `bookmark_bar`; `other` and `synced` hold "other
    // favourites" and mobile favourites. `workspaces_v2` is not a bookmark tree.
    for key in ["bookmark_bar", "other", "synced"] {
        if let Some(node) = roots.get(key) {
            collect_edge_children(node, "", &mut synced);
        }
    }
    // Drop exact duplicates (same folder + same URL) while keeping first occurrence order.
    let mut seen: HashSet<String> = HashSet::new();
    synced.retain(|b| {
        let key = format!(
            "{}\u{1}{}",
            b.folder.as_deref().unwrap_or(""),
            normalize(&b.url)
        );
        seen.insert(key)
    });
    let count = synced.len();
    let local: Vec<Bookmark> = list.iter().filter(|b| b.is_local()).cloned().collect();
    // Edge-synced entries first (bar order), then locally added bookmarks.
    synced.extend(local);
    *list = synced;
    Some(count)
}

/// Read Edge's favourites file and merge it into `list`. `None` if Edge has no favourites file
/// (or it cannot be parsed).
pub fn sync_from_edge(list: &mut Vec<Bookmark>) -> Option<usize> {
    let path = edge_bookmarks_file()?;
    let json = std::fs::read_to_string(path).ok()?;
    sync_from_edge_json(list, &json)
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

    #[test]
    fn legacy_json_without_folder_loads() {
        let v: Vec<Bookmark> =
            serde_json::from_str(r#"[{"title":"A","url":"https://a.example/"}]"#).unwrap();
        assert_eq!(v.len(), 1);
        assert!(v[0].is_local());
    }

    #[test]
    fn toggle_only_touches_local_entries() {
        let mut list = vec![Bookmark {
            title: "Docs".into(),
            url: "https://docs.example/".into(),
            folder: Some("工作".into()),
        }];
        assert!(toggle(&mut list, "Docs", "https://docs.example/"));
        assert_eq!(list.len(), 2);
        assert!(list[0].folder.is_some());
        assert!(list[1].is_local());
        assert!(!toggle(&mut list, "Docs", "https://docs.example/"));
        assert_eq!(list.len(), 1);
        assert!(list[0].folder.is_some());
    }

    #[test]
    fn sync_replaces_edge_entries_and_keeps_local() {
        let edge = r#"{
          "roots": {
            "bookmark_bar": {
              "type": "folder", "name": "收藏夹栏",
              "children": [
                {"type": "folder", "name": "工作", "children": [
                  {"type": "url", "name": "Docs", "url": "https://docs.example/"},
                  {"type": "folder", "name": "子", "children": [
                    {"type": "url", "name": "Sub", "url": "https://sub.example/"}
                  ]}
                ]},
                {"type": "url", "name": "Top", "url": "https://top.example/"},
                {"type": "url", "name": "Bad", "url": "javascript:void(0)"}
              ]
            },
            "other": {"type": "folder", "name": "其他收藏夹", "children": []}
          }
        }"#;
        let mut list = vec![
            Bookmark { title: "old".into(), url: "https://old.example/".into(), folder: Some("旧".into()) },
            Bookmark { title: "Local".into(), url: "https://local.example/".into(), folder: None },
        ];
        let n = sync_from_edge_json(&mut list, edge).unwrap();
        assert_eq!(n, 3);
        let got: Vec<(&str, Option<&str>)> =
            list.iter().map(|b| (b.title.as_str(), b.folder.as_deref())).collect();
        assert_eq!(
            got,
            vec![
                ("Docs", Some("工作")),
                ("Sub", Some("工作/子")),
                ("Top", Some("")),
                ("Local", None),
            ]
        );
        // Syncing again with the same data is stable.
        let before = list.clone();
        assert_eq!(sync_from_edge_json(&mut list, edge), Some(3));
        assert_eq!(list, before);
    }
}
