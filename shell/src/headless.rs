//! Headless (windowless / off-screen rendering) screenshot mode.
//!
//! `rmb-shell.exe --headless [--headless=new] --screenshot=<out.png> --window-size=W,H [options] <url>`
//!
//! This is a one-shot mode: it never creates a visible window, never forwards to the running
//! browser instance, never starts the control/CDP servers or hover poller, renders the page
//! through CEF's off-screen renderer (`Settings.windowless_rendering_enabled` +
//! `WindowInfo::set_as_windowless` + `RenderHandler::on_paint`), writes one PNG atomically and
//! exits. Without `--headless` the normal browser startup path in `main.rs` is untouched.
//!
//! Command line (compatible with Edge/Chrome `--headless --screenshot`):
//!   --headless | --headless=new        enable this mode
//!   --screenshot=<png>                 output PNG path (required; parent directory must exist)
//!   --window-size=W,H                  viewport in pixels (default 1280,900, DPR=1)
//!   --default-background-color=AARRGGBB  background (default FFFFFFFF; 00000000 = transparent)
//!   --user-data-dir=<dir>              profile/cache directory (default: private temp dir, cleaned)
//!   --url=<url> | <last positional>    http(s)://, file://, data:, rmb:// or a local file path
//!   --timeout-ms=<ms>                  total load + capture timeout (default 30000)
//!   --virtual-time-budget=<ms>         extra settle wait after load before capture (optional)
//!   --hide-scrollbars, --disable-gpu, --no-first-run, --no-default-browser-check,
//!   --use-mock-keychain, --password-store=basic, --disable-extensions  accepted / ignored
//!   -h | --help                        print this help
//!
//! Exit codes: 0 success, 1 general failure (load/CEF/write), 2 bad arguments, 3 timeout.

use cef::*;
use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const EXIT_OK: i32 = 0;
const EXIT_FAIL: i32 = 1;
const EXIT_USAGE: i32 = 2;
const EXIT_TIMEOUT: i32 = 3;

/// Delay between the main frame load finishing and taking the screenshot: lets layout,
/// images and the final paint settle. Extra `--virtual-time-budget` is added on top.
const SETTLE_MS: u64 = 150;

const HELP: &str = "\
RMBrowser headless screenshot mode

Usage:
  rmb-shell.exe --headless [--headless=new] --screenshot=<out.png> [options] <url>

Options:
  --screenshot=<png>                 PNG file to write (required)
  --window-size=W,H                  viewport size in pixels (default 1280,900, DPR=1)
  --default-background-color=AARRGGBB
                                     background colour (default FFFFFFFF; 00000000 = transparent)
  --user-data-dir=<dir>              profile/cache directory (default: temporary dir, removed on exit)
  --url=<url>                        page to render (or pass it as the last positional argument)
                                     supports http(s)://, file://..., data:... and local file paths
  --timeout-ms=<ms>                  total load + capture timeout (default 30000)
  --virtual-time-budget=<ms>         extra wait after load before capture (default 0)
  --hide-scrollbars                  accepted for Edge/Chrome compatibility
  --disable-gpu, --no-first-run, --no-default-browser-check, --use-mock-keychain,
  --password-store=basic, --disable-extensions
                                     accepted for Edge/Chrome compatibility
  -h, --help                         show this help

Exit codes:
  0  screenshot written
  1  general failure (load error, CEF init failed, cannot write file)
  2  invalid arguments
  3  timeout
";

// ------------------------------------------------------------------ option parsing

#[derive(Clone)]
struct HeadlessOpts {
    screenshot: PathBuf,
    url: String,
    width: i32,
    height: i32,
    bg_argb: u32,
    user_data_dir: Option<PathBuf>,
    timeout_ms: u64,
    virtual_time_budget_ms: u64,
    hide_scrollbars: bool,
}

enum Parsed {
    Help,
    Run(HeadlessOpts),
}

/// True when the raw process arguments select headless mode (`--headless` / `--headless=new`).
pub fn requested() -> bool {
    std::env::args_os()
        .skip(1)
        .any(|a| {
            let s = a.to_string_lossy();
            s == "--headless"
                || s.starts_with("--headless=")
                || s == "--help"
                || s == "-h"
        })
}

