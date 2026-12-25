//! Site permission decisions (`<profile>/permissions.json`).
//!
//! CEF asks the shell whenever a page wants the camera / microphone / location /
//! notifications / clipboard …; choices are remembered per origin so a site is not asked
//! again and again.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Store {
    /// origin -> ("perm<bit>" | "media<bit>") -> allowed
    #[serde(default)]
    pub origins: BTreeMap<String, BTreeMap<String, bool>>,
}

fn path(dir: &Path) -> std::path::PathBuf {
    dir.join("permissions.json")
}

pub fn load(dir: &Path) -> Store {
    std::fs::read_to_string(path(dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(dir: &Path, store: &Store) {
    if let Ok(json) = serde_json::to_string_pretty(store) {
        let _ = std::fs::create_dir_all(dir);
        let _ = std::fs::write(path(dir), json);
    }
}

pub fn clear(dir: &Path) {
    let _ = std::fs::remove_file(path(dir));
}

fn pretty(origin: &str) -> String {
    let s = origin.trim();
    let after = s.split_once("://").map(|(_, r)| r).unwrap_or(s);
    let host = after.split('/').next().unwrap_or(after);
    if host.is_empty() {
        s.to_string()
    } else {
        host.to_string()
    }
}

fn perm_label(bit: u32) -> &'static str {
    match bit {
        16 => "剪贴板",
        256 => "位置信息",
        4096 => "麦克风",
        4 => "摄像头",
        8192 => "MIDI 设备",
        32768 => "桌面通知",
        65536 => "键盘锁定",
        131072 => "鼠标锁定",
        16777216 => "文件系统访问",
        33554432 => "本地网络访问（旧版组合权限）",
        67108864 => "局域网设备访问",
        134217728 => "本机回环访问（本机上的应用）",
        1048576 => "跨站存储访问",
        524288 => "协议处理程序",
        _ => "其他权限",
    }
}

/// Bits granted to every site without asking (quota hints, bundled fonts, multi-file downloads).
fn auto_allow(bit: u32) -> bool {
    matches!(bit, 64 | 128 | 16384)
}

/// Permission prompt (non-media): true = allow. `dir` is the profile directory.
pub fn allow_permission(dir: &Path, origin: &str, mask: u32) -> bool {
    let host = pretty(origin);
    let mut unknown: Vec<u32> = Vec::new();
    let mut denied = false;
    {
        let store = load(dir);
        let map = store.origins.get(origin);
        for bit in 0..32u32 {
            let value = 1u32 << bit;
            if mask & value == 0 || auto_allow(value) {
                continue;
            }
            match map.and_then(|m| m.get(&format!("perm{bit}")).copied()) {
                Some(false) => denied = true,
                Some(true) => {}
                None => unknown.push(value),
            }
        }
    }
    if denied {
        return false;
    }
    if unknown.is_empty() {
        return true;
    }
    let labels: Vec<&str> = unknown.iter().map(|b| perm_label(*b)).collect();
    let allow = crate::update_confirm(
        "RMB Browser 网站权限",
        &format!(
            "{host} 想使用{}。\n\n允许吗？\n（选择会被记住）",
            labels.join("、")
        ),
    );
    let mut store = load(dir);
    let map = store.origins.entry(origin.to_string()).or_default();
    for b in &unknown {
        let idx = b.trailing_zeros();
        map.insert(format!("perm{idx}"), allow);
    }
    save(dir, &store);
    crate::rmb_log!("[rmb-perm] origin={origin} mask={mask} allow={allow}");
    allow
}

fn media_label(bit: u32) -> &'static str {
    match bit {
        1 => "麦克风",
        2 => "摄像头",
        _ => "屏幕录制",
    }
}

/// getUserMedia prompt: returns the subset of `requested` (CEF_MEDIA_PERMISSION_*) allowed.
/// Desktop capture bits (4 audio / 8 video) are refused: picking a screen is not wired up.
pub fn allow_media(dir: &Path, origin: &str, requested: u32) -> u32 {
    let host = pretty(origin);
    let mut allowed = 0u32;
    let mut unknown: Vec<u32> = Vec::new();
    let store = load(dir);
    for bit in [1u32, 2u32] {
        if requested & bit == 0 {
            continue;
        }
        match store.origins.get(origin).and_then(|m| m.get(&format!("media{bit}")).copied()) {
            Some(true) => allowed |= bit,
            Some(false) => {}
            None => unknown.push(bit),
        }
    }
    if unknown.is_empty() {
        return allowed;
    }
    let labels: Vec<&str> = unknown.iter().map(|b| media_label(*b)).collect();
    let ok = crate::update_confirm(
        "RMB Browser 网站权限",
        &format!("{host} 想使用{}。\n\n允许吗？\n（选择会被记住）", labels.join("、")),
    );
    {
        let mut store = load(dir);
        let map = store.origins.entry(origin.to_string()).or_default();
        for b in &unknown {
            map.insert(format!("media{b}"), ok);
        }
        save(dir, &store);
    }
    if ok {
        for b in unknown {
            allowed |= b;
        }
    }
    crate::rmb_log!("[rmb-perm] media origin={origin} requested={requested} allowed={allowed}");
    allowed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_roundtrip_and_auto_allow() {
        let dir = std::env::temp_dir().join(format!("rmb-perm-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Store::default();
        s.origins
            .entry("https://a.example".into())
            .or_default()
            .insert("perm8".into(), true); // geolocation (bit 8)
        save(&dir, &s);
        let loaded = load(&dir);
        assert_eq!(
            loaded.origins.get("https://a.example").and_then(|m| m.get("perm8")),
            Some(&true)
        );
        assert_eq!(pretty("https://a.example/page"), "a.example");
        assert!(auto_allow(128));
        assert!(!auto_allow(256));
        clear(&dir);
        assert!(load(&dir).origins.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
