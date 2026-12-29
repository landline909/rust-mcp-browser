//! Minimal raw Chrome DevTools Protocol client over WebSocket.
//!
//! Used when attaching to an existing browser (notably our own CEF `rmb-shell`),
//! where chromiumoxide's high-level target bookkeeping does not line up with
//! CEF's implementation. Everything here is plain JSON-RPC over a single
//! browser-level WebSocket using `Target.attachToTarget { flatten: true }`.

use anyhow::{anyhow, Context as _, Result};
use base64::Engine;
use futures_util::StreamExt;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, Mutex};

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;
type DialogStates = Arc<std::sync::Mutex<HashMap<String, DialogState>>>;

/// Tracks JavaScript dialog events (`Page.javascriptDialogOpening` / `Closed`) for one tab.
///
/// A JS dialog blocks the renderer, so any `Runtime.evaluate` sent while it is open stalls until
/// the dialog is handled. The MCP layer reads this state first and steers the caller to
/// `browser_dialog` instead of hanging.
#[derive(Clone, Default)]
pub struct DialogState {
    inner: Arc<std::sync::Mutex<DialogInner>>,
}

#[derive(Default)]
struct DialogInner {
    open: Option<Value>,
    closed: Vec<Value>,
}

impl DialogState {
    pub fn on_opening(&self, p: &Value) {
        let dialog = json!({
            "type": p.get("type").and_then(|x| x.as_str()).unwrap_or("alert"),
            "message": p.get("message").and_then(|x| x.as_str()).unwrap_or(""),
            "default_prompt": p.get("defaultPrompt").and_then(|x| x.as_str()),
            "url": p.get("url").and_then(|x| x.as_str()).unwrap_or(""),
        });
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.open = Some(dialog);
    }

    pub fn on_closed(&self, p: &Value) {
        let closed = json!({
            "result": p.get("result").and_then(|x| x.as_bool()).unwrap_or(false),
            "user_input": p.get("userInput").and_then(|x| x.as_str()).unwrap_or(""),
        });
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.open = None;
        g.closed.push(closed);
        if g.closed.len() > 10 {
            g.closed.remove(0);
        }
    }

    pub fn open_dialog(&self) -> Option<Value> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .open
            .clone()
    }

    pub fn snapshot(&self) -> Value {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        json!({
            "open": g.open.is_some(),
            "dialog": g.open,
            "recent_closed": g.closed,
        })
    }
}

/// Maximum number of entries kept in the network log ring buffer.
const NET_LOG_CAP: usize = 400;
/// 0.7.37: longest URL kept verbatim in a network log entry (chat-friendly width).
const NET_LOG_URL_MAX: usize = 140;

#[derive(Clone, Debug)]
pub struct MockRule {
    pub pattern: String,
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body_b64: String,
    pub body_bytes: usize,
}

#[derive(Default)]
struct NetInner {
    blocked: Vec<String>,
    headers: Vec<(String, String)>,
    offline: bool,
    mocks: Vec<MockRule>,
    log: VecDeque<Value>,
    last_urls: HashMap<String, String>,
    seq: u64,
}

impl NetInner {
    fn push_log(&mut self, mut entry: Value) {
        // 0.7.37: long URLs (tracking params, data: URLs, signed links) made every page of the
        // network log hundreds of characters wide. Keep a readable prefix and record the full
        // length separately; the un-truncated URL is still used for matching before logging.
        if let Some(u) = entry.get("url").and_then(|x| x.as_str()).map(str::to_string) {
            let n = u.chars().count();
            if n > NET_LOG_URL_MAX {
                let mut short: String = u.chars().take(NET_LOG_URL_MAX).collect();
                short.push('…');
                entry["url"] = json!(short);
                entry["url_len"] = json!(n);
            }
        }
        self.seq += 1;
        entry["seq"] = json!(self.seq);
        entry["t"] = json!(unix_ms());
        self.log.push_back(entry);
        while self.log.len() > NET_LOG_CAP {
            self.log.pop_front();
        }
    }
}

fn unix_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