fn value_of<'a>(arg: &'a str, name: &str) -> Option<&'a str> {
    arg.strip_prefix(name)?.strip_prefix('=')
}

fn parse_args(args: &[String]) -> Result<Parsed, (i32, String)> {
    let mut screenshot: Option<PathBuf> = None;
    let mut url: Option<String> = None;
    let mut width: i32 = 1280;
    let mut height: i32 = 900;
    let mut bg_argb: u32 = 0xFFFF_FFFF;
    let mut user_data_dir: Option<PathBuf> = None;
    let mut timeout_ms: u64 = 30_000;
    let mut virtual_time_budget_ms: u64 = 0;
    let mut hide_scrollbars = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--help" || a == "-h" {
            return Ok(Parsed::Help);
        }
        if a == "--headless" || a.starts_with("--headless=") || a == "--disable-gpu"
            || a == "--no-first-run" || a == "--no-default-browser-check"
            || a == "--use-mock-keychain" || a == "--password-store=basic"
            || a == "--disable-extensions"
        {
            i += 1;
            continue;
        }
        if a == "--hide-scrollbars" {
            hide_scrollbars = true;
            i += 1;
            continue;
        }
        if let Some(v) = value_of(a, "--screenshot") {
            if v.is_empty() {
                return Err((EXIT_USAGE, "--screenshot requires a file path".into()));
            }
            screenshot = Some(PathBuf::from(v));
        } else if a == "--screenshot" {
            i += 1;
            let Some(v) = args.get(i) else {
                return Err((EXIT_USAGE, "--screenshot requires a file path".into()));
            };
            screenshot = Some(PathBuf::from(v));
        } else if let Some(v) = value_of(a, "--window-size") {
            let Some((w, h)) = parse_size(v) else {
                return Err((
                    EXIT_USAGE,
                    format!("invalid --window-size={v} (expected W,H, e.g. 96,96)"),
                ));
            };
            width = w;
            height = h;
        } else if let Some(v) = value_of(a, "--default-background-color") {
            let Some(c) = parse_argb(v) else {
                return Err((
                    EXIT_USAGE,
                    format!("invalid --default-background-color={v} (expected AARRGGBB)"),
                ));
            };
            bg_argb = c;
        } else if let Some(v) = value_of(a, "--user-data-dir") {
            if v.is_empty() {
                return Err((EXIT_USAGE, "--user-data-dir requires a directory".into()));
            }
            user_data_dir = Some(PathBuf::from(v));
        } else if let Some(v) = value_of(a, "--timeout-ms") {
            match v.parse::<u64>() {
                Ok(n) if n > 0 => timeout_ms = n,
                _ => {
                    return Err((
                        EXIT_USAGE,
                        format!("invalid --timeout-ms={v} (expected positive milliseconds)"),
                    ))
                }
            }
        } else if let Some(v) = value_of(a, "--virtual-time-budget") {
            match v.parse::<u64>() {
                Ok(n) => virtual_time_budget_ms = n,
                Err(_) => {
                    return Err((
                        EXIT_USAGE,
                        format!("invalid --virtual-time-budget={v} (expected milliseconds)"),
                    ))
                }
            }
        } else if let Some(v) = value_of(a, "--url") {
            if v.is_empty() {
                return Err((EXIT_USAGE, "--url requires a value".into()));
            }
            url = Some(v.to_string());
        } else if a.starts_with("--") {
            // Unknown switches (Edge/Chrome compatibility): accept and ignore.
        } else if url.is_none() {
            url = Some(a.to_string());
        }
        i += 1;
    }

    let Some(screenshot) = screenshot else {
        return Err((
            EXIT_USAGE,
            "missing --screenshot=<png> (required in --headless mode)".into(),
        ));
    };
    let Some(url) = url else {
        return Err((
            EXIT_USAGE,
            "missing URL (pass --url=<url> or a positional URL / file path)".into(),
        ));
    };
    Ok(Parsed::Run(HeadlessOpts {
        screenshot,
        url,
        width,
        height,
        bg_argb,
        user_data_dir,
        timeout_ms,
        virtual_time_budget_ms,
        hide_scrollbars,
    }))
}

