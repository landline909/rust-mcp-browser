//! Startup update check: download a tiny `update.json` manifest and compare versions.
//!
//! Manifest (`update.json`, served from the repo / CDN):
//! ```json
//! { "version": "0.2.0", "url": "https://…/RMB-Browser-Setup-0.2.0.exe", "notes": "…" }
//! ```
//! Fetching uses WinINet (`InternetOpenUrlW`) on a background thread so it follows the
//! system proxy and needs no extra crate; the caller posts the result back to the UI thread.

/// Parsed update manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    pub version: String,
    /// Where to get the installer (direct download preferred, release page as fallback).
    pub url: String,
    /// Optional path (e.g. the OEC share) of the installer exe: copied to %TEMP% and run
    /// directly, so one click on "是" upgrades without any browser download.
    pub file: String,
    pub notes: String,
}

pub fn parse_manifest(body: &str) -> Option<Manifest> {
    let v: serde_json::Value = serde_json::from_str(body).ok()?;
    let version = v.get("version")?.as_str()?.trim().trim_start_matches('v').to_string();
    if version.is_empty() {
        return None;
    }
    let url = ["url", "download", "page"]
        .iter()
        .find_map(|k| v.get(*k).and_then(|x| x.as_str()))
        .unwrap_or("")
        .trim()
        .to_string();
    let file = v.get("file").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let notes = v
        .get("notes")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    Some(Manifest { version, url, file, notes })
}

