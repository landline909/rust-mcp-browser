# rmb-shell (P1–P5)

A minimal native browser window built on **Chromium Embedded Framework (CEF 158)** with a Rust host, written as the self-hosted shell for `rust-mcp-browser`.

Quick start (RMB 纯原浏览器 · 无广告、无套路、纯本地): install `RMB-Browser-Setup-<version>.exe` → fully restart WorkBuddy → 「连接器 → 自定义连接器」→ press 「信任」 (Trust) next to `rmb-browser` → ask the AI to "把其他浏览器的收藏和账号密码全部导进 RMB 浏览器". Everything (bookmarks, Spaces, history, encrypted password vault) stays on this machine.

What it does today:

- Opens a native top-level window (CEF Views, 1280x800) with a browser toolbar: Back / Forward / Reload buttons and an address bar.
- Address bar: type a URL (or search terms) and press Enter; `https://` is added automatically for public hosts (`example.org` → `https://example.org/`), while LAN / local addresses (bare IPv4 like `192.168.1.2`, IPv6 literals, `localhost`, single-label hosts like `oec`, and `.local/.lan/.internal/.intranet/.corp/.home/.localhost/.localdomain` suffixes) get plain `http://`; plain words fall back to a Bing search. Esc restores the current page URL. The bar follows navigation automatically (including CDP-driven navigation).
- Local certificates: many routers / NAS boxes redirect their plain-http page to https with a self-signed certificate (e.g. `http://192.168.1.2/` → 307 → `https://192.168.1.2/`). `RmbRequestHandler::on_certificate_error` accepts certificate errors for local hosts (logs `[rmb-cert] allow local self-signed cert …`) so such devices open normally instead of dead-ending on Chromium's "Your connection is not private" page; certificate errors on public domains are still rejected with the default error page.
- Theme: on startup `RmbApp::on_before_command_line_processing` appends `--force-light-mode` to Chromium's command line unless already present, so CEF's native theme (menus, text fields, scrollbars, error pages, views backgrounds) always uses the light palette even when Windows' app theme is dark. The hand-painted toolbar/tab colours above are light-only, so this keeps the whole chrome consistent.
- Startup update check: ~2.5 s after the window appears a background thread fetches the update manifest with WinINet (follows the system proxy). Default manifest URLs: `http://10.126.126.2/update.json` (OEC home hub), `https://raw.githubusercontent.com/landline909/rust-mcp-browser/main/update.json`, `https://cdn.jsdelivr.net/gh/landline909/rust-mcp-browser@main/update.json`; `RMB_UPDATE_URL` overrides them with a `;`-separated list (empty string disables the check). Manifest JSON: `{"version":"0.2.0","url":"http://…/RMB-Browser-Setup-0.2.0.exe","file":"optional local installer path","notes":"what's new"}`. If `version` is newer than `APP_VERSION` (Cargo package version) a native `MessageBoxW` prompt shows the version/notes and asks whether to download the installer. On 是: a reachable `file` is copied to `%TEMP%` and launched; else if `url` ends in `.exe` it is streamed to `%TEMP%` in the background (with a small "正在后台下载…" notice) and launched via `ShellExecuteW` when finished (failure shows an error box with the URL); else `url` is opened in a new tab; else a box tells where to find the installer manually. Each (version) is prompted at most once per 24 h (`<user-data-dir>/update-state.json`). Logs with `RMB_DEBUG_UI=1`: `[rmb-update] found/prompt/downloading/downloaded/launch installer …`. Unit tests cover manifest parsing and version ordering (`shell/src/update.rs`).
- Top bar (single row, no separate Space bar): the tab strip itself starts with two compact chips — a coloured `● ▾` **Space icon** (44x24, colour = Space accent) and a `▾ / ▴ / ✕` **mode button** (28x24). The Space icon opens the Space menu (same actions as before; names/colours in `<user-data-dir>/spaces.json`); the hover/pressed background of both chips is tracked natively.
- Mode button (three states, cycling on click): `▾` normal mode → click opens the **History & Search panel** `▴` → click again closes the panel, switches the active Space to **Incognito** `✕` (violet chip, white glyph, address-bar placeholder explains incognito) → click again leaves incognito and returns to `▾`. Incognito tabs run in an in-memory CEF `RequestContext` (`cache_path: ""`, session cookies not persisted) so cookies/cache are discarded when leaving incognito, and they are never written to history or the recently-closed list. Ctrl+Shift+A toggles the same panel.
- History & Search panel: frameless always-on-top popup anchored under the mode button (440x580) with a search field (`搜索标签页、历史记录，或输入网址 / 关键词后回车`), then groups: **打开的标签页** (current Space first, then other Spaces; click to activate, `×` closes the tab), **最近关闭的标签页** (click to reopen), **历史记录** (60 most recent). Typing filters by title/URL; Enter opens the first match, or navigates the active tab to the input (URL or Bing search); Esc or clicking outside closes the panel. History lives in `<user-data-dir>/history.json` (`history`: up to 800 visits `{url,title,time}`, `closed`: up to 30 recently-closed tabs); incognito tabs are excluded.
- Space bar details (ego-style): only the **active** Space is shown at the top-left as a coloured `● Name ▾` menu button (plus a `+` shortcut button). Clicking it opens a native menu listing every Space (the current one ticked, with its tab count), `＋ 新建空间…` (name + 6 accent colours), `✎ 重命名当前空间…`, `🎨 空间颜色 ▸` (blue / green / orange / purple / red / teal) and `🗑 删除当前空间` (closing its browsers; hidden while only one Space exists). Names and colours persist in `<user-data-dir>/spaces.json`; the rename/create dialog is a small native window centred on screen. Each Space is an isolated workspace with its own tabs and its own CEF `RequestContext` (a separate Chromium profile stored in `<user-data-dir>/space-<id>`: cookies, localStorage, IndexedDB and cache are not shared between Spaces and survive restarts). `+` (or Ctrl+Shift+N) creates a new Space with the next default name/colour, Ctrl+1..9 jumps to the n-th Space; switching to an empty Space gives it a fresh blank tab, and closing a Space's last tab hops to another Space that still has pages (the window only closes when every Space is tab-less).
- Tab bar above the toolbar: `+` opens a new tab, clicking a tab title switches to it, `×` closes it (closing the active tab activates its neighbour; closing the last tab closes the window and exits). Tab titles follow the page title and are truncated to 22 cells.
- Keyboard shortcuts on the main window: Ctrl+T (new tab), Ctrl+W (close tab), Ctrl+Tab / Ctrl+Shift+Tab (next / previous tab), Ctrl+L (focus address bar), Ctrl+R (reload), Ctrl+D (bookmark the current page).
- Bookmarks: the toolbar star (☆/★, or Ctrl+D) toggles a local bookmark for the active tab (it never touches Edge-synced entries). Bookmarks live in `<user-data-dir>/bookmarks.json` and are shared by all Spaces. The bookmarks bar appears below the toolbar while there is at least one bookmark or folder: local bookmarks are removable chips (click the title to open it in the active tab, `×` to remove); **top-level folders** (Edge folders plus folders the user created, even empty ones) appear first as dropdown chips (e.g. `▾ 360收藏夹`, `▾ 观客来`) whose native menu is anchored to the chip's left edge: on top `＋ 在此文件夹新建书签…` / `＋ 新建子文件夹…` / `✎ 管理收藏夹…`, then the folder's direct bookmarks followed by its subfolders as cascading submenus (3 levels in practice); clicking any bookmark opens it in the active tab. On startup — and whenever the `⟳ 同步收藏夹` chip at the end of the bar is pressed — the shell reads `%LOCALAPPDATA%\Microsoft\Edge\User Data\Default\Bookmarks` (`bookmark_bar`, `other`, `synced`), flattens the tree into entries carrying `folder: "顶层/子级"` (bar-level items get `folder: ""`), dedupes by folder + URL, keeps only `http/https/ftp/file` URLs, and refreshes the untouched synced entries from Edge's current contents while keeping local bookmarks and user-modified entries (`edited: true`). Deletions of synced entries and user-created folders are persisted in `<user-data-dir>/bookmarks-meta.json` (tombstones + folder list) so the next sync neither resurrects deleted items nor drops edits. **Bookmark manager (360-style)**: the `✎ 管理收藏夹` chip (or the folder-menu entries) opens a centred native window — a searchable, scrollable tree of folders (indented, with bookmark counts) followed by bookmarks (title · folder · URL); the form below edits the selected item or creates a new one: new bookmark, new folder (nested), rename bookmark or folder (subfolders follow), change URL, move to another folder (edit the 文件夹 field; empty = bar root), delete bookmark or folder (with its bookmarks). `保存` or Enter in a field applies the change. Hover / pressed feedback on toolbar buttons and chips is done by a 40 ms cursor poller (`RmbHoverTask`) that repaints the wrapper panel and its child button (`#DDE1E6` hover / `#CBD0D6` pressed for neutral, `#D7E3FB` / `#C2D5F7` for blue chips). With `RMB_DEBUG_UI=1`, `POST 127.0.0.1:9223/control/dev/menu?index=N` triggers the N-th folder dropdown programmatically.
- Password vault: the toolbar key button opens an "RMB Vault" window (filter by site/username, click a row to load it into the form, `Fill` injects it into the active tab, `Del` deletes a row, `Save` adds or updates an entry). Credentials are encrypted as one AES-256-GCM payload in `<user-data-dir>/vault.json`; the random 256-bit vault key is wrapped with Windows DPAPI (CurrentUser) in `<user-data-dir>/vault.key`, so it unlocks silently for the same Windows user on the same machine (non-Windows builds store the key file as-is).
- Autofill: when a http/https page finishes loading in the main frame, the vault looks up a credential by host (exact host first, then parent/child domain) and injects a script that fills the username and password inputs and fires `input`/`change` events (it never overwrites a password the user already typed). The vault window's `Fill` button injects the selected row into the active tab on demand.
- `target=_blank` / `window.open` popups open as new tabs in the tab bar; DevTools popups still get their own window.
- New tabs/popups open in the active Space and inherit its isolation; the address bar, back/forward and reload act on the active tab of the active Space.
- Updates the window title from the page title.
- Downloads: a CEF `DownloadHandler` (`can_download` allows every download, `on_before_download` picks the target file) saves files into `RMB_DOWNLOAD_DIR` when set, otherwise `%USERPROFILE%\Downloads` (falls back to `$HOME/Downloads` / `%TEMP%\rmb-downloads`). File names are sanitised (control chars and `<>:"/\|?*` stripped, trailing dots/spaces trimmed) and Windows paths are normalised to `\` because Chromium refuses forward-slash paths. Progress is logged only with `RMB_DEBUG_UI=1` (`[rmb-download] updated …`).
- External tab close: closing a tab from outside the UI thread (CDP `Target.closeTarget` / `Page.close` / `window.close()` on a popup) is handled by scheduling an `RmbExternalCloseTask` on the UI thread, which removes the tab from its Space and destroys the CEF browser so no blank tab is left behind. `do_close` always returns 1 so the UI itself stays in control of removal.
- User takeover pill: while the MCP server drives this window, a native Win32 child window pill drawn with GDI (`src/pill.rs`, layered/owner-drawn child of the main window — an earlier CEF `add_overlay_view` pill swallowed mouse input meant for the address bar) shows `AI 正在控制浏览器  [接手]` at the bottom-right. Clicking `接手` flips the shell into manual-control state; the pill then reads `你已接手 · AI 已暂停  [交还 AI]` and stays until the user clicks `交还 AI`. The pill auto-hides 10s after the last AI activity. Under the hood the shell exposes a loopback HTTP control endpoint (`127.0.0.1:9223`, `RMB_CONTROL_PORT` overrides, `0` disables): `GET /control/state` -> `{busy,takenOver,tool}`, `POST /control/activity?tool=<name>` (starts/refreshes the 10s AI lease), `POST /control/takeover`, `POST /control/resume`. The MCP server calls `/control/activity` before every tool call and gets `takenOver` back, refusing its own calls while the user holds control.
- Accepts `--url=...`, `RMB_REMOTE_DEBUG_PORT` (default `9222`), `RMB_USER_DATA_DIR` (default `<exe dir>/rmb-shell-data`), `RMB_DOWNLOAD_DIR` (download folder) and `RMB_DEBUG_KEYS=1` (log address-bar key events).
- Exposes a standard Chrome DevTools (CDP) endpoint on `http://127.0.0.1:9222` (`/json/version`, `/json/list`, browser/page WebSockets).

