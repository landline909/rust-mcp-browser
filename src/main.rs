mod browser;
mod cdp;
mod ocr;

use browser::{Action, BrowserSession, CookieOp, CookieSpec, NetCmd};
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{Implementation, ServerCapabilities, ServerConfig};
use rmcp::{schemars, tool, tool_handler, tool_router, ErrorData, ServerHandler, ServiceExt};
use serde::Deserialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone)]
struct BrowserServer {
    // Read through the generated `tool_handler` impl; rustc's dead-code pass can't see it.
    #[allow(dead_code)]
    tool_router: ToolRouter<Self>,
    session: Arc<BrowserSession>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct OpenParams {
    /// URL to open (http/https/file/about/data). A bare host gets https:// prepended.
    url: String,
    /// Open in a new tab instead of reusing the active tab.
    new_tab: Option<bool>,
    /// Extra time to wait after navigation, in ms (default 400, max 30000).
    wait_ms: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ImportParams {
    /// What to import: `all` (default), `bookmarks` or `passwords`.
    what: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct SnapshotParams {
    /// Maximum number of interactive elements to return (default 80, max 300).
    max_elements: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ActStep {
    /// One of: click, fill, upload, scroll, wait.
    op: String,
    /// For click/fill/upload: snapshot ref like "e3" or a CSS selector.
    target: Option<String>,
    /// For fill: text to set as the value.
    text: Option<String>,
    /// For upload: local file paths to attach to the file input (absolute, or relative to the server cwd).
    files: Option<Vec<String>>,
    /// For wait: milliseconds to sleep (max 60000).
    ms: Option<u64>,
    /// For scroll: horizontal delta in px (default 0).
    dx: Option<f64>,
    /// For scroll: vertical delta in px (default 0).
    dy: Option<f64>,
}

impl ActStep {
    fn into_action(self) -> Result<Action, String> {
        match self.op.as_str() {
            "click" => {
                let target = self.target.ok_or("click requires target")?;
                Ok(Action::Click { target })
            }
            "fill" => {
                let target = self.target.ok_or("fill requires target")?;
                let text = self.text.ok_or("fill requires text")?;
                Ok(Action::Fill { target, text })
            }
            "upload" => {
                let target = self.target.ok_or("upload requires target")?;
                let files = self.files.ok_or("upload requires files")?;
                if files.is_empty() {
                    return Err("upload requires at least one file in files".to_string());
                }
                Ok(Action::Upload { target, files })
            }
            "scroll" => Ok(Action::Scroll {
                dx: self.dx.unwrap_or(0.0),
                dy: self.dy.unwrap_or(0.0),
            }),
            "wait" => Ok(Action::Wait {
                ms: self.ms.unwrap_or(500),
            }),
            other => Err(format!(
                "unknown op '{other}' (expected click|fill|upload|scroll|wait)"
            )),
        }
    }
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct TaskParams {
    /// "start" announces a new task (or resumes one after handoff with the same title): opens
    /// an AI Space named after the task in the visible browser and shows the title on the
    /// bottom task bar; "handoff" pauses the Agent and asks the user to handle a manual step
    /// (「需要你处理」) — other tools are refused with user_handoff until the next start;
    /// "end" finishes the task: closes the task's own tabs and removes the task Space, unless
    /// `keep` lists tab indexes to leave open for the user.
    action: String,
    /// Task title, shown on the task bar and used as the new Space's name (start only;
    /// default: RMB_TASK_TITLE env, else the shell's current task title, else
    /// "AI 任务 <yyyy-MM-dd HH:mm>").
    title: Option<String>,
    /// end only: 0-based tab indexes (as returned by browser_tabs) to keep open for the user.
    /// Default [] = close every task tab and the task Space. The kept tabs and the Space stay
    /// in the browser; tabs in the user's own Spaces are never touched.
    keep: Option<Vec<u32>>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ActParams {
    /// Ordered list of steps to run on the active tab.
    steps: Vec<ActStep>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct EvalParams {
    /// JavaScript expression to evaluate (statements must be wrapped in an IIFE).
    expression: String,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ShotParams {
    /// Local file path for the PNG. Defaults to the system temp directory.
    path: Option<String>,
    /// Capture the full scrollable page instead of the viewport (default false).
    full_page: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct OcrParams {
    /// OCR a local image file (PNG/JPG/BMP/WebP) instead of the active tab.
    image: Option<String>,
    /// OCR image bytes given as base64 (a `data:image/...;base64,` prefix is allowed).
    image_base64: Option<String>,
    /// When OCRing the active tab: capture the whole scrollable page (default false = visible viewport).
    full_page: Option<bool>,
    /// Include per-line bounding boxes and confidence scores in `lines` (default false).
    include_boxes: Option<bool>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct TabsParams {
    /// One of: list, new, switch, close.
    op: String,
    /// Tab index for switch/close (default: active tab for close).
    index: Option<usize>,
    /// Optional URL to load when op=new.
    url: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct KeyParams {
    /// Key or combo to press, e.g. "Enter", "Escape", "Tab", "ArrowDown", "Backspace", "F5", "Control+A", "Ctrl+Shift+R".
    key: Option<String>,
    /// Type literal text into the focused element, one key event per character (non-ASCII via insertText).
    text: Option<String>,
    /// Repeat count for `key` (default 1, max 50).
    repeat: Option<u32>,
    /// Delay between key events in ms (default 0 for `key`, 8 for `text`; max 2000).
    delay_ms: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct CookiesParams {
    /// One of: list, set, delete, clear.
    op: String,
    /// For list: only cookies applicable to this URL (default: all cookies). For set/delete: cookie URL (defaults to the active tab URL when http/https).
    url: Option<String>,
    /// Cookie name (required for set/delete).
    name: Option<String>,
    /// Cookie value (set only; default empty string).
    value: Option<String>,
    /// Cookie domain (set/delete; alternative to url).
    domain: Option<String>,
    /// Cookie path (set/delete; default "/").
    path: Option<String>,
    /// Cookie Secure flag (set only).
    secure: Option<bool>,
    /// Cookie HttpOnly flag (set only).
    http_only: Option<bool>,
    /// Cookie SameSite: Strict | Lax | None (set only).
    same_site: Option<String>,
    /// Expiry as Unix timestamp in seconds; omit for a session cookie (set only).
    expires: Option<f64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct DialogParams {
    /// One of: info, accept, dismiss.
    op: String,
    /// Text to enter for a prompt() dialog when op=accept.
    prompt_text: Option<String>,
    /// For op=info: wait up to this many ms for a dialog to open (default 0, max 30000).
    wait_ms: Option<u64>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct DownloadsParams {
    /// One of: list (files in the download directory), wait (wait for a fresh completed download).
    op: String,
    /// For op=wait: only consider files whose name contains this text (case-insensitive).
    filename: Option<String>,
    /// For op=wait: max wait in ms (default 15000, max 120000).
    timeout_ms: Option<u64>,
    /// Directory to inspect (default: RMB_DOWNLOAD_DIR, else the user's Downloads folder).
    dir: Option<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct UploadParams {
    /// Snapshot ref like "e3" or a CSS selector for an <input type="file"> element.
    target: String,
    /// Local file paths to attach (absolute, or relative to the server working directory).
    files: Vec<String>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct NetworkParams {
    /// One of: block, unblock, headers, clear_headers, offline, online, mock, unmock, log, clear_log, reset, info.
    op: String,
    /// For block/unblock: URL patterns to block/unblock (`*` and `?` wildcards; plain text matches as substring). Omit urls on unblock to clear all.
    urls: Option<Vec<String>>,
    /// For headers: extra HTTP request headers to send on every request (name -> value).
    headers: Option<HashMap<String, String>>,
    /// For mock/unmock: URL pattern the rule applies to (`*` / `?` wildcards, or a substring).
    pattern: Option<String>,
    /// For mock: HTTP status code to return (default 200).
    status: Option<u16>,
    /// For mock: response body text to return (default empty).
    body: Option<String>,
    /// For mock: Content-Type header (default application/json).
    content_type: Option<String>,
    /// For mock: extra response headers (name -> value) merged over the defaults.
    response_headers: Option<HashMap<String, String>>,
    /// For log: only keep entries whose URL or kind contains this text (case-insensitive).
    filter: Option<String>,
    /// For log: maximum number of most-recent entries to return (default 50, max 400).
    limit: Option<u32>,
}

fn mcp_err(e: anyhow::Error) -> ErrorData {
    ErrorData::internal_error(format!("{e:#}"), None)
}

/// Refuse AI browser calls while the user holds manual control (「接管」) or has aborted the
/// task (「终止任务」) on rmb-shell's bottom task bar. No-op when no shell control endpoint
/// answers (launch mode / older shell).
fn guard_takeover(tool: &str) -> Result<(), ErrorData> {
    if let Some(ack) = browser::control_touch(tool) {
        if ack.stopped {
            return Err(ErrorData::invalid_request(browser::TASK_STOPPED_MSG.to_string(), None));
        }
        if ack.taken_over {
            return Err(ErrorData::invalid_request(
                browser::USER_TAKEOVER_MSG.to_string(),
                None,
            ));
        }
        if ack.needs_user {
            return Err(ErrorData::invalid_request(
                browser::USER_HANDOFF_MSG.to_string(),
                None,
            ));
        }
    }
    Ok(())
}

fn pretty(v: Value) -> Result<String, ErrorData> {
    serde_json::to_string_pretty(&v)
        .map_err(|e| ErrorData::internal_error(format!("serialize result: {e}"), None))
}

impl BrowserServer {
    /// Attach the one-line task state (`state`) to object results (ego-style status line).
    async fn with_state(&self, mut v: Value) -> Value {
        if v.is_object() {
            if let Some(obj) = v.as_object_mut() {
                obj.insert(
                    "state".to_string(),
                    Value::String(self.session.state_line().await),
                );
            }
        }
        v
    }
}

#[tool_router]
impl BrowserServer {
    fn new() -> Self {
        Self {
            tool_router: Self::tool_router(),
            session: Arc::new(BrowserSession::new(browser::default_profile_dir())),
        }
    }

    #[tool(
        description = "Import bookmarks and saved passwords from the other browsers installed on this PC (Edge, Chrome, 360 极速/安全, 夸克, QQ, Brave, Vivaldi, Opera) into RMBrowser. Runs locally on this machine and never uploads anything. Bookmarks from non-Edge browsers land under a folder named after that browser (duplicates and deleted entries are skipped); passwords are read from each browser's Login Data when they use the classic v10/DPAPI encryption, and from password CSV files exported by Edge/Chrome (`*Passwords*.csv` / `*密码*.csv`) placed in the Downloads folder — the supported route for App-Bound (v20) entries, which are counted in `passwords_app_bound`. Safe to call repeatedly: only new items are added. Never runs automatically at startup — the user triggers it (import buttons in the bookmark manager / vault, or this tool). what = all (default) | bookmarks | passwords. Returns { ok, report: { bookmarks_added, passwords_added, passwords_existing, passwords_app_bound, passwords_failed, notes } }."
    )]
    async fn browser_import(&self, Parameters(p): Parameters<ImportParams>) -> Result<String, ErrorData> {
        guard_takeover("browser_import")?;
        let what = p.what.unwrap_or_else(|| "all".to_string());
        let v = browser::control_import(&what)
            .map_err(|e| ErrorData::internal_error(e, None))?;
        pretty(v)
    }

    #[tool(
        description = "Start, hand off or finish a named AI task in the browser (ego-style TaskSpace). action=start brings up the visible RMBrowser if needed, shows the bottom task bar with the title, \"Agent 正在控制\" and the 接管 / 终止任务 buttons, and opens a Space named after the task (title defaults to RMB_TASK_TITLE, else the shell's current task title, else \"AI 任务 <date time>\" — never \"Agent 任务\"); all following browser_* tabs open in that Space so the user can watch and take over without their own tabs being touched. Starting with the same title as the live task Space reuses it (resumes after handoff, pages intact). Returns { ok, action, task, space: { id, name, origin: \"agent\", ownership: \"agent\" } }. action=handoff pauses the Agent when a manual step needs the user (QR scan, SMS verification, …): the Space card shows 「需要你处理」, the main window's ▦ Space button gets a red dot, and every other tool is refused with user_handoff until you call action=start again with the same title; returns { ok, action:\"handoff\", task, needsUser:true, space:{ id, name } }. action=end finishes the task like ego finish({ keep }): closes the task's own tabs and removes the task Space unless keep lists tab indexes (0-based, as in browser_tabs) to leave open for the user; refused with user_handoff while the user is handling a step. Returns { ok, action, task, space: { id, closed, ownership }, kept, closed_tabs } — ownership is \"agentDelegatedToUser\" when the Space was kept for the user, \"user\" when it was closed. If the user clicked 接管 or 终止任务, calls are refused with user_takeover / task_stopped."
    )]
    async fn browser_task(&self, Parameters(p): Parameters<TaskParams>) -> Result<String, ErrorData> {
        let op = p.action.trim().to_ascii_lowercase();
        if op != "start" && op != "end" && op != "handoff" {
            return Err(ErrorData::invalid_params(
                "action must be start, end or handoff",
                None,
            ));
        }
        let title = p.title.as_deref().map(str::trim).filter(|t| !t.is_empty());
        if op == "handoff" {
            // 0.7.32: pause for a manual step (scan QR code, verification...). The task Space
            // and its pages stay exactly as they are; other tools are refused user_handoff
            // until the user is done and the Agent calls browser_task action=start again.
            let ack = browser::control_task("handoff", None);
            if let Some(a) = ack {
                if a.stopped {
                    return Err(ErrorData::invalid_request(browser::TASK_STOPPED_MSG.to_string(), None));
                }
                if a.taken_over {
                    return Err(ErrorData::invalid_request(
                        browser::USER_TAKEOVER_MSG.to_string(),
                        None,
                    ));
                }
            }
            let space_id = browser::current_space_id();
            let task = browser::current_task_title();
            let name = browser::shell_task_state()
                .map(|st| st.title)
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| task.clone());
            let v = serde_json::json!({
                "ok": true,
                "action": "handoff",
                "task": task,
                "needsUser": true,
                "space": if space_id != 0 {
                    serde_json::json!({ "id": space_id, "name": name })
                } else {
                    Value::Null
                },
            });
            return pretty(self.with_state(v).await);
        }
        if op == "end" {
            // A user takeover / stop must not be worked around: do not close tabs under the user.
            guard_takeover("browser_task")?;
            let keep: Vec<usize> = p
                .keep
                .unwrap_or_default()
                .into_iter()
                .map(|i| i as usize)
                .collect();
            let v = self
                .session
                .finish_task(if keep.is_empty() { None } else { Some(&keep) })
                .await
                .map_err(mcp_err)?;
            return pretty(self.with_state(v).await);
        }
        // start: visible browser first (attach or launch), then announce + create the Space.
        self.session.ensure_started().await.map_err(mcp_err)?;
        let task_title = title
            .map(|t| t.to_string())
            .unwrap_or_else(browser::default_start_title);
        let prev_space = browser::current_space_id();
        browser::set_task_title(&task_title);
        // 0.7.37: check stopped / takeover BEFORE creating anything, but announce the task title
        // after `new_ai_space`: the shell's `/control/task?op=start` overwrites `task_title`, so
        // doing it first made `new_ai_space`'s same-title match see the *new* title and reuse
        // the old task Space even for a different task (start "B" while "A" was still active).
        if let Some(ack) = browser::control_state_ack() {
            if ack.stopped {
                return Err(ErrorData::invalid_request(browser::TASK_STOPPED_MSG.to_string(), None));
            }
            if ack.taken_over {
                return Err(ErrorData::invalid_request(
                    browser::USER_TAKEOVER_MSG.to_string(),
                    None,
                ));
            }
        }
        // 0.7.32: reuse the shell's live task Space when the name matches (same-title start
        // resumes after handoff with its pages intact); only a new Space clears tab handles.
        let space = browser::new_ai_space(Some(&task_title));
        if let Some(ack) = browser::control_task("start", Some(&task_title)) {
            if ack.stopped {
                return Err(ErrorData::invalid_request(browser::TASK_STOPPED_MSG.to_string(), None));
            }
            if ack.taken_over {
                return Err(ErrorData::invalid_request(
                    browser::USER_TAKEOVER_MSG.to_string(),
                    None,
                ));
            }
        }
        if let Some((id, _)) = &space {
            if *id != prev_space {
                // A new task Space starts with no AI tabs: don't carry the previous task's handles.
                self.session.reset_for_new_task().await;
            }
        }
        let v = serde_json::json!({
            "ok": true,
            "action": op,
            "task": task_title,
            "space": space.map(|(id, name)| serde_json::json!({
                "id": id,
                "name": name,
                "origin": "agent",
                "ownership": "agent",
            })),
        });
        pretty(self.with_state(v).await)
    }

    #[tool(
        description = "Open a URL in the local Chromium-based browser. Reuses the active tab unless new_tab=true. Returns tab index, final url, title and state."
    )]
    async fn browser_open(
        &self,
        Parameters(p): Parameters<OpenParams>,
    ) -> Result<String, ErrorData> {
        guard_takeover("browser_open")?;
        let v = self
            .session
            .open(&p.url, p.new_tab.unwrap_or(false), p.wait_ms)
            .await
            .map_err(mcp_err)?;
        pretty(self.with_state(v).await)
    }

    #[tool(
        description = "Capture interactive elements of the active page. Returns JSON with title, url, count, elements_total (all matching elements before max_elements), elements (ref, tag, role, name [accessible name, aria-label first], type, text, id, href, value), text (first 2000 chars of visible page text; text_len_total / text_truncated report when it was cut), refs_note and state (one-line task status). Refs like e3 are snapshot-scoped: valid only until the next browser_snapshot or browser_eval in the same tab (and only while the element stays in the document); stale refs are rejected with stale_ref — take a new browser_snapshot and use its refs."
    )]
    async fn browser_snapshot(
        &self,
        Parameters(p): Parameters<SnapshotParams>,
    ) -> Result<String, ErrorData> {
        guard_takeover("browser_snapshot")?;
        let v = self
            .session
            .snapshot(p.max_elements.unwrap_or(80) as usize)
            .await
            .map_err(mcp_err)?;
        pretty(self.with_state(v).await)
    }

    #[tool(
        description = "Run actions in order on the active tab. Each step: op=click(target), op=fill(target,text), op=upload(target,files), op=scroll(dx,dy), op=wait(ms). target is a snapshot ref like e3 or a CSS selector. Returns per-step results, current url, title and state. A stale or unknown ref fails with stale_ref / unknown_ref — take a fresh browser_snapshot and use its refs."
    )]
    async fn browser_act(
        &self,
        Parameters(p): Parameters<ActParams>,
    ) -> Result<String, ErrorData> {
        guard_takeover("browser_act")?;
        let mut actions = Vec::with_capacity(p.steps.len());
        for (i, step) in p.steps.into_iter().enumerate() {
            actions.push(
                step.into_action()
                    .map_err(|m| ErrorData::invalid_params(format!("step {i}: {m}"), None))?,
            );
        }
        let v = self.session.act(&actions).await.map_err(mcp_err)?;
        pretty(self.with_state(v).await)
    }

    #[tool(
        description = "Evaluate a JavaScript expression in the active tab and return its JSON value (undefined becomes null). Wrap statements in an IIFE expression. After browser_eval, snapshot refs become stale; take a new browser_snapshot before acting by ref."
    )]
    async fn browser_eval(
        &self,
        Parameters(p): Parameters<EvalParams>,
    ) -> Result<String, ErrorData> {
        guard_takeover("browser_eval")?;
        let v = self.session.eval(&p.expression).await.map_err(mcp_err)?;
        pretty(v)
    }

    #[tool(
        description = "Take a PNG screenshot of the active tab and save it to a local file. path defaults to the system temp directory. Returns the saved path and byte size."
    )]
    async fn browser_screenshot(
        &self,
        Parameters(p): Parameters<ShotParams>,
    ) -> Result<String, ErrorData> {
        guard_takeover("browser_screenshot")?;
        let v = self
            .session
            .screenshot(p.path.as_deref(), p.full_page.unwrap_or(false))
            .await
            .map_err(mcp_err)?;
        pretty(v)
    }

    #[tool(
        description = "Offline OCR (取字): read text from an image with the bundled RapidOCR engine — no network, nothing leaves this PC. Use it for images, <canvas>/charts and CAPTCHA screenshots that browser_snapshot cannot read. Give `image` (local file path) or `image_base64` (a data: URL is fine); with neither it takes a screenshot of the active tab and OCRs it (full_page=true for the whole scrollable page). Returns { ok, source, engine, count, text (lines joined by newline), lines? (per-line text/score/box when include_boxes=true) }. Handles Chinese, English and digits."
    )]
    async fn browser_ocr(
        &self,
        Parameters(p): Parameters<OcrParams>,
    ) -> Result<String, ErrorData> {
        guard_takeover("browser_ocr")?;
        let v = self
            .session
            .ocr(
                p.image.as_deref(),
                p.image_base64.as_deref(),
                p.full_page.unwrap_or(false),
                p.include_boxes.unwrap_or(false),
            )
            .await
            .map_err(mcp_err)?;
        pretty(v)
    }

    #[tool(
        description = "Manage tabs. op=list | new | switch | close. index selects the tab for switch/close; url is optional for new. In an attached session, list only ever returns tabs the AI opened in its own task Space — the user's tabs in other Spaces are never listed, switchable or closable."
    )]
    async fn browser_tabs(
        &self,
        Parameters(p): Parameters<TabsParams>,
    ) -> Result<String, ErrorData> {
        guard_takeover("browser_tabs")?;
        let v = self
            .session
            .tabs(&p.op, p.index, p.url.as_deref())
            .await
            .map_err(mcp_err)?;
        pretty(self.with_state(v).await)
    }

    #[tool(
        description = "Press a key or combo, and/or type text, in the active tab. Use key like \"Enter\", \"Escape\", \"Tab\", \"ArrowDown\", \"F5\", \"Control+A\", \"Ctrl+Shift+R\"; text types literal characters into the focused element. Returns pressed/typed counts and dialog info if a JavaScript dialog opened."
    )]
    async fn browser_key(&self, Parameters(p): Parameters<KeyParams>) -> Result<String, ErrorData> {
        guard_takeover("browser_key")?;
        let v = self
            .session
            .key(p.key.as_deref(), p.text.as_deref(), p.repeat, p.delay_ms)
            .await
            .map_err(mcp_err)?;
        pretty(v)
    }

    #[tool(
        description = "Read or modify cookies via CDP. op=list (optional url filter; default all cookies), op=set (name, value, url or domain, path, secure, http_only, same_site, expires), op=delete (name, url or domain, optional path), op=clear (all cookies in the browser profile)."
    )]
    async fn browser_cookies(
        &self,
        Parameters(p): Parameters<CookiesParams>,
    ) -> Result<String, ErrorData> {
        guard_takeover("browser_cookies")?;
        let op = match p.op.as_str() {
            "list" => CookieOp::List { url: p.url },
            "set" => {
                let name = p.name.ok_or_else(|| {
                    ErrorData::invalid_params("cookies set requires name", None)
                })?;
                CookieOp::Set(CookieSpec {
                    name,
                    value: p.value.unwrap_or_default(),
                    url: p.url,
                    domain: p.domain,
                    path: p.path,
                    secure: p.secure,
                    http_only: p.http_only,
                    same_site: p.same_site,
                    expires: p.expires,
                })
            }
            "delete" => {
                let name = p.name.ok_or_else(|| {
                    ErrorData::invalid_params("cookies delete requires name", None)
                })?;
                CookieOp::Delete {
                    name,
                    url: p.url,
                    domain: p.domain,
                    path: p.path,
                }
            }
            "clear" => CookieOp::Clear,
            other => {
                return Err(ErrorData::invalid_params(
                    format!("unknown cookies op '{other}' (expected list|set|delete|clear)"),
                    None,
                ))
            }
        };
        let v = self.session.cookies(op).await.map_err(mcp_err)?;
        pretty(v)
    }

    #[tool(
        description = "Inspect or handle a JavaScript dialog (alert / confirm / prompt) in the active tab. op=info (optional wait_ms to wait for one to open) returns whether a dialog is open, its type/message/default_prompt and recent closed results; op=accept or op=dismiss handles it (prompt_text is used for prompt() on accept). While a dialog is open, snapshot/eval/act/key fail fast and point here."
    )]
    async fn browser_dialog(
        &self,
        Parameters(p): Parameters<DialogParams>,
    ) -> Result<String, ErrorData> {
        guard_takeover("browser_dialog")?;
        let v = self
            .session
            .dialog(&p.op, p.prompt_text.as_deref(), p.wait_ms)
            .await
            .map_err(mcp_err)?;
        pretty(v)
    }

    #[tool(
        description = "List files in the download directory or wait for a download to finish. op=list returns dir/count/files (name, path, bytes, modified_ms, partial). op=wait polls until a matching completed file appears or changes (use after clicking a download link; already-just-finished files count) and returns found + file, or timed_out with the current files."
    )]
    async fn browser_downloads(
        &self,
        Parameters(p): Parameters<DownloadsParams>,
    ) -> Result<String, ErrorData> {
        guard_takeover("browser_downloads")?;
        let v = self
            .session
            .downloads(&p.op, p.filename.as_deref(), p.timeout_ms, p.dir.as_deref())
            .await
            .map_err(mcp_err)?;
        pretty(v)
    }

    #[tool(
        description = "Attach local files to an <input type=\"file\"> in the active tab via CDP DOM.setFileInputFiles (fires native input/change events). target is a snapshot ref like e3 or a CSS selector; files are absolute paths (or relative to the server cwd) and must exist. Returns ok, target, count, files, multiple."
    )]
    async fn browser_upload(
        &self,
        Parameters(p): Parameters<UploadParams>,
    ) -> Result<String, ErrorData> {
        guard_takeover("browser_upload")?;
        let v = self
            .session
            .upload(&p.target, &p.files)
            .await
            .map_err(mcp_err)?;
        pretty(v)
    }

    #[tool(
        description = "Control network behaviour for the active session and inspect requests. op=block(urls) fails matching requests (wildcards * ?; plain text = substring); op=unblock(urls) / unblock with no urls clears all; op=headers(headers) adds extra HTTP request headers; op=clear_headers; op=offline / online; op=mock(pattern, status, body, content_type, response_headers) answers matching requests locally with a canned response (CORS headers added automatically); op=unmock(pattern or empty to clear all); op=log(filter, limit) returns recent request/response/failed/mock entries; op=clear_log; op=reset clears blocking, headers, offline and mocks; op=info shows the current policy. Policy lives in this MCP session and is re-applied to tabs opened later."
    )]
    async fn browser_network(
        &self,
        Parameters(p): Parameters<NetworkParams>,
    ) -> Result<String, ErrorData> {
        guard_takeover("browser_network")?;
        let cmd = NetCmd {
            op: p.op,
            urls: p.urls,
            headers: p.headers.map(|m| m.into_iter().collect()),
            pattern: p.pattern,
            status: p.status,
            body: p.body,
            content_type: p.content_type,
            response_headers: p.response_headers.map(|m| m.into_iter().collect()),
            filter: p.filter,
            limit: p.limit.map(|n| n as usize),
        };
        let v = self.session.network(cmd).await.map_err(mcp_err)?;
        pretty(v)
    }
}

