use crate::cdp::{Attached, CdpClient, RawTab};
use anyhow::{anyhow, Context, Result};
use chromiumoxide::browser::{Browser, BrowserConfig};
use chromiumoxide::cdp::browser_protocol::page::CaptureScreenshotFormat;
use chromiumoxide::layout::Point;
use chromiumoxide::page::{Page, ScreenshotParams};
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

pub enum Action {
    Click { target: String },
    Fill { target: String, text: String },
    Scroll { dx: f64, dy: f64 },
    Wait { ms: u64 },
}

struct State {
    /// Set when we launched our own Chromium.
    browser: Option<Browser>,
    /// Set when attached to an external browser (e.g. our CEF `rmb-shell`).
    raw: Option<Arc<CdpClient>>,
    handler_task: Option<JoinHandle<()>>,
    tabs: Vec<Tab>,
    active: usize,
}

#[derive(Clone)]
enum Tab {
    /// Tab driven by chromiumoxide (launch mode).
    Ox(Page),
    /// Tab driven by the raw CDP client (attach mode).
    Raw(RawTab),
}

impl Tab {
    async fn url(&self) -> String {
        match self {
            Tab::Ox(p) => p.url().await.ok().flatten().unwrap_or_default(),
            Tab::Raw(t) => t.url().await,
        }
    }

    async fn title(&self) -> String {
        match self {
            Tab::Ox(p) => page_title(p).await,
            Tab::Raw(t) => t.title().await,
        }
    }

    async fn goto(&self, url: &str) -> Result<()> {
        match self {
            Tab::Ox(p) => p
                .goto(url)
                .await
                .with_context(|| format!("navigate to {url}"))
                .map(|_| ()),
            Tab::Raw(t) => t
                .goto(url)
                .await
                .with_context(|| format!("navigate to {url}")),
        }
    }

    async fn eval(&self, js: &str) -> Result<Value> {
        match self {
            Tab::Ox(p) => eval_value(p, js).await,
            Tab::Raw(t) => t.eval(js).await,
        }
    }

    async fn click(&self, x: f64, y: f64) -> Result<()> {
        match self {
            Tab::Ox(p) => p
                .click(Point::new(x, y))
                .await
                .with_context(|| format!("mouse click at ({x}, {y})"))
                .map(|_| ()),
            Tab::Raw(t) => t
                .click(x, y)
                .await
                .with_context(|| format!("mouse click at ({x}, {y})")),
        }
    }

    async fn screenshot_png(&self, full_page: bool) -> Result<Vec<u8>> {
        match self {
            Tab::Ox(p) => {
                let params = ScreenshotParams::builder()
                    .format(CaptureScreenshotFormat::Png)
                    .full_page(full_page)
                    .build();
                p.screenshot(params).await.context("take screenshot")
            }
            Tab::Raw(t) => t.screenshot(full_page).await.context("take screenshot"),
        }
    }

    async fn bring_to_front(&self) {
        match self {
            Tab::Ox(p) => {
                p.bring_to_front().await.ok();
            }
            Tab::Raw(t) => t.bring_to_front().await,
        }
    }

    async fn close(&self) {
        match self {
            Tab::Ox(p) => {
                p.clone().close().await.ok();
            }
            Tab::Raw(t) => {
                t.close().await.ok();
            }
        }
    }
}

async fn open_tab(st: &State, url: &str) -> Result<Tab> {
    if let Some(b) = &st.browser {
        Ok(Tab::Ox(b.new_page(url).await.context("open new tab")?))
    } else if let Some(c) = &st.raw {
        Ok(Tab::Raw(
            Attached::new(c.clone())
                .create_tab(url)
                .await
                .context("open new tab")?,
        ))
    } else {
        Err(anyhow!("browser state missing"))
    }
}

#[derive(Clone)]
pub struct BrowserSession {
    state: Arc<Mutex<Option<State>>>,
    profile_dir: PathBuf,
}