/// Case-insensitive URL pattern match: `*` matches any run of chars, `?` matches one char.
/// Patterns without wildcards match as a substring (`"ads"` matches every URL containing `ads`).
pub fn url_pattern_match(pattern: &str, url: &str) -> bool {
    let p: Vec<char> = pattern.to_ascii_lowercase().chars().collect();
    let s: Vec<char> = url.to_ascii_lowercase().chars().collect();
    if !p.iter().any(|c| *c == '*' || *c == '?') {
        let pat: String = p.into_iter().collect();
        return s.into_iter().collect::<String>().contains(&pat);
    }
    let (mut pi, mut si) = (0usize, 0usize);
    let mut star: Option<usize> = None;
    let mut mark = 0usize;
    while si < s.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            pi += 1;
            mark = si;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// Shared network policy + request log for one MCP session.
///
/// The same state is fed by both drivers: in launch mode chromiumoxide event listeners forward
/// `Network.*` / `Fetch.requestPaused` events into [`NetShared::handle_event`], in attach mode the
/// raw CDP reader task does the same. `Fetch.requestPaused` is answered from here: offline -> fail
/// every request, matching mock rule -> fulfill with the canned response, otherwise continue.
#[derive(Clone, Default)]
pub struct NetShared {
    inner: Arc<std::sync::Mutex<NetInner>>,
}

impl NetShared {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, NetInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn blocked(&self) -> Vec<String> {
        self.lock().blocked.clone()
    }

    pub fn add_blocked(&self, urls: &[String]) -> Vec<String> {
        let mut g = self.lock();
        for u in urls {
            if !g.blocked.iter().any(|b| b == u) {
                g.blocked.push(u.clone());
            }
        }
        g.blocked.clone()
    }

    pub fn remove_blocked(&self, urls: &[String]) -> usize {
        let mut g = self.lock();
        let before = g.blocked.len();
        if urls.is_empty() {
            g.blocked.clear();
        } else {
            g.blocked.retain(|b| !urls.iter().any(|u| u == b));
        }
        before - g.blocked.len()
    }

    pub fn headers(&self) -> Vec<(String, String)> {
        self.lock().headers.clone()
    }

    pub fn set_headers(&self, headers: Vec<(String, String)>) {
        self.lock().headers = headers;
    }

    pub fn clear_headers(&self) {
        self.lock().headers.clear();
    }

    pub fn set_offline(&self, v: bool) {
        self.lock().offline = v;
    }

    pub fn mocks(&self) -> Vec<MockRule> {
        self.lock().mocks.clone()
    }

    pub fn put_mock(&self, rule: MockRule) -> usize {
        let mut g = self.lock();
        if let Some(pos) = g.mocks.iter().position(|r| r.pattern == rule.pattern) {
            g.mocks[pos] = rule;
        } else {
            g.mocks.push(rule);
        }
        g.mocks.len()
    }

    pub fn remove_mock(&self, pattern: Option<&str>) -> usize {
        let mut g = self.lock();
        let before = g.mocks.len();
        match pattern.map(str::trim).filter(|s| !s.is_empty()) {
            Some(p) => g.mocks.retain(|r| r.pattern != p),
            None => g.mocks.clear(),
        }
        before - g.mocks.len()
    }

    /// True when request interception (the Fetch domain) has to stay enabled.
    pub fn needs_fetch(&self) -> bool {
        let g = self.lock();
        g.offline || !g.mocks.is_empty()
    }

    pub fn log(&self, filter: Option<&str>, limit: usize) -> Vec<Value> {
        let g = self.lock();
        let f = filter
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        let mut items: Vec<Value> = g
            .log
            .iter()
            .filter(|e| match &f {
                Some(f) => {
                    let url = e.get("url").and_then(|x| x.as_str()).unwrap_or("");
                    let kind = e.get("kind").and_then(|x| x.as_str()).unwrap_or("");
                    url.to_ascii_lowercase().contains(f.as_str())
                        || kind.to_ascii_lowercase().contains(f.as_str())
                }
                None => true,
            })
            .cloned()
            .collect();
        let limit = limit.clamp(1, NET_LOG_CAP);
        if items.len() > limit {
            items = items.split_off(items.len() - limit);
        }
        items
    }

    pub fn clear_log(&self) {
        self.lock().log.clear();
    }

    pub fn reset(&self) {
        let mut g = self.lock();
        g.blocked.clear();
        g.headers.clear();
        g.offline = false;
        g.mocks.clear();
    }

    pub fn state_snapshot(&self) -> Value {
        let g = self.lock();
        let headers: serde_json::Map<String, Value> = g
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), json!(v)))
            .collect();
        let mocks: Vec<Value> = g
            .mocks
            .iter()
            .map(|m| {
                json!({
                    "pattern": m.pattern,
                    "status": m.status,
                    "body_bytes": m.body_bytes,
                })
            })
            .collect();
        json!({
            "blocked": g.blocked,
            "headers": headers,
            "offline": g.offline,
            "mocks": mocks,
            "log_entries": g.log.len(),
        })
    }

    /// Feed one CDP event (its `params` as JSON). Returns a Fetch command + params to send back
    /// when a paused request must be answered; `None` for every other event.
    pub fn handle_event(&self, method: &str, params: &Value) -> Option<(&'static str, Value)> {
        match method {
            "Network.requestWillBeSent" => {
                let id = params.get("requestId").and_then(|x| x.as_str()).unwrap_or("");
                let url = params
                    .pointer("/request/url")
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                let verb = params
                    .pointer("/request/method")
                    .and_then(|x| x.as_str())
                    .unwrap_or("GET");
                let kind = params.get("type").and_then(|x| x.as_str()).unwrap_or("");
                let mut g = self.lock();
                if !id.is_empty() {
                    if g.last_urls.len() > 400 {
                        g.last_urls.clear();
                    }
                    g.last_urls.insert(id.to_string(), url.to_string());
                }
                g.push_log(json!({
                    "kind": "request",
                    "id": id,
                    "method": verb,
                    "url": url,
                    "type": kind,
                }));
                None
            }
            "Network.responseReceived" => {
                let id = params.get("requestId").and_then(|x| x.as_str()).unwrap_or("");
                let url = params
                    .pointer("/response/url")
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                let status = params
                    .pointer("/response/status")
                    .and_then(|x| x.as_i64())
                    .unwrap_or(0);
                let kind = params.get("type").and_then(|x| x.as_str()).unwrap_or("");
                let mut g = self.lock();
                g.push_log(json!({
                    "kind": "response",
                    "id": id,
                    "url": url,
                    "status": status,
                    "type": kind,
                }));
                None
            }
            "Network.loadingFailed" => {
                let id = params.get("requestId").and_then(|x| x.as_str()).unwrap_or("");
                let err = params
                    .get("errorText")
                    .and_then(|x| x.as_str())
                    .unwrap_or("");
                let blocked = params.get("blockedReason").and_then(|x| x.as_str());
                let kind = params.get("type").and_then(|x| x.as_str()).unwrap_or("");
                let mut g = self.lock();
                let url = g.last_urls.get(id).cloned().unwrap_or_default();
                let mut entry = json!({
                    "kind": "failed",
                    "id": id,
                    "url": url,
                    "error": err,
                    "type": kind,
                });
                if let Some(b) = blocked {
                    entry["blocked"] = json!(b);
                }
                g.push_log(entry);
                None
            }
            "Fetch.requestPaused" => Some(self.answer_paused(params)),
            _ => None,
        }
    }

    fn answer_paused(&self, params: &Value) -> (&'static str, Value) {
        let request_id = params
            .get("requestId")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let url = params
            .pointer("/request/url")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        let verb = params
            .pointer("/request/method")
            .and_then(|x| x.as_str())
            .unwrap_or("GET")
            .to_string();
        let kind = params
            .get("resourceType")
            .and_then(|x| x.as_str())
            .unwrap_or("");
        let mut g = self.lock();
        if g.offline {
            g.push_log(json!({
                "kind": "blocked",
                "reason": "offline",
                "id": request_id,
                "url": url,
                "type": kind,
            }));
            return (
                "Fetch.failRequest",
                json!({ "requestId": request_id, "errorReason": "InternetDisconnected" }),
            );
        }
        if let Some(rule) = g
            .mocks
            .iter()
            .find(|r| url_pattern_match(&r.pattern, &url))
            .cloned()
        {
            if verb.eq_ignore_ascii_case("OPTIONS") {
                let hdrs: Vec<Value> = rule
                    .headers
                    .iter()
                    .filter(|(k, _)| k.to_ascii_lowercase().starts_with("access-control-"))
                    .map(|(k, v)| json!({ "name": k, "value": v }))
                    .collect();
                g.push_log(json!({
                    "kind": "mock",
                    "id": request_id,
                    "url": url,
                    "status": 204,
                    "pattern": rule.pattern,
                    "preflight": true,
                }));
                return (
                    "Fetch.fulfillRequest",
                    json!({
                        "requestId": request_id,
                        "responseCode": 204,
                        "responseHeaders": hdrs,
                        "body": "",
                    }),
                );
            }
            let headers: Vec<Value> = rule
                .headers
                .iter()
                .map(|(k, v)| json!({ "name": k, "value": v }))
                .collect();
            g.push_log(json!({
                "kind": "mock",
                "id": request_id,
                "url": url,
                "status": rule.status,
                "pattern": rule.pattern,
            }));
            return (
                "Fetch.fulfillRequest",
                json!({
                    "requestId": request_id,
                    "responseCode": rule.status,
                    "responseHeaders": headers,
                    "body": rule.body_b64,
                }),
            );
        }
        (
            "Fetch.continueRequest",
            json!({ "requestId": request_id }),
        )
    }
}

