//! Account backup for rmb-shell (0.4.0): export the saved logins of bookmarked sites.
//!
//! The user story: "the accounts & passwords of my bookmarked sites, straight into my mailbox —
//! or one click to a local file". This module holds the pure, unit-testable parts:
//!
//! * `collect` — join the bookmark list with the encrypted vault: every credential whose host
//!   matches a bookmarked http(s) URL becomes a [`Row`] carrying the bookmark's folder / title /
//!   URL plus the vault's username / password / note.
//! * `build_csv` — RFC 4180 CSV (UTF-8 BOM + CRLF so Excel / WPS open Chinese correctly) with a
//!   header our own `import.rs` recognises (`网址` / `账号` / `密码`), so a backup file dropped
//!   into the download folder can be re-imported on a new PC with one click.
//! * `write_unique` — never overwrite an earlier backup (`…-2.csv`, `…-3.csv`, …).
//! * Membership (`license.json`): placeholder pricing ¥1 / year and ¥9.9 lifetime (see [`PLANS`]). Collection is
//!   **not** gated while `placeholder` is true ("付不付费都不影响使用"); the struct already
//!   carries the fields (plan / price / expires_at / placeholder) a real payment backend needs.
//! * Verified mailbox (`backup-account.json`): the address + token issued by the RMB Mail relay
//!   (`mail-relay/server.py` on OEC, `RMB_MAIL_API` overrides the base URL).
//! * `post_json` — tiny blocking HTTP/1.1 client used from worker threads for the relay API.

use crate::bookmarks::Bookmark;
use crate::vault::Credential;
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEFAULT_API: &str = "http://10.126.126.2:8096";
pub const PLAN_YEAR: &str = "year";
pub const PLAN_LIFETIME: &str = "lifetime";
pub const PRICE_YEAR: &str = "1";
pub const PRICE_LIFETIME: &str = "9.9";

/// One membership SKU. Both are one-off purchases (no auto-renewal). `cents` is the integer
/// minor-unit amount a future payment backend should charge (`price` stays as the display /
/// legacy string stored in `license.json`). Every label and number derives from [`PLANS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub id: &'static str,
    pub price: &'static str,
    pub cents: u32,
    pub unit: &'static str,
    pub days: Option<i64>,
    pub recommended: bool,
}

pub const PLANS: [Plan; 2] = [
    Plan { id: PLAN_YEAR, price: PRICE_YEAR, cents: 100, unit: "年", days: Some(365), recommended: false },
    Plan { id: PLAN_LIFETIME, price: PRICE_LIFETIME, cents: 990, unit: "终身", days: None, recommended: true },
];

pub fn plan(id: &str) -> Option<&'static Plan> {
    PLANS.iter().find(|p| p.id == id)
}

impl Plan {
    /// Compact label for status lines, e.g. `¥9.9 / 终身`.
    pub fn short_title(&self) -> String {
        format!("¥{} / {}", self.price, self.unit)
    }
    /// Button label, e.g. `¥9.9 / 终身（推荐）`.
    pub fn button_title(&self) -> String {
        format!("¥{} / {}{}", self.price, self.unit, if self.recommended { "（推荐）" } else { "" })
    }
}

pub const CSV_HEADER: [&str; 7] = ["收藏夹", "标题", "网址", "账号", "密码", "备注", "站点"];
/// Lifetime of a verified-mailbox token; keep in sync with `TOKEN_TTL` in `mail-relay/server.py`
/// (30 days). The window shows "N 天内有效" from this single constant.
pub const VERIFY_VALID_DAYS: i64 = 30;
/// Upper bound for one relay response (an outbox reply carries the whole .eml as base64).
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;

pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ------------------------------------------------------------------ collection

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub folder: String,
    pub title: String,
    pub url: String,
    pub username: String,
    pub password: String,
    pub note: String,
    pub site: String,
}

#[derive(Clone, Debug, Default)]
pub struct Collection {
    pub rows: Vec<Row>,
    pub bookmarks_total: usize,
    pub bookmarks_web: usize,
    pub vault_total: usize,
    pub folders: usize,
}