const SNAPSHOT_JS: &str = r#"(() => {
  const MAX = __MAX__;
  const els = new Map();
  globalThis.__rmbEls = els;
  const clean = (s) => String(s == null ? '' : s).replace(/\s+/g, ' ').trim();
  const selector = 'a[href],button,input,select,textarea,[role="button"],[role="link"],[role="textbox"],[role="checkbox"],[role="combobox"],[role="tab"],[contenteditable="true"],[onclick]';
  const nodes = Array.from(document.querySelectorAll(selector));
  const items = [];
  for (const el of nodes) {
    if (items.length >= MAX) break;
    const tag = el.tagName.toLowerCase();
    const type = (el.getAttribute('type') || '').toLowerCase();
    if (tag === 'input' && type === 'hidden') continue;
    const r = el.getBoundingClientRect();
    const cs = getComputedStyle(el);
    if (r.width <= 0 || r.height <= 0 || cs.visibility === 'hidden' || cs.display === 'none') continue;
    let label = '';
    if (tag === 'input' || tag === 'textarea') {
      if (type === 'submit' || type === 'button' || type === 'reset') label = el.value || '';
      else label = el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('name') || '';
    } else if (tag === 'select') {
      label = el.getAttribute('aria-label') || el.getAttribute('name') || '';
    } else {
      label = el.getAttribute('aria-label') || el.innerText || el.textContent || '';
    }
    label = clean(label).slice(0, 80);
    const ref = 'e' + (items.length + 1);
    els.set(ref, el);
    const item = { ref: ref, tag: tag };
    if (type) item.type = type;
    if (label) item.text = label;
    if (el.id) item.id = el.id;
    if (tag === 'a' && el.getAttribute('href')) item.href = el.getAttribute('href').slice(0, 160);
    if ((tag === 'input' || tag === 'textarea') && el.value) item.value = clean(el.value).slice(0, 80);
    items.push(item);
  }
  const text = clean(document.body ? document.body.innerText : '').slice(0, 2000);
  return { title: document.title, url: location.href, count: items.length, elements: items, text: text };
})()"#;

const CLICK_JS: &str = r#"(() => {
  const t = __TARGET__;
  const el = /^e\d+$/.test(t) && globalThis.__rmbEls ? globalThis.__rmbEls.get(t) : document.querySelector(t);
  if (!el) return { ok: false, error: 'element not found: ' + t };
  el.scrollIntoView({ block: 'center', inline: 'center' });
  const r = el.getBoundingClientRect();
  if (r.width <= 0 || r.height <= 0) return { ok: false, error: 'element is not visible: ' + t };
  return { ok: true, x: r.left + r.width / 2, y: r.top + r.height / 2 };
})()"#;

