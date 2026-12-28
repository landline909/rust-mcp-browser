//! Site favicons: CEF download -> PNG cache in `<profile>/favicons/` -> tab / bookmark /
//! history / bookmark-manager icons. Everything degrades to the grey globe on failure.

use cef::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_PNG_BYTES: usize = 256 * 1024;
const MAX_CACHE_FILES: usize = 500;
const FAIL_TTL: Duration = Duration::from_secs(300);
const ICON_DIP: f32 = 16.0;
const PNG_SIG: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

struct State {
    icons: HashMap<String, Vec<u8>>,
    pending: HashSet<String>,
    failed: HashMap<String, Instant>,
}

thread_local! {
    static FAV: RefCell<State> = RefCell::new(State {
        icons: HashMap::new(),
        pending: HashSet::new(),
        failed: HashMap::new(),
    });
}

/// Cache key / display group for a page URL: lower-cased authority (`host` or `host:port`).
pub fn host_key(url: &str) -> String {
    let s = url.trim();
    let lower = s.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return String::new();
    }
    let Some((scheme, rest)) = s.split_once("://") else {
        return String::new();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let authority = authority.trim();
    if authority.is_empty() {
        return String::new();
    }
    let mut a = authority.to_ascii_lowercase();
    if scheme.eq_ignore_ascii_case("http") {
        if let Some(h) = a.strip_suffix(":80") {
            a = h.to_string();
        }
    } else if let Some(h) = a.strip_suffix(":443") {
        a = h.to_string();
    }
    a
}

/// `scheme://authority` of a page URL (None unless http/https with a host).
fn origin_of(url: &str) -> Option<String> {
    let s = url.trim();
    let lower = s.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return None;
    }
    let (scheme, rest) = s.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit('@').next().unwrap_or(authority).trim();
    if authority.is_empty() {
        return None;
    }
    Some(format!("{}://{}", scheme.to_ascii_lowercase(), authority))
}

fn cache_dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join("favicons")
}

fn fnv1a64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

fn cache_file(profile_dir: &Path, host: &str) -> PathBuf {
    cache_dir(profile_dir).join(format!("{:016x}.png", fnv1a64(host)))
}

fn valid_png(bytes: &[u8]) -> bool {
    bytes.len() > 8 && bytes.len() <= MAX_PNG_BYTES && &bytes[..8] == PNG_SIG
}

fn png_width(bytes: &[u8]) -> u32 {
    if bytes.len() >= 24 && &bytes[12..16] == b"IHDR" {
        u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]])
    } else {
        0
    }
}

fn load_disk(profile_dir: &Path, host: &str) -> Option<Vec<u8>> {
    let p = cache_file(profile_dir, host);
    let meta = std::fs::metadata(&p).ok()?;
    if meta.len() as usize > MAX_PNG_BYTES {
        return None;
    }
    let bytes = std::fs::read(&p).ok()?;
    valid_png(&bytes).then_some(bytes)
}

fn save_disk(profile_dir: &Path, host: &str, png: &[u8]) -> bool {
    let dir = cache_dir(profile_dir);
    if std::fs::create_dir_all(&dir).is_err() {
        return false;
    }
    let path = cache_file(profile_dir, host);
    if path.exists() {
        return true;
    }
    if let Ok(rd) = std::fs::read_dir(&dir) {
        if rd.flatten().count() >= MAX_CACHE_FILES {
            return false;
        }
    }
    let tmp = dir.join(format!(
        "{:016x}.png.tmp{}",
        fnv1a64(host),
        std::process::id()
    ));
    if std::fs::write(&tmp, png).is_err() {
        return false;
    }
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

fn memory_bytes(profile_dir: Option<&Path>, url: &str) -> Option<Vec<u8>> {
    let host = host_key(url);
    if host.is_empty() {
        return None;
    }
    let hit = FAV.with(|cell| cell.borrow().icons.get(&host).cloned());
    if hit.is_some() {
        return hit;
    }
    let dir = profile_dir?;
    let bytes = load_disk(dir, &host)?;
    FAV.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.icons.len() >= 600 {
            if let Some(k) = st.icons.keys().next().cloned() {
                st.icons.remove(&k);
            }
        }
        st.icons.insert(host, bytes.clone());
    });
    Some(bytes)
}