#[tool_handler]
impl ServerHandler for BrowserServer {
    fn get_info(&self) -> ServerConfig {
        let mut who = Implementation::from_build_env();
        who.name = "RMBrowser".to_string();
        who.title = Some("RMBrowser MCP".to_string());
        who.description = Some("RM浏览器本地自动化 MCP（独立 Agent 任务窗口）".to_string());
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(who)
            .with_instructions(
            "Local Chromium browser driven over CDP from Rust. The browser is a normal visible window; AI tabs open in the task's own Space (ego-style TaskSpace) — call browser_task action=start with a goal title first to name it (all tabs then live in that Space and the user can watch or take over from the bottom bar). All Spaces share one login profile (cookies/logins are shared), and popups/window.open stay in the Space that opened them. When a step needs the user (scan a QR code, SMS verification), call browser_task action=handoff — other tools are refused user_handoff until browser_task action=start with the same title resumes. Loop: browser_open -> browser_snapshot -> browser_act (use refs from snapshot) -> browser_snapshot. Use browser_key for keys/typing, browser_upload for file inputs, browser_cookies for cookies, browser_dialog for alert/confirm/prompt, browser_downloads for download files, browser_network for request blocking/mocking/headers/offline/logging, browser_import to pull bookmarks and saved passwords from other browsers installed on this PC, browser_eval for custom JS, browser_screenshot for visuals and browser_ocr for offline text recognition (images / canvas / CAPTCHA screenshots / page screenshots).",
        )
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    if std::env::args().skip(1).any(|a| a == "--version" || a == "-V") {
        println!("rust-mcp-browser {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    eprintln!(
        "rust-mcp-browser {} | profile: {}",
        env!("CARGO_PKG_VERSION"),
        browser::default_profile_dir().display()
    );
    let server = BrowserServer::new();
    let session = server.session.clone();
    let service = server
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| anyhow::anyhow!("failed to start MCP server: {e:?}"))?;
    let result = service.waiting().await;
    session.shutdown().await;
    result.map_err(|e| anyhow::anyhow!("MCP service error: {e:?}"))?;
    Ok(())
}
