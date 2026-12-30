//! Built-in Space overview page.
//!
//! Rendered as a `data:` URL inside the main window (below the native tab bar). Pure
//! HTML/CSS — no scripts: each tile is an anchor to `rmb-overview://space/<index>` or
//! `rmb-overview://new`, which `RmbRequestHandler::on_before_browse` intercepts and turns
//! into an action on the UI thread.

pub struct OverviewSpace {
    /// Slot of this Space in the shell's `ui.spaces` (links use this, the overview list may
    /// hide empty Spaces).
    pub index: usize,
    pub name: String,
    /// ARGB colour of the Space (alpha byte is ignored).
    pub color: u32,
    /// Ownership metadata from `spaces.json`: "user" / "agent" / "agentDelegatedToUser".
    /// Anything other than the user's own Space gets a badge (「AI 留下」 / 「AI 任务」).
    pub ownership: String,
    /// Per-Space AI state: "" | "needs_user" | "agent".
    pub state: String,
    pub tabs: usize,
    pub title: String,
    pub url: String,
    /// True for the Space currently shown behind the overview.
    pub active: bool,
}

fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Short host label for the mini address pill.
fn host_label(url: &str) -> String {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed == "about:blank" {
        return String::new();
    }
    let rest = trimmed
        .split_once("://")
        .map(|(_, r)| r)
        .unwrap_or(trimmed);
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("")
        .trim_start_matches("www.");
    host.to_string()
}

const STYLE: &str = r#"
:root{
  --ink:#101828; --ink-2:#475467; --ink-3:#667085; --ink-4:#98a2b3;
  --surface:#ffffff; --line:rgba(16,24,40,.08);
  --bg:#f5f6f9; --radius:18px;
  --ease:cubic-bezier(.2,.8,.2,1);
}
*{box-sizing:border-box}
html,body{min-height:100%}
body{
  margin:0; color:var(--ink); overflow-x:hidden; overflow-y:auto;
  font-family:"Segoe UI Variable Text","Segoe UI","Microsoft YaHei UI","PingFang SC",system-ui,sans-serif;
  -webkit-font-smoothing:antialiased; text-rendering:optimizeLegibility;
  background:
    radial-gradient(1100px 560px at 8% -12%, rgba(26,115,232,.10), transparent 62%),
    radial-gradient(900px 520px at 102% -8%, rgba(123,63,228,.07), transparent 58%),
    radial-gradient(820px 620px at 50% 116%, rgba(0,150,136,.05), transparent 60%),
    var(--bg);
  selection-color:#1a73e8;
}
body::before{
  content:""; position:fixed; inset:0; pointer-events:none; z-index:0; opacity:.05;
  background-image:url("data:image/svg+xml;utf8,<svg xmlns='http://www.w3.org/2000/svg' width='180' height='180'><filter id='n'><feTurbulence type='fractalNoise' baseFrequency='.85' numOctaves='2' stitchTiles='stitch'/></filter><rect width='100%25' height='100%25' filter='url(%23n)' opacity='.55'/></svg>");
  mix-blend-mode:multiply;
}
::selection{background:rgba(26,115,232,.18)}
::-webkit-scrollbar{width:11px}
::-webkit-scrollbar-thumb{background:rgba(16,24,40,.16);border-radius:999px;border:3px solid transparent;background-clip:content-box}
::-webkit-scrollbar-thumb:hover{background:rgba(16,24,40,.26);border:3px solid transparent;background-clip:content-box}

