//! Password vault for rmb-shell.
//!
//! * Entries are serialized as JSON and encrypted with AES-256-GCM using a random 256-bit
//!   vault key (`<profile>/vault.key`).
//! * On Windows the vault key is wrapped with DPAPI (CurrentUser scope), so it can only be
//!   read by the same Windows user account on the same machine — the vault unlocks silently
//!   on startup, similar to Chrome's os_crypt.
//! * The encrypted payload lives in `<profile>/vault.json` as
//!   `{"v":1,"alg":"AES-256-GCM","nonce":"<b64>","data":"<b64>"}`.
//! * `autofill_script` builds the JavaScript injected into a page to fill the login form.

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Credential {
    /// Display name / host, e.g. "example.com" or "GitHub".
    pub site: String,
    /// Optional full URL used for matching (falls back to `site`).
    #[serde(default)]
    pub url: String,
    pub username: String,
    pub password: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Serialize, Deserialize)]
struct VaultFile {
    v: u32,
    alg: String,
    nonce: String,
    data: String,
}

#[derive(Serialize, Deserialize)]
struct Plain {
    entries: Vec<Credential>,
}

fn key_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("vault.key")
}

fn vault_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("vault.json")
}

/// Load the vault key, creating a fresh random one (wrapped with DPAPI on Windows) if needed.
pub fn load_or_create_key(profile_dir: &Path) -> Option<[u8; 32]> {
    let kp = key_path(profile_dir);
    if let Ok(raw) = std::fs::read(&kp) {
        if let Some(k) = unprotect(&raw) {
            if k.len() == 32 {
                let mut out = [0u8; 32];
                out.copy_from_slice(&k);
                return Some(out);
            }
        }
    }
    let mut fresh = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut fresh);
    let wrapped = protect(&fresh)?;
    let _ = std::fs::create_dir_all(profile_dir);
    std::fs::write(&kp, wrapped).ok()?;
    Some(fresh)
}

/// Load all credentials. A missing or undecryptable vault yields an empty list.
pub fn load(profile_dir: &Path, key: &[u8; 32]) -> Vec<Credential> {
    let Ok(text) = std::fs::read_to_string(vault_path(profile_dir)) else {
        return Vec::new();
    };
    let Ok(file) = serde_json::from_str::<VaultFile>(&text) else {
        return Vec::new();
    };
    if file.v != 1 || file.alg != "AES-256-GCM" {
        return Vec::new();
    }
    let (Ok(nonce), Ok(data)) = (B64.decode(file.nonce), B64.decode(file.data)) else {
        return Vec::new();
    };
    if nonce.len() != 12 {
        return Vec::new();
    }
    let cipher = Aes256Gcm::new_from_slice(key).ok();
    let Some(cipher) = cipher else {
        return Vec::new();
    };
    let Ok(plain) = cipher.decrypt(Nonce::from_slice(&nonce), data.as_slice()) else {
        return Vec::new();
    };
    serde_json::from_slice::<Plain>(&plain)
        .map(|p| p.entries)
        .unwrap_or_default()
}

/// Encrypt and write all credentials atomically-ish (temp file + rename).
pub fn save(profile_dir: &Path, key: &[u8; 32], entries: &[Credential]) -> bool {
    let Ok(cipher) = Aes256Gcm::new_from_slice(key) else {
        return false;
    };
    let mut nonce = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let Ok(plain) = serde_json::to_vec(&Plain {
        entries: entries.to_vec(),
    }) else {
        return false;
    };
    let Ok(data) = cipher.encrypt(Nonce::from_slice(&nonce), plain.as_slice()) else {
        return false;
    };
    let file = VaultFile {
        v: 1,
        alg: "AES-256-GCM".to_string(),
        nonce: B64.encode(nonce),
        data: B64.encode(data),
    };
    let Ok(json) = serde_json::to_string_pretty(&file) else {
        return false;
    };
    let _ = std::fs::create_dir_all(profile_dir);
    let tmp = profile_dir.join("vault.json.tmp");
    if std::fs::write(&tmp, json).is_err() {
        return false;
    }
    std::fs::rename(&tmp, vault_path(profile_dir)).is_ok()
}