/// True when `remote` is a strictly newer dotted version than `current` (0.2.0 > 0.1.9).
pub fn version_gt(remote: &str, current: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        v.trim()
            .trim_start_matches('v')
            .split(['.', '-', '+', ' '])
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect()
    }
    let (a, b) = (parts(remote), parts(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (*a.get(i).unwrap_or(&0), *b.get(i).unwrap_or(&0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// GET `url` and return the body as UTF-8 (max `max_bytes`, default ~64 KB is plenty).
/// Runs on a background thread; never call from the CEF UI thread.
#[cfg(windows)]
pub fn fetch(url: &str) -> Result<String, String> {
    use windows_sys::Win32::Networking::WinInet::{
        InternetCloseHandle, InternetOpenUrlW, InternetOpenW, InternetReadFile,
        InternetSetOptionW, INTERNET_FLAG_NO_CACHE_WRITE, INTERNET_FLAG_RELOAD,
        INTERNET_OPTION_CONNECT_TIMEOUT, INTERNET_OPTION_RECEIVE_TIMEOUT,
        INTERNET_OPTION_SEND_TIMEOUT,
    };
    const MAX_BYTES: usize = 64 * 1024;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("unsupported url: {url}"));
    }
    let agent = wide("RMB Browser update check");
    let target = wide(url);
    unsafe {
        let session = InternetOpenW(agent.as_ptr(), 0, std::ptr::null(), std::ptr::null(), 0);
        if session.is_null() {
            return Err("InternetOpen failed".into());
        }
        for (opt, ms) in [
            (INTERNET_OPTION_CONNECT_TIMEOUT, 5000u32),
            (INTERNET_OPTION_SEND_TIMEOUT, 5000u32),
            (INTERNET_OPTION_RECEIVE_TIMEOUT, 6000u32),
        ] {
            InternetSetOptionW(
                session,
                opt,
                &ms as *const u32 as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
        let req = InternetOpenUrlW(
            session,
            target.as_ptr(),
            std::ptr::null(),
            0,
            INTERNET_FLAG_RELOAD | INTERNET_FLAG_NO_CACHE_WRITE,
            0,
        );
        if req.is_null() {
            InternetCloseHandle(session);
            return Err("InternetOpenUrl failed".into());
        }
        let mut body: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 2048];
        loop {
            let mut read: u32 = 0;
            let ok = InternetReadFile(
                req,
                chunk.as_mut_ptr() as *mut core::ffi::c_void,
                chunk.len() as u32,
                &mut read,
            );
            if ok == 0 || read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read as usize]);
            if body.len() >= MAX_BYTES {
                break;
            }
        }
        InternetCloseHandle(req);
        InternetCloseHandle(session);
        if body.is_empty() {
            return Err("empty response".into());
        }
        String::from_utf8(body).map_err(|e| e.to_string())
    }
}

#[cfg(not(windows))]
pub fn fetch(_url: &str) -> Result<String, String> {
    Err("update check is Windows-only".into())
}

/// Stream `url` to `dest` (overwrite). Used to pull the installer into %TEMP% before running
/// it, so one click on the update prompt upgrades without manual download steps.
/// Runs on a background thread; never call from the CEF UI thread.
#[cfg(windows)]
pub fn download(url: &str, dest: &std::path::Path) -> Result<u64, String> {
    use std::io::Write;
    use windows_sys::Win32::Networking::WinInet::{
        InternetCloseHandle, InternetOpenUrlW, InternetOpenW, InternetReadFile,
        InternetSetOptionW, INTERNET_FLAG_NO_CACHE_WRITE, INTERNET_FLAG_RELOAD,
        INTERNET_OPTION_CONNECT_TIMEOUT, INTERNET_OPTION_RECEIVE_TIMEOUT,
        INTERNET_OPTION_SEND_TIMEOUT,
    };

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("unsupported url: {url}"));
    }
    let agent = wide("RMB Browser update download");
    let target = wide(url);
    unsafe {
        let session = InternetOpenW(agent.as_ptr(), 0, std::ptr::null(), std::ptr::null(), 0);
        if session.is_null() {
            return Err("InternetOpen failed".into());
        }
        for (opt, ms) in [
            (INTERNET_OPTION_CONNECT_TIMEOUT, 10000u32),
            (INTERNET_OPTION_SEND_TIMEOUT, 15000u32),
            (INTERNET_OPTION_RECEIVE_TIMEOUT, 60000u32),
        ] {
            InternetSetOptionW(
                session,
                opt,
                &ms as *const u32 as *const core::ffi::c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
        let req = InternetOpenUrlW(
            session,
            target.as_ptr(),
            std::ptr::null(),
            0,
            INTERNET_FLAG_RELOAD | INTERNET_FLAG_NO_CACHE_WRITE,
            0,
        );
        if req.is_null() {
            InternetCloseHandle(session);
            return Err("InternetOpenUrl failed".into());
        }
        let mut file = match std::fs::File::create(dest) {
            Ok(f) => f,
            Err(e) => {
                InternetCloseHandle(req);
                InternetCloseHandle(session);
                return Err(format!("cannot create {}: {e}", dest.display()));
            }
        };
        let mut total = 0u64;
        let mut chunk = vec![0u8; 64 * 1024];
        let mut failure: Option<String> = None;
        loop {
            let mut read: u32 = 0;
            let ok = InternetReadFile(
                req,
                chunk.as_mut_ptr() as *mut core::ffi::c_void,
                chunk.len() as u32,
                &mut read,
            );
            if ok == 0 {
                failure = Some("InternetReadFile failed".into());
                break;
            }
            if read == 0 {
                break;
            }
            if let Err(e) = file.write_all(&chunk[..read as usize]) {
                failure = Some(format!("write failed: {e}"));
                break;
            }
            total += read as u64;
        }
        drop(file);
        InternetCloseHandle(req);
        InternetCloseHandle(session);
        if let Some(err) = failure {
            let _ = std::fs::remove_file(dest);
            return Err(err);
        }
        if total == 0 {
            let _ = std::fs::remove_file(dest);
            return Err("empty response".into());
        }
        Ok(total)
    }
}

#[cfg(not(windows))]
pub fn download(_url: &str, _dest: &std::path::Path) -> Result<u64, String> {
    Err("update download is Windows-only".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_manifest() {
        let m = parse_manifest(
            r#"{"version":"v0.2.0","url":"https://example.com/setup.exe","notes":"修复配色"}"#,
        )
        .unwrap();
        assert_eq!(m.version, "0.2.0");
        assert_eq!(m.url, "https://example.com/setup.exe");
        assert_eq!(m.notes, "修复配色");
        assert_eq!(m.file, "");
        let with_file =
            parse_manifest(r#"{"version":"0.2.0","file":"Z:/AI工具推荐/RMB-Browser-Setup-0.2.0.exe"}"#)
                .unwrap();
        assert_eq!(with_file.file, "Z:/AI工具推荐/RMB-Browser-Setup-0.2.0.exe");
        assert!(parse_manifest("not json").is_none());
        assert!(parse_manifest(r#"{"url":"x"}"#).is_none());
    }

    #[test]
    fn version_ordering() {
        assert!(version_gt("0.2.0", "0.1.0"));
        assert!(version_gt("0.10.0", "0.9.9"));
        assert!(version_gt("1.0", "0.9.9"));
        assert!(version_gt("0.2.1", "0.2.0"));
        assert!(!version_gt("0.2.0", "0.2.0"));
        assert!(!version_gt("0.1.9", "0.2.0"));
        assert!(!version_gt("", "0.1.0"));
    }
}