fn parse_size(v: &str) -> Option<(i32, i32)> {
    let (w, h) = v.split_once(',')?;
    let w: i32 = w.trim().parse().ok()?;
    let h: i32 = h.trim().parse().ok()?;
    if (1..=16384).contains(&w) && (1..=16384).contains(&h) {
        Some((w, h))
    } else {
        None
    }
}

fn parse_argb(v: &str) -> Option<u32> {
    let s = v.trim().trim_start_matches('#').trim_start_matches("0x");
    if s.is_empty() || s.len() > 8 || !s.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(s, 16).ok().map(|n| {
        if s.len() == 6 {
            0xFF00_0000 | n
        } else {
            n
        }
    })
}

// ------------------------------------------------------------------ URL helpers

fn normalize_url(raw: &str) -> Result<String, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Err("empty URL".into());
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("file://")
        || lower.starts_with("data:")
        || lower.starts_with("about:")
        || lower.starts_with("rmb://")
    {
        return Ok(s.to_string());
    }
    let p = PathBuf::from(s);
    let abs = if p.is_absolute() {
        p
    } else {
        std::env::current_dir()
            .map_err(|e| format!("cannot resolve local path: {e}"))?
            .join(p)
    };
    let text = abs.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file:");
    if let Some(rest) = text.strip_prefix("//") {
        out.push_str("//");
        out.push_str(&percent_encode_path(rest));
    } else {
        out.push_str("///");
        out.push_str(&percent_encode_path(text.trim_start_matches('/')));
    }
    Ok(out)
}

fn percent_encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for b in path.bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/' | b':');
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Best-effort conversion of a `file://` URL back to a local path (for early existence checks).
fn file_url_to_path(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let mut bytes: Vec<u8> = Vec::with_capacity(rest.len());
    let raw = rest.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            let hi = (raw[i + 1] as char).to_digit(16)?;
            let lo = (raw[i + 2] as char).to_digit(16)?;
            bytes.push(((hi << 4) | lo) as u8);
            i += 3;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    let mut s = String::from_utf8(bytes).ok()?;
    if s.starts_with('/') {
        // file:///C:/... -> C:/...
        let b = s.as_bytes();
        if b.len() >= 3 && b[1].is_ascii_alphabetic() && b[2] == b':' {
            s.remove(0);
            s = s.replace('/', "\\");
            return Some(PathBuf::from(s));
        }
    }
    if let Some(unc) = s.strip_prefix("//") {
        return Some(PathBuf::from(format!("\\\\{}", unc.replace('/', "\\"))));
    }
    if s.starts_with('/') {
        s = s.replace('/', "\\");
        return Some(PathBuf::from(s));
    }
    None
}

// ------------------------------------------------------------------ shared state

struct PaintFrame {
    pixels: Vec<u8>, // RGBA8, width*height*4, unpremultiplied, background composited
    buf_w: i32,
    buf_h: i32,
}

struct Inner {
    loaded_at: Option<Instant>,
    load_error: Option<String>,
    browser_error: Option<String>,
    frame: Option<PaintFrame>,
}

struct State {
    opts: HeadlessOpts,
    url: String,
    profile_dir: PathBuf,
    temp_profile: bool,
    started: Instant,
    inner: Mutex<Inner>,
    exit_code: AtomicI32,
}

impl State {
    fn new(opts: HeadlessOpts, url: String, profile_dir: PathBuf, temp_profile: bool) -> Self {
        Self {
            opts,
            url,
            profile_dir,
            temp_profile,
            started: Instant::now(),
            inner: Mutex::new(Inner {
                loaded_at: None,
                load_error: None,
                browser_error: None,
                frame: None,
            }),
            exit_code: AtomicI32::new(EXIT_FAIL),
        }
    }

    fn mark_load_end(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            if inner.loaded_at.is_none() && inner.load_error.is_none() {
                inner.loaded_at = Some(Instant::now());
            }
        }
    }

    fn mark_load_error(&self, msg: String) {
        if let Ok(mut inner) = self.inner.lock() {
            if inner.load_error.is_none() {
                inner.load_error = Some(msg);
            }
        }
    }

    fn mark_browser_error(&self, msg: String) {
        if let Ok(mut inner) = self.inner.lock() {
            if inner.browser_error.is_none() {
                inner.browser_error = Some(msg);
            }
        }
    }

    fn store_frame(&self, frame: PaintFrame) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.frame = Some(frame);
        }
    }
}