/// Lower-case host name of an http(s)/file URL without a leading `www.`.
pub fn host_of(url: &str) -> Option<String> {
    let u = url.trim();
    let rest = u.split_once("://").map(|(_, r)| r)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = authority.rsplit('@').next().unwrap_or(authority);
    // Bracketed IPv6 literal (`[::1]:8080`) keeps the address inside the brackets.
    let host = if let Some(rest) = hostport.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        hostport.split(':').next().unwrap_or(hostport)
    };
    let host = host.trim().to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

fn site_host(cred: &Credential) -> Option<String> {
    if let Some(h) = host_of(&cred.url) {
        return Some(h);
    }
    // A bare hostname (no scheme) in `site` also counts.
    let s = cred.site.trim().to_ascii_lowercase();
    let s = s.strip_prefix("www.").unwrap_or(&s).trim_end_matches('/').to_string();
    if s.contains('.') && !s.contains(' ') && !s.contains('/') {
        Some(s)
    } else {
        None
    }
}

/// Score how well a credential matches a host: 2 = exact host, 1 = parent/child domain.
fn match_score(cred: &Credential, host: &str) -> u8 {
    let Some(site) = site_host(cred) else {
        return 0;
    };
    if site == host {
        return 2;
    }
    if site.len() > 3 && host.ends_with(&format!(".{site}")) {
        return 1;
    }
    if host.len() > 3 && site.ends_with(&format!(".{host}")) {
        return 1;
    }
    0
}

/// Match score of a credential against a URL: 2 = exact host, 1 = parent/child domain, 0 = no.
/// Used by `backup` to join bookmarked sites with saved logins.
pub fn score_for_url(cred: &Credential, url: &str) -> u8 {
    match host_of(url) {
        Some(h) => match_score(cred, &h),
        None => 0,
    }
}

/// Best credential for a page URL (exact host wins over subdomain matches; first wins ties).
pub fn find_for_url<'a>(entries: &'a [Credential], url: &str) -> Option<&'a Credential> {
    let host = host_of(url)?;
    let mut best: Option<(u8, &Credential)> = None;
    for c in entries {
        let score = match_score(c, &host);
        if score == 0 {
            continue;
        }
        if best.map(|(s, _)| score > s).unwrap_or(true) {
            best = Some((score, c));
        }
        if score == 2 && best.map(|(s, _)| s == 2).unwrap_or(false) {
            break;
        }
    }
    best.map(|(_, c)| c)
}

fn is_ip_literal(host: &str) -> bool {
    host.parse::<std::net::IpAddr>().is_ok()
}

/// Last two DNS labels of a host (the rough registrable site), used to recognise login
/// iframes on a sibling subdomain such as `passport.aliyun.com` for a credential saved on
/// `account.aliyun.com`. `shortcut:` two-label comparison; multi-part public suffixes such as
/// `.co.uk` just get a wider key. The credential itself is still chosen by the top-level URL.
fn site_base(host: &str) -> Option<String> {
    if is_ip_literal(host) {
        return None;
    }
    let parts: Vec<&str> = host.split('.').filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return None;
    }
    Some(format!(
        "{}.{}",
        parts[parts.len() - 2],
        parts[parts.len() - 1]
    ))
}

/// May a credential matched for the top-level page be injected into this frame host?
/// Exact/subdomain matches pass; sibling hosts under the same site base pass (cross-origin
/// login iframes); IP literals and unrelated domains are refused.
pub fn same_site_for_frame(cred: &Credential, frame_host: &str) -> bool {
    if match_score(cred, frame_host) > 0 {
        return true;
    }
    let Some(site) = site_host(cred) else {
        return false;
    };
    match (site_base(&site), site_base(frame_host)) {
        (Some(a), Some(b)) => a == b,
        _ => false,
    }
}

/// Subframes worth injecting the login script into: same-site frames whose URL looks like a
/// login / auth endpoint. Keeps the password script out of unrelated same-domain iframes
/// (marketing widgets, chat, …).
pub fn frame_may_host_login(frame_url: &str) -> bool {
    let Some(host) = host_of(frame_url) else {
        return false;
    };
    let rest = frame_url.split_once("://").map(|(_, r)| r).unwrap_or("");
    let hay = format!("{host}/{rest}").to_ascii_lowercase();
    [
        "login", "signin", "sign-in", "passport", "auth", "account", "sso",
    ]
    .iter()
    .any(|k| hay.contains(k))
}

fn js_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