const FILL_JS: &str = r#"(() => {
  const t = __TARGET__;
  const text = __TEXT__;
  const el = /^e\d+$/.test(t) && globalThis.__rmbEls ? globalThis.__rmbEls.get(t) : document.querySelector(t);
  if (!el) return { ok: false, error: 'element not found: ' + t };
  el.scrollIntoView({ block: 'center', inline: 'center' });
  el.focus();
  const tag = el.tagName.toLowerCase();
  if (tag === 'input' || tag === 'textarea') {
    const proto = tag === 'textarea' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    const setter = Object.getOwnPropertyDescriptor(proto, 'value')?.set;
    if (!setter) return { ok: false, error: 'cannot set value on ' + tag };
    setter.call(el, text);
    el.dispatchEvent(new Event('input', { bubbles: true }));
    el.dispatchEvent(new Event('change', { bubbles: true }));
    return { ok: true, value: el.value };
  }
  if (el.isContentEditable) {
    el.innerText = text;
    el.dispatchEvent(new Event('input', { bubbles: true }));
    return { ok: true };
  }
  return { ok: false, error: 'element is not fillable: ' + tag };
})()"#;

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub fn default_profile_dir() -> PathBuf {
    if let Ok(p) = std::env::var("RMB_USER_DATA_DIR") {
        let p = p.trim();
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    if cfg!(target_os = "windows") {
        if let Ok(l) = std::env::var("LOCALAPPDATA") {
            return PathBuf::from(l).join("rust-mcp-browser").join("profile");
        }
    }
    if cfg!(target_os = "macos") {
        if let Ok(h) = std::env::var("HOME") {
            return PathBuf::from(h)
                .join("Library/Application Support/rust-mcp-browser/profile");
        }
    }
    if let Ok(x) = std::env::var("XDG_DATA_HOME") {
        if !x.trim().is_empty() {
            return PathBuf::from(x).join("rust-mcp-browser/profile");
        }
    }
    if let Ok(h) = std::env::var("HOME") {
        return PathBuf::from(h).join(".local/share/rust-mcp-browser/profile");
    }
    std::env::temp_dir().join("rust-mcp-browser").join("profile")
}


/// If `RMB_CDP_WS` (full browser websocket URL) or `RMB_CDP_PORT` is set, attach to an already
/// running Chromium/CEF browser instead of launching a new one. This is how the MCP server drives
/// our own `rmb-shell` (CEF) window.
async fn attach_target() -> Result<Option<String>> {
    if let Ok(ws) = std::env::var("RMB_CDP_WS") {
        let ws = ws.trim();
        if !ws.is_empty() {
            return Ok(Some(ws.to_string()));
        }
    }
    if let Ok(port) = std::env::var("RMB_CDP_PORT") {
        let port = port.trim();
        if !port.is_empty() {
            let port: u16 = port
                .parse()
                .with_context(|| format!("invalid RMB_CDP_PORT: {port}"))?;
            return Ok(Some(resolve_browser_ws(port).await?));
        }
    }
    Ok(None)
}

async fn resolve_browser_ws(port: u16) -> Result<String> {
    let addr = format!("127.0.0.1:{port}");
    let mut stream = tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(&addr))
        .await
        .map_err(|_| anyhow!("timed out connecting to CDP port {port}"))?
        .with_context(|| format!("connect to CDP port {port} (is rmb-shell running?)"))?;
    let req = format!(
        "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await?;
    let mut buf = Vec::new();
    // Some embedded Chromium builds keep the HTTP connection open; do not wait forever.
    let _ = tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut buf)).await;
    let text = String::from_utf8_lossy(&buf);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .unwrap_or(text.as_ref());
    let v: Value = serde_json::from_str(body.trim())
        .with_context(|| format!("unexpected /json/version response on port {port}"))?;
    v.get("webSocketDebuggerUrl")
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| anyhow!("no webSocketDebuggerUrl from CDP port {port}"))
}

fn find_browser() -> Result<PathBuf> {
    if let Ok(p) = std::env::var("RMB_BROWSER_PATH") {
        let p = PathBuf::from(p.trim());
        if p.is_file() {
            return Ok(p);
        }
        return Err(anyhow!(
            "RMB_BROWSER_PATH does not point to a file: {}",
            p.display()
        ));
    }
    let candidates: Vec<PathBuf> = if cfg!(target_os = "windows") {
        let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| "C:\\Program Files".into());
        let pf86 =
            std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| "C:\\Program Files (x86)".into());
        let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
        vec![
            PathBuf::from(&pf86).join("Microsoft\\Edge\\Application\\msedge.exe"),
            PathBuf::from(&pf).join("Microsoft\\Edge\\Application\\msedge.exe"),
            PathBuf::from(&pf).join("Google\\Chrome\\Application\\chrome.exe"),
            PathBuf::from(&pf86).join("Google\\Chrome\\Application\\chrome.exe"),
            PathBuf::from(&local).join("Google\\Chrome\\Application\\chrome.exe"),
            PathBuf::from(&local).join("Chromium\\Application\\chrome.exe"),
        ]
    } else if cfg!(target_os = "macos") {
        vec![
            PathBuf::from("/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"),
            PathBuf::from("/Applications/Chromium.app/Contents/MacOS/Chromium"),
            PathBuf::from("/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge"),
        ]
    } else {
        let mut found = Vec::new();
        if let Some(path) = std::env::var_os("PATH") {
            for dir in std::env::split_paths(&path) {
                for name in [
                    "google-chrome",
                    "google-chrome-stable",
                    "chromium",
                    "chromium-browser",
                    "microsoft-edge",
                ] {
                    let candidate = dir.join(name);
                    if candidate.is_file() {
                        found.push(candidate);
                    }
                }
            }
        }
        found
    };
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| {
            anyhow!("no Chromium-based browser found; set RMB_BROWSER_PATH to chrome/msedge/chromium")
        })
}