/// Write an error line to stderr without ever panicking (GUI subsystem may lack stderr).
fn report(msg: &str) {
    let _ = std::io::stderr().write_all(format!("rmb-shell headless: {msg}\n").as_bytes());
}

/// Debug tracing, enabled with `RMB_HEADLESS_DEBUG=1`.
fn hlog(msg: &str) {
    if std::env::var_os("RMB_HEADLESS_DEBUG").is_some() {
        let _ = std::io::stderr().write_all(format!("[rmb-headless] {msg}\n").as_bytes());
    }
}

fn write_stdout(text: &str) {
    let _ = std::io::stdout().write_all(text.as_bytes());
}

fn remove_dir_retry(dir: &Path) {
    let mut last = String::new();
    for i in 0..60 {
        if !dir.exists() {
            return;
        }
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return,
            Err(e) => last = e.to_string(),
        }
        std::thread::sleep(Duration::from_millis(50 + (i.min(10) as u64) * 10));
    }
    hlog(&format!(
        "could not remove temp profile {}: {last}",
        dir.display()
    ));
}

// ------------------------------------------------------------------ PNG + paint conversion

/// Convert one CEF OSR `on_paint` buffer (premultiplied BGRA) to unpremultiplied RGBA,
/// composited over the requested background colour (`AARRGGBB`).
fn convert_paint(src: &[u8], buf_w: usize, buf_h: usize, out_w: usize, out_h: usize, bg_argb: u32) -> Vec<u8> {
    let bg_a = ((bg_argb >> 24) & 0xFF) as u32;
    let bg_r = ((bg_argb >> 16) & 0xFF) as u32;
    let bg_g = ((bg_argb >> 8) & 0xFF) as u32;
    let bg_b = (bg_argb & 0xFF) as u32;
    // Background in premultiplied form.
    let bg_pa = bg_a;
    let bg_pr = (bg_r * bg_a + 127) / 255;
    let bg_pg = (bg_g * bg_a + 127) / 255;
    let bg_pb = (bg_b * bg_a + 127) / 255;

    let copy_w = buf_w.min(out_w);
    let copy_h = buf_h.min(out_h);
    let mut out = vec![0u8; out_w * out_h * 4];

    // Pixels outside the buffer keep the plain background colour.
    if bg_pa > 0 {
        for y in 0..out_h {
            for x in 0..out_w {
                if x < copy_w && y < copy_h {
                    continue;
                }
                let di = (y * out_w + x) * 4;
                let (r, g, b) = if bg_pa == 255 {
                    (bg_r, bg_g, bg_b)
                } else {
                    (
                        (bg_pr * 255 / bg_pa).min(255),
                        (bg_pg * 255 / bg_pa).min(255),
                        (bg_pb * 255 / bg_pa).min(255),
                    )
                };
                out[di] = r as u8;
                out[di + 1] = g as u8;
                out[di + 2] = b as u8;
                out[di + 3] = bg_pa as u8;
            }
        }
    }

    for y in 0..copy_h {
        for x in 0..copy_w {
            let si = (y * buf_w + x) * 4;
            let b = src[si] as u32;
            let g = src[si + 1] as u32;
            let r = src[si + 2] as u32;
            let a = src[si + 3] as u32;

            // Porter-Duff "over": premultiplied src over premultiplied background.
            let inv = 255 - a;
            let out_a = a + (bg_pa * inv + 127) / 255;
            let out_r_pre = r + (bg_pr * inv + 127) / 255;
            let out_g_pre = g + (bg_pg * inv + 127) / 255;
            let out_b_pre = b + (bg_pb * inv + 127) / 255;

            let (rr, gg, bb) = if out_a > 0 {
                (
                    (out_r_pre * 255 / out_a).min(255),
                    (out_g_pre * 255 / out_a).min(255),
                    (out_b_pre * 255 / out_a).min(255),
                )
            } else {
                (0, 0, 0)
            };
            let di = (y * out_w + x) * 4;
            out[di] = rr as u8;
            out[di + 1] = gg as u8;
            out[di + 2] = bb as u8;
            out[di + 3] = out_a.min(255) as u8;
        }
    }
    out
}

