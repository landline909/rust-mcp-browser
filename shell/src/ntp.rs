//! Built-in local New Tab Page (`rmb://newtab/`).
//!
//! The real page is a generated static HTML file in `<profile>/newtab.html` (no network, no
//! remote assets) so it renders offline; tabs keep `rmb://newtab/` as their canonical URL.

use base64::engine::general_purpose::STANDARD as B64;
use base64::Engine as _;
use std::path::{Path, PathBuf};

pub const NEWTAB_URL: &str = "rmb://newtab/";
const LOGO_PNG: &[u8] = include_bytes!("../icon/rmb-256.png");

const GLOBE_SVG: &str = r#"data:image/svg+xml;utf8,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='%235F6368' stroke-width='1.6'%3E%3Ccircle cx='12' cy='12' r='9'/%3E%3Cpath d='M3 12h18M12 3c2.8 2.6 4.2 5.6 4.2 9S14.8 18.4 12 21M12 3C9.2 5.6 7.8 8.6 7.8 12S9.2 18.4 12 21'/%3E%3C/svg%3E"#;
/// Same globe with the dark-theme stroke (`#9AA0A6`) for the fallback tile icon.
const GLOBE_SVG_DARK: &str = r#"data:image/svg+xml;utf8,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 24 24' fill='none' stroke='%239AA0A6' stroke-width='1.6'%3E%3Ccircle cx='12' cy='12' r='9'/%3E%3Cpath d='M3 12h18M12 3c2.8 2.6 4.2 5.6 4.2 9S14.8 18.4 12 21M12 3C9.2 5.6 7.8 8.6 7.8 12S9.2 18.4 12 21'/%3E%3C/svg%3E"#;