/// Join bookmarks with vault credentials: one row per credential that matches at least one
/// bookmarked http(s) site (exact host wins over a parent/child domain match; first bookmark
/// wins ties). Rows are ordered by folder, title, username for a stable readable backup.
fn starts_with_ignore_ascii(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(prefix))
}

fn is_web_url(url: &str) -> bool {
    let u = url.trim();
    starts_with_ignore_ascii(u, "https://") || starts_with_ignore_ascii(u, "http://")
}

pub fn collect(bookmarks: &[Bookmark], entries: &[Credential]) -> Collection {
    let mut c = Collection {
        bookmarks_total: bookmarks.len(),
        vault_total: entries.len(),
        ..Default::default()
    };
    for b in bookmarks {
        if is_web_url(&b.url) {
            c.bookmarks_web += 1;
        }
    }
    for e in entries {
        let mut best: Option<(u8, &Bookmark)> = None;
        for b in bookmarks {
            if !is_web_url(&b.url) {
                continue;
            }
            let url = b.url.trim();
            let score = crate::vault::score_for_url(e, url);
            if score == 0 {
                continue;
            }
            if best.map(|(s, _)| score > s).unwrap_or(true) {
                best = Some((score, b));
                if score == 2 {
                    break;
                }
            }
        }
        if let Some((_, b)) = best {
            c.rows.push(Row {
                folder: b.folder.clone().unwrap_or_default(),
                title: b.title.clone(),
                url: b.url.trim().to_string(),
                username: e.username.clone(),
                password: e.password.clone(),
                note: e.note.clone(),
                site: e.site.clone(),
            });
        }
    }
    c.rows.sort_by(|a, b| {
        a.folder
            .cmp(&b.folder)
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
            .then_with(|| a.username.cmp(&b.username))
    });
    // Distinct folders that actually contribute at least one backup row.
    let mut folders = std::collections::BTreeSet::new();
    for r in &c.rows {
        let f = r.folder.trim();
        folders.insert(if f.is_empty() { "收藏栏" } else { f });
    }
    c.folders = folders.len();
    c
}

// ------------------------------------------------------------------ CSV backup file

pub fn csv_escape(field: &str) -> String {
    let needs_quote = field.contains([',', '"', '\n', '\r'])
        || field.starts_with(' ')
        || field.ends_with(' ')
        || field.starts_with('\t')
        || field.ends_with('\t');
    if needs_quote {
        format!("\"{}\"", field.replace('"', "\"\""))
    } else {
        field.to_string()
    }
}

/// Description columns (folder / title / note) come from web pages and may start with a
/// spreadsheet formula trigger. Prefixing `'` makes Excel / WPS treat them as plain text.
/// Credentials (username / password / url / site) are written **byte-exact** — passwords
/// legitimately start with `-`, `+` or `@` and must survive a round trip unchanged.
fn csv_display_field(field: &str) -> String {
    if field.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        format!("'{field}")
    } else {
        field.to_string()
    }
}

