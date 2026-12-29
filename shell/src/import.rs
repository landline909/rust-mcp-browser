//! Import bookmarks and saved passwords from the other browsers installed on this PC.
//!
//! Everything happens locally; nothing leaves the machine. Bookmarks and passwords are read
//! straight from the browsers' own data directories and written into RMB's own store
//! (`bookmarks.json` / the DPAPI-sealed `vault.json`).
//!
//! Supported sources:
//! * Chromium-family browsers — Edge, Chrome, 360 极速/安全, 夸克, QQ 浏览器, Brave, Vivaldi,
//!   Chromium, Opera: `Bookmarks` (JSON) and `Login Data` (SQLite `logins` table).
//! * Password CSV files exported by Edge / Chrome (`Edge Passwords.csv`, `… 密码.csv`, …) placed
//!   in the download directory. This is the supported path for `v20` entries: Chromium ≥ 127
//!   seals their key to the browser's SYSTEM elevation service (App-Bound Encryption), so no
//!   offline reader can unwrap them — include them as `app_bound` in the report instead.
//!
//! Password formats handled offline:
//! * `v10` / `v11` — AES-256-GCM with the per-user key from `Local State`
//!   (`os_crypt.encrypted_key`, a DPAPI blob with a `DPAPI` prefix).
//! * legacy (pre-Chrome 80) — the password itself is a DPAPI blob.
//!
//! SQLite is read through Windows' inbox `winsqlite3.dll` (loaded dynamically, so there is no
//! build-time dependency); the database file is copied to a temp path first so a running
//! browser's locks never get in the way.

use crate::bookmarks::{self, Bookmark, Meta};
use crate::vault::{self, Credential};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Per-profile record of what has already been imported (`<profile>/import-state.json`).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ImportState {
    /// Credential keys (`source|host|username`) already imported, so credentials the user
    /// deleted from the vault are not resurrected on the next import.
    #[serde(default)]
    pub seen_creds: Vec<String>,
    /// Password CSV files already consumed (`name|size|mtime`).
    #[serde(default)]
    pub seen_csv: Vec<String>,
}

fn state_file(profile_dir: &Path) -> PathBuf {
    profile_dir.join("import-state.json")
}

pub fn load_state(profile_dir: &Path) -> ImportState {
    std::fs::read_to_string(state_file(profile_dir))
        .ok()
        .and_then(|s| serde_json::from_str::<ImportState>(&s).ok())
        .unwrap_or_default()
}

pub fn save_state(profile_dir: &Path, state: &ImportState) {
    let _ = std::fs::create_dir_all(profile_dir);
    if let Ok(json) = serde_json::to_string_pretty(state) {
        let _ = std::fs::write(state_file(profile_dir), json);
    }
}

/// Outcome of one import pass (bookmarks from other browsers + passwords from all sources).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Report {
    pub bookmarks_added: usize,
    pub bookmarks_skipped: usize,
    pub passwords_added: usize,
    pub passwords_existing: usize,
    /// `v20` App-Bound entries: only the browser's own elevation service can unwrap them.
    pub passwords_app_bound: usize,
    pub passwords_failed: usize,
    /// Per-source detail lines, e.g. `Edge：密码 +4`, `360极速浏览器：书签 +12`.
    pub notes: Vec<String>,
}

impl Report {
    /// One-line summary for the vault status line / bookmark manager status (fits the label).
    pub fn summary(&self) -> String {
        let mut s = format!(
            "已导入：书签 +{}，密码 +{}",
            self.bookmarks_added, self.passwords_added
        );
        if self.passwords_existing > 0 {
            s.push_str(&format!("，已存在 {}", self.passwords_existing));
        }
        if self.passwords_app_bound > 0 {
            s.push_str(&format!("，{} 条系统加密需导出 CSV", self.passwords_app_bound));
        }
        if self.passwords_failed > 0 {
            s.push_str(&format!("，失败 {}", self.passwords_failed));
        }
        s
    }