/// Dark palette overrides, appended after the light CSS. `html.dark` comes from
/// `ui_theme::is_dark()` at generation time (no `prefers-color-scheme`: the setting wins).
const DARK_CSS: &str = r"
html.dark body{background:#202124;color:#e8eaed}
html.dark .brand .name{color:#e8eaed}
html.dark .brand .sub{color:#9aa0a6}
html.dark form{background:#303134}
html.dark form:focus-within{background:#303134;box-shadow:0 0 0 2px #8ab4f8,0 1px 6px rgba(0,0,0,.5)}
html.dark form svg.lead{color:#9aa0a6}
html.dark input#q{color:#e8eaed}
html.dark input#q::placeholder{color:#9aa0a6}
html.dark .sec-title{color:#9aa0a6}
html.dark .card{color:#e8eaed}
html.dark .card:hover{background:#3c4043}
html.dark .tile{background:#28292c}
html.dark .letter{color:#9aa0a6}
html.dark .ct{color:#e8eaed}
html.dark .ch{color:#9aa0a6}
html.dark .hint{color:#9aa0a6;background:#28292c;border-color:#5f6368}
html.dark .foot{color:#80868b}
";

pub fn is_newtab_url(url: &str) -> bool {
    let s = url.trim();
    s == NEWTAB_URL || s == "rmb://newtab"
}

pub fn html_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("newtab.html")
}

/// Incognito variant of the new-tab page: same layout, but no bookmark-derived shortcut
/// cards (personal data must not show up in a private window).
pub fn private_html_path(profile_dir: &Path) -> PathBuf {
    profile_dir.join("newtab-private.html")
}

fn encode_path_part(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn file_url_base_for(path: &Path) -> String {
    let norm = path.to_string_lossy().replace('\\', "/");
    let norm = norm.trim_start_matches('/').to_string();
    format!("file:///{}", encode_path_part(&norm))
}

/// True when `url` points at the generated new-tab HTML of this profile (normal or private).
pub fn is_ntp_file_url(profile_dir: &Path, url: &str) -> bool {
    let u = url.trim();
    let u = u.split(['?', '#']).next().unwrap_or(u);
    let normal = file_url_base_for(&html_path(profile_dir));
    let private = file_url_base_for(&private_html_path(profile_dir));
    u.eq_ignore_ascii_case(&normal) || u.eq_ignore_ascii_case(&private)
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn js_str(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '"' => out.push_str("\\\""),
            '\n' | '\r' => {}
            '<' => out.push_str("\\u003c"),
            _ => out.push(c),
        }
    }
    out
}

/// "常用站点" cards: the sites the user opened most recently (browsing history, newest first,
/// grouped by host) first, then bookmarks (root level first) to fill any remaining slots.
/// Regenerated on every new tab, so a site you just visited shows up on the next new tab.
fn shortcut_cards(profile_dir: &Path) -> (String, usize) {
    const MAX_CARDS: usize = 8;
    let mut sites: Vec<(String, String)> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();

    // 1) Recently opened sites from history (live store, falling back to the saved file).
    let history: Vec<crate::history::Visit> = crate::HIST_STORE.with(|cell| {
        let st = cell.borrow();
        if st.history.is_empty() {
            crate::history::load(profile_dir).history
        } else {
            st.history.clone()
        }
    });
    for v in &history {
        let url = v.url.trim();
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            continue;
        }
        let key = crate::favicon::host_key(url);
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        let title = if v.title.trim().is_empty() {
            crate::title_from_url(url)
        } else {
            v.title.trim().to_string()
        };
        sites.push((title, url.to_string()));
        if sites.len() >= MAX_CARDS {
            break;
        }
    }

    // 2) Bookmarks fill the remaining slots (root-level bookmarks first, then folders).
    if sites.len() < MAX_CARDS {
        let bookmarks: Vec<(String, String)> = crate::UI.with(|cell| {
            cell.borrow()
                .as_ref()
                .map(|ui| {
                    let mut bar: Vec<(String, String)> = Vec::new();
                    let mut other: Vec<(String, String)> = Vec::new();
                    for bm in &ui.bookmarks {
                        let url = bm.url.trim();
                        if !(url.starts_with("http://") || url.starts_with("https://")) {
                            continue;
                        }
                        let title = if bm.title.trim().is_empty() {
                            crate::title_from_url(url)
                        } else {
                            bm.title.trim().to_string()
                        };
                        let is_root = bm.folder.as_deref().map_or(true, |f| f.is_empty());
                        if is_root {
                            bar.push((title, url.to_string()));
                        } else {
                            other.push((title, url.to_string()));
                        }
                    }
                    bar.extend(other);
                    bar
                })
                .unwrap_or_default()
        });
        for (title, url) in bookmarks {
            if sites.len() >= MAX_CARDS {
                break;
            }
            let key = crate::favicon::host_key(&url);
            if key.is_empty() || !seen.insert(key) {
                continue;
            }
            sites.push((title, url));
        }
    }

    let mut cards = String::new();
    let bookmarks = sites;
    for (title, url) in &bookmarks {
        let bytes = crate::favicon::bytes_for_url(profile_dir, url);
        if bytes.is_none() {
            crate::favicon::ensure_for_url(url);
        }
        let globe = if crate::ui_theme::is_dark() {
            GLOBE_SVG_DARK
        } else {
            GLOBE_SVG
        };
        let icon = match bytes {
            Some(png) => format!("data:image/png;base64,{}", B64.encode(&png)),
            None => globe.to_string(),
        };
        let host = crate::favicon::host_key(url);
        let initial: String = title.chars().take(1).collect();
        let tile_inner = if icon == globe {
            format!("<img class=\"fav\" src=\"{}\" alt=\"\">", icon)
        } else {
            format!(
                "<img class=\"fav\" src=\"{}\" alt=\"\" onerror=\"this.style.display='none';this.nextElementSibling.style.display='inline'\"><span class=\"letter\" style=\"display:none\">{}</span>",
                icon,
                esc(&initial)
            )
        };
        cards.push_str(&format!(
            "<a class=\"card\" href=\"{}\" title=\"{}\"><span class=\"tile\">{}</span><span class=\"meta\"><span class=\"ct\">{}</span><span class=\"ch\">{}</span></span></a>",
            esc(url),
            esc(url),
            tile_inner,
            esc(&crate::truncate_label(title, 24)),
            esc(&host)
        ));
    }
    let n = bookmarks.len();
    (cards, n)
}

/// Regenerate `<profile>/newtab.html` from current settings + bookmarks; returns its file URL.
pub fn prepare(profile_dir: &Path) -> Option<String> {
    prepare_variant(profile_dir, false)
}

/// Incognito new-tab page: no bookmark-derived shortcut cards (see `private_html_path`).
pub fn prepare_private(profile_dir: &Path) -> Option<String> {
    prepare_variant(profile_dir, true)
}

fn prepare_variant(profile_dir: &Path, private: bool) -> Option<String> {
    let st = crate::settings_now();
    let (engine_name, search_prefix) = crate::settings::engine_by_key(&st.search_engine)
        .map(|(_, name, prefix)| (name.to_string(), prefix.to_string()))
        .unwrap_or_else(|| ("Bing".to_string(), "https://www.bing.com/search?q=".to_string()));
    let (cards, n) = if private {
        (String::new(), 0)
    } else {
        shortcut_cards(profile_dir)
    };
    let cards_block = if private {
        "<section class=\"shortcuts\"><div class=\"hint\">无痕浏览中：不显示你的书签与常用站点。</div></section>"
            .to_string()
    } else if n > 0 {
        format!(
            "<section class=\"shortcuts\"><div class=\"sec-title\">常用站点</div><div class=\"grid\">{cards}</div></section>"
        )
    } else {
        "<section class=\"shortcuts\"><div class=\"hint\">最近打开的网站和收藏的书签会显示在这里。</div></section>"
            .to_string()
    };
    let logo = B64.encode(LOGO_PNG);
    let dark = crate::ui_theme::is_dark();
    let html_class = if dark { " class=\"dark\"" } else { "" };
    let scheme = if dark { "dark" } else { "light" };
    let dark_css = if dark { DARK_CSS } else { "" };
    let html = format!(
        r#"<!doctype html>
<html lang="zh-CN"{html_class}><head><meta charset="utf-8">
<meta name="color-scheme" content="{scheme}">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>新标签页</title>
<style>
*{{box-sizing:border-box}}
html,body{{height:100%;margin:0}}
body{{font-family:"Microsoft YaHei UI","Microsoft YaHei","Segoe UI",system-ui,sans-serif;background:#fff;color:#1f1f1f;display:flex;flex-direction:column;align-items:center;justify-content:center;min-height:100vh;padding:24px 28px 40px;gap:0}}
.brand{{display:flex;flex-direction:column;align-items:center;gap:10px;margin-bottom:24px;user-select:none}}
.brand img{{width:64px;height:64px;border-radius:14px}}
.brand .name{{font-size:22px;font-weight:600;letter-spacing:.5px;color:#1f1f1f}}
.brand .sub{{font-size:13px;color:#80868b}}
.searchwrap{{width:min(640px,100%);margin-bottom:24px}}
form{{display:flex;align-items:center;background:#f1f3f4;border:0;border-radius:24px;padding:0 10px 0 18px;height:48px;transition:background .15s,box-shadow .15s}}
form:focus-within{{background:#fff;box-shadow:0 0 0 2px #d2e3fc,0 1px 6px rgba(32,33,36,.12)}}
form svg.lead{{flex:none;width:20px;height:20px;color:#5f6368}}
input#q{{flex:1;border:0;outline:0;background:transparent;font-size:14px;line-height:1.4;font-family:inherit;padding:0 12px;min-width:0;color:#1f1f1f}}
input#q::placeholder{{color:#80868b}}
button.go{{flex:none;width:28px;height:28px;padding:0;border:0;border-radius:50%;background:#1a73e8;color:#fff;display:flex;align-items:center;justify-content:center;cursor:pointer;transition:background .15s}}
button.go:hover{{background:#1765cc}}
button.go svg{{width:16px;height:16px}}
.shortcuts{{width:min(640px,100%)}}
.sec-title{{font-size:13px;color:#5f6368;margin:0 4px 10px;display:flex;align-items:center;gap:6px}}
.grid{{display:grid;grid-template-columns:repeat(auto-fill,minmax(140px,1fr));gap:12px}}
.card{{display:flex;align-items:center;gap:12px;height:76px;padding:0 12px;border-radius:12px;text-decoration:none;color:#1f1f1f;min-width:0}}
.card:hover{{background:#f1f3f4}}
.tile{{flex:none;width:40px;height:40px;border-radius:10px;background:#f7f7f7;display:flex;align-items:center;justify-content:center;overflow:hidden}}
.fav{{width:20px;height:20px;object-fit:contain}}
.letter{{font-size:15px;font-weight:600;color:#5f6368}}
.meta{{display:flex;flex-direction:column;gap:2px;min-width:0;flex:1}}
.ct{{font-size:13px;color:#202124;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}}
.ch{{font-size:11px;color:#80868b;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}}
.hint{{font-size:13px;color:#80868b;background:#f7f7f7;border:1px dashed #dadce0;border-radius:12px;padding:16px;text-align:center}}
.foot{{margin-top:20px;font-size:11px;color:#9aa0a6}}
{dark_css}
@media (max-height:520px){{body{{justify-content:flex-start;padding-top:14px}}.brand{{margin-bottom:12px}}.brand img{{width:44px;height:44px}}.brand .name{{font-size:18px}}.searchwrap{{margin-bottom:16px}}form{{height:44px}}}}
</style></head>
<body>
<div class="brand">
  <img src="data:image/png;base64,{logo}" alt="RM浏览器">
  <div class="name">RM浏览器</div>
  <div class="sub">无广告 · 无捆绑推荐 · 默认本地</div>
</div>
<div class="searchwrap">
  <form id="sf" autocomplete="off">
    <svg class="lead" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><circle cx="11" cy="11" r="7"/><path d="M20 20l-3.5-3.5"/></svg>
    <input id="q" placeholder="搜索或输入网址" spellcheck="false" autofocus>
    <button type="submit" class="go" aria-label="搜索" title="搜索"><svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 12h13M12 5l7 7-7 7"/></svg></button>
  </form>
</div>
{cards_block}
<div class="foot">RM浏览器 · 本地新标签页</div>
<script>
(function(){{
  var PREFIX='{prefix}', ENGINE='{engine}';
  var q=document.getElementById('q');
  q.focus();
  function isLocal(hostPort){{
    var h=hostPort.split(':')[0].toLowerCase();
    if(h==='localhost'||/^\d+\.\d+\.\d+\.\d+$/.test(h)||h.indexOf('.')<0) return true;
    return /\.(local|lan|internal|intranet|corp|home)$/.test(h);
  }}
  function target(raw){{
    var s=(raw||'').trim();
    if(!s) return '';
    if(/^(https?|file|about|data):/i.test(s)) return s;
    var hasSpace=/\s/.test(s);
    var looksHost=!hasSpace&&(s.indexOf('.')>=0||s.indexOf('localhost')===0||(/^[^:]+:\d+/.test(s)));
    if(looksHost){{ return (isLocal(s.split('/')[0])?'http://':'https://')+s; }}
    return PREFIX+encodeURIComponent(s);
  }}
  document.getElementById('sf').addEventListener('submit',function(e){{
    e.preventDefault();
    var t=target(q.value);
    if(t) location.href=t;
  }});
  document.addEventListener('keydown',function(e){{
    if(e.key==='Escape'){{ if(document.activeElement===q){{ q.blur(); }} }}
    if((e.ctrlKey||e.metaKey)&&(e.key==='l'||e.key==='L')){{ /* let the shell accelerator handle Ctrl+L */ }}
  }},true);
  window.addEventListener('pageshow',function(){{ setTimeout(function(){{ if(!document.activeElement||document.activeElement===document.body) q.focus(); }},0); }});
}})();
</script>
</body></html>"#,
        logo = logo,
        cards_block = cards_block,
        html_class = html_class,
        scheme = scheme,
        dark_css = dark_css,
        prefix = js_str(&search_prefix),
        engine = js_str(&engine_name),
    );
    let path = if private {
        private_html_path(profile_dir)
    } else {
        html_path(profile_dir)
    };
    let _ = std::fs::create_dir_all(profile_dir);
    let tmp = path.with_extension("html.tmp");
    if std::fs::write(&tmp, html.as_bytes()).is_err() {
        return None;
    }
    if std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
        if std::fs::write(&path, html.as_bytes()).is_err() {
            return None;
        }
    }
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    Some(format!("{}?v={}", file_url_base_for(&path), ms))
}

/// Map a canonical / marker new-tab URL to the actual local file URL. An incognito Space
/// gets the private variant without bookmark-derived shortcut cards.
pub fn resolve_nav_url(url: &str) -> String {
    if !is_newtab_url(url) {
        return url.to_string();
    }
    let from_ui = crate::UI.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|u| (u.profile_dir.clone(), u.active_space_ref().map(|s| s.incognito).unwrap_or(false)))
    });
    let (dir, private) = match from_ui {
        Some((d, p)) => (Some(d), p),
        None => (crate::DATA_DIR.get().map(PathBuf::from), false),
    };
    let prepared = dir.and_then(|d| if private { prepare_private(&d) } else { prepare(&d) });
    match prepared {
        Some(u) => u,
        None => "about:blank".to_string(),
    }
}
