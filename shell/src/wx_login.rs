//! WeChat "quick login" window hosted in the system WebView2 runtime.
//!
//! The WeChat desktop app answers its loopback `check-login` API (which powers the
//! "微信快捷登录" card) only for WebView2/Edge-class clients; CEF is cut off during the TLS
//! handshake. So when a page embeds the WeChat login iframe
//! (`https://open.weixin.qq.com/connect/qrconnect?...`) we leave the page as-is (its QR code
//! still works) and open the same qrconnect URL in a small WebView2 window. Once WeChat
//! redirects to the page's `redirect_uri` (with `code` / `state`), the window intercepts that
//! navigation, closes itself and hands the URL back to the CEF UI thread so the active tab
//! finishes the login in its own session.

use super::*;
use cef::*;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::core::{w, Interface, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{E_POINTER, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::UpdateWindow;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, GetMessageW,
    GetSystemMetrics, LoadCursorW, PostMessageW, PostQuitMessage, RegisterClassW, ShowWindow,
    TranslateMessage, IDC_ARROW, MSG, SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, WM_CLOSE, WM_DESTROY,
    WM_SIZE, WNDCLASSW, WS_OVERLAPPEDWINDOW,
};

use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    take_pwstr, CoreWebView2EnvironmentOptions, CreateCoreWebView2ControllerCompletedHandler,
    CreateCoreWebView2EnvironmentCompletedHandler, NavigationStartingEventHandler,
    NewWindowRequestedEventHandler, PermissionRequestedEventHandler,
    WindowCloseRequestedEventHandler,
};

// ---------------------------------------------------------------- CEF bridge

wrap_task! {
    struct RmbWxLoginTask {
        url: String,
    }
    impl Task {
        fn execute(&self) {
            open(&self.url);
        }
    }
}

wrap_task! {
    struct RmbWxLoginDoneTask {
        url: String,
    }
    impl Task {
        fn execute(&self) {
            rmb_log!("[rmb-wx] navigating active tab to oauth callback");
            navigate_active_tab(&self.url);
        }
    }
}

/// Queue opening the WebView2 login window on the CEF UI thread. May be called from any thread.
pub fn schedule_open(qrconnect_url: String) {
    let mut task = RmbWxLoginTask::new(qrconnect_url);
    post_task(ThreadId::UI, Some(&mut task));
}

/// Hand a completed OAuth callback URL to the CEF UI thread. May be called from any thread.
fn deliver_callback(url: String) {
    let mut task = RmbWxLoginDoneTask::new(url);
    post_task(ThreadId::UI, Some(&mut task));
}

// ---------------------------------------------------------------- detection

/// True for the WeChat web-login page URL used inside login iframes (`/connect/qrconnect`).
pub fn is_wechat_qrconnect_url(url: &str) -> bool {
    const PATH: &str = "open.weixin.qq.com/connect/qrconnect";
    let Some(rest) = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
    else {
        return false;
    };
    if rest.len() < PATH.len() || !rest[..PATH.len()].eq_ignore_ascii_case(PATH) {
        return false;
    }
    matches!(rest.as_bytes().get(PATH.len()), None | Some(b'?') | Some(b'#'))
}

/// Scheme + lower-case host + path of the `redirect_uri` embedded in a qrconnect URL.
fn callback_prefix(qrconnect_url: &str) -> Option<String> {
    let (_, query) = qrconnect_url.split_once('?')?;
    let query = query.split('#').next().unwrap_or(query);
    let mut raw = None;
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key.eq_ignore_ascii_case("redirect_uri") {
            raw = Some(percent_decode(value));
            break;
        }
    }
    let mut redirect = raw?;
    if !redirect.contains("://") {
        redirect = percent_decode(&redirect);
    }
    // Drop the redirect's own query/fragment; keep scheme://host/path.
    let trimmed = redirect.split('#').next().unwrap_or(&redirect);
    let trimmed = trimmed.split('?').next().unwrap_or(trimmed);
    let (scheme, rest) = trimmed.split_once("://")?;
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if host.is_empty() {
        return None;
    }
    Some(format!(
        "{}://{}{}",
        scheme.to_ascii_lowercase(),
        host.to_ascii_lowercase(),
        path
    ))
}