/// UTF-8 BOM + header + CRLF rows. `导入` in `import.rs` understands the `网址/账号/密码` columns;
/// `scan_csv_dir` deliberately skips `RMB账号密码备份-*` files so a backup sitting in Downloads is
/// never auto-merged back into the vault (rename it, e.g. `restore.csv`, to restore on purpose).
pub fn build_csv(rows: &[Row]) -> String {
    let mut out = String::from("\u{feff}");
    out.push_str(&CSV_HEADER.join(","));
    out.push_str("\r\n");
    for r in rows {
        let display = [csv_display_field(&r.folder), csv_display_field(&r.title), csv_display_field(&r.note)];
        let fields = [
            display[0].as_str(),
            display[1].as_str(),
            r.url.as_str(),
            r.username.as_str(),
            r.password.as_str(),
            display[2].as_str(),
            r.site.as_str(),
        ];
        let line: Vec<String> = fields.iter().map(|f| csv_escape(f)).collect();
        out.push_str(&line.join(","));
        out.push_str("\r\n");
    }
    out
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalTime {
    pub year: i32,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
}

#[cfg(windows)]
fn local_now() -> LocalTime {
    #[repr(C)]
    struct SysTime {
        w_year: u16,
        w_month: u16,
        w_day_of_week: u16,
        w_day: u16,
        w_hour: u16,
        w_minute: u16,
        w_second: u16,
        w_milliseconds: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(lp_system_time: *mut SysTime);
    }
    let mut st = SysTime {
        w_year: 0,
        w_month: 0,
        w_day_of_week: 0,
        w_day: 0,
        w_hour: 0,
        w_minute: 0,
        w_second: 0,
        w_milliseconds: 0,
    };
    unsafe {
        GetLocalTime(&mut st);
    }
    LocalTime {
        year: st.w_year as i32,
        month: st.w_month as u32,
        day: st.w_day as u32,
        hour: st.w_hour as u32,
        minute: st.w_minute as u32,
    }
}

#[cfg(not(windows))]
fn local_now() -> LocalTime {
    // UTC fallback (only used off Windows; the product ships for Windows).
    let secs = now_unix().max(0);
    let days = secs / 86400;
    let rem = secs % 86400;
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;
    LocalTime {
        year,
        month: m as u32,
        day: d as u32,
        hour: (rem / 3600) as u32,
        minute: ((rem % 3600) / 60) as u32,
    }
}

/// `RMB账号密码备份-YYYYMMDD-HHMM.csv` (the name contains 密码 so `import.rs` will pick it up).
pub fn filename_for(t: LocalTime) -> String {
    format!(
        "RMB账号密码备份-{:04}{:02}{:02}-{:02}{:02}.csv",
        t.year, t.month, t.day, t.hour, t.minute
    )
}

pub fn filename_now() -> String {
    filename_for(local_now())
}

/// Write `data` to `dir/filename` without overwriting: adds `-2`, `-3`, … before the extension.
pub fn write_unique(dir: &Path, filename: &str, data: &[u8]) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("无法创建目录 {}：{e}", dir.display()))?;
    let name = filename.rsplit(['/', '\\']).next().unwrap_or(filename).trim();
    let name = if name.is_empty() { "RMB账号密码备份.csv" } else { name };
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    for i in 1..500 {
        let candidate = if i == 1 {
            dir.join(format!("{stem}{ext}"))
        } else {
            dir.join(format!("{stem}-{i}{ext}"))
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(mut f) => {
                if let Err(e) = f.write_all(data) {
                    drop(f);
                    let _ = std::fs::remove_file(&candidate);
                    return Err(format!("写入 {} 失败：{e}", candidate.display()));
                }
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("无法写入 {}：{e}", candidate.display())),
        }
    }
    Err("同名备份文件过多，请先整理下载目录".into())
}

// ------------------------------------------------------------------ placeholder membership

/// Persisted to `<profile>/license.json`. `placeholder: true` means no payment was collected
/// (the checkout is a placeholder) and the feature stays fully usable.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct License {
    #[serde(default)]
    pub plan: Option<String>,
    #[serde(default)]
    pub price: Option<String>,
    #[serde(default)]
    pub activated_at: Option<i64>,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub placeholder: bool,
}

pub fn load_license(dir: &Path) -> License {
    std::fs::read_to_string(dir.join("license.json"))
        .ok()
        .and_then(|s| serde_json::from_str::<License>(&s).ok())
        .unwrap_or_default()
}

/// Write `<name>.tmp` then rename over the target, so a crash never leaves a truncated JSON.
fn write_atomic(dir: &Path, name: &str, data: &[u8]) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let target = dir.join(name);
    let tmp = dir.join(format!("{name}.{}.tmp", std::process::id()));
    if std::fs::write(&tmp, data).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    if std::fs::rename(&tmp, &target).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    true
}

pub fn save_license(dir: &Path, lic: &License) -> bool {
    let Ok(json) = serde_json::to_string_pretty(lic) else {
        return false;
    };
    write_atomic(dir, "license.json", json.as_bytes())
}