/// JavaScript that fills the login form on the current page. SPA / iframe login pages render
/// their password field after `load_end`, so the script polls for up to ~12 s (40 × 300 ms).
/// It refuses to overwrite a password the user already typed and flashes filled fields.
pub fn autofill_script(username: &str, password: &str) -> String {
    format!(
        r#"(function(){{
  try {{
    var tries = 0, timer = 0, done = false;
    var visible = function(e){{
      var r = e.getBoundingClientRect();
      var st = window.getComputedStyle(e);
      return r.width > 0 && r.height > 0 && st.visibility !== 'hidden' && st.display !== 'none' && !e.disabled && !e.readOnly;
    }};
    var setVal = function(el, v) {{
      var d = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value');
      d.set.call(el, v);
      el.dispatchEvent(new Event('input', {{bubbles: true}}));
      el.dispatchEvent(new Event('change', {{bubbles: true}}));
    }};
    var flash = function(el) {{
      var prev = el.style.backgroundColor;
      el.style.backgroundColor = '#fff8c5';
      setTimeout(function(){{ el.style.backgroundColor = prev; }}, 2500);
    }};
    var stop = function(){{ done = true; if (timer) {{ clearInterval(timer); timer = 0; }} }};
    var attempt = function() {{
      tries++;
      try {{
        var pws = Array.prototype.slice.call(document.querySelectorAll('input[type=password]')).filter(visible);
        if (!pws.length) {{
          if (tries >= 40) stop();
          return;
        }}
        var pw = pws[0];
        if (pw.value) {{ stop(); return; }}
        var scope = pw.form || document;
        var texts = Array.prototype.slice.call(scope.querySelectorAll('input')).filter(function(e){{
          var t = (e.getAttribute('type') || 'text').toLowerCase();
          return (t === 'text' || t === 'email' || t === 'tel' || t === '') && visible(e) && e !== pw;
        }});
        var user = null;
        for (var i = 0; i < texts.length; i++) {{
          if (texts[i].compareDocumentPosition(pw) & Node.DOCUMENT_POSITION_FOLLOWING) user = texts[i];
        }}
        if (!user) {{
          user = texts.filter(function(e){{ return /user|email|account|login|name/i.test((e.name || '') + ' ' + (e.id || '') + ' ' + (e.placeholder || '')); }})[0] || null;
        }}
        if (user && !user.value) {{ setVal(user, {username}); flash(user); }}
        setVal(pw, {password}); flash(pw);
        stop();
      }} catch (e) {{ stop(); }}
    }};
    attempt();
    if (!done && tries < 40) timer = setInterval(attempt, 300);
  }} catch (e) {{}}
  return 'armed';
}})()"#,
        username = js_string(username),
        password = js_string(password),
    )
}

// ---------------------------------------------------------------- save-password capture

fn never_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("vault-never.json")
}

/// Hosts the user chose "从不保存" for.
pub fn load_never(profile_dir: &Path) -> Vec<String> {
    std::fs::read_to_string(never_path(profile_dir))
        .ok()
        .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
        .unwrap_or_default()
}

pub fn save_never(profile_dir: &Path, list: &[String]) {
    if let Ok(json) = serde_json::to_string_pretty(list) {
        let _ = std::fs::create_dir_all(profile_dir);
        let _ = std::fs::write(never_path(profile_dir), json);
    }
}

pub fn is_never(profile_dir: &Path, host: &str) -> bool {
    let h = host.trim().to_ascii_lowercase();
    load_never(profile_dir)
        .iter()
        .any(|x| x.eq_ignore_ascii_case(&h))
}

pub fn add_never(profile_dir: &Path, host: &str) {
    let h = host.trim().to_ascii_lowercase();
    if h.is_empty() {
        return;
    }
    let mut list = load_never(profile_dir);
    if !list.iter().any(|x| x.eq_ignore_ascii_case(&h)) {
        list.push(h);
        save_never(profile_dir, &list);
    }
}