fn encode_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc
            .write_header()
            .map_err(|e| format!("png header: {e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("png data: {e}"))?;
    }
    Ok(out)
}

fn write_png_atomic(dest: &Path, rgba: &[u8], width: u32, height: u32) -> Result<(), String> {
    let data = encode_png(rgba, width, height)?;
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    if !parent.is_dir() {
        return Err(format!(
            "output directory does not exist: {}",
            parent.display()
        ));
    }
    let name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "screenshot.png".to_string());
    let tmp = parent.join(format!(".{name}.tmp-{}", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, &data) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("cannot write {}: {e}", tmp.display()));
    }
    match std::fs::rename(&tmp, dest) {
        Ok(()) => Ok(()),
        Err(first) => {
            // On Windows rename fails when the destination already exists; replace it.
            if dest.exists() && std::fs::remove_file(dest).is_ok() {
                if std::fs::rename(&tmp, dest).is_ok() {
                    return Ok(());
                }
            }
            let _ = std::fs::remove_file(&tmp);
            Err(format!("cannot move screenshot to {}: {first}", dest.display()))
        }
    }
}

// ------------------------------------------------------------------ coordinator thread

fn coordinator(state: Arc<State>) {
    let deadline = state.started + Duration::from_millis(state.opts.timeout_ms);
    let settle = Duration::from_millis(SETTLE_MS)
        + Duration::from_millis(state.opts.virtual_time_budget_ms);

    let code = loop {
        let now = Instant::now();
        let mut failure: Option<(i32, String)> = None;
        let mut snapshot: Option<(Vec<u8>, i32, i32)> = None;

        {
            let mut inner = match state.inner.lock() {
                Ok(inner) => inner,
                Err(_) => {
                    report("internal state lock poisoned");
                    break EXIT_FAIL;
                }
            };
            if let Some(err) = inner.browser_error.take() {
                failure = Some((EXIT_FAIL, err));
            } else if let Some(err) = inner.load_error.take() {
                failure = Some((EXIT_FAIL, err));
            } else if let Some(loaded) = inner.loaded_at {
                if now.duration_since(loaded) >= settle {
                    if let Some(frame) = inner.frame.as_ref() {
                        if frame.buf_w >= state.opts.width && frame.buf_h >= state.opts.height {
                            snapshot =
                                Some((frame.pixels.clone(), state.opts.width, state.opts.height));
                        }
                    }
                }
            }
        }

        if let Some((code, msg)) = failure.take() {
            report(&msg);
            break code;
        }

        if let Some((pixels, w, h)) = snapshot {
            match write_png_atomic(&state.opts.screenshot, &pixels, w as u32, h as u32) {
                Ok(()) => break EXIT_OK,
                Err(e) => {
                    report(&format!("failed to write screenshot: {e}"));
                    break EXIT_FAIL;
                }
            }
        }

        if now >= deadline {
            report(&format!(
                "timeout after {} ms waiting for load/paint (url={})",
                state.opts.timeout_ms, state.url
            ));
            break EXIT_TIMEOUT;
        }
        std::thread::sleep(Duration::from_millis(15));
    };

    state.exit_code.store(code, Ordering::SeqCst);
    hlog(&format!("outcome decided code={code}, posting quit task"));

    // Ask the UI thread to close the off-screen browser; `on_before_close` quits the loop.
    let mut task = RmbHeadlessQuitTask::new();
    post_task(ThreadId::UI, Some(&mut task));

    // Safety net: if CEF shutdown ever stalls, do not hang the caller.
    std::thread::sleep(Duration::from_millis(2500));
    if state.temp_profile {
        remove_dir_retry(&state.profile_dir);
    }
    std::process::exit(code);
}

// ------------------------------------------------------------------ CEF handlers

thread_local! {
    static HEADLESS_BROWSER: RefCell<Option<Browser>> = RefCell::new(None);
}