/// Cached PNG bytes for the page's host, if present (memory or disk).
pub fn bytes_for_url(profile_dir: &Path, url: &str) -> Option<Vec<u8>> {
    memory_bytes(Some(profile_dir), url)
}

pub(crate) fn current_profile_dir() -> Option<PathBuf> {
    crate::UI
        .with(|cell| cell.borrow().as_ref().map(|u| u.profile_dir.clone()))
        .or_else(|| crate::DATA_DIR.get().map(PathBuf::from))
}

/// Render `bytes` (or the grey globe fallback) into a label button's normal image.
pub fn set_icon_image(btn: &LabelButton, bytes: Option<&[u8]>) {
    if let Some(png) = bytes.filter(|b| valid_png(b)) {
        let w = png_width(png);
        let scale = if w > 0 { w as f32 / ICON_DIP } else { 1.0 };
        if let Some(mut img) = image_create() {
            if img.add_png(scale.clamp(0.5, 4.0), Some(png)) != 0 {
                btn.set_image(ButtonState::NORMAL, Some(&mut img));
                return;
            }
        }
    }
    if let Some(mut img) = crate::icon_image(0xE774, crate::ICON_GRAY, 12) {
        btn.set_image(ButtonState::NORMAL, Some(&mut img));
    }
}

/// Apply the cached favicon (or globe) to a tab widget. Takes the profile dir explicitly so
/// callers already holding the UI RefCell borrow (e.g. tab pin refresh) do not re-enter it.
pub fn apply_cached_to_tab_widget(dir: &Path, url: &str, btn: &LabelButton) {
    let bytes = bytes_for_url(dir, url);
    set_icon_image(btn, bytes.as_deref());
}

/// Apply the cached favicon (or globe) to one tab in the UI. Caller must not hold the UI borrow.
pub fn apply_cached_to_tab(tab_id: u64) {
    let Some(dir) = current_profile_dir() else {
        return;
    };
    let info = crate::UI.with(|cell| {
        let borrow = cell.borrow();
        let ui = borrow.as_ref()?;
        for sp in &ui.spaces {
            if let Some(t) = sp.tabs.iter().find(|t| t.id == tab_id) {
                return Some((t.url.clone(), t.icon_button.clone()));
            }
        }
        None
    });
    if let Some((url, btn)) = info {
        let bytes = bytes_for_url(&dir, &url);
        set_icon_image(&btn, bytes.as_deref());
    }
}

/// Update every tab + bookmark bar + open history/bookmark-manager rows for `host`.
pub fn apply_host_ui(host: &str) {
    let Some(dir) = current_profile_dir() else {
        return;
    };
    let png = FAV.with(|cell| cell.borrow().icons.get(host).cloned())
        .or_else(|| load_disk(&dir, host));
    let Some(png) = png else {
        return;
    };
    crate::UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return;
        };
        for sp in &ui.spaces {
            for t in &sp.tabs {
                if host_key(&t.url) == host {
                    set_icon_image(&t.icon_button, Some(&png));
                }
            }
        }
    });
    // Torn-off / Agent windows keep their own tab chip outside the main tab bar.
    crate::update_chrome_favicon(host, &png);
    // Rebuilding views outside the UI borrow block above.
    crate::schedule_bookmarks_refresh();
    let hist_open = crate::HIST_UI.with(|c| c.borrow().is_some());
    if hist_open {
        crate::hist_rebuild_rows();
    }
    let bm_open = crate::BM_UI.with(|c| {
        c.borrow()
            .as_ref()
            .and_then(|u| u.window.as_ref())
            .map(|w| w.is_closed() == 0)
            .unwrap_or(false)
    });
    if bm_open {
        crate::bm_rebuild_rows();
    }
    crate::ui_windows::refresh_history_window_if_open();
}

/// Refresh one tab's icon after the browser navigated (cache hit applied immediately).
pub fn apply_cached_to_browser(browser_id: i32, url: &str) {
    let Some(dir) = current_profile_dir() else {
        return;
    };
    let bytes = bytes_for_url(&dir, url);
    crate::UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return;
        };
        for sp in &ui.spaces {
            if let Some(t) = sp.tabs.iter().find(|t| t.browser_id == Some(browser_id)) {
                set_icon_image(&t.icon_button, bytes.as_deref());
                break;
            }
        }
    });
}