    /// Longer Chinese description used in logs / docs.
    pub fn describe(&self) -> String {
        let mut parts = vec![format!(
            "书签 +{}（跳过 {}）",
            self.bookmarks_added, self.bookmarks_skipped
        )];
        parts.push(format!(
            "密码 +{}（已存在 {}，v20 跳过 {}，失败 {}）",
            self.passwords_added,
            self.passwords_existing,
            self.passwords_app_bound,
            self.passwords_failed
        ));
        if !self.notes.is_empty() {
            parts.push(self.notes.join("、"));
        }
        parts.join("；")
    }
}

// ---------------------------------------------------------------- source discovery

struct ProfileSource {
    /// Browser label shown in imported folder names / notes (`Edge`, `360极速浏览器`, …).
    label: &'static str,
    /// Profile directory name (`Default`, `Profile 1`, …) — for logs only.
    name: String,
    local_state: PathBuf,
    bookmarks: Option<PathBuf>,
    login_data: Option<PathBuf>,
}

fn chromium_user_data_dirs() -> Vec<(&'static str, PathBuf)> {
    let mut out = Vec::new();
    if let Some(la) = std::env::var_os("LOCALAPPDATA") {
        let la = PathBuf::from(la);
        out.push(("Edge", la.join("Microsoft").join("Edge").join("User Data")));
        out.push(("Chrome", la.join("Google").join("Chrome").join("User Data")));
        out.push(("360极速浏览器", la.join("360ChromeX").join("Chrome").join("User Data")));
        out.push(("360极速浏览器", la.join("360Chrome").join("Chrome").join("User Data")));
        out.push(("夸克浏览器", la.join("Quark").join("User Data")));
        out.push(("QQ浏览器", la.join("Tencent").join("QQBrowser").join("User Data")));
        out.push(("Brave", la.join("BraveSoftware").join("Brave-Browser").join("User Data")));
        out.push(("Vivaldi", la.join("Vivaldi").join("User Data")));
        out.push(("Chromium", la.join("Chromium").join("User Data")));
    }
    if let Some(ra) = std::env::var_os("APPDATA") {
        // Opera keeps its single profile directly in `Opera Stable` (it has its own Local State).
        out.push((
            "Opera",
            PathBuf::from(ra).join("Opera Software").join("Opera Stable"),
        ));
    }
    out
}

/// Every readable Chromium profile on this machine that has bookmarks or saved logins.
fn profile_sources() -> Vec<ProfileSource> {
    let mut out = Vec::new();
    for (label, dir) in chromium_user_data_dirs() {
        if !dir.is_dir() {
            continue;
        }
        let mut candidates: Vec<(String, PathBuf)> = Vec::new();
        // Opera keeps the profile files directly in its user data dir; Chromium / Edge / Chrome
        // keep them in `Default` / `Profile N` subdirectories while `Local State` sits at the root.
        if dir.join("Bookmarks").is_file() || dir.join("Login Data").is_file() {
            candidates.push((label.to_string(), dir.clone()));
        } else if let Ok(rd) = std::fs::read_dir(&dir) {
            let mut subs: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_dir())
                .collect();
            subs.sort();
            for p in subs {
                let name = p
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                candidates.push((name, p));
            }
        }
        for (name, p) in candidates {
            if name == "Guest Profile" || name == "System Profile" {
                continue;
            }
            let bm = p.join("Bookmarks");
            let ld = p.join("Login Data");
            let (has_bm, has_ld) = (bm.is_file(), ld.is_file());
            if !has_bm && !has_ld {
                continue;
            }
            out.push(ProfileSource {
                label,
                name,
                local_state: dir.join("Local State"),
                bookmarks: has_bm.then_some(bm),
                login_data: has_ld.then_some(ld),
            });
        }
    }
    out
}

// ---------------------------------------------------------------- bookmarks