pub struct CdpClient {
    tx: mpsc::UnboundedSender<async_tungstenite::tungstenite::Message>,
    pending: Pending,
    dialogs: DialogStates,
    next_id: AtomicU64,
    closed: AtomicBool,
}

impl CdpClient {
    pub async fn connect_with_net(ws_url: &str, net: NetShared) -> Result<Arc<CdpClient>> {
        let (stream, _resp) =
            tokio::time::timeout(Duration::from_secs(10), async_tungstenite::tokio::connect_async(ws_url))
                .await
                .map_err(|_| anyhow!("timed out opening WebSocket {ws_url}"))?
                .map_err(|e| anyhow!("open WebSocket {ws_url}: {e}"))?;
        let (mut write, mut read) = stream.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<async_tungstenite::tungstenite::Message>();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let dialogs: DialogStates = Arc::new(std::sync::Mutex::new(HashMap::new()));

        let client = Arc::new(CdpClient {
            tx,
            pending: pending.clone(),
            dialogs: dialogs.clone(),
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
        });

        // Writer task.
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if write.send(msg).await.is_err() {
                    break;
                }
            }
        });

        // Reader task: resolve pending requests; record JS dialog events per target session and
        // feed network / Fetch events into the shared network state (answering paused requests).
        let pending_reader = pending.clone();
        let dialogs_reader = dialogs.clone();
        let net_reader = net.clone();
        let client_reader = client.clone();
        tokio::spawn(async move {
            while let Some(item) = read.next().await {
                let msg = match item {
                    Ok(m) => m,
                    Err(_) => break,
                };
                let text = match msg {
                    async_tungstenite::tungstenite::Message::Text(t) => t.to_string(),
                    async_tungstenite::tungstenite::Message::Close(_) => break,
                    _ => continue,
                };
                let Ok(v) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(id) = v.get("id").and_then(|x| x.as_u64()) {
                    let slot = pending_reader.lock().await.remove(&id);
                    if let Some(txr) = slot {
                        let outcome = if let Some(err) = v.get("error") {
                            Err(format!(
                                "{} (code {})",
                                err.get("message").and_then(|x| x.as_str()).unwrap_or("CDP error"),
                                err.get("code").and_then(|x| x.as_i64()).unwrap_or(0)
                            ))
                        } else {
                            Ok(v.get("result").cloned().unwrap_or(Value::Null))
                        };
                        let _ = txr.send(outcome);
                    }
                } else if let (Some(sid), Some(method)) = (
                    v.get("sessionId").and_then(|x| x.as_str()),
                    v.get("method").and_then(|x| x.as_str()),
                ) {
                    if method == "Page.javascriptDialogOpening"
                        || method == "Page.javascriptDialogClosed"
                    {
                        let params = v.get("params").cloned().unwrap_or(Value::Null);
                        let state = dialogs_reader
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .entry(sid.to_string())
                            .or_default()
                            .clone();
                        if method == "Page.javascriptDialogOpening" {
                            state.on_opening(&params);
                        } else {
                            state.on_closed(&params);
                        }
                    } else {
                        let params = v.get("params").cloned().unwrap_or(Value::Null);
                        if let Some((cmd, cmd_params)) = net_reader.handle_event(method, &params) {
                            let c = client_reader.clone();
                            let sid = sid.to_string();
                            tokio::spawn(async move {
                                let _ = c.call_on(&sid, cmd, cmd_params).await;
                            });
                        }
                    }
                }
            }
            // Connection closed: fail every waiter.
            let mut map = pending_reader.lock().await;
            for (_, txr) in map.drain() {
                let _ = txr.send(Err("CDP connection closed".to_string()));
            }
        });

        Ok(client)
    }

    pub fn dialog_state(&self, session_id: &str) -> DialogState {
        self.dialogs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(session_id.to_string())
            .or_default()
            .clone()
    }

    /// Cheap liveness probe: false once the WebSocket reader/writer stopped (rmb-shell
    /// restarted or was killed), so `ensure_started` can drop the stale session and re-attach.
    pub async fn is_alive(&self) -> bool {
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        match tokio::time::timeout(
            Duration::from_millis(1500),
            self.call("Browser.getVersion", json!({}), None),
        )
        .await
        {
            Ok(Ok(_)) => true,
            _ => false,
        }
    }

    pub async fn call(&self, method: &str, params: Value, session: Option<&str>) -> Result<Value> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(anyhow!("{method}: CDP connection is closed"));
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let mut msg = json!({ "id": id, "method": method, "params": params });
        if let Some(s) = session {
            msg["sessionId"] = json!(s);
        }
        let (otx, orx) = oneshot::channel();
        self.pending.lock().await.insert(id, otx);
        let text = serde_json::to_string(&msg)?;
        if self
            .tx
            .send(async_tungstenite::tungstenite::Message::Text(text.into()))
            .is_err()
        {
            self.pending.lock().await.remove(&id);
            return Err(anyhow!("{method}: CDP writer stopped"));
        }
        match tokio::time::timeout(Duration::from_secs(20), orx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(e))) => Err(anyhow!("{method}: {e}")),
            Ok(Err(_)) => Err(anyhow!("{method}: CDP connection closed")),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(anyhow!("{method}: timed out waiting for CDP response"))
            }
        }
    }

    pub async fn call_on(&self, session: &str, method: &str, params: Value) -> Result<Value> {
        self.call(method, params, Some(session)).await
    }

    /// Page targets currently known to the browser, with the URL/title reported by CDP.
    pub async fn page_target_infos(&self) -> Result<Vec<PageTarget>> {
        let v = self.call("Target.getTargets", json!({}), None).await?;
        let infos = v
            .get("targetInfos")
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(infos
            .iter()
            .filter(|t| t.get("type").and_then(|x| x.as_str()) == Some("page"))
            .filter_map(|t| {
                let target_id = t.get("targetId").and_then(|x| x.as_str())?.to_string();
                let url = t.get("url").and_then(|x| x.as_str()).unwrap_or("").to_string();
                let title = t.get("title").and_then(|x| x.as_str()).unwrap_or("").to_string();
                Some(PageTarget { target_id, url, title })
            })
            .collect())
    }

    /// Page target ids currently known to the browser.
    pub async fn page_targets(&self) -> Result<Vec<String>> {
        Ok(self
            .page_target_infos()
            .await?
            .into_iter()
            .map(|t| t.target_id)
            .collect())
    }

    pub async fn create_target(&self, url: &str) -> Result<String> {
        let v = self
            .call("Target.createTarget", json!({ "url": url }), None)
            .await?;
        v.get("targetId")
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .ok_or_else(|| anyhow!("Target.createTarget returned no targetId"))
    }

    pub async fn close_target(&self, target_id: &str) -> Result<()> {
        self.call("Target.closeTarget", json!({ "targetId": target_id }), None)
            .await
            .map(|_| ())
    }
}

