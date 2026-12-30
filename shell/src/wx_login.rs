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
//!
//! The window is only revealed once the login page has actually loaded. If WebView2's sandboxed
//! renderer cannot start in the current process tree (e.g. the browser was launched from inside a
//! restricted job / agent sandbox), the attempt is torn down and retried once with `--no-sandbox`
//! instead of leaving a blank white window on screen.

use super::*;
use cef::*;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};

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
    CreateCoreWebView2EnvironmentCompletedHandler, ExecuteScriptCompletedHandler,
    NavigationCompletedEventHandler, NavigationStartingEventHandler, NewWindowRequestedEventHandler,
    PermissionRequestedEventHandler, ProcessFailedEventHandler, WindowCloseRequestedEventHandler,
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

/// Posted (wparam = attempt generation) once the login page has loaded, to reveal the window.
const WM_WX_SHOW: u32 = 0x8000 + 0x51;
/// Posted (wparam = attempt generation) when the current attempt must be torn down.
const WM_WX_ABORT: u32 = 0x8000 + 0x52;

/// Fallback argument for the second attempt: a browser launched from inside a restricted process
/// tree / job (IDE, agent sandbox, …) cannot create Chromium's sandboxed renderer, which leaves
/// the WebView2 window blank. Retrying once without the renderer sandbox keeps the login window
/// usable there; ordinary desktop launches never need the retry and keep WebView2's sandbox.
const WX_FALLBACK_ARGS: &str = "--no-sandbox";
/// How long an attempt may sit on a blank page before the fallback kicks in.
const WX_NAV_TIMEOUT_MS: u64 = 8_000;
/// WeChat's login page keeps a classic scrollbar visible inside this small window even when its
/// content fits. Hide the page scrollbar (the content still scrolls with the wheel/touch); do not
/// force `overflow: hidden`, so a taller variant of the page is never clipped by the window.
const WX_HIDE_SCROLLBAR_JS: &str = "(function(){var s=document.createElement('style');s.id='rmb-wx-noscroll';s.textContent='html,body{scrollbar-width:none !important;-ms-overflow-style:none !important}html::-webkit-scrollbar,body::-webkit-scrollbar,*::-webkit-scrollbar{width:0 !important;height:0 !important;display:none !important}';document.documentElement.appendChild(s);})();";

/// Per-attempt state shared with the WebView2 event closures and the load watchdog thread.
struct WxAttemptFlags {
    completed: AtomicBool,
    delivered: AtomicBool,
    failed: AtomicBool,
}

enum AttemptEnd {
    /// Window was closed (callback delivered or the user closed it).
    Closed,
    /// The page never came up (renderer failed to start) — a retry may succeed.
    Failed,
}

static OPEN: AtomicBool = AtomicBool::new(false);
/// HWND of the open login window (0 when there is none).
static WX_HWND: AtomicIsize = AtomicIsize::new(0);
/// OAuth callback prefix (scheme://host/path) the open login window is waiting for.
static WX_PREFIX: Mutex<Option<String>> = Mutex::new(None);

thread_local! {
    static WX_CONTROLLER: RefCell<Option<ICoreWebView2Controller>> = const { RefCell::new(None) };
    static WX_GEN: Cell<u32> = const { Cell::new(0) };
    static WX_FLAGS: RefCell<Option<Arc<WxAttemptFlags>>> = const { RefCell::new(None) };
}

/// Whether the quick-login window may pop up on its own.
///
/// A quiet/background launch (`--hidden`, automation switches/ports — see `hidden_launch`)
/// promises not to put any window on the user's desktop, so the automatic popup stays off
/// there; the page's own QR code still works. `RMB_NO_WX_LOGIN` disables the popup everywhere,
/// `RMB_WX_LOGIN_SHOW=1` opts back in for a hidden launch.
fn auto_popup_enabled(hidden: bool, forced_by_env: bool, disabled_by_env: bool) -> bool {
    !disabled_by_env && (!hidden || forced_by_env)
}

