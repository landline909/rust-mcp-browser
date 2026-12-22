//! Startup update check: download a tiny `update.json` manifest and compare versions.
//!
//! Manifest (`update.json`, served from the repo / CDN):
//! ```json
//! { "version": "0.5.0", "url": "https://…/RMB-Browser-Setup-0.5.0.exe", "notes": "…",
//!   "page": "https://…/rmb/", "sha256": "…", "size": 132726830 }
//! ```
//! `page` (download guide), `sha256` and `size` are optional; older clients and manifests
//! without them keep working.
//!
//! Fetching uses WinINet (`InternetOpenUrlW`) on a background thread so it follows the
//! system proxy and needs no extra crate; the caller posts the result back to the UI thread.

/// Parsed update manifest.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Manifest {
    pub version: String,
    /// Where to get the installer (direct download preferred, release page as fallback).
    pub url: String,
    /// Optional path (e.g. the OEC share) of the installer exe: copied to %TEMP% and run
    /// directly, so one click on "是" upgrades without any browser download.
    pub file: String,
    pub notes: String,
    /// Download guide page for this release (empty = client falls back to its built-in URL).
    pub page: String,
    /// Optional lowercase hex SHA-256 of the installer; verified after download when present.
    pub sha256: String,
    /// Optional installer size in bytes (0 = unknown, shown on the download page).
    pub size: u64,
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
    let page = v.get("page").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    let sha256 = v
        .get("sha256")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let sha256 = if sha256.len() == 64 && sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        sha256
    } else {
        String::new()
    };
    let size = match v.get("size") {
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(serde_json::Value::String(s)) => s.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    };
    Some(Manifest { version, url, file, notes, page, sha256, size })
}

/// Lowercase hex SHA-256 of `data` (FIPS 180-4). Small enough to keep here so the updater
/// can verify a downloaded installer without pulling in a hashing crate.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());
    let mut w = [0u32; 64];
    for block in msg.chunks_exact(64) {
        for (i, chunk) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

/// Verify `path` against a lowercase hex SHA-256. Reads the installer once into memory
/// (~130 MB, same order as the download itself) and compares the hex digest.
pub fn verify_file_sha256(path: &std::path::Path, expected: &str) -> Result<(), String> {
    let expected = expected.trim().to_ascii_lowercase();
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("清单里的 sha256 格式不对".into());
    }
    let data = std::fs::read(path).map_err(|e| format!("读取安装包失败：{e}"))?;
    let got = sha256_hex(&data);
    if got == expected {
        Ok(())
    } else {
        Err(format!("校验不一致（期望 {expected}，实际 {got}）"))
    }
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
        assert_eq!(m.page, "");
        assert_eq!(m.sha256, "");
        assert_eq!(m.size, 0);
        let with_file =
            parse_manifest(r#"{"version":"0.2.0","file":"Z:/AI工具推荐/RMB-Browser-Setup-0.2.0.exe"}"#)
                .unwrap();
        assert_eq!(with_file.file, "Z:/AI工具推荐/RMB-Browser-Setup-0.2.0.exe");
        let full = parse_manifest(
            r##"{"version":"0.5.0","url":"http://x/setup.exe","page":"http://x/rmb/",
               "sha256":"5D04CEAA7B6F270D94CF9F60FBEEDC2A7033C337F35A2D14BBF967EFB966ED52",
               "size":"132726830","notes":"a"}"##,
        )
        .unwrap();
        assert_eq!(full.page, "http://x/rmb/");
        assert_eq!(full.size, 132726830);
        assert_eq!(
            full.sha256,
            "5d04ceaa7b6f270d94cf9f60fbeedc2a7033c337f35a2d14bbf967efb966ed52"
        );
        // Garbage hashes are dropped, not trusted.
        assert_eq!(parse_manifest(r#"{"version":"1.0","sha256":"xyz"}"#).unwrap().sha256, "");
        assert!(parse_manifest("not json").is_none());
        assert!(parse_manifest(r#"{"url":"x"}"#).is_none());
    }

    #[test]
    fn sha256_known_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        // Crosses the 56-byte padding boundary twice.
        assert_eq!(
            sha256_hex(&[b'a'; 1000]),
            "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
        );
    }

    #[test]
    fn file_sha256_roundtrip() {
        let p = std::env::temp_dir().join(format!("rmb-sha-test-{}.bin", std::process::id()));
        std::fs::write(&p, b"abc").unwrap();
        let good = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify_file_sha256(&p, good).is_ok());
        assert!(verify_file_sha256(&p, &good.replace('b', "c")).is_err());
        assert!(verify_file_sha256(&p, "short").is_err());
        let _ = std::fs::remove_file(&p);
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
