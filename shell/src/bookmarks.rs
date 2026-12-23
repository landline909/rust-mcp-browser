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
//! Users can edit everything from the bookmark manager (new / rename / move / delete). Entries
//! they created in a folder or modified carry `edited = true`; `sync_from_edge` keeps those and
//! replaces only the untouched synced entries. Deleted synced entries are remembered as
//! tombstones in `<profile>/bookmarks-meta.json` so they do not come back on the next sync.
//! The same meta file stores folders the user created (so empty folders survive restarts).

use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Bookmark {
    pub title: String,
    pub url: String,
    /// `None` = added locally in rmb-shell; `Some(path)` = synced from Edge (see module docs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    /// User-created / user-modified entry: kept as-is when Edge favourites are re-synced.
    #[serde(default, skip_serializing_if = "is_false")]
    pub edited: bool,
}

impl Bookmark {
    /// True for bookmarks added locally in rmb-shell at the bar root (shown as removable chips).
    pub fn is_local(&self) -> bool {
        self.folder.is_none()
    }
}

/// Extra persisted state beside the bookmark list: user folders and deletion tombstones.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Meta {
    /// Folders created / renamed by the user (may be empty, e.g. right after "新建文件夹").
    #[serde(default)]
    pub folders: Vec<String>,
    /// Keys (`folder\u{1}url`) of deleted synced entries that sync must not resurrect.
    #[serde(default)]
    pub deleted: Vec<String>,
}

fn file(profile_dir: &Path) -> PathBuf {
    profile_dir.join("bookmarks.json")
}

fn meta_file(profile_dir: &Path) -> PathBuf {
    profile_dir.join("bookmarks-meta.json")
}

/// URLs that make no sense as bookmarks (blank tabs, internal pages).
pub fn is_bookmarkable(url: &str) -> bool {
    let u = url.trim();
    !u.is_empty() && u != "about:blank" && !u.starts_with("chrome://") && !u.starts_with("devtools://")
}

fn normalize(url: &str) -> &str {
    url.trim().trim_end_matches('/')
}