/// Record the plan the user picked. Purely a placeholder: no money moves, nothing is locked.
pub fn activate_placeholder(dir: &Path, plan_id: &str, now: i64) -> Option<License> {
    let p = plan(plan_id)?;
    let lic = License {
        plan: Some(p.id.to_string()),
        price: Some(p.price.to_string()),
        activated_at: Some(now),
        expires_at: p.days.map(|d| now + d * 86400),
        placeholder: true,
    };
    if save_license(dir, &lic) {
        Some(lic)
    } else {
        None
    }
}

impl License {
    /// Whether a licence is currently valid. Placeholder licences always allow use
    /// ("实际用户付不付都不影响使用"); a future real (non-placeholder) licence is checked
    /// against `expires_at` — kept ready for the real payment backend, covered by unit tests.
    #[allow(dead_code)]
    pub fn is_active(&self, now: i64) -> bool {
        if self.placeholder {
            return true;
        }
        match self.plan.as_deref() {
            Some(PLAN_LIFETIME) => true,
            Some(PLAN_YEAR) => self.expires_at.map(|t| t > now).unwrap_or(false),
            _ => false,
        }
    }

    pub fn plan_title(&self) -> String {
        self.plan
            .as_deref()
            .and_then(plan)
            .map(|p| p.short_title())
            .unwrap_or_else(|| "未选择方案".to_string())
    }

    pub fn status_line(&self) -> String {
        match (self.plan.as_deref(), self.placeholder) {
            (None, _) => "内测期间免费：未选方案，全部功能可用".to_string(),
            (Some(_), true) => format!(
                "已选：{}（内测占位，未扣款），全部功能可用",
                self.plan_title()
            ),
            (Some(p), false) => {
                let Some(name) = plan(p).map(|pl| pl.short_title()) else {
                    return "已开通".to_string();
                };
                match self.expires_at {
                    Some(t) if t <= now_unix() => format!("已到期：{name} · 续费后可继续使用"),
                    _ => format!("已开通：{name}"),
                }
            }
        }
    }
}

// ------------------------------------------------------------------ verified mailbox

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct Verified {
    #[serde(default)]
    pub email: String,
    #[serde(default)]
    pub token: String,
    #[serde(default)]
    pub verified_at: i64,
}

pub fn load_verified(dir: &Path) -> Option<Verified> {
    let v: Verified = serde_json::from_str(&std::fs::read_to_string(dir.join("backup-account.json")).ok()?).ok()?;
    if v.email.is_empty() || v.token.is_empty() {
        None
    } else {
        Some(v)
    }
}

pub fn save_verified(dir: &Path, v: &Verified) -> bool {
    match serde_json::to_string_pretty(v) {
        Ok(json) => write_atomic(dir, "backup-account.json", json.as_bytes()),
        Err(_) => false,
    }
}

pub fn clear_verified(dir: &Path) {
    let _ = std::fs::remove_file(dir.join("backup-account.json"));
}

/// `verified_at` is a local epoch second; older records (or a clock that moved backwards) are
/// treated as valid — the relay still rejects an expired token, this is only a fast local hint.
pub fn verified_valid(v: &Verified, now: i64) -> bool {
    now.saturating_sub(v.verified_at) < VERIFY_VALID_DAYS * 86400
}

/// Log-safe form of an address: `n***@qq.com` (never write the full mailbox to stderr logs).
pub fn mask_email(email: &str) -> String {
    match email.split_once('@') {
        Some((local, domain)) if !domain.is_empty() => {
            let first = local.chars().next().map(|c| c.to_string()).unwrap_or_default();
            format!("{first}***@{domain}")
        }
        _ => "***".to_string(),
    }
}