wrap_task! {
    struct RmbHeadlessQuitTask;
    impl Task {
        fn execute(&self) {
            hlog("quit task execute");
            HEADLESS_BROWSER.with(|cell| {
                if let Some(browser) = cell.borrow_mut().take() {
                    if let Some(host) = browser.host() {
                        hlog("quit task: closing browser");
                        host.close_browser(1);
                    } else {
                        hlog("quit task: browser has no host");
                    }
                } else {
                    hlog("quit task: no browser handle");
                }
            });
            // CloseBrowser() does not reliably reach OnBeforeClose for a windowless browser
            // (there is no native window to tear down), so end the loop here; shutdown() below
            // performs CEF teardown.
            quit_message_loop();
        }
    }
}

wrap_render_handler! {
    struct RmbHeadlessRenderHandler {
        state: Arc<State>,
    }

    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                *rect = Rect {
                    x: 0,
                    y: 0,
                    width: self.state.opts.width,
                    height: self.state.opts.height,
                };
            }
        }

        fn screen_info(
            &self,
            _browser: Option<&mut Browser>,
            screen_info: Option<&mut ScreenInfo>,
        ) -> i32 {
            if let Some(info) = screen_info {
                let rect = Rect {
                    x: 0,
                    y: 0,
                    width: self.state.opts.width,
                    height: self.state.opts.height,
                };
                *info = ScreenInfo {
                    device_scale_factor: 1.0,
                    depth: 32,
                    depth_per_component: 8,
                    is_monochrome: 0,
                    rect: rect.clone(),
                    available_rect: rect,
                    ..Default::default()
                };
            }
            1
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            _dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: i32,
            height: i32,
        ) {
            if type_ != PaintElementType::VIEW || buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            let (bw, bh) = (width as usize, height as usize);
            let len = match bw.checked_mul(bh).and_then(|n| n.checked_mul(4)) {
                Some(n) => n,
                None => return,
            };
            hlog(&format!("on_paint type={} {}x{}", type_.get_raw(), width, height));
            let src = unsafe { std::slice::from_raw_parts(buffer, len) };
            let out_w = self.state.opts.width as usize;
            let out_h = self.state.opts.height as usize;
            let pixels = convert_paint(src, bw, bh, out_w, out_h, self.state.opts.bg_argb);
            self.state.store_frame(PaintFrame {
                pixels,
                buf_w: width,
                buf_h: height,
            });
        }
    }
}

wrap_load_handler! {
    struct RmbHeadlessLoadHandler {
        state: Arc<State>,
    }

    impl LoadHandler {
        fn on_load_end(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _http_status_code: i32,
        ) {
            if let Some(frame) = frame {
                if frame.is_main() != 0 {
                    hlog(&format!("main frame on_load_end status={_http_status_code}"));
                    self.state.mark_load_end();
                }
            }
        }

        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            error_text: Option<&CefString>,
            failed_url: Option<&CefString>,
        ) {
            let Some(f) = frame else { return };
            if f.is_main() == 0 {
                return;
            }
            let code = error_code.get_raw();
            hlog(&format!("main frame on_load_error code={code}"));
            if code == 0 {
                return;
            }
            let text = error_text.map(|s| s.to_string()).unwrap_or_default();
            let url = failed_url.map(|s| s.to_string()).unwrap_or_default();
            self.state.mark_load_error(format!(
                "failed to load {url}: {text} (error {code})"
            ));
        }
    }
}

wrap_life_span_handler! {
    struct RmbHeadlessLifeSpanHandler;

    impl LifeSpanHandler {
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            hlog("life_span on_after_created");
            if let Some(browser) = browser {
                let browser = browser.clone();
                HEADLESS_BROWSER.with(|cell| {
                    *cell.borrow_mut() = Some(browser);
                });
            }
        }

        fn do_close(&self, _browser: Option<&mut Browser>) -> i32 {
            hlog("life_span do_close");
            1
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            hlog("life_span on_before_close");
            HEADLESS_BROWSER.with(|cell| {
                cell.borrow_mut().take();
            });
            quit_message_loop();
        }
    }
}

wrap_client! {
    struct RmbHeadlessClient {
        state: Arc<State>,
    }

    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(RmbHeadlessRenderHandler::new(self.state.clone()))
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(RmbHeadlessLoadHandler::new(self.state.clone()))
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(RmbHeadlessLifeSpanHandler::new())
        }
    }
}