/// JavaScript injected into pages to report a filled login form right before it is submitted.
/// The shell sees it through the `RMB_PW_CAPTURE:` console line (DisplayHandler). One report
/// per page load; only visible password fields count.
pub fn capture_script() -> String {
    r#"(function(){
  try {
    // Runs in the main frame and in login iframes (the shell only injects into those).
    if (window.__rmbCaptureArmed) return 'armed';
    window.__rmbCaptureArmed = true;
    var sent = false;
    var visible = function(e){
      var r = e.getBoundingClientRect();
      var st = window.getComputedStyle(e);
      return r.width > 0 && r.height > 0 && st.visibility !== 'hidden' && st.display !== 'none';
    };
    var collect = function(){
      var pws = Array.prototype.slice.call(document.querySelectorAll('input[type=password]')).filter(visible);
      if (!pws.length) return null;
      var pw = null;
      for (var i = 0; i < pws.length; i++) { if (pws[i].value) { pw = pws[i]; } }
      if (!pw || !pw.value) return null;
      var scope = pw.form || document;
      var texts = Array.prototype.slice.call(scope.querySelectorAll('input')).filter(function(e){
        var t = (e.getAttribute('type') || 'text').toLowerCase();
        return (t === 'text' || t === 'email' || t === 'tel' || t === '') && visible(e) && e !== pw;
      });
      var user = null;
      for (var j = 0; j < texts.length; j++) {
        if (texts[j].compareDocumentPosition(pw) & Node.DOCUMENT_POSITION_FOLLOWING) user = texts[j];
      }
      if (!user) {
        user = texts.filter(function(e){ return /user|email|account|login|name|phone|mobile/i.test((e.name || '') + ' ' + (e.id || '') + ' ' + (e.placeholder || '')); })[0] || null;
      }
      return { u: user ? String(user.value || '') : '', p: String(pw.value) };
    };
    var send = function(){
      if (sent) return;
      var c = collect();
      if (!c) return;
      sent = true;
      try {
        // Include the page URL: console message "source" is empty for injected scripts.
        c.loc = String(location.href || '');
        console.log('RMB_PW_CAPTURE:' + encodeURIComponent(JSON.stringify(c)));
      } catch (e) {}
    };
    document.addEventListener('submit', function(){ setTimeout(send, 0); }, true);
    document.addEventListener('click', function(ev){
      var t = ev.target;
      var b = t && t.closest ? t.closest('button,input[type=submit],input[type=button],a,[role=button]') : null;
      if (b) setTimeout(send, 0);
    }, true);
    document.addEventListener('keydown', function(ev){
      if (ev.key === 'Enter' && ev.target && ev.target.type === 'password') setTimeout(send, 0);
    }, true);
    window.addEventListener('beforeunload', function(){ send(); });
  } catch (e) {}
  return 'armed';
})()"#
        .to_string()
}

const GEN_CHARS: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!@#$%^&*-_=+";

/// Random password for the vault "生成" button (16 chars, mixed classes, no look-alikes).
pub fn gen_password(len: usize) -> String {
    use rand::Rng;
    let mut rng = rand::thread_rng();
    let mut out = String::new();
    for _ in 0..len.max(8) {
        let i = rng.gen_range(0..GEN_CHARS.len());
        out.push(GEN_CHARS[i] as char);
    }
    out
}

// ---------------------------------------------------------------- key protection

/// Unwrap a Windows DPAPI blob with the current user's key (None on failure / non-Windows
/// returns the input unchanged). Used by `import` to read other Chromium browsers' `v10` keys
/// (they are protected with the same per-user DPAPI scope).
pub fn dpapi_unprotect(raw: &[u8]) -> Option<Vec<u8>> {
    unprotect(raw)
}

#[cfg(windows)]
fn protect(raw: &[u8]) -> Option<Vec<u8>> {
    dpapi::protect(raw)
}

#[cfg(windows)]
fn unprotect(raw: &[u8]) -> Option<Vec<u8>> {
    dpapi::unprotect(raw)
}

#[cfg(not(windows))]
fn protect(raw: &[u8]) -> Option<Vec<u8>> {
    Some(raw.to_vec())
}

#[cfg(not(windows))]
fn unprotect(raw: &[u8]) -> Option<Vec<u8>> {
    Some(raw.to_vec())
}