fn is_callback_url(url: &str, prefix: Option<&str>) -> bool {
    let Some(prefix) = prefix else {
        return false;
    };
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let rest = rest.split('#').next().unwrap_or(rest);
    let rest = rest.split('?').next().unwrap_or(rest);
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let normalized = format!(
        "{}://{}{}",
        scheme.to_ascii_lowercase(),
        host.to_ascii_lowercase(),
        path
    );
    normalized == prefix
        || (normalized.starts_with(prefix)
            && normalized.as_bytes().get(prefix.len()) == Some(&b'/'))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn shorten(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max).collect::<String>())
    }
}

// ---------------------------------------------------------------- window host

static OPEN: AtomicBool = AtomicBool::new(false);

thread_local! {
    static WX_CONTROLLER: RefCell<Option<ICoreWebView2Controller>> = const { RefCell::new(None) };
}

/// Open the WebView2 login window for `qrconnect_url` (called on the CEF UI thread).
pub fn open(qrconnect_url: &str) {
    if std::env::var_os("RMB_NO_WX_LOGIN").is_some() {
        return;
    }
    if OPEN.swap(true, Ordering::SeqCst) {
        return;
    }
    let dir = profile_dir_now()
        .map(|p| p.join("wx-webview2"))
        .unwrap_or_else(|| std::env::temp_dir().join("rmb-wx-webview2"));
    let url = qrconnect_url.to_string();
    let spawned = std::thread::Builder::new()
        .name("rmb-wx-login".into())
        .spawn(move || {
            rmb_log!("[rmb-wx] opening webview2 login window");
            if let Err(err) = run_host(&url, &dir) {
                rmb_log!("[rmb-wx] login window failed: {err}");
            }
            OPEN.store(false, Ordering::SeqCst);
        });
    if spawned.is_err() {
        OPEN.store(false, Ordering::SeqCst);
        rmb_log!("[rmb-wx] failed to spawn login thread");
    }
}

unsafe extern "system" fn wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_SIZE => {
            WX_CONTROLLER.with(|slot| {
                if let Some(controller) = slot.borrow().as_ref() {
                    let mut rc = RECT::default();
                    if unsafe { GetClientRect(hwnd, &mut rc) }.is_ok() {
                        let _ = unsafe {
                            controller.SetBounds(RECT {
                                left: 0,
                                top: 0,
                                right: rc.right.max(0),
                                bottom: rc.bottom.max(0),
                            })
                        };
                    }
                }
            });
            LRESULT(0)
        }
        WM_CLOSE => {
            WX_CONTROLLER.with(|slot| {
                if let Some(controller) = slot.borrow_mut().take() {
                    let _ = unsafe { controller.Close() };
                }
            });
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn deliver(hwnd: HWND, url: &str, delivered: &Rc<RefCell<bool>>) {
    if *delivered.borrow() {
        return;
    }
    *delivered.borrow_mut() = true;
    rmb_log!("[rmb-wx] oauth callback captured: {}", shorten(url, 140));
    deliver_callback(url.to_string());
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

fn read_uri(args: &ICoreWebView2NavigationStartingEventArgs) -> Option<String> {
    let mut pw = PWSTR::null();
    if unsafe { args.Uri(&mut pw) }.is_ok() && !pw.is_null() {
        let uri = take_pwstr(pw);
        if !uri.is_empty() {
            return Some(uri);
        }
    }
    None
}

fn read_new_window_uri(args: &ICoreWebView2NewWindowRequestedEventArgs) -> Option<String> {
    let mut pw = PWSTR::null();
    if unsafe { args.Uri(&mut pw) }.is_ok() && !pw.is_null() {
        let uri = take_pwstr(pw);
        if !uri.is_empty() {
            return Some(uri);
        }
    }
    None
}

fn run_host(qrconnect_url: &str, data_dir: &PathBuf) -> Result<(), String> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED)
            .ok()
            .map_err(|e| format!("CoInitializeEx: {e}"))?;
    }
    let result = run_host_inner(qrconnect_url, data_dir);
    unsafe { CoUninitialize() };
    result
}