/// One `type=page` entry of CDP `Target.getTargets`.
#[derive(Clone, Debug)]
pub struct PageTarget {
    pub target_id: String,
    pub url: String,
    pub title: String,
}

/// Wrapper that holds the client Arc for target operations.
pub struct Attached {
    pub client: Arc<CdpClient>,
}

impl Attached {
    pub fn new(client: Arc<CdpClient>) -> Self {
        Self { client }
    }

    pub async fn attach(&self, target_id: &str) -> Result<RawTab> {
        let v = self
            .client
            .call(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                None,
            )
            .await?;
        let session_id = v
            .get("sessionId")
            .and_then(|x| x.as_str())
            .ok_or_else(|| anyhow!("Target.attachToTarget returned no sessionId"))?
            .to_string();
        // Page events (notably javascriptDialogOpening/Closed) only fire while the domain is
        // enabled. Best effort with a short timeout: a renderer blocked on a JS dialog does not
        // answer Page.enable, and attaching must not stall on that.
        let _ = tokio::time::timeout(
            Duration::from_millis(800),
            self.client.call_on(&session_id, "Page.enable", json!({})),
        )
        .await;
        // Network events feed the request log and Fetch pause handling; best effort, same timeout
        // reasoning as Page.enable.
        let _ = tokio::time::timeout(
            Duration::from_millis(800),
            self.client.call_on(&session_id, "Network.enable", json!({})),
        )
        .await;
        let dialogs = self.client.dialog_state(&session_id);
        Ok(RawTab {
            client: self.client.clone(),
            target_id: target_id.to_string(),
            session_id,
            dialogs,
        })
    }