/// Import bookmarks from every Chromium browser other than Edge (Edge has its own live sync).
/// Each browser's bookmarks land under a top-level folder named after the browser; duplicates
/// (by URL) and previously deleted entries are skipped. Returns `(added, skipped, notes)`.
pub fn import_bookmarks(list: &mut Vec<Bookmark>, meta: &mut Meta) -> (usize, usize, Vec<String>) {
    let mut added = 0usize;
    let mut skipped = 0usize;
    let mut notes: Vec<String> = Vec::new();
    let mut per_label: Vec<(String, usize)> = Vec::new();
    for src in profile_sources() {
        if src.label == "Edge" {
            continue; // handled by `bookmarks::sync_from_edge` so Edge keeps its own folders
        }
        let Some(path) = src.bookmarks.as_ref() else {
            continue;
        };
        let Ok(json) = std::fs::read_to_string(path) else {
            continue;
        };
        if let Some((a, s)) = bookmarks::import_from_browser(list, meta, src.label, &json) {
            added += a;
            skipped += s;
            if a > 0 {
                match per_label.iter_mut().find(|(l, _)| l == src.label) {
                    Some((_, n)) => *n += a,
                    None => per_label.push((src.label.to_string(), a)),
                }
            }
        }
    }
    for (label, n) in per_label {
        notes.push(format!("{label}：书签 +{n}"));
    }
    (added, skipped, notes)
}

// ---------------------------------------------------------------- passwords

struct LoginRow {
    origin_url: String,
    username: String,
    password: Vec<u8>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PwSummary {
    pub added: usize,
    pub existing: usize,
    pub app_bound: usize,
    pub failed: usize,
    pub notes: Vec<String>,
}

fn cred_key(host: &str, username: &str) -> String {
    format!("{}|{}", host.to_ascii_lowercase(), username.trim().to_ascii_lowercase())
}

/// Collect new credentials from every browser profile and from exported password CSVs.
/// `existing` is the current vault contents (used for de-duplication, never modified).
pub fn import_passwords(existing: &[Credential], state: &mut ImportState) -> (Vec<Credential>, PwSummary) {
    let mut out: Vec<Credential> = Vec::new();
    let mut summary = PwSummary::default();
    let mut have: HashSet<String> = existing.iter().map(|c| cred_key(&c.site, &c.username)).collect();
    let mut per_label: Vec<(String, usize, usize, usize)> = Vec::new(); // label, added, existing, appbound

    for src in profile_sources() {
        let Some(db) = src.login_data.as_ref() else {
            continue;
        };
        let rows = match read_logins(db) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("[rmb-import] {} ({}): read Login Data failed: {e}", src.label, src.name);
                continue;
            }
        };
        if rows.is_empty() {
            continue;
        }
        let key = local_v10_key(&src.local_state);
        let mut added = 0usize;
        let mut existed = 0usize;
        let mut app_bound = 0usize;
        for row in &rows {
            if row.password.is_empty() {
                continue;
            }
            let url = row.origin_url.trim();
            if url.is_empty() {
                continue;
            }
            let Some(host) = vault::host_of(url) else {
                continue;
            };
            let username = row.username.trim().to_string();
            let vault_key = cred_key(&host, &username);
            let seen_key = format!("{}|{}", src.label, vault_key);
            if have.contains(&vault_key) || state.seen_creds.iter().any(|k| k == &seen_key) {
                if !state.seen_creds.contains(&seen_key) {
                    state.seen_creds.push(seen_key);
                }
                existed += 1;
                continue;
            }
            match decrypt_chromium_blob(key.as_ref(), &row.password) {
                PwOutcome::Ok(password) => {
                    if password.is_empty() {
                        continue;
                    }
                    have.insert(vault_key);
                    state.seen_creds.push(seen_key);
                    out.push(Credential {
                        site: host,
                        url: url.to_string(),
                        username,
                        password,
                        note: format!("导入自 {}", src.label),
                    });
                    added += 1;
                }
                PwOutcome::AppBound => app_bound += 1,
                PwOutcome::Empty => {}
                PwOutcome::Failed => summary.failed += 1,
            }
        }
        summary.added += added;
        summary.existing += existed;
        summary.app_bound += app_bound;
        match per_label.iter_mut().find(|(l, _, _, _)| l == src.label) {
            Some((_, a, e, b)) => {
                *a += added;
                *e += existed;
                *b += app_bound;
            }
            None => per_label.push((src.label.to_string(), added, existed, app_bound)),
        }
    }

    for (label, added, existed, app_bound) in &per_label {
        if *added == 0 && *app_bound == 0 {
            continue;
        }
        let mut line = format!("{label}：密码 +{added}");
        if *app_bound > 0 {
            line.push_str(&format!("（{app_bound} 条 v20 加密跳过）"));
        }
        let _ = existed;
        summary.notes.push(line);
    }

    import_csv_files(&mut have, state, &mut out, &mut summary);
    (out, summary)
}