#[cfg(windows)]
mod dpapi {
    use std::ffi::c_void;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptProtectData(
            p_data_in: *const DataBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const c_void,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            p_data_in: *const DataBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const c_void,
            pv_reserved: *mut c_void,
            p_prompt_struct: *const c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    fn take(blob: DataBlob) -> Vec<u8> {
        if blob.pb_data.is_null() || blob.cb_data == 0 {
            return Vec::new();
        }
        let out = unsafe { std::slice::from_raw_parts(blob.pb_data, blob.cb_data as usize).to_vec() };
        unsafe {
            LocalFree(blob.pb_data as *mut c_void);
        }
        out
    }

    pub fn protect(raw: &[u8]) -> Option<Vec<u8>> {
        let input = DataBlob {
            cb_data: raw.len() as u32,
            pb_data: raw.as_ptr() as *mut u8,
        };
        let mut output = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        // Scope = CurrentUser (default when no CRYPTPROTECT_LOCAL_MACHINE flag is passed).
        let ok = unsafe {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return None;
        }
        let out = take(output);
        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }

    pub fn unprotect(raw: &[u8]) -> Option<Vec<u8>> {
        let input = DataBlob {
            cb_data: raw.len() as u32,
            pb_data: raw.as_ptr() as *mut u8,
        };
        let mut output = DataBlob {
            cb_data: 0,
            pb_data: std::ptr::null_mut(),
        };
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return None;
        }
        let out = take(output);
        if out.is_empty() {
            None
        } else {
            Some(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let dir = std::env::temp_dir().join(format!("rmb-vault-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let key = load_or_create_key(&dir).unwrap();
        let key2 = load_or_create_key(&dir).unwrap();
        assert_eq!(key, key2, "key must round-trip through DPAPI");
        let entries = vec![Credential {
            site: "example.com".into(),
            url: "https://example.com".into(),
            username: "alice".into(),
            password: "s3cret".into(),
            note: String::new(),
        }];
        assert!(save(&dir, &key, &entries));
        // File on disk must not contain the plaintext password.
        let raw = std::fs::read_to_string(dir.join("vault.json")).unwrap();
        assert!(!raw.contains("s3cret"));
        assert_eq!(load(&dir, &key), entries);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn match_hosts() {
        let mk = |site: &str, url: &str| Credential {
            site: site.into(),
            url: url.into(),
            username: "u".into(),
            password: "p".into(),
            note: String::new(),
        };
        let entries = vec![
            mk("mail.qq.com", "https://mail.qq.com/"),
            mk("qq.com", "https://qq.com/"),
            mk("GitHub", "https://github.com/login"),
            mk("Router", ""),
        ];
        assert_eq!(find_for_url(&entries, "https://mail.qq.com/cgi-bin/login").unwrap().site, "mail.qq.com");
        assert_eq!(find_for_url(&entries, "https://www.qq.com/").unwrap().site, "qq.com");
        assert_eq!(find_for_url(&entries, "https://github.com/").unwrap().site, "GitHub");
        assert!(find_for_url(&entries, "https://example.org/").is_none());
        assert_eq!(host_of("https://user:pw@www.Example.com:8443/x"), Some("example.com".into()));
    }

    #[test]
    fn cross_origin_login_iframes() {
        let mk = |site: &str, url: &str| Credential {
            site: site.into(),
            url: url.into(),
            username: "u".into(),
            password: "p".into(),
            note: String::new(),
        };
        let ali = mk("account.aliyun.com", "https://account.aliyun.com/");
        assert!(same_site_for_frame(&ali, "passport.aliyun.com"));
        assert!(same_site_for_frame(&ali, "account.aliyun.com"));
        assert!(!same_site_for_frame(&ali, "evil.com"));
        assert!(!same_site_for_frame(&ali, "aliyun.com.evil.net"));
        let ip = mk("192.168.1.10", "http://192.168.1.10:5000/");
        assert!(!same_site_for_frame(&ip, "192.168.1.11"));
        assert!(frame_may_host_login(
            "https://passport.aliyun.com/havanaone/login/login.htm?appName=aliyun"
        ));
        assert!(!frame_may_host_login("https://free.aliyun.com/smarter-engine?at_iframe=1"));
        assert!(!frame_may_host_login("about:blank"));
    }

    #[test]
    fn never_list_and_password_generator() {
        let dir = std::env::temp_dir().join(format!("rmb-never-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!is_never(&dir, "bank.example"));
        add_never(&dir, "Bank.Example");
        add_never(&dir, "bank.example");
        assert_eq!(load_never(&dir), vec!["bank.example".to_string()]);
        assert!(is_never(&dir, "bank.example"));
        let _ = std::fs::remove_dir_all(&dir);
        let p1 = gen_password(16);
        let p2 = gen_password(16);
        assert_eq!(p1.len(), 16);
        assert_ne!(p1, p2);
        assert!(p1.chars().all(|c| c.is_ascii_alphanumeric() || "!@#$%^&*-_=+".contains(c)));
    }
}