fn normalize_url(input: &str) -> Result<String> {
    let s = input.trim();
    if s.is_empty() {
        return Err(anyhow!("url is empty"));
    }
    if let Some((scheme, _)) = s.split_once("://") {
        let scheme = scheme.to_ascii_lowercase();
        if matches!(scheme.as_str(), "http" | "https" | "file") {
            return Ok(s.to_string());
        }
        return Err(anyhow!("unsupported URL scheme: {scheme} (use http/https/file/about/data)"));
    }
    let lower = s.to_ascii_lowercase();
    for prefix in ["about:", "data:", "file:"] {
        if lower.starts_with(prefix) {
            return Ok(s.to_string());
        }
    }
    Ok(format!("https://{s}"))
}

async fn eval_value(page: &Page, js: &str) -> Result<Value> {
    let res = page
        .evaluate(js)
        .await
        .context("page.evaluate failed (is the page loaded and scriptable?)")?;
    Ok(res.value().cloned().unwrap_or(Value::Null))
}

async fn page_title(page: &Page) -> String {
    page.evaluate("document.title")
        .await
        .ok()
        .and_then(|r| r.value().and_then(|v| v.as_str()).map(|s| s.to_string()))
        .unwrap_or_default()
}

impl BrowserSession {
    pub fn new(profile_dir: PathBuf) -> Self {
        Self {
            state: Arc::new(Mutex::new(None)),
            profile_dir,
        }
    }