/// Open the WebView2 login window for `qrconnect_url` (called on the CEF UI thread).
pub fn open(qrconnect_url: &str) {
    let disabled = std::env::var_os("RMB_NO_WX_LOGIN").is_some();
    if !auto_popup_enabled(hidden_launch(), env_flag("RMB_WX_LOGIN_SHOW"), disabled) {
        if !disabled {
            rmb_log!(
                "[rmb-wx] hidden launch: auto popup skipped (set RMB_WX_LOGIN_SHOW=1 or --show to show it)"
            );
        }
        return;
    }
    if OPEN.swap(true, Ordering::SeqCst) {
        return;
    }
    *WX_PREFIX.lock().unwrap_or_else(|e| e.into_inner()) = callback_prefix(qrconnect_url);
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
            *WX_PREFIX.lock().unwrap_or_else(|e| e.into_inner()) = None;
            WX_HWND.store(0, Ordering::SeqCst);
            OPEN.store(false, Ordering::SeqCst);
        });
    if spawned.is_err() {
        *WX_PREFIX.lock().unwrap_or_else(|e| e.into_inner()) = None;
        OPEN.store(false, Ordering::SeqCst);
        rmb_log!("[rmb-wx] failed to spawn login thread");
    }
}

/// The page's own QR code (or any other login path in the tab) reached the OAuth callback URL.
/// The WebView2 window has done its job and must not linger over the logged-in page, so close it.
/// Called on the CEF UI thread; `url` is a main-frame navigation of a tab.
pub fn close_if_callback(url: &str) {
    let prefix = WX_PREFIX
        .lock()
        .map(|g| g.clone())
        .unwrap_or_else(|e| e.into_inner().clone());
    if !is_callback_url(url, prefix.as_deref()) {
        return;
    }
    let hwnd = WX_HWND.load(Ordering::SeqCst);
    if hwnd == 0 {
        return;
    }
    rmb_log!("[rmb-wx] tab reached oauth callback; closing login window");
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd as *mut core::ffi::c_void)),
            WM_CLOSE,
            WPARAM(0),
            LPARAM(0),
        );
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
        WM_WX_SHOW => {
            let gen = wparam.0 as u32;
            if WX_GEN.with(|g| g.get()) == gen {
                let delivered = WX_FLAGS.with(|f| {
                    f.borrow()
                        .as_ref()
                        .map(|a| a.delivered.load(Ordering::SeqCst))
                        .unwrap_or(true)
                });
                if !delivered {
                    unsafe {
                        let _ = ShowWindow(hwnd, SW_SHOW);
                        let _ = UpdateWindow(hwnd);
                    }
                }
            }
            LRESULT(0)
        }
        WM_WX_ABORT => {
            let gen = wparam.0 as u32;
            if WX_GEN.with(|g| g.get()) == gen {
                let pending = WX_FLAGS.with(|f| {
                    f.borrow()
                        .as_ref()
                        .map(|a| {
                            !a.delivered.load(Ordering::SeqCst)
                                && !a.completed.load(Ordering::SeqCst)
                        })
                        .unwrap_or(false)
                });
                if pending {
                    WX_FLAGS.with(|f| {
                        if let Some(a) = f.borrow().as_ref() {
                            a.failed.store(true, Ordering::SeqCst);
                        }
                    });
                    WX_CONTROLLER.with(|slot| {
                        if let Some(controller) = slot.borrow_mut().take() {
                            let _ = unsafe { controller.Close() };
                        }
                    });
                    unsafe { PostQuitMessage(0) };
                }
            }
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
            WX_HWND.store(0, Ordering::SeqCst);
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn deliver(hwnd: HWND, url: &str, flags: &WxAttemptFlags) {
    if flags.delivered.swap(true, Ordering::SeqCst) {
        return;
    }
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

    // 1. Host window (stays hidden until the login page has actually loaded).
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
    // 0.7.29: the slim WeChat login card reads best in a narrow window. 356x563 outer gives a
    // 334x507 client area: the page fits without scrolling and there is no empty band below it.
    let width = 356i32;
    let height = 563i32;
    let (sw, sh) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    let x = ((sw - width) / 2).max(0);
    let y = ((sh - height) / 2).max(0);
    let title = HSTRING::from("微信登录 - RM浏览器");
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
    WX_HWND.store(hwnd.0 as isize, Ordering::SeqCst);

    // 2. First attempt keeps WebView2's own sandbox; if the renderer cannot start in this process
    // tree (restricted launcher / job), retry once with `--no-sandbox` so the window still works.
    let mut failure: Option<String> = None;
    let mut closed_by_peer = false;
    let attempts: [Option<&'static str>; 2] = [None, Some(WX_FALLBACK_ARGS)];
    for (idx, extra_args) in attempts.into_iter().enumerate() {
        if idx > 0 {
            rmb_log!("[rmb-wx] retrying login window with {WX_FALLBACK_ARGS}");
        }
        match run_attempt(hwnd, qrconnect_url, data_dir, prefix.as_deref(), extra_args) {
            Ok(AttemptEnd::Closed) => {
                closed_by_peer = true;
                break;
            }
            Ok(AttemptEnd::Failed) => {
                if idx + 1 == attempts.len() {
                    rmb_log!("[rmb-wx] login page could not be rendered in this environment");
                }
            }
            Err(e) => {
                // A controller that cannot even start (e.g. WebView2 host blocked inside a
                // restricted launcher/job) is exactly what the --no-sandbox fallback is for.
                if idx + 1 < attempts.len() {
                    rmb_log!("[rmb-wx] attempt failed ({e}); retrying with fallback");
                    continue;
                }
                failure = Some(e);
                break;
            }
        }
    }
    if !closed_by_peer {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    if let Some(e) = failure {
        return Err(e);
    }
    rmb_log!("[rmb-wx] login window closed");
    Ok(())
}

/// WebView2 reports ERROR_INVALID_STATE (`0x8007139F`) when the previous environment/controller
/// in this process is still winding down; both creations are retried briefly on that code.
fn is_invalid_state(msg: &str) -> bool {
    msg.contains("0x8007139F")
}

fn create_environment(
    env_options: &ICoreWebView2EnvironmentOptions,
    data_dir: &PathBuf,
) -> Result<ICoreWebView2Environment, String> {
    let data_str = data_dir.to_string_lossy().to_string();
    let mut last_err = String::new();
    for attempt in 0..12 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        let data_w = HSTRING::from(data_str.as_str());
        let options = env_options.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        if let Err(e) = CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| unsafe {
                CreateCoreWebView2EnvironmentWithOptions(
                    PCWSTR::null(),
                    PCWSTR(data_w.as_ptr()),
                    &options,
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
            last_err = format!("CreateCoreWebView2Environment: {e:?}");
        } else {
            match rx.recv() {
                Ok(Ok(env)) => return Ok(env),
                Ok(Err(e)) => last_err = format!("CreateCoreWebView2Environment: {e:?}"),
                Err(_) => last_err = "CreateCoreWebView2Environment: channel closed".into(),
            }
        }
        if !is_invalid_state(&last_err) {
            break;
        }
    }
    Err(last_err)
}

fn create_controller(
    environment: &ICoreWebView2Environment,
    hwnd: HWND,
) -> Result<ICoreWebView2Controller, String> {
    let mut last_err = String::new();
    for attempt in 0..20 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        let env = environment.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        if let Err(e) = CreateCoreWebView2ControllerCompletedHandler::wait_for_async_operation(
            Box::new(move |handler| unsafe {
                env.CreateCoreWebView2Controller(hwnd, &handler)
                    .map_err(webview2_com::Error::WindowsError)
            }),
            Box::new(move |error_code, controller| {
                error_code?;
                let _ = tx.send(controller.ok_or_else(|| windows::core::Error::from(E_POINTER)));
                Ok(())
            }),
        ) {
            last_err = format!("CreateCoreWebView2Controller: {e:?}");
        } else {
            match rx.recv() {
                Ok(Ok(c)) => return Ok(c),
                Ok(Err(e)) => last_err = format!("CreateCoreWebView2Controller: {e:?}"),
                Err(_) => last_err = "CreateCoreWebView2Controller: channel closed".into(),
            }
        }
        if !is_invalid_state(&last_err) {
            break;
        }
    }
    Err(last_err)
}

fn run_attempt(
    hwnd: HWND,
    qrconnect_url: &str,
    data_dir: &PathBuf,
    prefix: Option<&str>,
    extra_args: Option<&str>,
) -> Result<AttemptEnd, String> {    let cleanup_controller = || {
        WX_CONTROLLER.with(|slot| {
            if let Some(c) = slot.borrow_mut().take() {
                let _ = unsafe { c.Close() };
            }
        });
    };

    // 1. WebView2 environment backed by a folder under the RMB profile.
    let options = CoreWebView2EnvironmentOptions::default();
    if let Some(args) = extra_args {
        unsafe { options.set_additional_browser_arguments(args.to_string()) };
    }
    let env_options: ICoreWebView2EnvironmentOptions = options.into();
    let environment = create_environment(&env_options, data_dir)?;
    rmb_log!("[rmb-wx] environment ready args={extra_args:?}");

    // 2. Controller filling the client area.
    let controller = create_controller(&environment, hwnd)?;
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
            cleanup_controller();
            return Err(format!("CoreWebView2: {e}"));
        }
    };
    if let Ok(settings) = unsafe { webview.Settings() } {
        unsafe {
            let _ = settings.SetAreDefaultContextMenusEnabled(false);
            let _ = settings.SetAreDevToolsEnabled(false);
            let _ = settings.SetIsStatusBarEnabled(false);
        }
    }

    // 3. Per-attempt state + generation (posts from an earlier attempt are ignored).
    let flags = Arc::new(WxAttemptFlags {
        completed: AtomicBool::new(false),
        delivered: AtomicBool::new(false),
        failed: AtomicBool::new(false),
    });
    let gen = WX_GEN.with(|g| {
        let next = g.get().wrapping_add(1).max(1);
        g.set(next);
        next
    });
    WX_FLAGS.with(|f| *f.borrow_mut() = Some(flags.clone()));

    // 4. Events: capture the OAuth callback, allow local-network checks, keep links in-window,
    //    show the window only after the page loads, and detect a renderer that never starts.
    let mut token: i64 = 0;
    {
        let flags_nav = flags.clone();
        let handler = NavigationCompletedEventHandler::create(Box::new(move |_webview, args| {
            let mut ok = windows::core::BOOL::default();
            let mut status = COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN;
            if let Some(args) = args {
                let _ = unsafe { args.IsSuccess(&mut ok) };
                let _ = unsafe { args.WebErrorStatus(&mut status) };
            }
            let success = ok.as_bool();
            // A renderer that dies while starting aborts the navigation; that is not a real
            // page error and must not be shown as the final state.
            let aborted = !success
                && (status == COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED
                    || status == COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN);
            rmb_log!(
                "[rmb-wx] navigation completed success={success} aborted={aborted} status={status:?}"
            );
            if flags_nav.failed.load(Ordering::SeqCst)
                || flags_nav.delivered.load(Ordering::SeqCst)
            {
                return Ok(());
            }
            if aborted {
                flags_nav.failed.store(true, Ordering::SeqCst);
                unsafe {
                    let _ = PostMessageW(
                        Some(hwnd),
                        WM_WX_ABORT,
                        WPARAM(gen as usize),
                        LPARAM(0),
                    );
                }
            } else {
                // Hide WeChat's page scrollbar before the window is shown (it keeps a classic
                // scrollbar visible in this small window even when the content fits).
                let _ = _webview.map(|wv| {
                    let script = HSTRING::from(WX_HIDE_SCROLLBAR_JS);
                    let handler =
                        ExecuteScriptCompletedHandler::create(Box::new(|_res, _json| Ok(())));
                    unsafe {
                        let _ = wv.ExecuteScript(PCWSTR(script.as_ptr()), &handler);
                    }
                });
                flags_nav.completed.store(true, Ordering::SeqCst);
                unsafe {
                    let _ = PostMessageW(
                        Some(hwnd),
                        WM_WX_SHOW,
                        WPARAM(gen as usize),
                        LPARAM(0),
                    );
                }
            }
            Ok(())
        }));
        if let Err(e) = unsafe { webview.add_NavigationCompleted(&handler, &mut token) } {
            rmb_log!("[rmb-wx] add_NavigationCompleted failed: {e}");
        }
    }

    let mut token: i64 = 0;
    {
        let flags_pf = flags.clone();
        let handler = ProcessFailedEventHandler::create(Box::new(move |_webview, args| {
            let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND_UNKNOWN_PROCESS_EXITED;
            if let Some(args) = args {
                let _ = unsafe { args.ProcessFailedKind(&mut kind) };
            }
            rmb_log!("[rmb-wx] webview2 process failed kind={kind:?}");
            if !flags_pf.completed.load(Ordering::SeqCst)
                && !flags_pf.delivered.load(Ordering::SeqCst)
                && kind != COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE
            {
                flags_pf.failed.store(true, Ordering::SeqCst);
                unsafe {
                    let _ = PostMessageW(
                        Some(hwnd),
                        WM_WX_ABORT,
                        WPARAM(gen as usize),
                        LPARAM(0),
                    );
                }
            }
            Ok(())
        }));
        if let Err(e) = unsafe { webview.add_ProcessFailed(&handler, &mut token) } {
            rmb_log!("[rmb-wx] add_ProcessFailed failed: {e}");
        }
    }

    let delivered_nav = flags.clone();
    let prefix_nav = prefix.map(str::to_string);
    let mut token: i64 = 0;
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

    let delivered_popup = flags.clone();
    let prefix_popup = prefix.map(str::to_string);
    let mut token: i64 = 0;
    if let Err(e) = unsafe {
        webview.add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |sender, args| {
                if let Some(args) = args {
                    let _ = unsafe { args.SetHandled(true) };
                    if let Some(uri) = read_new_window_uri(&args) {
                        if is_callback_url(&uri, prefix_popup.as_deref()) {
                            rmb_log!("[rmb-wx] intercept popup callback: {}", shorten(&uri, 140));
                            deliver(hwnd, &uri, &delivered_popup);
                        } else if uri.starts_with("https://") || uri.starts_with("http://") {
                            let h = HSTRING::from(uri.as_str());
                            if let Some(w) = sender {
                                let _ = unsafe { w.Navigate(PCWSTR(h.as_ptr())) };
                            }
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

    // 5. Watchdog: an attempt that sits on a blank page for too long is abandoned so the
    //    fallback (or the next attempt) can take over instead of leaving a white window.
    {
        let flags_wd = flags.clone();
        let raw_hwnd = hwnd.0 as isize;
        let spawned = std::thread::Builder::new()
            .name("rmb-wx-watch".into())
            .spawn(move || {
                let steps = (WX_NAV_TIMEOUT_MS / 500).max(2);
                for _ in 0..steps {
                    std::thread::sleep(std::time::Duration::from_millis(500));
                    if flags_wd.completed.load(Ordering::SeqCst)
                        || flags_wd.delivered.load(Ordering::SeqCst)
                        || flags_wd.failed.load(Ordering::SeqCst)
                    {
                        return;
                    }
                }
                rmb_log!("[rmb-wx] page still blank after {WX_NAV_TIMEOUT_MS} ms");
                flags_wd.failed.store(true, Ordering::SeqCst);
                let h = HWND(raw_hwnd as *mut core::ffi::c_void);
                unsafe {
                    let _ = PostMessageW(Some(h), WM_WX_ABORT, WPARAM(gen as usize), LPARAM(0));
                }
            });
        if spawned.is_err() {
            rmb_log!("[rmb-wx] failed to start load watchdog");
        }
    }

    // 6. Navigate and pump until the window closes or this attempt is aborted.
    let nav = HSTRING::from(qrconnect_url);
    if let Err(e) = unsafe { webview.Navigate(PCWSTR(nav.as_ptr())) } {
        rmb_log!("[rmb-wx] Navigate failed: {e}");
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

    cleanup_controller();
    WX_FLAGS.with(|f| *f.borrow_mut() = None);
    drop(webview);
    drop(controller);
    drop(environment);
    if flags.failed.load(Ordering::SeqCst) {
        Ok(AttemptEnd::Failed)
    } else {
        Ok(AttemptEnd::Closed)
    }
}

#[cfg(test)]
mod tests {
    use super::{auto_popup_enabled, callback_prefix, is_callback_url};

    #[test]
    fn callback_prefix_matches_the_oauth_callback_url() {
        let q = "https://open.weixin.qq.com/connect/qrconnect?appid=wx67b031cd23e5da1b&redirect_uri=https%3A%2F%2Fgkl.supay.tech%2Fes-wx%2Fcallback&response_type=code&scope=snsapi_login&state=abc123&login_type=jssdk&fast_login=0#wechat_redirect";
        let prefix = callback_prefix(q);
        assert_eq!(prefix.as_deref(), Some("https://gkl.supay.tech/es-wx/callback"));
        assert!(is_callback_url("https://gkl.supay.tech/es-wx/callback?code=C&state=abc123", prefix.as_deref()));
        assert!(!is_callback_url("https://gkl.supay.tech/es-wx/other?code=C", prefix.as_deref()));
        assert!(!is_callback_url("https://easyshare.supay.tech/", prefix.as_deref()));
    }

    #[test]
    fn quiet_launch_does_not_pop_the_login_window() {
        // Visible launch: popup allowed (old behaviour).
        assert!(auto_popup_enabled(false, false, false));
        // Quiet / automation launch: no surprise window on the user's desktop.
        assert!(!auto_popup_enabled(true, false, false));
        // Explicit opt-ins still work.
        assert!(auto_popup_enabled(true, true, false));
        assert!(auto_popup_enabled(false, true, false));
        // RMB_NO_WX_LOGIN wins over everything.
        assert!(!auto_popup_enabled(false, false, true));
        assert!(!auto_popup_enabled(true, true, true));
    }
}