## Usage

```sh
rmb-shell.exe --url=https://example.com/
# in another terminal:
curl http://127.0.0.1:9222/json/version
```

The MCP server can attach to it with `RMB_CDP_PORT=9222` (or a full `RMB_CDP_WS=ws://...` URL) instead of launching its own browser. Attach mode uses the raw CDP client in `src/cdp.rs` and drives CEF tabs end to end (navigate / snapshot / click / fill / eval / screenshot / tabs); the whole `tests/smoke.py` suite passes against `rmb-shell`. The MCP server never closes a browser it did not launch.

## Build (Windows)

CEF's Rust bindings need the C++ `libcef_dll_wrapper` (CMake + MSVC ABI). Requirements:

- Rust (stable), a compiler/linker for `x86_64-pc-windows-msvc` (Visual Studio Build Tools, or `cargo-xwin` with LLVM tools);
- CMake + Ninja (or Visual Studio generator);
- CEF binary distribution 158.0.7 (downloaded automatically by `cef-dll-sys`'s build script).

```sh
cd shell
cargo build --release
```

On success, `cef-dll-sys` leaves the CEF runtime in
`target/<triple>/release/build/cef-dll-sys-*/out/cef_windows_x86_64/`.
Copy the runtime files next to `rmb-shell.exe`:

```
libcef.dll  chrome_elf.dll  *.pak  icudtl.dat  v8_context_snapshot.bin
locales/  vk_swiftshader.dll  vk_swiftshader_icd.json  vulkan-1.dll
d3dcompiler_47.dll  dxcompiler.dll
```

Then run `rmb-shell.exe`.

> Note: the sandbox is disabled (`no_sandbox: 1`) so the shell can launch without `bootstrap.exe`; run it as a normal desktop app.

## No console window (GUI subsystem)

`src/main.rs` starts with `#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]`, so both `rmb-shell.exe` **and every CEF child process** (renderer / GPU / utility) are GUI-subsystem binaries: there is no console to allocate at all, so launching the shell never flashes or keeps a black console window full of Chromium logs. Diagnostics go to two places instead:

- `rmb_log!` writes to stderr when a parent attached one (ignored silently when there is none);
- CEF's own log goes to `<user-data-dir>/cef.log` with `log_severity = ERROR` only.

## Application icon

`icon/make_icon.py` hand-draws the icon (blue→violet gradient squircle — normal + incognito — with a white **R** and an incognito ring dot) and writes multi-size `icon/rmb.ico` (16/20/24/32/40/48/64/128/256) plus PNG previews. `rmb.rc` binds it as resource id 1 together with a `VERSIONINFO` block; `build.rs` compiles `rmb.rc` with GNU `windres` (`-O coff`) and links the object via `cargo:rustc-link-arg-bins`. At runtime `apply_exe_icon()` (in `main.rs`, `init_control_ui`) sends `WM_SETICON` for `ICON_SMALL`/`ICON_BIG` to the main window so the caption bar and Alt+Tab use the same icon as the taskbar/Explorer. Set `RMB_WINDRES` to override the windres path; if windres is missing the build still succeeds (warning only, no icon).

## Installer (NSIS, per-user, no admin)

`installer/rmb-browser.nsi` + `wizard-banner.bmp` / `wizard-header.bmp` build a self-contained setup exe:

```sh
# 1) stage the runtime (release build output): rmb-shell.exe + CEF dlls/paks/locales + README.txt
# 2) build the installer (NSIS 3.x, Unicode input)
makensis.exe -INPUTCHARSET UTF8 /DPAYLOAD_DIR=<payload dir> /DOUT_FILE=<out setup.exe> installer/rmb-browser.nsi
```

It installs per-user to `%LOCALAPPDATA%\Programs\RMB Browser` (writable, so the browser profile `<install dir>\rmb-shell-data` works without elevation), creates Desktop + Start Menu shortcuts (`--url=https://www.bing.com/ --disable-gpu`), writes a per-user uninstall entry (`Settings > Apps` → RMB Browser) and ships `Uninstall.exe`. Before copying files the installer runs `taskkill /F /IM rmb-shell.exe /T` (via `nsExec`) so an in-place upgrade over a running copy succeeds; the profile directory `rmb-shell-data` is not touched by the installer, so bookmarks / spaces / history survive upgrades. Current version: `0.2.0` (`RMB-Browser-Setup-0.2.0.exe`, see `installer/build-installer.sh`). The installer is published to the OEC share under `AI工具推荐/` and also served by the OEC portal (`http://10.126.126.2/RMB-Browser-Setup-0.2.0.exe`) for the in-app auto-update.