wrap_browser_process_handler! {
    struct RmbHeadlessBrowserProcessHandler {
        state: Arc<State>,
    }

    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            hlog("on_context_initialized");
            let state = self.state.clone();
            #[cfg(windows)]
            let parent_handle = sys::HWND(std::ptr::null_mut());
            #[cfg(not(windows))]
            let parent_handle = 0 as sys::cef_window_handle_t;
            let mut window_info = WindowInfo::default().set_as_windowless(parent_handle);
            window_info.window_name = CefString::from("rmb-headless");
            window_info.bounds = Rect {
                x: 0,
                y: 0,
                width: state.opts.width,
                height: state.opts.height,
            };

            let mut browser_settings = BrowserSettings::default();
            browser_settings.windowless_frame_rate = 60;
            // Keep CEF's transparent OSR canvas; the requested background colour is
            // composited onto the captured pixels in `convert_paint`.
            browser_settings.background_color = 0;

            let mut client = RmbHeadlessClient::new(state.clone());
            let url = CefString::from(state.url.as_str());
            let ok = browser_host_create_browser(
                Some(&window_info),
                Some(&mut client),
                Some(&url),
                Some(&browser_settings),
                None,
                None,
            );
            hlog(&format!("browser_host_create_browser -> {ok}"));
            if ok == 0 {
                state.mark_browser_error("failed to create off-screen browser".into());
            }
        }
    }
}

wrap_app! {
    struct RmbHeadlessApp {
        state: Arc<State>,
    }

    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(RmbHeadlessBrowserProcessHandler::new(self.state.clone()))
        }

        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            let Some(cmd) = command_line else { return };
            // Chromium/CEF must not treat our own `--headless` switch as a browser-mode flag:
            // we drive off-screen rendering through CEF's windowless API instead.
            let headless = CefString::from("headless");
            if cmd.has_switch(Some(&headless)) != 0 {
                cmd.remove_switch(Some(&headless));
            }
            let disable_gpu = CefString::from("disable-gpu");
            if cmd.has_switch(Some(&disable_gpu)) == 0 {
                cmd.append_switch(Some(&disable_gpu));
            }
            let force_light = CefString::from("force-light-mode");
            if cmd.has_switch(Some(&force_light)) == 0 {
                cmd.append_switch(Some(&force_light));
            }
            let scale = CefString::from("force-device-scale-factor");
            if cmd.has_switch(Some(&scale)) == 0 {
                cmd.append_switch_with_value(Some(&scale), Some(&CefString::from("1")));
            }
            let hidpi = CefString::from("high-dpi-support");
            if cmd.has_switch(Some(&hidpi)) == 0 {
                cmd.append_switch_with_value(Some(&hidpi), Some(&CefString::from("1")));
            }
            if self.state.opts.hide_scrollbars {
                let hide = CefString::from("hide-scrollbars");
                if cmd.has_switch(Some(&hide)) == 0 {
                    cmd.append_switch(Some(&hide));
                }
            }
        }
    }
}

// ------------------------------------------------------------------ entry

