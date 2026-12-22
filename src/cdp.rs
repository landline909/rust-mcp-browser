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
use std::collections::HashMap;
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

pub struct CdpClient {
    tx: mpsc::UnboundedSender<async_tungstenite::tungstenite::Message>,
    pending: Pending,
    dialogs: DialogStates,
    next_id: AtomicU64,
    closed: AtomicBool,
}

impl CdpClient {
    pub async fn connect(ws_url: &str) -> Result<Arc<CdpClient>> {
        let (stream, _resp) =
            tokio::time::timeout(Duration::from_secs(10), async_tungstenite::tokio::connect_async(ws_url))
                .await
                .map_err(|_| anyhow!("timed out opening WebSocket {ws_url}"))?
                .map_err(|e| anyhow!("open WebSocket {ws_url}: {e}"))?;
        let (mut write, mut read) = stream.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<async_tungstenite::tungstenite::Message>();
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let dialogs: DialogStates = Arc::new(std::sync::Mutex::new(HashMap::new()));

        // Writer task.
        tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                if write.send(msg).await.is_err() {
                    break;
                }
            }
        });

        // Reader task: resolve pending requests; record JS dialog events per target session.
        let pending_reader = pending.clone();
        let dialogs_reader = dialogs.clone();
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
                    }
                }
            }
            // Connection closed: fail every waiter.
            let mut map = pending_reader.lock().await;
            for (_, txr) in map.drain() {
                let _ = txr.send(Err("CDP connection closed".to_string()));
            }
        });

        Ok(Arc::new(CdpClient {
            tx,
            pending,
            dialogs,
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
        }))
    }

    pub fn dialog_state(&self, session_id: &str) -> DialogState {
        self.dialogs
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(session_id.to_string())
            .or_default()
            .clone()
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

    /// Page targets currently known to the browser.
    pub async fn page_targets(&self) -> Result<Vec<String>> {
        let v = self.call("Target.getTargets", json!({}), None).await?;
        let infos = v
            .get("targetInfos")
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(infos
            .iter()
            .filter(|t| t.get("type").and_then(|x| x.as_str()) == Some("page"))
            .filter_map(|t| t.get("targetId").and_then(|x| x.as_str()).map(|s| s.to_string()))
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