    async fn ensure_started(&self) -> Result<()> {
        let mut guard = self.state.lock().await;
        if guard.is_some() {
            return Ok(());
        }
        let profile = &self.profile_dir;
        std::fs::create_dir_all(profile)
            .with_context(|| format!("create profile dir {}", profile.display()))?;

        if let Some(ws) = attach_target().await? {
            let client = CdpClient::connect(&ws)
                .await
                .with_context(|| format!("attach to browser CDP at {ws}"))?;
            eprintln!("[rust-mcp-browser] connected via CDP: {ws}");
            let att = Attached::new(client.clone());
            let mut tabs = Vec::new();
            let target_ids = client.page_targets().await.context("list page targets")?;
            for tid in &target_ids {
                match att.attach(tid).await {
                    Ok(t) => tabs.push(Tab::Raw(t)),
                    Err(e) => eprintln!("[rust-mcp-browser] skip target {tid}: {e:#}"),
                }
            }
            if tabs.is_empty() {
                tabs.push(Tab::Raw(
                    att.create_tab("about:blank").await.context("open first tab")?,
                ));
            }
            eprintln!(
                "[rust-mcp-browser] attached to {ws} with {} tab(s)",
                tabs.len()
            );
            *guard = Some(State {
                browser: None,
                raw: Some(client),
                handler_task: None,
                tabs,
                active: 0,
            });
            return Ok(());
        }

        let exe = find_browser()?;
        let mut builder = BrowserConfig::builder()
            .chrome_executable(&exe)
            .user_data_dir(profile)
            .window_size(1280, 900)
            .arg("--no-default-browser-check");
        let headless = std::env::var("RMB_HEADLESS")
            .map(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes"))
            .unwrap_or(false);
        if !headless {
            builder = builder.with_head();
        }
        let config = builder
            .build()
            .map_err(|e| anyhow!("invalid browser config: {e}"))?;
        let (browser, mut handler) = Browser::launch(config)
            .await
            .with_context(|| format!("launch browser {}", exe.display()))?;
        let handler_task = tokio::spawn(async move {
            while let Some(item) = handler.next().await {
                if item.is_err() {
                    break;
                }
            }
        });
        let mut tabs: Vec<Tab> = browser
            .pages()
            .await
            .unwrap_or_default()
            .into_iter()
            .map(Tab::Ox)
            .collect();
        if tabs.is_empty() {
            tabs.push(Tab::Ox(
                browser.new_page("about:blank").await.context("open first tab")?,
            ));
        }
        eprintln!(
            "[rust-mcp-browser] launched {} with {} tab(s), profile {}",
            exe.display(),
            tabs.len(),
            profile.display()
        );
        *guard = Some(State {
            browser: Some(browser),
            raw: None,
            handler_task: Some(handler_task),
            tabs,
            active: 0,
        });
        Ok(())
    }

    async fn active_tab(&self) -> Result<Tab> {
        self.ensure_started().await?;
        let guard = self.state.lock().await;
        let st = guard.as_ref().ok_or_else(|| anyhow!("browser state missing"))?;
        st.tabs
            .get(st.active)
            .cloned()
            .ok_or_else(|| anyhow!("no active tab"))
    }

    pub async fn open(&self, url: &str, new_tab: bool, wait_ms: Option<u64>) -> Result<Value> {
        let url = normalize_url(url)?;
        self.ensure_started().await?;
        let mut guard = self.state.lock().await;
        let st = guard.as_mut().ok_or_else(|| anyhow!("browser state missing"))?;
        if new_tab || st.tabs.is_empty() {
            let tab = open_tab(st, "about:blank").await?;
            st.tabs.push(tab);
            st.active = st.tabs.len() - 1;
        }
        let idx = st.active;
        let tab = st.tabs[idx].clone();
        tab.goto(url.as_str())
            .await
            .with_context(|| format!("navigate to {url}"))?;
        tokio::time::sleep(Duration::from_millis(wait_ms.unwrap_or(400).min(30_000))).await;
        let url_now = tab.url().await;
        let title = tab.title().await;
        Ok(json!({ "tab": idx, "url": url_now, "title": title }))
    }

    pub async fn snapshot(&self, max_elements: usize) -> Result<Value> {
        let tab = self.active_tab().await?;
        let js = SNAPSHOT_JS.replace("__MAX__", &max_elements.clamp(1, 300).to_string());
        tab.eval(&js).await
    }

    pub async fn eval(&self, expression: &str) -> Result<Value> {
        let tab = self.active_tab().await?;
        tab.eval(expression).await
    }

    pub async fn screenshot(&self, path: Option<&str>, full_page: bool) -> Result<Value> {
        let tab = self.active_tab().await?;
        let bytes = tab.screenshot_png(full_page).await?;
        let path_buf = match path {
            Some(p) if !p.trim().is_empty() => PathBuf::from(p.trim()),
            _ => std::env::temp_dir().join(format!("rmb-screenshot-{}.png", unix_millis())),
        };
        if let Some(parent) = path_buf.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).ok();
            }
        }
        std::fs::write(&path_buf, &bytes)
            .with_context(|| format!("write screenshot {}", path_buf.display()))?;
        Ok(json!({
            "path": path_buf.display().to_string(),
            "bytes": bytes.len(),
            "full_page": full_page
        }))
    }

    pub async fn act(&self, actions: &[Action]) -> Result<Value> {
        let tab = self.active_tab().await?;
        let mut done = Vec::new();
        for (i, action) in actions.iter().enumerate() {
            match action {
                Action::Wait { ms } => {
                    tokio::time::sleep(Duration::from_millis((*ms).min(60_000))).await;
                    done.push(json!({ "step": i, "op": "wait", "ok": true }));
                }
                Action::Scroll { dx, dy } => {
                    let js = format!(
                        "(() => {{ window.scrollBy({dx}, {dy}); return {{ x: window.scrollX, y: window.scrollY }}; }})()"
                    );
                    let v = tab.eval(&js).await?;
                    done.push(json!({ "step": i, "op": "scroll", "ok": true, "position": v }));
                }
                Action::Click { target } => {
                    let js = CLICK_JS.replace("__TARGET__", &serde_json::to_string(target)?);
                    let v = tab.eval(&js).await?;
                    if v.get("ok").and_then(|b| b.as_bool()) != Some(true) {
                        return Err(anyhow!("step {i} click failed: {v}"));
                    }
                    let x = v
                        .get("x")
                        .and_then(|n| n.as_f64())
                        .ok_or_else(|| anyhow!("step {i}: click point missing x"))?;
                    let y = v
                        .get("y")
                        .and_then(|n| n.as_f64())
                        .ok_or_else(|| anyhow!("step {i}: click point missing y"))?;
                    tab.click(x, y)
                        .await
                        .with_context(|| format!("step {i} mouse click at ({x}, {y})"))?;
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    done.push(json!({ "step": i, "op": "click", "ok": true, "target": target }));
                }
                Action::Fill { target, text } => {
                    let js = FILL_JS
                        .replace("__TARGET__", &serde_json::to_string(target)?)
                        .replace("__TEXT__", &serde_json::to_string(text)?);
                    let v = tab.eval(&js).await?;
                    if v.get("ok").and_then(|b| b.as_bool()) != Some(true) {
                        return Err(anyhow!("step {i} fill failed: {v}"));
                    }
                    done.push(json!({ "step": i, "op": "fill", "ok": true, "target": target }));
                }
            }
        }
        let url_now = tab.url().await;
        let title = tab.title().await;
        Ok(json!({ "steps": done, "url": url_now, "title": title }))
    }

    pub async fn tabs(&self, op: &str, index: Option<usize>, url: Option<&str>) -> Result<Value> {
        self.ensure_started().await?;
        let mut guard = self.state.lock().await;
        let st = guard.as_mut().ok_or_else(|| anyhow!("browser state missing"))?;
        match op {
            "list" => {
                let mut out = Vec::new();
                for (i, tab) in st.tabs.iter().enumerate() {
                    out.push(json!({
                        "index": i,
                        "active": i == st.active,
                        "url": tab.url().await,
                        "title": tab.title().await,
                    }));
                }
                Ok(json!({ "tabs": out }))
            }
            "new" => {
                let tab = open_tab(st, "about:blank").await?;
                let new_idx = st.tabs.len();
                st.tabs.push(tab);
                st.active = new_idx;
                if let Some(u) = url {
                    let u = normalize_url(u)?;
                    let tab = st.tabs[new_idx].clone();
                    tab.goto(u.as_str())
                        .await
                        .with_context(|| format!("navigate to {u}"))?;
                    tokio::time::sleep(Duration::from_millis(400)).await;
                }
                Ok(json!({ "tab": new_idx }))
            }
            "switch" => {
                let i = index.ok_or_else(|| anyhow!("index is required for switch"))?;
                if i >= st.tabs.len() {
                    return Err(anyhow!("tab index {i} out of range (0..{})", st.tabs.len()));
                }
                st.active = i;
                let tab = st.tabs[i].clone();
                drop(guard);
                tab.bring_to_front().await;
                let url_now = tab.url().await;
                let title = tab.title().await;
                Ok(json!({ "tab": i, "url": url_now, "title": title }))
            }
            "close" => {
                if st.tabs.len() <= 1 {
                    return Err(anyhow!("refusing to close the last tab"));
                }
                let i = index.unwrap_or(st.active);
                if i >= st.tabs.len() {
                    return Err(anyhow!("tab index {i} out of range (0..{})", st.tabs.len()));
                }
                let tab = st.tabs.remove(i);
                if st.active >= st.tabs.len() {
                    st.active = st.tabs.len() - 1;
                } else if i < st.active {
                    st.active -= 1;
                }
                let active_after = st.active;
                drop(guard);
                tab.close().await;
                Ok(json!({ "closed": i, "active": active_after }))
            }
            other => Err(anyhow!(
                "unknown tabs op: {other} (expected list|new|switch|close)"
            )),
        }
    }

    pub async fn shutdown(&self) {
        let mut guard = self.state.lock().await;
        if let Some(mut st) = guard.take() {
            if let Some(t) = st.handler_task.take() {
                t.abort();
            }
            // Only shut down a browser we launched ourselves; an attached browser
            // (e.g. rmb-shell) belongs to the user.
            if let Some(mut b) = st.browser.take() {
                let _ = b.close().await;
            }
        }
    }
}