.page{position:relative;z-index:1;max-width:1200px;margin:0 auto;padding:30px clamp(22px,4vw,50px) 54px;}
.top{display:flex;align-items:flex-end;justify-content:space-between;gap:20px;margin:2px 2px 26px;}
h1{
  margin:0; font-family:"Segoe UI Variable Display","Segoe UI","Microsoft YaHei UI",sans-serif;
  font-size:26px; line-height:1.15; letter-spacing:-.02em; font-weight:650; color:var(--ink);
}
.sub{margin:8px 0 0; font-size:13px; color:var(--ink-3); letter-spacing:.01em;}
.esc{display:flex;align-items:center;gap:9px;font-size:12px;color:var(--ink-3);padding-bottom:3px;white-space:nowrap;}
kbd{
  font:600 11px/1 "Segoe UI",sans-serif;color:var(--ink-2);background:#fff;
  border:1px solid rgba(16,24,40,.12);border-bottom-color:rgba(16,24,40,.22);
  border-radius:6px;padding:4px 7px;box-shadow:0 1px 0 rgba(16,24,40,.06);
}

.grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(296px,1fr));gap:24px;align-items:stretch;}

.card{
  position:relative;display:flex;flex-direction:column;text-decoration:none;color:inherit;
  background:var(--surface);border:1px solid var(--line);border-radius:var(--radius);
  box-shadow:0 1px 2px rgba(16,24,40,.04),0 10px 26px -14px rgba(16,24,40,.16);
  overflow:hidden;isolation:isolate;
  transition:transform .22s var(--ease),box-shadow .22s var(--ease),border-color .22s var(--ease);
  animation:rise .5s var(--ease) both;animation-delay:calc(var(--i,0)*60ms + 40ms);
  -webkit-user-drag:none;user-select:none;outline:none;cursor:pointer;
}
.card:focus-within{outline:2px solid var(--accent,#1a73e8);outline-offset:3px;}
.card:hover{
  transform:translateY(-4px);
  border-color:color-mix(in oklab,var(--accent,#1a73e8) 40%,#fff);
  box-shadow:0 2px 4px rgba(16,24,40,.05),0 24px 46px -18px color-mix(in oklab,var(--accent,#1a73e8) 42%,rgba(16,24,40,.30));
}
.card:active{transform:translateY(-1px);transition-duration:.08s;}
.card:focus-visible{outline:2px solid var(--accent,#1a73e8);outline-offset:3px;}

.preview{
  position:relative;height:178px;padding:14px;flex:0 0 auto;
  background:
    radial-gradient(130% 150% at 8% 0%, rgba(255,255,255,.40), transparent 55%),
    radial-gradient(100% 120% at 100% 100%, rgba(8,12,28,.28), transparent 60%),
    linear-gradient(135deg, color-mix(in oklab,var(--accent) 72%, #fff) 0%, var(--accent) 48%, color-mix(in oklab,var(--accent) 66%, #0b1220) 100%);
}
.mock{
  position:relative;height:100%;border-radius:12px;padding:10px 12px 11px;
  display:flex;flex-direction:column;gap:9px;overflow:hidden;
  background:rgba(255,255,255,.13);border:1px solid rgba(255,255,255,.25);
  box-shadow:inset 0 1px 0 rgba(255,255,255,.30),0 12px 26px -12px rgba(3,10,26,.45);
}
.mock.empty{background:rgba(255,255,255,.07);border-style:dashed;border-color:rgba(255,255,255,.36);box-shadow:inset 0 1px 0 rgba(255,255,255,.18);}
.empty-body{flex:1;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:4px;text-align:center;min-height:0;}
.empty-title{font-size:13.5px;font-weight:600;letter-spacing:.02em;color:rgba(255,255,255,.92);text-shadow:0 1px 2px rgba(0,0,0,.12);}
.empty-hint{font-size:11px;letter-spacing:.02em;color:rgba(255,255,255,.64);}
.mock-bar{display:flex;align-items:center;gap:8px;flex:0 0 auto;}
.mock.has-owner .mock-bar{padding-left:62px;}
.dots{display:flex;gap:4px;flex:0 0 auto;}
.dots i{width:6px;height:6px;border-radius:50%;background:rgba(255,255,255,.48);}
.url{
  flex:1;min-width:0;height:19px;border-radius:7px;background:rgba(255,255,255,.18);
  display:flex;align-items:center;gap:5px;padding:0 7px;
  font-size:10.5px;letter-spacing:.01em;color:rgba(255,255,255,.88);
  white-space:nowrap;overflow:hidden;text-overflow:ellipsis;
}
.url svg{flex:0 0 auto;opacity:.82;}
.mock-body{flex:1;display:flex;flex-direction:column;justify-content:center;min-height:0;}
.page-title{
  color:#fff;font-size:16px;font-weight:600;line-height:1.28;letter-spacing:-.005em;
  text-shadow:0 1px 2px rgba(0,0,0,.16);
  display:-webkit-box;-webkit-line-clamp:2;-webkit-box-orient:vertical;overflow:hidden;overflow-wrap:anywhere;
}

.skeleton{display:flex;flex-direction:column;gap:6px;margin-top:9px;}
.skeleton i{display:block;height:5px;border-radius:999px;background:rgba(255,255,255,.27);}
.skeleton i:nth-child(1){width:86%;}
.skeleton i:nth-child(2){width:62%;opacity:.78;}
.skeleton i:nth-child(3){width:40%;opacity:.55;}
.badge{
  position:absolute;right:44px;top:10px;padding:3px 9px;border-radius:999px;
  font-size:10.5px;font-weight:600;letter-spacing:.03em;color:#fff;
  background:rgba(255,255,255,.22);border:1px solid rgba(255,255,255,.34);
  box-shadow:0 2px 8px rgba(3,10,26,.18);backdrop-filter:blur(6px);
}
.hit{position:absolute;inset:0;z-index:1;border-radius:inherit;}
.card .x{
  position:absolute;right:10px;top:10px;z-index:2;width:24px;height:24px;border-radius:50%;
  display:grid;place-items:center;color:#fff;text-decoration:none;
  background:rgba(12,20,40,.42);border:1px solid rgba(255,255,255,.38);
  box-shadow:0 2px 8px rgba(3,10,26,.18);backdrop-filter:blur(6px);
  transition:background .18s var(--ease),border-color .18s var(--ease),transform .18s var(--ease);
}
.card .x:hover{background:#d93025;border-color:#d93025;transform:scale(1.08);}
.card .x:focus-visible{outline:2px solid #fff;outline-offset:2px;}
.notice{
  display:inline-flex;align-items:center;gap:7px;margin:0 0 16px;padding:7px 12px;
  border-radius:10px;font-size:12.5px;color:#92400e;background:#fffbeb;border:1px solid #fde68a;
}
.badge.owner{
  right:auto;left:11px;background:rgba(12,20,40,.42);border-color:rgba(255,255,255,.42);
}
.badge.state.needs{
  background:#FDD663;border-color:#FDD663;color:#5C3B00;
  box-shadow:0 2px 8px rgba(3,10,26,.22);
}
.badge.state.agent{
  background:rgba(26,115,232,.88);border-color:rgba(255,255,255,.55);color:#fff;
}
.card.active{border-color:color-mix(in oklab,var(--accent) 26%,var(--line));}

.meta{display:flex;align-items:center;gap:9px;padding:12px 14px 13px;background:#fff;}
.dot{
  width:9px;height:9px;border-radius:50%;background:var(--accent);flex:0 0 auto;
  box-shadow:0 0 0 3px color-mix(in oklab,var(--accent) 18%, transparent);
}
.name{flex:1;min-width:0;font-size:14px;font-weight:600;color:#101828;letter-spacing:.005em;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;}
.count{font-size:11px;color:var(--ink-3);background:#f2f4f7;border-radius:999px;padding:3px 9px;white-space:nowrap;}
.go{
  width:24px;height:24px;border-radius:50%;display:grid;place-items:center;flex:0 0 auto;
  color:var(--accent);background:color-mix(in oklab,var(--accent) 11%, transparent);
  transition:background .2s var(--ease),color .2s var(--ease),transform .2s var(--ease);
}
.go svg{display:block;transform:translateX(-.5px);}
.card:hover .go{background:var(--accent);color:#fff;transform:translateX(2px);}

.card.add{
  background:rgba(255,255,255,.55);border:1.5px dashed rgba(16,24,40,.18);
  box-shadow:none;
}
.card.add:hover{
  transform:translateY(-3px);background:#fff;border-color:#1a73e8;
  box-shadow:0 20px 40px -22px rgba(26,115,232,.55);
}
.add-inner{flex:1;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:11px;padding:26px;text-align:center;}
.add-ico{
  width:48px;height:48px;border-radius:16px;display:grid;place-items:center;
  color:#344054;background:#fff;border:1px solid rgba(16,24,40,.08);
  box-shadow:0 6px 16px -8px rgba(16,24,40,.25);
  transition:transform .25s var(--ease),background .25s var(--ease),color .25s var(--ease),border-color .25s var(--ease),box-shadow .25s var(--ease);
}
.card.add:hover .add-ico{
  background:#1a73e8;color:#fff;border-color:transparent;transform:scale(1.06);
  box-shadow:0 10px 22px -8px rgba(26,115,232,.65);
}
.add-title{font-size:14px;font-weight:600;color:#1d2939;}
.add-hint{font-size:11.5px;color:var(--ink-4);letter-spacing:.02em;}

.ai-state{
  display:inline-flex;align-items:center;gap:7px;font-size:12px;font-weight:600;
  letter-spacing:.01em;padding:4px 11px 4px 9px;border-radius:999px;white-space:nowrap;
  background:#fff;border:1px solid var(--line);color:var(--ink-2);
  box-shadow:0 1px 2px rgba(16,24,40,.05);
}
.ai-state i{display:block;flex:0 0 auto;width:7px;height:7px;border-radius:50%;background:currentColor;}
.ai-state.busy{color:#1a73e8;}
.ai-state.busy i{animation:aiPulse 1.1s ease-in-out infinite;}
.ai-state.taken{color:#667085;}
.ai-state.stopped{color:#d93025;}
.ai-state.completed{color:#188038;}
@keyframes aiPulse{
  0%,100%{opacity:1;transform:scale(1);}
  50%{opacity:.35;transform:scale(.72);}
}
@keyframes rise{
  from{opacity:0;transform:translateY(10px) scale(.985);}
  to{opacity:1;transform:none;}
}
@media (max-width:600px){
  .page{padding:22px 16px 40px;}
  .top{flex-direction:column;align-items:flex-start;gap:12px;}
  .grid{grid-template-columns:1fr;gap:18px;}
  .preview{height:164px;}
}
@media (prefers-reduced-motion:reduce){
  *{animation:none!important;transition:none!important;}
}
"#;

/// Dark overrides, appended after `STYLE` when the shell runs the dark theme (`html.dark`
/// comes from `ui_theme::is_dark()`; no `prefers-color-scheme` so the setting always wins).
const DARK_STYLE: &str = r#"
html.dark{
  --ink:#e8eaed; --ink-2:#bdc1c6; --ink-3:#9aa0a6; --ink-4:#80868b;
  --surface:#28292c; --line:rgba(232,234,237,.12);
  --bg:#202124;
}
html.dark body{
  background:
    radial-gradient(1100px 560px at 8% -12%, rgba(26,115,232,.16), transparent 62%),
    radial-gradient(900px 520px at 102% -8%, rgba(123,63,228,.12), transparent 58%),
    radial-gradient(820px 620px at 50% 116%, rgba(0,150,136,.08), transparent 60%),
    var(--bg);
}
html.dark body::before{mix-blend-mode:screen;opacity:.04}
html.dark ::selection{background:rgba(138,180,248,.28)}
html.dark kbd{
  color:var(--ink-2);background:#303134;border-color:rgba(232,234,237,.16);
  border-bottom-color:rgba(232,234,237,.28);box-shadow:0 1px 0 rgba(0,0,0,.35);
}
html.dark ::-webkit-scrollbar-thumb{background:rgba(232,234,237,.20);border:3px solid transparent;background-clip:content-box}
html.dark ::-webkit-scrollbar-thumb:hover{background:rgba(232,234,237,.32);border:3px solid transparent;background-clip:content-box}
html.dark .meta{background:#28292c}
html.dark .name{color:#e8eaed}
html.dark .count{color:#9aa0a6;background:#303134}
html.dark .card.add{background:rgba(40,41,44,.72);border-color:rgba(232,234,237,.20)}
html.dark .card.add:hover{background:#28292c;border-color:#8ab4f8}
html.dark .add-ico{color:#bdc1c6;background:#303134;border-color:rgba(232,234,237,.12);box-shadow:0 6px 16px -8px rgba(0,0,0,.60)}
html.dark .card.add:hover .add-ico{background:#1a73e8;color:#fff}
html.dark .add-title{color:#e8eaed}
html.dark .add-hint{color:#86868b}
html.dark .ai-state{background:#28292c;border-color:rgba(232,234,237,.12)}
html.dark .ai-state.busy{color:#8ab4f8}
html.dark .ai-state.taken{color:#bdc1c6}
html.dark .ai-state.stopped{color:#f28b82}
html.dark .ai-state.completed{color:#81c995}
html.dark .notice{color:#fbd38d;background:rgba(146,64,14,.25);border-color:rgba(251,211,141,.28)}
html.dark .badge.state.needs{background:#FDD663;border-color:#FDD663;color:#3B2A00}
html.dark .badge.state.agent{background:rgba(138,180,248,.92);border-color:rgba(32,33,36,.6);color:#202124}
"#;

const LOCK_SVG: &str = r#"<svg width="9" height="9" viewBox="0 0 10 10" fill="none" aria-hidden="true"><rect x="2" y="4.4" width="6" height="4.6" rx="1.2" stroke="currentColor" stroke-width="1.1"/><path d="M3.4 4.4V3.2a1.6 1.6 0 0 1 3.2 0v1.2" stroke="currentColor" stroke-width="1.1" stroke-linecap="round"/></svg>"#;
const ARROW_SVG: &str = r#"<svg width="12" height="12" viewBox="0 0 12 12" fill="none" aria-hidden="true"><path d="M2.6 6h6.6M6.4 3.2 9.2 6l-2.8 2.8" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>"#;
const PLUS_SVG: &str = r#"<svg width="20" height="20" viewBox="0 0 20 20" fill="none" aria-hidden="true"><path d="M10 4.4v11.2M4.4 10h11.2" stroke="currentColor" stroke-width="1.8" stroke-linecap="round"/></svg>"#;
const CLOSE_SVG: &str = r#"<svg width="12" height="12" viewBox="0 0 12 12" fill="none" aria-hidden="true"><path d="M2.6 2.6l6.8 6.8M9.4 2.6l-6.8 6.8" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/></svg>"#;

pub fn render(spaces: &[OverviewSpace]) -> String {
    render_with(spaces, "", "")
}

/// Like `render`; `_ai_status` is kept for call compatibility (0.7.32: no header chip).
pub fn render_with_status(spaces: &[OverviewSpace], ai_status: &str) -> String {
    render_with(spaces, ai_status, "")
}

/// Full render: optional one-line notice (e.g. why a close was refused). 0.7.32: the header
/// no longer shows a global AI status chip — each Space card carries its own state badge
/// (`state`: "" | "needs_user" | "agent"); `_ai_status` is kept for call compatibility.
pub fn render_with(spaces: &[OverviewSpace], _ai_status: &str, notice: &str) -> String {
    let status_html = String::new();
    let notice_html = if notice.trim().is_empty() {
        String::new()
    } else {
        format!(r#"<div class="notice" role="status">{}</div>"#, esc(notice.trim()))
    };
    let can_close = spaces.len() > 1;
    let total_tabs: usize = spaces.iter().map(|s| s.tabs).sum();
    let mut cards = String::new();
    for (i, s) in spaces.iter().enumerate() {
        let accent = format!("#{:06x}", s.color & 0x00ff_ffff);
        let name = esc(&s.name);
        let empty = s.tabs == 0;
        let title_raw = s.title.trim();
        let title = if empty || title_raw.is_empty() {
            "空空间".to_string()
        } else {
            esc(title_raw)
        };
        let host_raw = host_label(&s.url);
        let host = if host_raw.is_empty() {
            "尚未打开页面".to_string()
        } else {
            esc(&host_raw)
        };
        let count_label = format!("{} 个标签", s.tabs);
        let preview_body = if empty {
            String::from(
                r#"<div class="empty-body"><span class="empty-title">空空间</span><span class="empty-hint">还没有打开任何页面</span></div>"#,
            )
        } else {
            format!(
                r#"<div class="mock-body"><div class="page-title">{title}</div><div class="skeleton"><i></i><i></i><i></i></div></div>"#
            )
        };
        let current_badge = if s.active {
            r#"<span class="badge current">当前</span>"#
        } else {
            ""
        };
        // Per-Space AI state badge (0.7.32): needs_user → 需要你处理, agent → Agent 正在控制;
        // otherwise the ownership badge (AI 留下 / AI 任务).
        let state_badge = match s.state.as_str() {
            "needs_user" => r#"<span class="badge owner state needs" title="Agent 把这一步交给你处理">需要你处理</span>"#,
            "agent" => r#"<span class="badge owner state agent" title="Agent 正在这个空间里操作">Agent 正在控制</span>"#,
            _ => "",
        };
        let owner_badge = if !state_badge.is_empty() {
            state_badge
        } else {
            match s.ownership.as_str() {
                "agentDelegatedToUser" => r#"<span class="badge owner" title="AI 任务结束后留给你的空间">AI 留下</span>"#,
                "agent" => r#"<span class="badge owner" title="AI 正在使用的任务空间">AI 任务</span>"#,
                _ => "",
            }
        };
        let owner_cls = if !owner_badge.is_empty() { " has-owner" } else { "" };
        let close_link = if can_close {
            format!(
                r#"<a class="x" href="rmb-overview://close/{slot}" title="彻底关闭这个空间（会关闭它里面的所有标签）" aria-label="关闭空间 {name}" draggable="false">{close}</a>"#,
                slot = s.index, name = name, close = CLOSE_SVG,
            )
        } else {
            String::new()
        };
        cards.push_str(&format!(
            r#"<div class="card{empty_cls}{active_cls}" style="--accent:{accent};--i:{i}"><a class="hit" href="rmb-overview://space/{slot}" aria-label="切换到空间 {name}" draggable="false"></a>{close_link}<div class="preview"><div class="mock{empty_cls}{owner_cls}"><div class="mock-bar"><span class="dots"><i></i><i></i><i></i></span><span class="url">{lock}{host}</span></div>{preview_body}{owner_badge}{current_badge}</div></div><div class="meta"><span class="dot"></span><span class="name">{name}</span><span class="count">{count_label}</span><span class="go">{arrow}</span></div></div>"#,
            empty_cls = if empty { " empty" } else { "" },
            owner_cls = owner_cls,
            active_cls = if s.active { " active" } else { "" },
            i = i,
            slot = s.index,
            accent = accent,
            name = name,
            close_link = close_link,
            lock = LOCK_SVG,
            host = host,
            preview_body = preview_body,
            owner_badge = owner_badge,
            current_badge = current_badge,
            count_label = count_label,
            arrow = ARROW_SVG,
        ));
    }
    let add_index = spaces.len();
    cards.push_str(&format!(
        r#"<a class="card add" href="rmb-overview://new" style="--i:{add_index}" aria-label="新建空间" draggable="false"><div class="add-inner"><span class="add-ico">{plus}</span><span class="add-title">新建空间</span><span class="add-hint">Ctrl + Shift + N</span></div></a>"#,
        add_index = add_index,
        plus = PLUS_SVG,
    ));

    let dark = crate::ui_theme::is_dark();
    let html_class = if dark { " class=\"dark\"" } else { "" };
    let scheme = if dark { "dark" } else { "light" };
    let dark_style = if dark { DARK_STYLE } else { "" };
    format!(
        r#"<!doctype html><html lang="zh-CN"{html_class}><head><meta charset="utf-8"><meta name="color-scheme" content="{scheme}"><title>空间总览</title><style>{style}{dark_style}</style></head><body><main class="page"><header class="top"><div><h1>我的空间</h1><p class="sub">{n} 个空间 · 共 {total} 个标签</p></div><div class="esc">{status_html}<kbd>Esc</kbd><span>返回当前页面</span></div></header>{notice_html}<section class="grid">{cards}</section></main></body></html>"#,
        style = STYLE,
        dark_style = dark_style,
        html_class = html_class,
        scheme = scheme,
        n = spaces.len(),
        total = total_tabs,
        notice_html = notice_html,
        cards = cards,
        status_html = status_html,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<OverviewSpace> {
        vec![
            OverviewSpace {
                index: 0,
                name: "工作 <daily>".into(),
                color: 0xFF_1A73E8,
                ownership: "user".into(),
                state: String::new(),
                tabs: 2,
                title: "Search - Microsoft Bing".into(),
                url: "https://www.bing.com/search?q=1".into(),
                active: true,
            },
            OverviewSpace {
                index: 1,
                name: "空闲".into(),
                color: 0xFF_188038,
                ownership: "user".into(),
                state: String::new(),
                tabs: 0,
                title: "空空间".into(),
                url: "about:blank".into(),
                active: false,
            },
        ]
    }

    #[test]
    fn renders_cards_and_escapes() {
        let html = render(&sample());
        assert!(html.contains("href=\"rmb-overview://space/0\""));
        assert!(html.contains("href=\"rmb-overview://space/1\""));
        assert!(html.contains("href=\"rmb-overview://close/0\""));
        assert!(html.contains("href=\"rmb-overview://close/1\""));
        assert!(!render(&sample()[..1]).contains("rmb-overview://close/"));
        assert!(html.contains("href=\"rmb-overview://new\""));
        assert!(html.contains("工作 &lt;daily&gt;"));
        assert!(html.contains("bing.com"));
        assert!(html.contains("2 个空间 · 共 2 个标签"));
        assert!(html.contains("2 个标签"));
        assert!(html.contains("空空间"));
        assert!(html.contains("当前"));
        assert!(!html.contains("class=\"badge\">1 个标签"));
    }

    #[test]
    fn notice_is_rendered_only_when_set() {
        assert!(!render(&sample()).contains("class=\"notice\""));
        let html = render_with(&sample(), "", "AI 正在操作，先终止任务");
        assert!(html.contains(r#"<div class="notice" role="status">AI 正在操作，先终止任务</div>"#));
        assert!(render_with(&sample(), "", "<b>x</b>").contains("&lt;b&gt;x&lt;/b&gt;"));
    }

    #[test]
    fn no_global_header_chip_any_more() {
        for status in ["", "busy", "taken", "stopped", "completed", "bogus"] {
            let html = render_with_status(&sample(), status);
            assert!(!html.contains("class=\"ai-state"), "header chip leaked for {status}");
        }
        assert!(!render(&sample()).contains("class=\"ai-state"));
    }

    #[test]
    fn per_space_state_badges() {
        let mut spaces = sample();
        spaces[0].state = "needs_user".into();
        spaces[1].state = "agent".into();
        let html = render(&spaces);
        assert!(html.contains("badge owner state needs"));
        assert!(html.contains("需要你处理"));
        assert!(html.contains("badge owner state agent"));
        assert!(html.contains("Agent 正在控制"));
        assert!(!html.contains("class=\"ai-state"));
        let mut delegated = sample();
        delegated[0].ownership = "agentDelegatedToUser".into();
        assert!(render(&delegated).contains("AI 留下"));
    }

    #[test]
    fn host_label_strips_scheme_and_www() {
        assert_eq!(host_label("https://www.example.com/a/b"), "example.com");
        assert_eq!(host_label("about:blank"), "");
        assert_eq!(host_label(""), "");
        assert_eq!(host_label("file:///D:/x.html"), "");
    }
}