/// `%RMB_DOWNLOAD_DIR%` or `%USERPROFILE%\Downloads` — same folder RMB saves downloads into.
fn downloads_dir() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("RMB_DOWNLOAD_DIR") {
        let t = p.trim();
        if !t.is_empty() {
            return Some(PathBuf::from(t));
        }
    }
    let up = std::env::var_os("USERPROFILE")?;
    Some(PathBuf::from(up).join("Downloads"))
}

fn import_csv_files(
    have: &mut HashSet<String>,
    state: &mut ImportState,
    out: &mut Vec<Credential>,
    summary: &mut PwSummary,
) {
    let Some(dir) = downloads_dir() else {
        return;
    };
    scan_csv_dir(&dir, have, state, out, summary);
}

/// Import password CSV files (`*Passwords*.csv`, `*密码*.csv`, `*passwd*.csv`) from `dir`.
fn scan_csv_dir(
    dir: &Path,
    have: &mut HashSet<String>,
    state: &mut ImportState,
    out: &mut Vec<Credential>,
    summary: &mut PwSummary,
) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
    files.sort();
    for path in files {
        let name = path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default();
        let lower = name.to_lowercase();
        if !lower.ends_with(".csv") {
            continue;
        }
        // Account-backup exports (0.4.0) live in Downloads too; never auto-merge them back into
        // the vault (would re-create deleted entries and duplicate keys when `site` != bookmark
        // host). To restore from one on purpose, rename it (e.g. `restore.csv`) first.
        if name.starts_with("RM浏览器账号密码备份-") {
            continue;
        }
        if !(lower.contains("password") || lower.contains("密码") || lower.contains("passwd")) {
            continue;
        }
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let fp = format!("{}|{}|{}", name, meta.len(), mtime);
        if state.seen_csv.iter().any(|s| s == &fp) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let rows = parse_csv(text.trim_start_matches('\u{feff}'));
        if rows.len() < 2 {
            continue;
        }
        let header: Vec<String> = rows[0].iter().map(|h| h.trim().to_lowercase()).collect();
        let find = |names: &[&str]| header.iter().position(|h| names.iter().any(|n| h.contains(n)));
        let url_i = find(&["url", "网址", "链接"]);
        let user_i = find(&["username", "user", "用户名", "账号", "login"]);
        let pw_i = find(&["password", "密码", "pwd"]);
        let (Some(url_i), Some(pw_i)) = (url_i, pw_i) else {
            continue;
        };
        let mut added = 0usize;
        for r in &rows[1..] {
            let url = r.get(url_i).map(|s| s.trim()).unwrap_or("");
            let pw = r.get(pw_i).map(|s| s.as_str()).unwrap_or("");
            if url.is_empty() || pw.is_empty() {
                continue;
            }
            let Some(host) = vault::host_of(url) else {
                continue;
            };
            let username = user_i
                .and_then(|i| r.get(i))
                .map(|s| s.trim().to_string())
                .unwrap_or_default();
            let vault_key = cred_key(&host, &username);
            if !have.insert(vault_key) {
                summary.existing += 1;
                continue;
            }
            out.push(Credential {
                site: host,
                url: url.to_string(),
                username,
                password: pw.to_string(),
                note: format!("导入自 {name}"),
            });
            added += 1;
        }
        if added > 0 {
            summary.notes.push(format!("{name}：密码 +{added}"));
        }
        summary.added += added;
        state.seen_csv.push(fp);
    }
}