pub fn normalize_email(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// Same rule as `EMAIL_RE` in `mail-relay/server.py` (ASCII local part, dot-separated labels,
/// alphabetic TLD of 2..=63 chars) so the window never accepts an address the relay then rejects.
pub fn is_valid_email(raw: &str) -> bool {
    let e = raw.trim();
    if e.is_empty() || e.len() > 254 || !e.is_ascii() {
        return false;
    }
    let Some((local, domain)) = e.split_once('@') else {
        return false;
    };
    if local.is_empty() || local.len() > 64 || domain.is_empty() || domain.contains('@') {
        return false;
    }
    let local_ok = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+/=?^_`{|}~-.".contains(&b);
    if !local.bytes().all(local_ok) {
        return false;
    }
    let labels: Vec<&str> = domain.split('.').collect();
    let Some((tld, rest)) = labels.split_last() else {
        return false;
    };
    if rest.is_empty() || !(2..=63).contains(&tld.len()) || !tld.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    rest.iter().all(|l| {
        !l.is_empty()
            && l.len() <= 63
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

// ------------------------------------------------------------------ relay HTTP client

#[derive(Clone, Debug)]
pub struct ApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

pub fn api_base() -> String {
    std::env::var("RMB_MAIL_API")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_API.to_string())
}

fn http_post(base: &str, path: &str, body: &str, timeout: Duration) -> Result<(u16, String), String> {
    let rest = base
        .strip_prefix("http://")
        .ok_or_else(|| "RMB_MAIL_API 仅支持 http:// 地址".to_string())?;
    let (auth, prefix) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if auth.is_empty() {
        return Err("备份服务地址无效".into());
    }
    let (host, port) = if let Some(rest) = auth.strip_prefix('[') {
        // IPv6 literal: [::1] or [::1]:8096
        let Some((h, after)) = rest.split_once(']') else {
            return Err("备份服务地址无效".into());
        };
        if after.is_empty() {
            (h, 80u16)
        } else if let Some(p) = after.strip_prefix(':') {
            (h, p.parse::<u16>().map_err(|_| "备份服务端口无效".to_string())?)
        } else {
            return Err("备份服务地址无效".into());
        }
    } else {
        match auth.rfind(':') {
            Some(i) => {
                let p: u16 = auth[i + 1..].parse().map_err(|_| "备份服务端口无效".to_string())?;
                (&auth[..i], p)
            }
            None => (auth, 80u16),
        }
    };
    let full_path = format!("{}{}", prefix.trim_end_matches('/'), path);
    let addr = if host.contains(':') { format!("[{host}]:{port}") } else { format!("{host}:{port}") };
    let sock = addr
        .to_socket_addrs()
        .map_err(|e| format!("无法解析邮件服务地址 {addr}：{e}"))?
        .next()
        .ok_or_else(|| format!("无法解析邮件服务地址 {addr}"))?;
    let mut stream = TcpStream::connect_timeout(&sock, Duration::from_secs(4))
        .map_err(|e| format!("无法连接邮件服务 {addr}：{e}"))?;
    stream.set_read_timeout(Some(timeout)).ok();
    stream.set_write_timeout(Some(Duration::from_secs(10))).ok();
    let req = format!(
        "POST {full_path} HTTP/1.1\r\nHost: {auth}\r\nContent-Type: application/json; charset=utf-8\r\nAccept: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream
        .write_all(req.as_bytes())
        .and_then(|_| stream.write_all(body.as_bytes()))
        .and_then(|_| stream.flush())
        .map_err(|e| format!("发送邮件请求失败：{e}"))?;
    let mut raw = Vec::new();
    // The relay always answers with Content-Length + Connection: close; cap the read so a
    // misbehaving server cannot exhaust memory.
    (&stream)
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut raw)
        .map_err(|e| format!("读取邮件服务响应失败：{e}"))?;
    if raw.len() as u64 > MAX_RESPONSE_BYTES {
        return Err("邮件服务响应过大".to_string());
    }
    let text = String::from_utf8_lossy(&raw);
    let (head, resp_body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| "邮件服务响应格式异常".to_string())?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "邮件服务响应状态异常".to_string())?;
    Ok((status, resp_body.to_string()))
}

/// POST a JSON payload to the relay and return the parsed JSON object. HTTP errors carry the
/// relay's `{code, error}` fields. Blocking — call from a worker thread, never the UI thread.
pub fn post_json(base: &str, path: &str, payload: &serde_json::Value) -> Result<serde_json::Value, ApiError> {
    let body = serde_json::to_string(payload).unwrap_or_else(|_| "{}".to_string());
    let (status, text) = http_post(base, path, &body, Duration::from_secs(25)).map_err(|msg| ApiError {
        status: 0,
        code: "unreachable".into(),
        message: msg,
    })?;
    let parsed: serde_json::Value = serde_json::from_str(&text).map_err(|_| ApiError {
        status,
        code: "bad_response".into(),
        message: "邮件服务返回了无法识别的内容".into(),
    })?;
    if status == 200 && parsed.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        return Ok(parsed);
    }
    let code = parsed.get("code").and_then(|v| v.as_str()).unwrap_or("error").to_string();
    let message = parsed
        .get("error")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("邮件服务返回错误（HTTP {status}）"));
    Err(ApiError { status, code, message })
}

pub fn b64_encode(data: &[u8]) -> String {
    B64.encode(data)
}

pub fn b64_decode(text: &str) -> Option<Vec<u8>> {
    B64.decode(text.trim()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bm(title: &str, url: &str, folder: Option<&str>) -> Bookmark {
        Bookmark {
            title: title.into(),
            url: url.into(),
            folder: folder.map(|s| s.into()),
            edited: false,
        }
    }

    fn cred(site: &str, url: &str, user: &str, pass: &str) -> Credential {
        Credential {
            site: site.into(),
            url: url.into(),
            username: user.into(),
            password: pass.into(),
            note: String::new(),
        }
    }

    #[test]
    fn collect_matches_only_bookmarked_hosts() {
        let bookmarks = vec![
            bm("汇付", "https://dashboard.huifu.com/login", Some("360收藏夹/易分钱")),
            bm("汇付首页", "https://huifu.com/", Some("360收藏夹")),
            bm("GitHub", "HTTPS://github.com/login", Some("360极速浏览器/工作")),
            bm("新标签", "about:blank", None),
            bm("本地文件", "file:///D:/a.html", None),
        ];
        let entries = vec![
            cred("dashboard.huifu.com", "https://dashboard.huifu.com/", "alice", "p1"),
            cred("huifu.com", "https://huifu.com/", "bob", "p2"),
            cred("github.com", "https://github.com/login", "octo", "p3"),
            cred("unbookmarked.example", "https://unbookmarked.example/", "zed", "p4"),
            cred("Router", "", "admin", "p5"),
        ];
        let c = collect(&bookmarks, &entries);
        assert_eq!(c.bookmarks_total, 5);
        assert_eq!(c.bookmarks_web, 3);
        assert_eq!(c.vault_total, 5);
        assert_eq!(c.folders, 3);
        // 3 credentials match a bookmark (unbookmarked.example and Router are dropped).
        assert_eq!(c.rows.len(), 3);
        let users: Vec<&str> = c.rows.iter().map(|r| r.username.as_str()).collect();
        assert_eq!(users, vec!["bob", "alice", "octo"]);
        // folder order: 360收藏夹 < 360收藏夹/易分钱 < 360极速浏览器/工作
        assert_eq!(c.rows[0].folder, "360收藏夹");
        assert_eq!(c.rows[0].url, "https://huifu.com/");
        assert_eq!(c.rows[1].folder, "360收藏夹/易分钱");
        assert_eq!(c.rows[1].title, "汇付");
        assert_eq!(c.rows[2].folder, "360极速浏览器/工作");
        assert_eq!(c.rows[2].password, "p3");
        // Scheme match is case-insensitive; URL is kept as bookmarked.
        assert_eq!(c.rows[2].url, "HTTPS://github.com/login");
        // IPv6 literals: the host must be the address inside brackets, not "[".
        assert_eq!(crate::vault::host_of("http://[::1]:8080/login"), Some("::1".into()));
    }

    #[test]
    fn csv_display_columns_are_formula_safe_but_secrets_are_exact() {
        let rows = vec![Row {
            folder: "@SUM(1,1)".into(),
            title: "=cmd|' /C calc'!A0".into(),
            url: "https://a.example/".into(),
            username: "+8613800000000".into(),
            password: "-p@ss=1".into(),
            note: "\t-2+3".into(),
            site: "a.example".into(),
        }];
        let csv = build_csv(&rows);
        let parsed = crate::import::parse_csv(csv.trim_start_matches('\u{feff}'));
        let r = &parsed[1];
        // Display-only columns get a leading apostrophe so spreadsheets keep them as text.
        assert_eq!(r[0], "'@SUM(1,1)");
        assert_eq!(r[1], "'=cmd|' /C calc'!A0");
        assert_eq!(r[5], "'\t-2+3");
        // Secrets and identifiers are byte-exact: starting with + - @ must not be altered.
        assert_eq!(r[3], "+8613800000000");
        assert_eq!(r[4], "-p@ss=1");
        assert_eq!(r[2], "https://a.example/");
        assert_eq!(r[6], "a.example");
    }

    #[test]
    fn csv_quotes_and_headers() {
        let rows = vec![Row {
            folder: "360收藏夹/易分钱".into(),
            title: "A, \"B\"".into(),
            url: "https://a.example/?x=1&y=2".into(),
            username: "user,one".into(),
            password: " p@ss\nline2 ".into(),
            note: "line1\r\nline2".into(),
            site: "a.example".into(),
        }];
        let csv = build_csv(&rows);
        assert!(csv.starts_with("\u{feff}收藏夹,标题,网址,账号,密码,备注,站点\r\n"));
        assert!(csv.contains("\"A, \"\"B\"\"\""));
        assert!(csv.contains(",\" p@ss\nline2 \",\"line1\r\nline2\",a.example\r\n"));
        // Our importer's parser sees exactly 7 columns with the original values.
        let parsed = crate::import::parse_csv(csv.trim_start_matches('\u{feff}'));
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0], CSV_HEADER);
        assert_eq!(parsed[1][0], rows[0].folder);
        assert_eq!(parsed[1][1], rows[0].title);
        assert_eq!(parsed[1][3], rows[0].username);
        assert_eq!(parsed[1][4], rows[0].password);
        assert_eq!(parsed[1][5], rows[0].note);
        // Header aliases recognised by import.rs: 网址 / 账号 / 密码 columns exist.
        let h = &parsed[0];
        assert!(h.iter().any(|c| c.contains("网址")));
        assert!(h.iter().any(|c| c.contains("账号")));
        assert!(h.iter().any(|c| c.contains("密码")));
    }

    #[test]
    fn filename_and_write_unique() {
        let name = filename_for(LocalTime { year: 2026, month: 12, day: 22, hour: 22, minute: 45 });
        assert_eq!(name, "RMB账号密码备份-20261222-2245.csv");
        let dir = std::env::temp_dir().join(format!("rmb-backup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let p1 = write_unique(&dir, &name, b"one").unwrap();
        let p2 = write_unique(&dir, &name, b"two").unwrap();
        let p3 = write_unique(&dir, "mail.eml", b"eml").unwrap();
        assert_eq!(p1.file_name().unwrap().to_string_lossy(), name);
        assert_eq!(p2.file_name().unwrap().to_string_lossy(), "RMB账号密码备份-20261222-2245-2.csv");
        assert_eq!(p3.file_name().unwrap().to_string_lossy(), "mail.eml");
        assert_eq!(std::fs::read(&p1).unwrap(), b"one");
        assert_eq!(std::fs::read(&p2).unwrap(), b"two");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn email_validation() {
        for ok in ["a@b.co", "first.last+tag@sub.example.com", "NAME@QQ.COM", " x@y.io "] {
            assert!(is_valid_email(ok), "{ok} should be valid");
        }
        for bad in [
            "", "plain", "a@b", "@b.com", "a@.com", "a@b..com", "a b@c.com", "a@b.c", "a@@b.com",
            "a@b.com.", "用户@qq.com", "a@b.12", "a@-b.com", "a@b-.com",
        ] {
            assert!(!is_valid_email(bad), "{bad} should be invalid");
        }
        assert_eq!(normalize_email("  Alice@Example.COM "), "alice@example.com");
    }

    #[test]
    fn placeholder_pricing_never_blocks_use() {
        let dir = std::env::temp_dir().join(format!("rmb-license-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let empty = load_license(&dir);
        assert!(empty.plan.is_none());
        assert!(!empty.is_active(100)); // nothing picked yet -> only placeholder flow unlocks
        let now = 1_800_000_000i64;
        let y = activate_placeholder(&dir, PLAN_YEAR, now).unwrap();
        assert_eq!(y.plan.as_deref(), Some("year"));
        assert_eq!(y.price.as_deref(), Some("1"));
        assert_eq!(y.expires_at, Some(now + 365 * 86400));
        assert!(y.placeholder);
        assert!(y.is_active(now + 10 * 365 * 86400), "placeholder year plan never locks the user out");
        assert!(y.status_line().contains("¥1 / 年"));
        let l = activate_placeholder(&dir, PLAN_LIFETIME, now).unwrap();
        assert_eq!(l.price.as_deref(), Some("9.9"));
        assert_eq!(l.expires_at, None);
        assert!(l.status_line().contains("¥9.9 / 终身"));
        assert!(l.status_line().contains("未扣款"), "placeholder licences must say they were not charged");
        assert_eq!(l.status_line(), "已选：¥9.9 / 终身（内测占位，未扣款），全部功能可用");
        assert_eq!(load_license(&dir).plan.as_deref(), Some("lifetime"));
        assert!(activate_placeholder(&dir, "weird", now).is_none());
        // All labels / amounts come from the single PLANS table.
        assert_eq!(plan(PLAN_YEAR).unwrap().button_title(), "¥1 / 年");
        assert_eq!(plan(PLAN_LIFETIME).unwrap().button_title(), "¥9.9 / 终身（推荐）");
        assert_eq!(plan(PLAN_YEAR).unwrap().cents, 100);
        assert_eq!(plan(PLAN_LIFETIME).unwrap().cents, 990);
        // A real (non-placeholder) licence would be enforced by expiry.
        let real_year = License { plan: Some(PLAN_YEAR.into()), price: Some("1".into()), activated_at: Some(now), expires_at: Some(now + 365 * 86400), placeholder: false };
        assert!(real_year.is_active(now + 100));
        assert!(!real_year.is_active(now + 366 * 86400));
        let real_life = License { plan: Some(PLAN_LIFETIME.into()), placeholder: false, ..Default::default() };
        assert!(real_life.is_active(now + 100 * 365 * 86400));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verified_roundtrip() {
        let dir = std::env::temp_dir().join(format!("rmb-verified-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(load_verified(&dir).is_none());
        let v = Verified { email: "alice@example.com".into(), token: "v1.abc.1.def".into(), verified_at: 42 };
        assert!(save_verified(&dir, &v));
        assert_eq!(load_verified(&dir), Some(v.clone()));
        clear_verified(&dir);
        assert!(load_verified(&dir).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn verified_window_and_log_masking() {
        let v = Verified { email: "alice@example.com".into(), token: "t".into(), verified_at: 1_000 };
        let day = 86400;
        assert!(verified_valid(&v, 1_000));
        assert!(verified_valid(&v, 1_000 + VERIFY_VALID_DAYS * day - 1));
        assert!(!verified_valid(&v, 1_000 + VERIFY_VALID_DAYS * day));
        // Local clock slightly behind verified_at must not lock the user out.
        assert!(verified_valid(&v, 900));
        assert_eq!(mask_email("alice@example.com"), "a***@example.com");
        assert_eq!(mask_email("@example.com"), "***@example.com");
        assert_eq!(mask_email("no-at-sign"), "***");
    }
}
