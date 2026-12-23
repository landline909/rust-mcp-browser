//! Small Windows platform helpers used by the browser chrome: clipboard, default-browser
//! status, opening Windows settings.

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_SZ,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Copy plain text to the Windows clipboard (CF_UNICODETEXT).
    pub fn clipboard_set(text: &str) -> bool {
        let mut data: Vec<u16> = text.encode_utf16().collect();
        data.push(0);
        let bytes = data.len() * 2;
        unsafe {
            if OpenClipboard(std::ptr::null_mut()) == 0 {
                return false;
            }
            let _ = EmptyClipboard();
            let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
            if h.is_null() {
                CloseClipboard();
                return false;
            }
            let p = GlobalLock(h) as *mut u16;
            if p.is_null() {
                CloseClipboard();
                return false;
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), p, data.len());
            let _ = GlobalUnlock(h);
            let ok = !SetClipboardData(13, h).is_null(); // CF_UNICODETEXT = 13
            CloseClipboard();
            ok
        }
    }

    /// Read one string value under HKCU; None when missing or not a string.
    pub fn hkcu_string(subkey: &str, value: &str) -> Option<String> {
        let sub = wide(subkey);
        let val = wide(value);
        let mut hkey: HKEY = std::ptr::null_mut();
        let rc = unsafe {
            RegOpenKeyExW(
                HKEY_CURRENT_USER,
                sub.as_ptr(),
                0,
                KEY_READ,
                &mut hkey,
            )
        };
        if rc != 0 {
            return None;
        }
        let mut ty: u32 = 0;
        let mut size: u32 = 0;
        let mut out = None;
        unsafe {
            let q = RegQueryValueExW(
                hkey,
                val.as_ptr(),
                std::ptr::null(),
                &mut ty,
                std::ptr::null_mut(),
                &mut size,
            );
            if q == 0 && ty == REG_SZ && size >= 2 && size < 64 * 1024 {
                let mut buf = vec![0u16; (size as usize) / 2 + 1];
                let mut sz = size;
                let q2 = RegQueryValueExW(
                    hkey,
                    val.as_ptr(),
                    std::ptr::null(),
                    &mut ty,
                    buf.as_mut_ptr() as *mut u8,
                    &mut sz,
                );
                if q2 == 0 {
                    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                    out = Some(String::from_utf16_lossy(&buf[..end]));
                }
            }
            RegCloseKey(hkey);
        }
        out
    }

    /// True when Windows currently routes http/https links to this browser's ProgID.
    pub fn is_default_browser() -> bool {
        let key = "Software\\Microsoft\\Windows\\Shell\\Associations\\UrlAssociations\\http\\UserChoice";
        hkcu_string(key, "ProgId").as_deref() == Some("RMBHtml")
    }

    /// Open the Windows "Default apps" settings page (Windows refuses silent changes).
    pub fn open_default_apps_settings() -> bool {
        let verb = wide("open");
        let target = wide("ms-settings:defaultapps");
        let r = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            )
        };
        r as isize > 32
    }

    /// Open Explorer with `path` selected when possible; falls back to the containing folder.
    pub fn reveal_in_explorer(path: &str) -> bool {
        let p = std::path::Path::new(path);
        let dir = p
            .parent()
            .map(|d| d.to_path_buf())
            .unwrap_or_else(|| std::path::PathBuf::from(path));
        let target = if dir.exists() { dir } else { p.to_path_buf() };
        let verb = wide("open");
        let t = wide(&target.to_string_lossy());
        let r = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                t.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                1,
            )
        };
        r as isize > 32
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn clipboard_set(_text: &str) -> bool {
        false
    }
    pub fn hkcu_string(_subkey: &str, _value: &str) -> Option<String> {
        None
    }
    pub fn is_default_browser() -> bool {
        false
    }
    pub fn open_default_apps_settings() -> bool {
        false
    }
    pub fn reveal_in_explorer(_path: &str) -> bool {
        false
    }
}

pub use imp::*;