fn run_host_inner(qrconnect_url: &str, data_dir: &PathBuf) -> Result<(), String> {
    let _ = std::fs::create_dir_all(data_dir);
    let prefix = callback_prefix(qrconnect_url);
    rmb_log!("[rmb-wx] callback prefix = {:?}", prefix);

    // 1. Host window (hidden until the webview has content).
    let hinstance = unsafe { GetModuleHandleW(None) }
        .map(|h| HINSTANCE(h.0))
        .map_err(|e| format!("GetModuleHandleW: {e}"))?;
    let class_name = w!("RmbWxLoginWnd");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wndproc),
        hInstance: hinstance,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
    }
    let width = 500i32;
    let height = 760i32;
    let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let x = ((sw - width) / 2).max(0);
    let y = ((sh - height) / 2).max(0);
    let title = HSTRING::from("微信登录 - RMB浏览器");
    let hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            class_name,
            PCWSTR(title.as_ptr()),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW: {e}"))?;
    // Same bull-tile app icon as every other RMB window (otherwise the plain registered class
    // falls back to the generic Windows icon in the caption / Alt+Tab).
    crate::apply_exe_icon(hwnd.0 as isize);

    let fail = |hwnd: HWND, what: String| -> Result<(), String> {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        Err(what)
    };

    // 2. WebView2 environment backed by a folder under the RMB profile.
    let data_str = data_dir.to_string_lossy().to_string();
    let data_w = HSTRING::from(data_str.as_str());
    let env_options: ICoreWebView2EnvironmentOptions =
        CoreWebView2EnvironmentOptions::default().into();
    let (tx, rx) = std::sync::mpsc::channel();
    if let Err(e) = CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            CreateCoreWebView2EnvironmentWithOptions(
                PCWSTR::null(),
                PCWSTR(data_w.as_ptr()),
                &env_options,
                &handler,
            )
            .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |error_code, environment| {
            error_code?;
            let _ = tx.send(environment.ok_or_else(|| windows::core::Error::from(E_POINTER)));
            Ok(())
        }),
    ) {
        rmb_log!("[rmb-wx] WebView2 runtime unavailable: {e:?}");
        return fail(hwnd, format!("CreateCoreWebView2Environment: {e:?}"));
    }
    let environment = match rx.recv() {
        Ok(Ok(env)) => env,
        Ok(Err(e)) => return fail(hwnd, format!("CreateCoreWebView2Environment: {e:?}")),
        Err(_) => return fail(hwnd, "CreateCoreWebView2Environment: channel closed".into()),
    };

    // 3. Controller filling the client area.
    let env_for_controller = environment.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    if let Err(e) = CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| unsafe {
            env_for_controller
                .CreateCoreWebView2Controller(hwnd, &handler)
                .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |error_code, controller| {
            error_code?;
            let _ = tx.send(controller.ok_or_else(|| windows::core::Error::from(E_POINTER)));
            Ok(())
        }),
    ) {
        return fail(hwnd, format!("CreateCoreWebView2Controller: {e:?}"));
    }
    let controller = match rx.recv() {
        Ok(Ok(c)) => c,
        Ok(Err(e)) => return fail(hwnd, format!("CreateCoreWebView2Controller: {e:?}")),
        Err(_) => return fail(hwnd, "CreateCoreWebView2Controller: channel closed".into()),
    };
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
        let _ = controller.SetBounds(RECT {
            left: 0,
            top: 0,
            right: rc.right.max(0),
            bottom: rc.bottom.max(0),
        });
        let _ = controller.SetIsVisible(true);
    }
    WX_CONTROLLER.with(|slot| {
        *slot.borrow_mut() = Some(controller.clone());
    });
    let webview = match unsafe { controller.CoreWebView2() } {
        Ok(w) => w,
        Err(e) => {
            WX_CONTROLLER.with(|slot| {
                if let Some(c) = slot.borrow_mut().take() {
                    let _ = unsafe { c.Close() };
                }
            });
            return fail(hwnd, format!("CoreWebView2: {e}"));
        }
    };
    if let Ok(settings) = unsafe { webview.Settings() } {
        unsafe {
            let _ = settings.SetAreDefaultContextMenusEnabled(false);
            let _ = settings.SetAreDevToolsEnabled(false);
            let _ = settings.SetIsStatusBarEnabled(false);
        }
    }

    // 4. Events: capture the OAuth callback, allow local-network checks, keep links in-window.
    let delivered = Rc::new(RefCell::new(false));
    let mut token: i64 = 0;

    let delivered_nav = delivered.clone();
    let prefix_nav = prefix.clone();
    if let Err(e) = unsafe {
        webview.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_webview, args| {
                if let Some(args) = args {
                    if let Some(uri) = read_uri(&args) {
                        if is_callback_url(&uri, prefix_nav.as_deref()) {
                            rmb_log!("[rmb-wx] intercept navigation: {}", shorten(&uri, 140));
                            let _ = unsafe { args.SetCancel(true) };
                            deliver(hwnd, &uri, &delivered_nav);
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        )
    } {
        rmb_log!("[rmb-wx] add_NavigationStarting failed: {e}");
    }

    let mut token: i64 = 0;
    if let Err(e) = unsafe {
        webview.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(move |_webview, args| {
                if let Some(args) = args {
                    let _ = unsafe { args.SetState(COREWEBVIEW2_PERMISSION_STATE_ALLOW) };
                    if let Ok(args2) = args.cast::<ICoreWebView2PermissionRequestedEventArgs2>() {
                        let _ = unsafe { args2.SetHandled(true) };
                    }
                }
                Ok(())
            })),
            &mut token,
        )
    } {
        rmb_log!("[rmb-wx] add_PermissionRequested failed: {e}");
    }

    let delivered_popup = delivered.clone();
    let prefix_popup = prefix.clone();
    let webview_popup = webview.clone();
    let mut token: i64 = 0;
    if let Err(e) = unsafe {
        webview.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_webview, args| {
                if let Some(args) = args {
                    let _ = unsafe { args.SetHandled(true) };
                    if let Some(uri) = read_new_window_uri(&args) {
                        if is_callback_url(&uri, prefix_popup.as_deref()) {
                            rmb_log!("[rmb-wx] intercept popup callback: {}", shorten(&uri, 140));
                            deliver(hwnd, &uri, &delivered_popup);
                        } else if uri.starts_with("https://") || uri.starts_with("http://") {
                            let h = HSTRING::from(uri.as_str());
                            let _ = unsafe { webview_popup.Navigate(PCWSTR(h.as_ptr())) };
                        }
                    }
                }
                Ok(())
            })),
            &mut token,
        )
    } {
        rmb_log!("[rmb-wx] add_NewWindowRequested failed: {e}");
    }

    let mut token: i64 = 0;
    if let Err(e) = unsafe {
        webview.add_WindowCloseRequested(
            &WindowCloseRequestedEventHandler::create(Box::new(move |_webview, _args| {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                Ok(())
            })),
            &mut token,
        )
    } {
        rmb_log!("[rmb-wx] add_WindowCloseRequested failed: {e}");
    }

    // 5. Navigate and pump until the window closes.
    let nav = HSTRING::from(qrconnect_url);
    if let Err(e) = unsafe { webview.Navigate(PCWSTR(nav.as_ptr())) } {
        rmb_log!("[rmb-wx] Navigate failed: {e}");
    }
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = UpdateWindow(hwnd);
    }

    let mut msg = MSG::default();
    loop {
        let r = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if r.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    WX_CONTROLLER.with(|slot| {
        if let Some(c) = slot.borrow_mut().take() {
            let _ = unsafe { c.Close() };
        }
    });
    drop(webview);
    drop(controller);
    drop(environment);
    rmb_log!("[rmb-wx] login window closed");
    Ok(())
}