    pub async fn create_tab(&self, url: &str) -> Result<RawTab> {
        let target_id = self.client.create_target(url).await?;
        // The target may need a moment before it accepts flattened session commands.
        let mut last_err = None;
        for _ in 0..30 {
            match self.attach(&target_id).await {
                Ok(tab) => return Ok(tab),
                Err(e) => {
                    last_err = Some(e);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
        }
        Err(last_err.unwrap_or_else(|| anyhow!("could not attach to new target {target_id}")))
    }
}

#[derive(Clone)]
pub struct RawTab {
    client: Arc<CdpClient>,
    pub target_id: String,
    pub session_id: String,
    dialogs: DialogState,
}

impl RawTab {
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.client.call_on(&self.session_id, method, params).await
    }

    /// Browser-scoped command (no target session), e.g. `Storage.getCookies`.
    pub async fn call_browser(&self, method: &str, params: Value) -> Result<Value> {
        self.client.call(method, params, None).await
    }

    pub fn dialogs(&self) -> DialogState {
        self.dialogs.clone()
    }

    pub async fn eval(&self, expression: &str) -> Result<Value> {
        let v = self
            .client
            .call_on(
                &self.session_id,
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true,
                    "userGesture": true
                }),
            )
            .await?;
        if let Some(exc) = v.get("exceptionDetails") {
            let desc = exc
                .get("exception")
                .and_then(|e| e.get("description"))
                .and_then(|x| x.as_str())
                .or_else(|| exc.get("text").and_then(|x| x.as_str()))
                .unwrap_or("JavaScript exception");
            return Err(anyhow!("JS error: {desc}"));
        }
        let res = v.get("result").cloned().unwrap_or(Value::Null);
        Ok(res.get("value").cloned().unwrap_or(Value::Null))
    }

    pub async fn url(&self) -> String {
        self.eval("location.href")
            .await
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_default()
    }

    pub async fn title(&self) -> String {
        self.eval("document.title")
            .await
            .ok()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_default()
    }

    pub async fn goto(&self, url: &str) -> Result<()> {
        let v = self
            .client
            .call_on(
                &self.session_id,
                "Page.navigate",
                json!({ "url": url }),
            )
            .await?;
        if let Some(err) = v.get("errorText").and_then(|x| x.as_str()) {
            if !err.is_empty() {
                return Err(anyhow!("Page.navigate failed: {err}"));
            }
        }
        self.wait_loaded(Duration::from_secs(15)).await;
        Ok(())
    }

    async fn wait_loaded(&self, timeout: Duration) {
        let start = std::time::Instant::now();
        tokio::time::sleep(Duration::from_millis(120)).await;
        while start.elapsed() < timeout {
            if let Ok(v) = self.eval("document.readyState").await {
                if v.as_str() == Some("complete") {
                    return;
                }
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    pub async fn screenshot(&self, full_page: bool) -> Result<Vec<u8>> {
        let v = self
            .client
            .call_on(
                &self.session_id,
                "Page.captureScreenshot",
                json!({
                    "format": "png",
                    "fromSurface": true,
                    "captureBeyondViewport": full_page
                }),
            )
            .await?;
        let data = v
            .get("data")
            .and_then(|x| x.as_str())
            .ok_or_else(|| anyhow!("Page.captureScreenshot returned no data"))?;
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .context("decode screenshot base64")
    }

    pub async fn bring_to_front(&self) {
        let _ = self
            .client
            .call_on(&self.session_id, "Page.bringToFront", json!({}))
            .await;
    }

    async fn target_exists(&self) -> bool {
        self.client
            .page_targets()
            .await
            .map(|t| t.contains(&self.target_id))
            .unwrap_or(true)
    }

    pub async fn close(&self) -> Result<()> {
        let _ = self.client.close_target(&self.target_id).await;
        for _ in 0..10 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if !self.target_exists().await {
                return Ok(());
            }
        }
        // CEF ignores Target.closeTarget for some tabs (e.g. window.open popups). Try the
        // page-level close paths instead.
        let _ = self
            .client
            .call_on(&self.session_id, "Page.close", json!({}))
            .await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        if !self.target_exists().await {
            return Ok(());
        }
        let _ = self.eval("window.close()").await;
        for _ in 0..12 {
            tokio::time::sleep(Duration::from_millis(100)).await;
            if !self.target_exists().await {
                return Ok(());
            }
        }
        Err(anyhow!("target {} is still open after close", self.target_id))
    }
}