/// Run the headless screenshot job. Returns the process exit code.
pub fn run(main_args: &MainArgs) -> i32 {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let opts = match parse_args(&args) {
        Ok(Parsed::Help) => {
            write_stdout(HELP);
            return EXIT_OK;
        }
        Ok(Parsed::Run(o)) => o,
        Err((code, msg)) => {
            report(&msg);
            return code;
        }
    };

    let url = match normalize_url(&opts.url) {
        Ok(u) => u,
        Err(msg) => {
            report(&msg);
            return EXIT_USAGE;
        }
    };
    if url.starts_with("file://") {
        if let Some(path) = file_url_to_path(&url) {
            if !path.exists() {
                report(&format!("file not found: {}", path.display()));
                return EXIT_FAIL;
            }
        }
    }

    let shot = &opts.screenshot;
    if shot.is_dir() {
        report(&format!("--screenshot points at a directory: {}", shot.display()));
        return EXIT_USAGE;
    }
    let shot_parent = shot
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    if !shot_parent.is_dir() {
        report(&format!(
            "screenshot directory does not exist: {}",
            shot_parent.display()
        ));
        return EXIT_USAGE;
    }

    let temp_profile = opts.user_data_dir.is_none();
    let profile_dir = match &opts.user_data_dir {
        Some(d) => d.clone(),
        None => std::env::temp_dir().join(format!("rmb-headless-{}", std::process::id())),
    };
    if let Err(e) = std::fs::create_dir_all(&profile_dir) {
        report(&format!(
            "cannot create profile directory {}: {e}",
            profile_dir.display()
        ));
        return EXIT_FAIL;
    }

    let state = Arc::new(State::new(
        opts.clone(),
        url,
        profile_dir.clone(),
        temp_profile,
    ));

    // With a caller-supplied `--user-data-dir` keep the normal on-disk profile/cache there.
    // For the default throwaway session leave both empty: CEF then keeps its cache in memory
    // and holds no file handles in the private temp directory, so it can be removed cleanly
    // before the process exits (CEF's disk cache keeps files locked until process exit).
    let (cache, log_file) = if temp_profile {
        (CefString::from(""), CefString::from(""))
    } else {
        let cache = CefString::from(profile_dir.to_string_lossy().as_ref());
        let log_path = profile_dir.join("cef.log");
        (cache, CefString::from(log_path.to_string_lossy().as_ref()))
    };
    let settings = Settings {
        no_sandbox: 1,
        windowless_rendering_enabled: 1,
        remote_debugging_port: 0,
        cache_path: cache,
        log_file,
        log_severity: LogSeverity::ERROR,
        ..Default::default()
    };

    let mut app = RmbHeadlessApp::new(state.clone());
    let init = initialize(Some(main_args), Some(&settings), Some(&mut app), std::ptr::null_mut());
    if init == 0 {
        report("CEF initialize failed");
        if temp_profile {
            remove_dir_retry(&profile_dir);
        }
        return EXIT_FAIL;
    }

    let coord_state = state.clone();
    std::thread::spawn(move || coordinator(coord_state));

    run_message_loop();
    hlog("message loop returned");
    shutdown();
    hlog("shutdown returned");

    let code = state.exit_code.load(Ordering::SeqCst);
    if temp_profile {
        remove_dir_retry(&profile_dir);
    }
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_size_ok_and_bad() {
        assert_eq!(parse_size("96,96"), Some((96, 96)));
        assert_eq!(parse_size("0,10"), None);
        assert_eq!(parse_size("abc"), None);
    }

    #[test]
    fn parse_argb_transparent_white_and_rgb() {
        assert_eq!(parse_argb("00000000"), Some(0));
        assert_eq!(parse_argb("FFFFFFFF"), Some(0xFFFF_FFFF));
        assert_eq!(parse_argb("FF0000"), Some(0xFFFF_0000));
        assert_eq!(parse_argb("80FF0000"), Some(0x80FF_0000));
        assert_eq!(parse_argb("zz"), None);
    }

    #[test]
    fn bg_is_composited_and_unpremultiplied() {
        // One premultiplied BGRA red pixel (b=0,g=0,r=255,a=255) -> RGBA red.
        let bgra = [0u8, 0, 255, 255];
        let out = convert_paint(&bgra, 1, 1, 1, 1, 0xFFFF_FFFF);
        assert_eq!(out, vec![255, 0, 0, 255]);
        // Transparent background: unpremultiply a half-transparent red pixel.
        let bgra = [0u8, 0, 128, 128];
        let out = convert_paint(&bgra, 1, 1, 1, 1, 0x0000_0000);
        assert_eq!(out[3], 128);
        assert!(out[0] >= 254, "unpremultiplied red expected, got {}", out[0]);
        // Opaque blue background behind a transparent pixel.
        let bgra = [0u8, 0, 0, 0];
        let out = convert_paint(&bgra, 1, 1, 1, 1, 0xFF00_00FF);
        assert_eq!(out, vec![0, 0, 255, 255]);
    }

    #[test]
    #[cfg(windows)] // expects a Windows drive-letter path (`D://...`)
    fn local_path_becomes_file_url() {
        let u = normalize_url(r"D:\tmp\a b\页.html").unwrap();
        assert!(u.starts_with("file:///D:/tmp/a%20b/"), "got {u}");
        assert!(u.ends_with(".html"));
        assert!(u.contains("%E9%A1%B5"));
    }
}