fn can_request(key: &str, icon_url: &str) -> bool {
    let len = icon_url.len();
    if icon_url.starts_with("http://") || icon_url.starts_with("https://") {
        if len > 2048 {
            return false;
        }
    } else if icon_url.starts_with("data:image/") {
        if len > 16 * 1024 {
            return false;
        }
    } else {
        return false;
    }
    let now = Instant::now();
    FAV.with(|cell| {
        let mut st = cell.borrow_mut();
        st.failed.retain(|_, at| now.duration_since(*at) < FAIL_TTL);
        if st.pending.contains(key) || st.failed.contains_key(key) {
            return false;
        }
        st.pending.insert(key.to_string());
        true
    })
}

fn request_icon(browser: &mut Browser, host: &str, icon_url: &str) {
    if host.is_empty() || !can_request(&format!("{host}|{icon_url}"), icon_url) {
        return;
    }
    let Some(mut bhost) = browser.host() else {
        FAV.with(|cell| {
            cell.borrow_mut().pending.remove(&format!("{host}|{icon_url}"));
        });
        return;
    };
    let dir = current_profile_dir().unwrap_or_default();
    crate::dbg_ui!("[rmb-fav] request host={host} url={icon_url}");
    let mut cb = RmbFaviconCallback::new(host.to_string(), icon_url.to_string(), dir);
    bhost.download_image(
        Some(&CefString::from(icon_url)),
        1,  // is_favicon
        32, // max_image_size
        0,  // bypass_cache
        Some(&mut cb),
    );
}

/// Try to satisfy `url` from cache; otherwise start one download for its `/favicon.ico`.
pub fn ensure_for_browser(browser: &mut Browser, url: &str) -> Option<Vec<u8>> {
    let host = host_key(url);
    if host.is_empty() {
        return None;
    }
    let dir = current_profile_dir()?;
    if let Some(bytes) = memory_bytes(Some(&dir), url) {
        return Some(bytes);
    }
    if let Some(origin) = origin_of(url) {
        let icon_url = format!("{origin}/favicon.ico");
        request_icon(browser, &host, &icon_url);
    }
    None
}

/// Best-effort fetch for a bookmark/history URL we have never loaded (uses any live browser host).
pub fn ensure_for_url(url: &str) {
    let host = host_key(url);
    if host.is_empty() {
        return;
    }
    let Some(dir) = current_profile_dir() else {
        return;
    };
    if memory_bytes(Some(&dir), url).is_some() {
        return;
    }
    let Some(origin) = origin_of(url) else {
        return;
    };
    let icon_url = format!("{origin}/favicon.ico");
    if !can_request(&format!("{host}|{icon_url}"), &icon_url) {
        return;
    }
    let Some(mut browser) = crate::main_browser() else {
        FAV.with(|cell| {
            cell.borrow_mut().pending.remove(&format!("{host}|{icon_url}"));
        });
        return;
    };
    request_icon(&mut browser, &host, &icon_url);
}

/// DisplayHandler::OnFaviconURLChange entry point.
pub fn on_favicon_urlchange(browser: &mut Browser, page_url: &str, icon_urls: &[String]) {
    let host = host_key(page_url);
    if host.is_empty() {
        return;
    }
    let mut chosen: Option<String> = None;
    for u in icon_urls {
        let u = u.trim();
        if u.starts_with("http://") || u.starts_with("https://") || u.starts_with("data:image/") {
            chosen = Some(u.to_string());
            break;
        }
    }
    let Some(icon_url) = chosen else {
        return;
    };
    request_icon(browser, &host, &icon_url);
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
        }
    }
    !c
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Minimal PNG encoder (8-bit RGBA, uncompressed deflate blocks) — enough for 16-32px icons.
fn encode_png_rgba(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let need = w as usize * h as usize * 4;
    if w == 0 || h == 0 || rgba.len() < need {
        return None;
    }
    let row = w as usize * 4;
    let mut raw = Vec::with_capacity((row + 1) * h as usize);
    for y in 0..h as usize {
        raw.push(0);
        raw.extend_from_slice(&rgba[y * row..(y + 1) * row]);
    }
    let mut z = Vec::with_capacity(raw.len() + 16);
    z.extend_from_slice(&[0x78, 0x01]);
    let mut off = 0usize;
    while off < raw.len() {
        let n = (raw.len() - off).min(65535);
        let last = if off + n >= raw.len() { 1u8 } else { 0u8 };
        z.push(last);
        z.extend_from_slice(&(n as u16).to_le_bytes());
        z.extend_from_slice(&(!(n as u16)).to_le_bytes());
        z.extend_from_slice(&raw[off..off + n]);
        off += n;
    }
    z.extend_from_slice(&adler32(&raw).to_be_bytes());
    let mut out = Vec::new();
    out.extend_from_slice(PNG_SIG);
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    png_chunk(&mut out, b"IHDR", &ihdr);
    png_chunk(&mut out, b"IDAT", &z);
    png_chunk(&mut out, b"IEND", &[]);
    Some(out)
}