/// `A/B/` -> `Some("A/B")`; empty -> `None` (the bar root).
pub fn clean_folder(raw: &str) -> Option<String> {
    let parts: Vec<&str> = raw
        .split('/')
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

fn norm_key(folder: Option<&str>, url: &str) -> String {
    let f = match folder {
        None => "\u{2}",
        Some(p) => p,
    };
    format!("{f}\u{1}{}", normalize(url))
}

/// Stable identity of a bookmark: folder path + normalized URL.
pub fn entry_key(b: &Bookmark) -> String {
    norm_key(b.folder.as_deref(), &b.url)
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

pub fn load_meta(profile_dir: &Path) -> Meta {
    std::fs::read_to_string(meta_file(profile_dir))
        .ok()
        .and_then(|s| serde_json::from_str::<Meta>(&s).ok())
        .unwrap_or_default()
}

pub fn save_meta(profile_dir: &Path, meta: &Meta) {
    let _ = std::fs::create_dir_all(profile_dir);
    if let Ok(json) = serde_json::to_string_pretty(meta) {
        let _ = std::fs::write(meta_file(profile_dir), json);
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

/// Position of an entry by folder (`None` = local root, `Some("")` = Edge bar root) and URL.
pub fn find(list: &[Bookmark], folder: Option<&str>, url: &str) -> Option<usize> {
    let k = norm_key(folder, url);
    list.iter().position(|b| entry_key(b) == k)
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
            edited: false,
        });
        true
    }
}

#[allow(dead_code)]
pub fn remove(list: &mut Vec<Bookmark>, url: &str) -> bool {
    if let Some(i) = position(list, url) {
        list.remove(i);
        true
    } else {
        false
    }
}

// ---------------------------------------------------------------- editing (bookmark manager)

/// Every folder path known to the manager: user-created ones plus all paths implied by
/// bookmarks (including intermediate segments). Sorted, so the list is stable.
pub fn all_folders(meta: &Meta, list: &[Bookmark]) -> Vec<String> {
    let mut set: BTreeSet<String> = BTreeSet::new();
    let mut add = |path: &str| {
        let mut acc = String::new();
        for seg in path.split('/').map(|s| s.trim()).filter(|s| !s.is_empty()) {
            if !acc.is_empty() {
                acc.push('/');
            }
            acc.push_str(seg);
            set.insert(acc.clone());
        }
    };
    for f in &meta.folders {
        add(f);
    }
    for b in list {
        if let Some(f) = b.folder.as_deref() {
            add(f);
        }
    }
    set.into_iter().collect()
}

fn valid_folder_name(name: &str) -> Result<String, String> {
    let n = name.trim();
    if n.is_empty() {
        return Err("文件夹名称不能为空".into());
    }
    if n.contains('/') {
        return Err("文件夹名称不能包含 /".into());
    }
    if n == "." || n == ".." {
        return Err("文件夹名称无效".into());
    }
    Ok(n.to_string())
}

/// Create a new bookmark in `folder` (`None` = bar root). An existing entry for the same URL in
/// the same folder is updated in place instead of duplicated. Returns its index.
pub fn add(
    list: &mut Vec<Bookmark>,
    meta: &mut Meta,
    title: &str,
    url: &str,
    folder: Option<&str>,
) -> Result<usize, String> {
    let url = url.trim();
    if !is_bookmarkable(url) {
        return Err("请输入有效的网址（http:// 或 https:// 开头）".into());
    }
    let folder = folder.and_then(clean_folder);
    let title = title.trim();
    if let Some(i) = find(list, folder.as_deref(), url) {
        if !title.is_empty() {
            list[i].title = title.to_string();
        }
        return Ok(i);
    }
    let title = if title.is_empty() {
        url.to_string()
    } else {
        title.to_string()
    };
    let key = norm_key(folder.as_deref(), url);
    meta.deleted.retain(|d| d != &key);
    list.push(Bookmark {
        edited: folder.is_some(),
        title,
        url: url.to_string(),
        folder,
    });
    Ok(list.len() - 1)
}

/// Edit the entry at `idx`: title, URL and folder (moving = changing `folder`). Marks it as
/// user-modified so Edge sync keeps the change, and tombstones the old synced key if the URL or
/// folder changed.
pub fn update(
    list: &mut Vec<Bookmark>,
    meta: &mut Meta,
    idx: usize,
    title: &str,
    url: &str,
    folder: Option<&str>,
) -> Result<(), String> {
    if idx >= list.len() {
        return Err("请先在列表中选择要编辑的书签".into());
    }
    let url = url.trim();
    if !is_bookmarkable(url) {
        return Err("网址无效：请输入 http:// 或 https:// 开头的地址".into());
    }
    let folder = folder.and_then(clean_folder);
    let new_key = norm_key(folder.as_deref(), url);
    if list
        .iter()
        .enumerate()
        .any(|(i, b)| i != idx && entry_key(b) == new_key)
    {
        return Err("目标位置已经有一个相同网址的书签".into());
    }
    let old_key = entry_key(&list[idx]);
    let old_was_synced = list[idx].folder.is_some();
    if old_was_synced && old_key != new_key && !meta.deleted.contains(&old_key) {
        meta.deleted.push(old_key);
    }
    meta.deleted.retain(|d| d != &new_key);
    let t = title.trim();
    let title = if t.is_empty() { url.to_string() } else { t.to_string() };
    let b = &mut list[idx];
    b.title = title;
    b.url = url.to_string();
    b.folder = folder;
    b.edited = b.folder.is_some();
    Ok(())
}

/// Delete the entry at `idx`; synced entries leave a tombstone so sync does not bring them back.
pub fn remove_at(list: &mut Vec<Bookmark>, meta: &mut Meta, idx: usize) -> Option<Bookmark> {
    if idx >= list.len() {
        return None;
    }
    let b = list.remove(idx);
    if b.folder.is_some() {
        let k = entry_key(&b);
        if !meta.deleted.contains(&k) {
            meta.deleted.push(k);
        }
    }
    Some(b)
}

/// Create a folder under `parent` (`None` = top level). Returns the new folder path.
pub fn add_folder(
    meta: &mut Meta,
    list: &[Bookmark],
    parent: Option<&str>,
    name: &str,
) -> Result<String, String> {
    let name = valid_folder_name(name)?;
    let path = match parent.and_then(clean_folder) {
        Some(p) => format!("{p}/{name}"),
        None => name,
    };
    if all_folders(meta, list).iter().any(|f| f == &path) {
        return Err("同名文件夹已存在".into());
    }
    meta.folders.push(path.clone());
    Ok(path)
}

/// Rename a folder (and every nested folder). Bookmarks inside follow the move and become
/// user-modified, so syncing from Edge keeps them in the renamed folder.
pub fn rename_folder(
    meta: &mut Meta,
    list: &mut Vec<Bookmark>,
    old_path: &str,
    new_name: &str,
) -> Result<String, String> {
    let Some(old_path) = clean_folder(old_path) else {
        return Err("请先选择一个文件夹".into());
    };
    let name = valid_folder_name(new_name)?;
    if !all_folders(meta, list).iter().any(|f| f == &old_path) {
        return Err("文件夹不存在（可能已被删除）".into());
    }
    let new_path = match old_path.rsplit_once('/') {
        Some((parent, _)) => format!("{parent}/{name}"),
        None => name,
    };
    if new_path == old_path {
        return Ok(new_path);
    }
    if all_folders(meta, list).iter().any(|f| f == &new_path) {
        return Err("同名文件夹已存在".into());
    }
    let prefix = format!("{old_path}/");
    let new_prefix = format!("{new_path}/");
    let remap = |f: &str| -> Option<String> {
        if f == old_path {
            Some(new_path.clone())
        } else {
            f.strip_prefix(&prefix).map(|rest| format!("{new_prefix}{rest}"))
        }
    };
    for f in meta.folders.iter_mut() {
        if let Some(n) = remap(f) {
            *f = n;
        }
    }
    for b in list.iter_mut() {
        let Some(f) = b.folder.as_deref().map(|s| s.to_string()) else {
            continue;
        };
        let Some(n) = remap(&f) else {
            continue;
        };
        let old_key = entry_key(b);
        b.folder = Some(n);
        b.edited = true;
        let new_key = entry_key(b);
        if old_key != new_key && !meta.deleted.contains(&old_key) {
            meta.deleted.push(old_key);
        }
    }
    Ok(new_path)
}

/// Delete a folder and everything inside it. Synced entries leave tombstones so a later Edge
/// sync does not recreate them. Returns the number of bookmarks removed.
pub fn remove_folder(meta: &mut Meta, list: &mut Vec<Bookmark>, path: &str) -> usize {
    let Some(path) = clean_folder(path) else {
        return 0;
    };
    let prefix = format!("{path}/");
    let in_folder = |f: &str| f == path || f.starts_with(&prefix);
    meta.folders.retain(|f| !in_folder(f));
    let mut removed = 0;
    let mut kept = Vec::with_capacity(list.len());
    for b in list.drain(..) {
        let hit = b.folder.as_deref().map(in_folder).unwrap_or(false);
        if hit {
            removed += 1;
            if b.folder.is_some() {
                let k = entry_key(&b);
                if !meta.deleted.contains(&k) {
                    meta.deleted.push(k);
                }
            }
        } else {
            kept.push(b);
        }
    }
    *list = kept;
    removed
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
                edited: false,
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

/// Parse a Chromium-style `Bookmarks` file (Edge / Chrome / 360 / Quark / Brave / …). Each
/// returned bookmark carries the folder path inside that browser (`Some("")` = bar root).
pub fn parse_chromium_bookmarks(json: &str) -> Option<Vec<Bookmark>> {
    let root: serde_json::Value = serde_json::from_str(json).ok()?;
    let roots = root.get("roots")?;
    let mut out: Vec<Bookmark> = Vec::new();
    // `bookmark_bar` is the favourites bar; `other` / `synced` hold "other favourites" and
    // mobile favourites. `workspaces_v2` is not a bookmark tree.
    for key in ["bookmark_bar", "other", "synced", "mobile"] {
        if let Some(node) = roots.get(key) {
            collect_edge_children(node, "", &mut out);
        }
    }
    Some(out)
}

/// Import another browser's `Bookmarks` JSON into `list` under a top-level folder `<label>`
/// (the browser's own folders are kept below it). URLs already present anywhere in the list are
/// skipped, as are entries the user previously deleted (tombstones). Imported entries are
/// marked `edited` so Edge's sync keeps them. Returns `(added, skipped)`.
pub fn import_from_browser(
    list: &mut Vec<Bookmark>,
    meta: &mut Meta,
    label: &str,
    json: &str,
) -> Option<(usize, usize)> {
    let parsed = parse_chromium_bookmarks(json)?;
    let label = label.trim();
    if label.is_empty() {
        return None;
    }
    let mut known: HashSet<String> = list.iter().map(|b| normalize(&b.url).to_string()).collect();
    let mut added = 0usize;
    let mut skipped = 0usize;
    for b in parsed {
        if !known.insert(normalize(&b.url).to_string()) {
            skipped += 1;
            continue;
        }
        let sub = b.folder.as_deref().unwrap_or("");
        let folder = if sub.is_empty() {
            label.to_string()
        } else {
            format!("{label}/{sub}")
        };
        let Some(folder) = clean_folder(&folder) else {
            skipped += 1;
            continue;
        };
        if meta.deleted.contains(&norm_key(Some(&folder), &b.url)) {
            skipped += 1;
            continue;
        }
        list.push(Bookmark {
            title: b.title,
            url: b.url,
            folder: Some(folder),
            edited: true,
        });
        added += 1;
    }
    Some((added, skipped))
}

/// Parse Edge's `Bookmarks` JSON and refresh the Edge-synced part of `list`:
/// untouched synced entries are replaced by Edge's current data (minus user-deleted tombstones);
/// user-modified folder entries and local bookmarks are kept untouched.
pub fn sync_from_edge_meta(list: &mut Vec<Bookmark>, meta: &mut Meta, json: &str) -> Option<usize> {
    let mut synced: Vec<Bookmark> = parse_chromium_bookmarks(json)?;
    // Drop exact duplicates (same folder + same URL) while keeping first occurrence order.
    let mut seen: HashSet<String> = HashSet::new();
    synced.retain(|b| {
        let k = entry_key(b);
        seen.insert(k)
    });
    // Respect deletions made in the manager.
    synced.retain(|b| !meta.deleted.contains(&entry_key(b)));
    let count = synced.len();
    let kept: Vec<Bookmark> = list
        .iter()
        .filter(|b| b.is_local() || (b.folder.is_some() && b.edited))
        .cloned()
        .collect();
    // Edge-synced entries first (bar order), then user-modified folder entries, then local ones.
    let mut out = synced;
    let mut keys: HashSet<String> = out.iter().map(entry_key).collect();
    for b in kept {
        if keys.insert(entry_key(&b)) {
            out.push(b);
        }
    }
    *list = out;
    Some(count)
}

/// Read Edge's favourites file and merge it into `list`. `None` if Edge has no favourites file
/// (or it cannot be parsed).
pub fn sync_from_edge(list: &mut Vec<Bookmark>, meta: &mut Meta) -> Option<usize> {
    let path = edge_bookmarks_file()?;
    let json = std::fs::read_to_string(path).ok()?;
    sync_from_edge_meta(list, meta, &json)
}

/// Meta-less variant kept for tests / callers that do not track edits.
#[allow(dead_code)]
pub fn sync_from_edge_json(list: &mut Vec<Bookmark>, json: &str) -> Option<usize> {
    let mut meta = Meta::default();
    sync_from_edge_meta(list, &mut meta, json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bm(title: &str, url: &str, folder: Option<&str>) -> Bookmark {
        Bookmark {
            title: title.into(),
            url: url.into(),
            folder: folder.map(|f| f.to_string()),
            edited: false,
        }
    }

    const EDGE: &str = r#"{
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
        assert!(!v[0].edited);
    }

    #[test]
    fn toggle_only_touches_local_entries() {
        let mut list = vec![bm("Docs", "https://docs.example/", Some("工作"))];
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
        let mut list = vec![
            bm("old", "https://old.example/", Some("旧")),
            bm("Local", "https://local.example/", None),
        ];
        let n = sync_from_edge_json(&mut list, EDGE).unwrap();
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
        assert_eq!(sync_from_edge_json(&mut list, EDGE), Some(3));
        assert_eq!(list, before);
    }

    #[test]
    fn manager_add_edit_move_and_delete() {
        let mut list = vec![bm("Docs", "https://docs.example/", Some("工作"))];
        let mut meta = Meta::default();
        // New bookmark in a folder is user-created -> survives sync.
        let i = add(&mut list, &mut meta, "Note", "https://note.example/", Some(" 我的/笔记 "))
            .unwrap();
        assert_eq!(list[i].folder.as_deref(), Some("我的/笔记"));
        assert!(list[i].edited);
        // Duplicate URL in the same folder updates instead of duplicating.
        add(&mut list, &mut meta, "Note 2", "https://note.example", Some("我的/笔记")).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[i].title, "Note 2");
        // Invalid URL rejected.
        assert!(add(&mut list, &mut meta, "x", "about:blank", None).is_err());

        // Edit: rename + change URL + move to another folder.
        update(&mut list, &mut meta, 0, "文档", "https://docs.example/v2", Some("归档")).unwrap();
        assert_eq!(list[0].title, "文档");
        assert_eq!(list[0].url, "https://docs.example/v2");
        assert_eq!(list[0].folder.as_deref(), Some("归档"));
        // The old synced key is tombstoned so sync does not bring back the old row.
        sync_from_edge_meta(&mut list, &mut meta, EDGE).unwrap();
        assert!(!list.iter().any(|b| b.url == "https://docs.example/"));
        // Our edited entry and the user-created note are still there.
        assert!(list.iter().any(|b| b.title == "文档" && b.folder.as_deref() == Some("归档")));
        assert!(list.iter().any(|b| b.title == "Note 2" && b.folder.as_deref() == Some("我的/笔记")));

        // Delete a synced row: it stays gone after re-sync.
        let idx = list.iter().position(|b| b.url == "https://sub.example/").unwrap();
        assert!(remove_at(&mut list, &mut meta, idx).is_some());
        sync_from_edge_meta(&mut list, &mut meta, EDGE).unwrap();
        assert!(!list.iter().any(|b| b.url == "https://sub.example/"));

        // Add a local bookmark again after deleting nothing: fine.
        assert!(add(&mut list, &mut meta, "", "https://local.example/", None).is_ok());

        // Duplicate target rejected on update.
        let a = list.iter().position(|b| b.url == "https://top.example/").unwrap();
        let b = list.iter().position(|b| b.url == "https://local.example/").unwrap();
        assert!(update(&mut list, &mut meta, a, "dup", "https://local.example/", None).is_err());
        assert_eq!(list[a].url, "https://top.example/");
        let _ = b;
    }

    #[test]
    fn folders_create_rename_delete() {
        let mut list = vec![
            bm("Docs", "https://docs.example/", Some("工作")),
            bm("Sub", "https://sub.example/", Some("工作/子")),
            bm("Local", "https://local.example/", None),
        ];
        let mut meta = Meta::default();
        assert_eq!(
            all_folders(&meta, &list),
            vec!["工作".to_string(), "工作/子".to_string()]
        );
        let p = add_folder(&mut meta, &list, None, "我的收藏").unwrap();
        assert_eq!(p, "我的收藏");
        assert!(add_folder(&mut meta, &list, None, "我的收藏").is_err());
        assert!(add_folder(&mut meta, &list, Some("我的收藏"), "a/b").is_err());
        let child = add_folder(&mut meta, &list, Some("我的收藏"), "购物").unwrap();
        assert_eq!(child, "我的收藏/购物");
        assert_eq!(
            all_folders(&meta, &list),
            vec!["工作", "工作/子", "我的收藏", "我的收藏/购物"]
                .into_iter()
                .map(String::from)
                .collect::<Vec<_>>()
        );

        // Rename moves nested folders and bookmarks, and marks them edited.
        let renamed = rename_folder(&mut meta, &mut list, "工作", "项目").unwrap();
        assert_eq!(renamed, "项目");
        assert_eq!(list[0].folder.as_deref(), Some("项目"));
        assert_eq!(list[1].folder.as_deref(), Some("项目/子"));
        assert!(list[0].edited && list[1].edited);
        assert!(all_folders(&meta, &list).contains(&"项目/子".to_string()));
        assert!(!all_folders(&meta, &list).contains(&"工作/子".to_string()));
        assert!(rename_folder(&mut meta, &mut list, "项目", "我的收藏").is_err());

        // Removing a folder removes nested folders and bookmarks, keeps others.
        let n = remove_folder(&mut meta, &mut list, "项目");
        assert_eq!(n, 2);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "Local");
        assert!(!all_folders(&meta, &list).iter().any(|f| f.starts_with("项目")));
    }

    #[test]
    fn meta_roundtrip_and_tombstone_survives_reload() {
        let dir = std::env::temp_dir().join(format!("rmb-bm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut list = vec![bm("Top", "https://top.example/", Some(""))];
        let mut meta = Meta::default();
        list.push(bm("Local", "https://local.example/", None));
        add_folder(&mut meta, &list, None, "待读").unwrap();
        let idx = list.iter().position(|b| b.url == "https://top.example/").unwrap();
        remove_at(&mut list, &mut meta, idx);
        save(&dir, &list);
        save_meta(&dir, &meta);

        let mut loaded = load(&dir);
        let mut loaded_meta = load_meta(&dir);
        assert_eq!(loaded_meta.folders, vec!["待读".to_string()]);
        assert_eq!(loaded.len(), 1);
        sync_from_edge_meta(&mut loaded, &mut loaded_meta, EDGE).unwrap();
        assert!(!loaded.iter().any(|b| b.url == "https://top.example/"));
        assert!(loaded.iter().any(|b| b.url == "https://docs.example/"));
        assert!(loaded.iter().any(|b| b.url == "https://local.example/"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn import_other_browser_under_its_own_folder() {
        let mut list = vec![bm("Top", "https://top.example/", Some(""))];
        let mut meta = Meta::default();
        // "Top" already exists -> skipped; Docs + Sub are imported below the browser label.
        let (added, skipped) = import_from_browser(&mut list, &mut meta, "360极速浏览器", EDGE).unwrap();
        assert_eq!((added, skipped), (2, 1));
        let imported: Vec<(&str, Option<&str>)> = list[1..]
            .iter()
            .map(|b| (b.title.as_str(), b.folder.as_deref()))
            .collect();
        assert_eq!(
            imported,
            vec![
                ("Docs", Some("360极速浏览器/工作")),
                ("Sub", Some("360极速浏览器/工作/子")),
            ]
        );
        assert!(list[1].edited && list[2].edited);
        // Re-importing is a no-op.
        assert_eq!(import_from_browser(&mut list, &mut meta, "360极速浏览器", EDGE), Some((0, 3)));
        // Deleting an imported entry leaves a tombstone, so it does not come back.
        let idx = list.iter().position(|b| b.title == "Docs").unwrap();
        assert!(remove_at(&mut list, &mut meta, idx).is_some());
        assert_eq!(import_from_browser(&mut list, &mut meta, "360极速浏览器", EDGE).unwrap().0, 0);
        assert!(!list.iter().any(|b| b.title == "Docs"));
        // Not a Bookmarks file -> None.
        assert!(import_from_browser(&mut list, &mut meta, "X", "not json").is_none());
    }
}

// ---------------------------------------------------------------- Netscape HTML import / export

fn html_escape(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

fn html_unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

/// Export bookmarks as a Netscape bookmark file (the HTML format Chrome / Edge / Firefox import).
pub fn to_html(list: &[Bookmark]) -> String {
    fn write_items(out: &mut String, list: &[Bookmark], prefix: &str, depth: usize) {
        let indent = "    ".repeat(depth);
        for bm in list {
            let folder = bm.folder.as_deref().unwrap_or("");
            if folder != prefix && !folder.starts_with(&format!("{prefix}/")) {
                continue;
            }
            if folder != prefix {
                continue;
            }
            out.push_str(&format!(
                "{indent}<DT><A HREF=\"{}\">{}</A>\n",
                html_escape(&bm.url),
                html_escape(if bm.title.trim().is_empty() { &bm.url } else { &bm.title })
            ));
        }
        let mut subs: Vec<String> = Vec::new();
        for bm in list {
            let folder = bm.folder.as_deref().unwrap_or("");
            if prefix.is_empty() {
                if !folder.is_empty() {
                    let top = folder.split('/').next().unwrap_or("");
                    if !top.is_empty() && !subs.iter().any(|x| x == top) {
                        subs.push(top.to_string());
                    }
                }
            } else if let Some(rest) = folder.strip_prefix(&format!("{prefix}/")) {
                let top = rest.split('/').next().unwrap_or("");
                if !top.is_empty() && !subs.iter().any(|x| x == top) {
                    subs.push(top.to_string());
                }
            }
        }
        for sub in subs {
            let path = if prefix.is_empty() { sub.clone() } else { format!("{prefix}/{sub}") };
            out.push_str(&format!("{indent}<DT><H3>{}</H3>\n{indent}<DL><p>\n", html_escape(&sub)));
            write_items(out, list, &path, depth + 1);
            out.push_str(&format!("{indent}</DL><p>\n"));
        }
    }
    let mut out = String::from(
        "<!DOCTYPE NETSCAPE-Bookmark-file-1>\n<!-- This is an automatically generated file.\n     It will be read and overwritten. DO NOT EDIT! -->\n<META HTTP-EQUIV=\"Content-Type\" CONTENT=\"text/html; charset=UTF-8\">\n<TITLE>Bookmarks</TITLE>\n<H1>Bookmarks</H1>\n<DL><p>\n",
    );
    write_items(&mut out, list, "", 1);
    out.push_str("</DL><p>\n");
    out
}

/// Parse a Netscape bookmark file into bookmarks with folder paths (None = root).
pub fn parse_html(html: &str) -> Vec<Bookmark> {
    let lower = html.to_ascii_lowercase();
    let mut out: Vec<Bookmark> = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut pending_folder: Option<String> = None;
    let mut i = 0usize;
    let bytes = html.as_bytes();
    while i < bytes.len() {
        let Some(rel) = lower[i..].find('<') else { break };
        let start = i + rel;
        let Some(gt) = html[start..].find('>') else { break };
        let tag_end = start + gt + 1;
        let raw = &html[start..tag_end];
        let ltag = &lower[start..tag_end];
        if ltag.starts_with("<h3") {
            if let Some(close) = lower[tag_end..].find("</h3>") {
                let text = &html[tag_end..tag_end + close];
                let clean = html_unescape(text.trim());
                if !clean.is_empty() {
                    pending_folder = Some(clean);
                }
                i = tag_end + close + 5;
                continue;
            }
        } else if ltag.starts_with("<dl") {
            if let Some(name) = pending_folder.take() {
                stack.push(name);
            } else {
                stack.push(String::new());
            }
        } else if ltag.starts_with("</dl") {
            stack.pop();
        } else if ltag.starts_with("<a ") {
            // href attribute
            let attr = &raw[..];
            let mut href = String::new();
            if let Some(hpos) = attr.to_ascii_lowercase().find("href=") {
                let rest = &attr[hpos + 5..];
                let quote = rest.chars().next().unwrap_or('"');
                if quote == '"' || quote == '\'' {
                    if let Some(e) = rest[1..].find(quote) {
                        href = html_unescape(&rest[1..1 + e]);
                    }
                } else if let Some(e) = rest.find(|c: char| c.is_whitespace() || c == '>') {
                    href = html_unescape(&rest[..e]);
                }
            }
            let url = href.trim().to_string();
            let mut title = String::new();
            let mut next_i = tag_end;
            if let Some(close) = lower[tag_end..].find("</a>") {
                title = html_unescape(html[tag_end..tag_end + close].trim()).to_string();
                next_i = tag_end + close + 4;
            }
            let lu = url.to_ascii_lowercase();
            if (lu.starts_with("http://") || lu.starts_with("https://") || lu.starts_with("ftp://"))
                && url.len() <= 2048
            {
                let folder_path: Vec<&str> = stack.iter().filter(|s| !s.is_empty()).map(|s| s.as_str()).collect();
                let folder = if folder_path.is_empty() {
                    None
                } else {
                    Some(folder_path.join("/"))
                };
                let clean_title = if title.is_empty() { url.clone() } else { title };
                out.push(Bookmark {
                    title: clean_title,
                    url,
                    folder,
                    edited: true,
                });
            }
            i = next_i;
            continue;
        }
        i = tag_end;
    }
    out
}

/// Add bookmarks parsed from a Netscape HTML file; returns how many were new.
pub fn import_from_html(list: &mut Vec<Bookmark>, html: &str) -> usize {
    let parsed = parse_html(html);
    let mut added = 0usize;
    for bm in parsed {
        if list.iter().any(|b| b.url == bm.url) {
            continue;
        }
        list.push(bm);
        added += 1;
    }
    added
}

#[cfg(test)]
mod html_tests {
    use super::*;

    #[test]
    fn html_export_and_import_roundtrip() {
        let list = vec![
            Bookmark { title: "Top <1>".into(), url: "https://top.example/?a=1&b=2".into(), folder: None, edited: false },
            Bookmark { title: "Work".into(), url: "https://work.example/".into(), folder: Some("工作".into()), edited: true },
            Bookmark { title: "Sub".into(), url: "https://sub.example/".into(), folder: Some("工作/子".into()), edited: true },
            Bookmark { title: "Other".into(), url: "https://other.example/".into(), folder: Some("待读".into()), edited: true },
        ];
        let html = to_html(&list);
        assert!(html.contains("NETSCAPE-Bookmark-file-1"));
        assert!(html.contains("<H3>工作</H3>"));
        let parsed = parse_html(&html);
        assert_eq!(parsed.len(), 4);
        let find = |u: &str| parsed.iter().find(|b| b.url == u).unwrap();
        assert_eq!(find("https://top.example/?a=1&b=2").title, "Top <1>");
        assert_eq!(find("https://top.example/?a=1&b=2").folder, None);
        assert_eq!(find("https://work.example/").folder.as_deref(), Some("工作"));
        assert_eq!(find("https://sub.example/").folder.as_deref(), Some("工作/子"));
        assert_eq!(find("https://other.example/").folder.as_deref(), Some("待读"));
        let mut existing = vec![list[0].clone()];
        assert_eq!(import_from_html(&mut existing, &html), 3);
        assert_eq!(existing.len(), 4);
    }
}