/// Minimal RFC-4180-style CSV parser: quoted fields, `""` escapes, embedded newlines / commas.
pub(crate) fn parse_csv(text: &str) -> Vec<Vec<String>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
        } else {
            match c {
                '"' if field.is_empty() => in_quotes = true,
                ',' => row.push(std::mem::take(&mut field)),
                '\r' => {}
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                _ => field.push(c),
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows.retain(|r| !(r.len() == 1 && r[0].trim().is_empty()));
    rows
}

enum PwOutcome {
    Ok(String),
    Empty,
    AppBound,
    Failed,
}

/// 32-byte AES key from `Local State` → `os_crypt.encrypted_key` (base64 of `DPAPI` + DPAPI blob).
fn local_v10_key(local_state: &Path) -> Option<[u8; 32]> {
    let text = std::fs::read_to_string(local_state).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let enc = v.get("os_crypt")?.get("encrypted_key")?.as_str()?;
    let raw = B64.decode(enc.trim()).ok()?;
    let blob = raw.strip_prefix(b"DPAPI")?;
    let key = vault::dpapi_unprotect(blob)?;
    if key.len() == 32 {
        let mut k = [0u8; 32];
        k.copy_from_slice(&key);
        Some(k)
    } else {
        None
    }
}

/// Decrypt one `logins.password_value` blob. `v10`/`v11` → AES-256-GCM (`nonce = bytes 3..15`,
/// then ciphertext + tag); anything else (legacy) → DPAPI blob; `v20` → App-Bound (not readable
/// offline). A plaintext that is not valid UTF-8 is reported as failed rather than mangled.
fn decrypt_chromium_blob(key: Option<&[u8; 32]>, blob: &[u8]) -> PwOutcome {
    use aes_gcm::aead::{Aead, KeyInit};
    use aes_gcm::{Aes256Gcm, Nonce};
    if blob.is_empty() {
        return PwOutcome::Empty;
    }
    if blob.starts_with(b"v20") {
        return PwOutcome::AppBound;
    }
    let utf8 = |p: Vec<u8>| match String::from_utf8(p) {
        Ok(s) => {
            let s = s.trim_end_matches('\0').to_string();
            if s.is_empty() {
                PwOutcome::Failed
            } else {
                PwOutcome::Ok(s)
            }
        }
        Err(_) => PwOutcome::Failed,
    };
    if blob.starts_with(b"v10") || blob.starts_with(b"v11") {
        let Some(key) = key else {
            return PwOutcome::Failed;
        };
        if blob.len() < 3 + 12 + 16 {
            return PwOutcome::Failed;
        }
        let Ok(cipher) = Aes256Gcm::new_from_slice(key) else {
            return PwOutcome::Failed;
        };
        let nonce = Nonce::from_slice(&blob[3..15]);
        return match cipher.decrypt(nonce, &blob[15..]) {
            Ok(p) => utf8(p),
            Err(_) => PwOutcome::Failed,
        };
    }
    match vault::dpapi_unprotect(blob) {
        Some(p) => utf8(p),
        None => PwOutcome::Failed,
    }
}

// ---------------------------------------------------------------- sqlite (winsqlite3.dll)

#[cfg(windows)]
fn read_logins(db: &Path) -> Result<Vec<LoginRow>, String> {
    sqlite_win::read_logins(db)
}

#[cfg(not(windows))]
fn read_logins(_db: &Path) -> Result<Vec<LoginRow>, String> {
    Ok(Vec::new())
}

#[cfg(windows)]
mod sqlite_win {
    use super::LoginRow;
    use std::ffi::c_void;
    use std::path::Path;
    use std::sync::OnceLock;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
    }

    type OpenFn = unsafe extern "system" fn(*const u8, *mut *mut c_void, i32, *const u8) -> i32;
    type PrepareFn =
        unsafe extern "system" fn(*mut c_void, *const u8, i32, *mut *mut c_void, *mut *const u8) -> i32;
    type StepFn = unsafe extern "system" fn(*mut c_void) -> i32;
    type FinalizeFn = unsafe extern "system" fn(*mut c_void) -> i32;
    type CloseFn = unsafe extern "system" fn(*mut c_void) -> i32;
    type ColumnTextFn = unsafe extern "system" fn(*mut c_void, i32) -> *const u8;
    type ColumnBlobFn = unsafe extern "system" fn(*mut c_void, i32) -> *const c_void;
    type ColumnBytesFn = unsafe extern "system" fn(*mut c_void, i32) -> i32;

    struct Api {
        open: OpenFn,
        prepare: PrepareFn,
        step: StepFn,
        finalize: FinalizeFn,
        close: CloseFn,
        col_text: ColumnTextFn,
        col_blob: ColumnBlobFn,
        col_bytes: ColumnBytesFn,
    }

    // SAFETY: `Api` is just a bundle of function pointers into winsqlite3.dll.
    unsafe impl Send for Api {}
    unsafe impl Sync for Api {}

    fn api() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| unsafe {
            let name: Vec<u16> = "winsqlite3.dll"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            let module = LoadLibraryW(name.as_ptr());
            if module.is_null() {
                return None;
            }
            macro_rules! sym {
                ($n:literal, $t:ty) => {{
                    let p = GetProcAddress(module, concat!($n, "\0").as_ptr());
                    if p.is_null() {
                        return None;
                    }
                    std::mem::transmute::<*const c_void, $t>(p)
                }};
            }
            Some(Api {
                open: sym!("sqlite3_open_v2", OpenFn),
                prepare: sym!("sqlite3_prepare_v2", PrepareFn),
                step: sym!("sqlite3_step", StepFn),
                finalize: sym!("sqlite3_finalize", FinalizeFn),
                close: sym!("sqlite3_close", CloseFn),
                col_text: sym!("sqlite3_column_text", ColumnTextFn),
                col_blob: sym!("sqlite3_column_blob", ColumnBlobFn),
                col_bytes: sym!("sqlite3_column_bytes", ColumnBytesFn),
            })
        })
        .as_ref()
    }

    pub fn read_logins(db: &Path) -> Result<Vec<LoginRow>, String> {
        let api = api().ok_or_else(|| "winsqlite3.dll unavailable".to_string())?;
        // Copy first: the browser keeps `Login Data` open and may hold locks / hot journals.
        let tmp = std::env::temp_dir().join(format!(
            "rmb-import-{}-{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::copy(db, &tmp).map_err(|e| format!("copy: {e}"))?;
        let result = read_copy(api, &tmp);
        let _ = std::fs::remove_file(&tmp);
        result
    }

    fn read_copy(api: &Api, path: &Path) -> Result<Vec<LoginRow>, String> {
        let mut cpath = path.to_string_lossy().replace('\\', "/").into_bytes();
        cpath.push(0);
        let mut handle: *mut c_void = std::ptr::null_mut();
        // SQLITE_OPEN_READONLY = 0x01
        let rc = unsafe { (api.open)(cpath.as_ptr(), &mut handle, 0x01, std::ptr::null()) };
        if rc != 0 || handle.is_null() {
            if !handle.is_null() {
                unsafe { (api.close)(handle) };
            }
            return Err(format!("open rc={rc}"));
        }
        let sql = b"SELECT origin_url, username_value, password_value FROM logins\0";
        let mut stmt: *mut c_void = std::ptr::null_mut();
        let rc = unsafe {
            (api.prepare)(handle, sql.as_ptr(), -1, &mut stmt, std::ptr::null_mut())
        };
        if rc != 0 || stmt.is_null() {
            unsafe { (api.close)(handle) };
            return Err(format!("prepare rc={rc}"));
        }
        let mut rows = Vec::new();
        unsafe {
            loop {
                // SQLITE_ROW = 100, SQLITE_DONE = 101
                let step = (api.step)(stmt);
                if step != 100 {
                    break;
                }
                let text = |i: i32| -> String {
                    let len = (api.col_bytes)(stmt, i);
                    let ptr = (api.col_text)(stmt, i);
                    if ptr.is_null() || len <= 0 {
                        return String::new();
                    }
                    let bytes = std::slice::from_raw_parts(ptr, len as usize);
                    String::from_utf8_lossy(bytes).to_string()
                };
                let origin_url = text(0);
                let username = text(1);
                let len = (api.col_bytes)(stmt, 2);
                let ptr = (api.col_blob)(stmt, 2);
                let password = if ptr.is_null() || len <= 0 {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(ptr as *const u8, len as usize).to_vec()
                };
                rows.push(LoginRow {
                    origin_url,
                    username,
                    password,
                });
            }
            (api.finalize)(stmt);
            (api.close)(handle);
        }
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_quotes_commas_and_newlines() {
        let rows = parse_csv(
            "name,url,username,password,note\r\n\"A, \"\"B\"\"\",https://a.example/login,user1,\"p,w\",x\r\nD,https://d.example,u2,pw2,\r\n",
        );
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[1][0], "A, \"B\"");
        assert_eq!(rows[1][1], "https://a.example/login");
        assert_eq!(rows[1][3], "p,w");
        assert_eq!(rows[2][2], "u2");
    }

    #[test]
    fn v10_blob_roundtrip_and_v20_reported() {
        use aes_gcm::aead::{Aead, KeyInit};
        use aes_gcm::{Aes256Gcm, Nonce};
        let key = [7u8; 32];
        let cipher = Aes256Gcm::new_from_slice(&key).unwrap();
        let nonce = [9u8; 12];
        let ct = cipher.encrypt(Nonce::from_slice(&nonce), b"hunter2".as_ref()).unwrap();
        let mut blob = b"v10".to_vec();
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&ct);
        match decrypt_chromium_blob(Some(&key), &blob) {
            PwOutcome::Ok(p) => assert_eq!(p, "hunter2"),
            _ => panic!("v10 should decrypt"),
        }
        // Wrong key → Failed, not garbage.
        assert!(matches!(decrypt_chromium_blob(Some(&[0u8; 32]), &blob), PwOutcome::Failed));
        assert!(matches!(decrypt_chromium_blob(None, &blob), PwOutcome::Failed));
        // App-Bound entries are counted, never mis-decrypted.
        assert!(matches!(decrypt_chromium_blob(Some(&key), b"v20\x00\x01\x02"), PwOutcome::AppBound));
        // Garbage (not DPAPI, not v10) → Failed. Windows-only: the non-Windows DPAPI stub
        // hands its input back unchanged, so it cannot classify an opaque blob here.
        #[cfg(windows)]
        assert!(matches!(decrypt_chromium_blob(Some(&key), b"junk"), PwOutcome::Failed));
        assert!(matches!(decrypt_chromium_blob(Some(&key), b""), PwOutcome::Empty));
    }

    #[test]
    fn csv_dir_import_scores_new_rows_only() {
        let dir = std::env::temp_dir().join(format!("rmb-import-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let csv = "name,url,username,password,note\nGitHub,https://github.com/login,alice,s3cret,\nRouter,http://192.168.1.2/,admin,pw,\n";
        std::fs::write(dir.join("Edge Passwords.csv"), csv).unwrap();
        std::fs::write(dir.join("shopping list.csv"), "a,b\n1,2\n").unwrap();

        let mut have = HashSet::new();
        let mut state = ImportState::default();
        let mut out = Vec::new();
        let mut summary = PwSummary::default();
        scan_csv_dir(&dir, &mut have, &mut state, &mut out, &mut summary);
        assert_eq!(out.len(), 2);
        assert_eq!(summary.added, 2);
        assert!(out.iter().any(|c| c.site == "github.com" && c.username == "alice" && c.password == "s3cret"));
        assert!(out.iter().any(|c| c.site == "192.168.1.2" && c.url == "http://192.168.1.2/"));

        // Second pass: the same file is skipped by fingerprint; a fresh export only adds new rows.
        let mut out2 = Vec::new();
        let mut summary2 = PwSummary::default();
        scan_csv_dir(&dir, &mut have, &mut state, &mut out2, &mut summary2);
        assert!(out2.is_empty());
        assert_eq!(summary2.added, 0);

        std::fs::write(
            dir.join("Edge Passwords.csv"),
            "name,url,username,password,note\nGitHub,https://github.com/login,alice,s3cret,\nMail,https://mail.example/,bob,pw3,\n",
        )
        .unwrap();
        // Make sure mtime/size differ even on coarse filesystems.
        let mut summary3 = PwSummary::default();
        scan_csv_dir(&dir, &mut have, &mut state, &mut out, &mut summary3);
        assert!(out.iter().any(|c| c.site == "mail.example" && c.username == "bob"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