fn callback_failed(host: &str, url: &str, status: i32, why: &str) {
    let key = format!("{host}|{url}");
    FAV.with(|cell| {
        let mut st = cell.borrow_mut();
        st.pending.remove(&key);
        st.failed.insert(key, Instant::now());
    });
    crate::rmb_log!("[rmb-fav] host={host} url={url} fail status={status} why={why}");
}

wrap_download_image_callback! {
    struct RmbFaviconCallback {
        host: String,
        icon_url: String,
        profile_dir: PathBuf,
    }

    impl DownloadImageCallback {
        fn on_download_image_finished(
            &self,
            _image_url: Option<&CefString>,
            status: i32,
            image: Option<&mut Image>,
        ) {
            let key = format!("{}|{}", self.host, self.icon_url);
            let Some(img) = image else {
                callback_failed(&self.host, &self.icon_url, status, "no_image");
                return;
            };
            crate::rmb_log!(
                "[rmb-fav] img host={} empty={} w={} h={} has1={} has2={}",
                self.host,
                img.is_empty(),
                img.width(),
                img.height(),
                img.has_representation(1.0),
                img.has_representation(2.0)
            );
            // GetAsPNG returns NULL for downloaded favicon images in this CEF build, so
            // decode the bitmap and encode the PNG ourselves (unpremultiplied RGBA).
            let (mut pw, mut ph) = (0i32, 0i32);
            let Some(bin) = img.as_bitmap(
                1.0,
                ColorType::RGBA_8888,
                AlphaType::PREMULTIPLIED,
                Some(&mut pw),
                Some(&mut ph),
            ) else {
                callback_failed(&self.host, &self.icon_url, status, "as_bitmap_none");
                return;
            };
            if pw <= 0 || ph <= 0 {
                callback_failed(&self.host, &self.icon_url, status, "bad_dims");
                return;
            }
            let size = bin.size();
            if size < (pw as usize * ph as usize * 4) || size > MAX_PNG_BYTES * 4 {
                callback_failed(&self.host, &self.icon_url, status, "bad_bitmap_size");
                return;
            }
            let mut px = vec![0u8; size];
            let got = bin.data(Some(&mut px), 0);
            if got < pw as usize * ph as usize * 4 {
                callback_failed(&self.host, &self.icon_url, status, "data_short");
                return;
            }
            px.truncate(pw as usize * ph as usize * 4);
            for chunk in px.chunks_exact_mut(4) {
                let a = chunk[3] as u32;
                if a > 0 && a < 255 {
                    for c in &mut chunk[..3] {
                        *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                    }
                }
            }
            let Some(buf) = encode_png_rgba(pw as u32, ph as u32, &px) else {
                callback_failed(&self.host, &self.icon_url, status, "encode_failed");
                return;
            };
            if !valid_png(&buf) {
                callback_failed(&self.host, &self.icon_url, status, "not_png");
                return;
            }
            let host = self.host.clone();
            FAV.with(|cell| {
                let mut st = cell.borrow_mut();
                st.pending.remove(&key);
                st.failed.remove(&key);
                st.icons.insert(host.clone(), buf.clone());
            });
            let saved = save_disk(&self.profile_dir, &host, &buf);
            crate::rmb_log!(
                "[rmb-fav] host={} ok bytes={} cached_disk={saved}",
                host,
                buf.len()
            );
            let mut task = RmbFaviconUpdatedTask::new(host);
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

wrap_task! {
    struct RmbFaviconUpdatedTask {
        host: String,
    }

    impl Task {
        fn execute(&self) {
            apply_host_ui(&self.host);
        }
    }
}
