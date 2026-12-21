mod browser;
mod cdp;

use browser::{Action, BrowserSession};
use rmcp::handler::server::{router::tool::ToolRouter, wrapper::Parameters};
use rmcp::model::{ServerCapabilities, ServerConfig};
use rmcp::{schemars, tool, tool_handler, tool_router, ErrorData, ServerHandler, ServiceExt};
use serde::Deserialize;
use serde_json::Value;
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
struct SnapshotParams {
    /// Maximum number of interactive elements to return (default 80, max 300).
    max_elements: Option<u32>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct ActStep {
    /// One of: click, fill, scroll, wait.
    op: String,
    /// For click/fill: snapshot ref like "e3" or a CSS selector.
    target: Option<String>,
    /// For fill: text to set as the value.
    text: Option<String>,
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
            "scroll" => Ok(Action::Scroll {
                dx: self.dx.unwrap_or(0.0),
                dy: self.dy.unwrap_or(0.0),
            }),
            "wait" => Ok(Action::Wait {
                ms: self.ms.unwrap_or(500),
            }),
            other => Err(format!(
                "unknown op '{other}' (expected click|fill|scroll|wait)"
            )),
        }
    }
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
struct TabsParams {
    /// One of: list, new, switch, close.
    op: String,
    /// Tab index for switch/close (default: active tab for close).
    index: Option<usize>,
    /// Optional URL to load when op=new.
    url: Option<String>,
}

fn mcp_err(e: anyhow::Error) -> ErrorData {
    ErrorData::internal_error(format!("{e:#}"), None)
}

fn pretty(v: Value) -> Result<String, ErrorData> {
    serde_json::to_string_pretty(&v)
        .map_err(|e| ErrorData::internal_error(format!("serialize result: {e}"), None))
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
        description = "Open a URL in the local Chromium-based browser. Reuses the active tab unless new_tab=true. Returns tab index, final url and title."
    )]
    async fn browser_open(
        &self,
        Parameters(p): Parameters<OpenParams>,
    ) -> Result<String, ErrorData> {
        let v = self
            .session
            .open(&p.url, p.new_tab.unwrap_or(false), p.wait_ms)
            .await
            .map_err(mcp_err)?;
        pretty(v)
    }

    #[tool(
        description = "Capture interactive elements of the active page. Returns JSON with title, url, count, elements (ref, tag, type, text, id, href, value) and text (first 2000 chars of visible page text). Refs like e3 stay valid until the next browser_snapshot in the same tab."
    )]
    async fn browser_snapshot(
        &self,
        Parameters(p): Parameters<SnapshotParams>,
    ) -> Result<String, ErrorData> {
        let v = self
            .session
            .snapshot(p.max_elements.unwrap_or(80) as usize)
            .await
            .map_err(mcp_err)?;
        pretty(v)
    }

    #[tool(
        description = "Run actions in order on the active tab. Each step: op=click(target), op=fill(target,text), op=scroll(dx,dy), op=wait(ms). target is a snapshot ref like e3 or a CSS selector. Returns per-step results, current url and title."
    )]
    async fn browser_act(
        &self,
        Parameters(p): Parameters<ActParams>,
    ) -> Result<String, ErrorData> {
        let mut actions = Vec::with_capacity(p.steps.len());
        for (i, step) in p.steps.into_iter().enumerate() {
            actions.push(
                step.into_action()
                    .map_err(|m| ErrorData::invalid_params(format!("step {i}: {m}"), None))?,
            );
        }
        let v = self.session.act(&actions).await.map_err(mcp_err)?;
        pretty(v)
    }

    #[tool(
        description = "Evaluate a JavaScript expression in the active tab and return its JSON value (undefined becomes null). Wrap statements in an IIFE expression."
    )]
    async fn browser_eval(
        &self,
        Parameters(p): Parameters<EvalParams>,
    ) -> Result<String, ErrorData> {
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
        let v = self
            .session
            .screenshot(p.path.as_deref(), p.full_page.unwrap_or(false))
            .await
            .map_err(mcp_err)?;
        pretty(v)
    }

    #[tool(
        description = "Manage tabs. op=list | new | switch | close. index selects the tab for switch/close; url is optional for new."
    )]
    async fn browser_tabs(
        &self,
        Parameters(p): Parameters<TabsParams>,
    ) -> Result<String, ErrorData> {
        let v = self
            .session
            .tabs(&p.op, p.index, p.url.as_deref())
            .await
            .map_err(mcp_err)?;
        pretty(v)
    }
}

#[tool_handler]
impl ServerHandler for BrowserServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_instructions(
            "Local Chromium browser driven over CDP from Rust. Loop: browser_open -> browser_snapshot -> browser_act (use refs from snapshot) -> browser_snapshot. Use browser_eval for custom JS and browser_screenshot for visuals.",
        )
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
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
