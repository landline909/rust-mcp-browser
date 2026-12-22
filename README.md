# rust-mcp-browser

用 Rust 写的本地浏览器 MCP 服务器：把 Edge / Chrome / Chromium 通过 CDP 变成一组标准 MCP 工具，任何 MCP 客户端（Claude Code、Codex、WorkBuddy 等）都能直接驱动它。

> 状态：**P0 驱动层已完成**；**P1 CEF 自研浏览器外壳 `rmb-shell`** 已能打开原生窗口、加载网页、带工具栏（后退/前进/刷新 + 地址栏）、多标签栏和隔离的 Space（独立标签组 + 独立 Cookie/存储/缓存），并暴露 CDP（端口 9222），MCP 可完整驱动它。**P2** 已落地书签（星标 + 书签栏）与加密密码库（独立管理窗口 + 登录页自动填充），扩展能力 CEF 暂不支持，留作后续。路线：P0 Rust MCP + CDP → P1 CEF 内核 + Rust 外壳（工具栏 ✓ / 多标签 ✓ / Space 隔离 ✓）→ P2 书签 ✓ / 密码库 ✓ / 扩展（待评估）。
>
> 仓库：<https://github.com/landline909/rust-mcp-browser>

## 工具

| 工具 | 作用 |
|---|---|
| `browser_open` | 打开 URL（复用当前标签或 `new_tab: true`），返回 `tab/url/title` |
| `browser_snapshot` | 抓取页面可交互元素（带 `ref`，如 `e3`）和最多 2000 字可见文本 |
| `browser_act` | 按顺序执行步骤：`click`、`fill`、`scroll`、`wait`；`target` 用快照 `ref` 或 CSS 选择器 |
| `browser_eval` | 在页面上下文执行 JS 表达式并返回 JSON 值 |
| `browser_screenshot` | 截 PNG 存本地文件（可全页） |
| `browser_tabs` | 标签页管理：`list` / `new` / `switch` / `close` |

典型循环：`browser_open` → `browser_snapshot` → `browser_act`（用快照里的 ref）→ `browser_snapshot`。
快照 ref 在下一次 `browser_snapshot` 之前保持有效；点击使用真实鼠标事件（CDP `Input`），填表用原生 value setter 并派发 `input`/`change`。

## 环境变量

| 变量 | 说明 |
|---|---|
| `RMB_BROWSER_PATH` | 指定浏览器可执行文件；不设时自动找 Edge / Chrome / Chromium |
| `RMB_USER_DATA_DIR` | 浏览器 profile 目录，默认 `%LOCALAPPDATA%\rust-mcp-browser\profile`（Windows）或 `~/.local/share/rust-mcp-browser/profile`（Linux） |
| `RMB_HEADLESS` | `1`/`true` 无头运行；默认有头（可见窗口） |
| `RMB_CDP_PORT` | 附着到已运行的浏览器/`rmb-shell` 的 CDP 端口（如 `9222`），不再自己启动浏览器 |
| `RMB_CDP_WS` | 直接给出浏览器级 CDP WebSocket 地址（优先于 `RMB_CDP_PORT`） |

## P1–P2：CEF 自研浏览器外壳（`shell/`）

`shell/` 是独立的 Rust 小工程，用 [CEF 158](https://github.com/tauri-apps/cef-rs) 打开原生窗口（Views，1280×800），带后退 / 前进 / 刷新按钮和地址栏（回车导航，裸域名自动补 `https://`，无协议内容走搜索，Esc 恢复当前网址，地址栏跟随页面导航自动更新）；顶部是 Space 栏（每个 Space 一个标签芯片 + `+` 新建）和标签栏，支持 `+` 新建标签、点击标题切换、点 `×` 关闭（关闭当前标签自动切到相邻标签，关掉某个 Space 的最后一个标签会跳到其他还有页面的 Space，全部关完才退出），快捷键 Ctrl+T / Ctrl+W / Ctrl+Tab / Ctrl+Shift+Tab / Ctrl+L / Ctrl+R / Ctrl+Shift+N（新 Space）/ Ctrl+1..9（切 Space），页面里 `target=_blank` / `window.open` 直接在标签栏新开标签（DevTools 才用独立窗口）；每个 Space 用独立的 CEF RequestContext，Cookie / localStorage / 缓存互不可见（落在 `<数据目录>/space-<id>` 独立 profile 里，重启后保留）。同时同步页面标题，并在 `127.0.0.1:9222` 暴露标准 CDP 接口。

P2 能力：

- **书签**：工具栏星标 `☆/★`（或 Ctrl+D）切换当前页书签，书签栏显示书签芯片（点标题在当前标签打开、点 `×` 删除），存入 `<数据目录>/bookmarks.json`，所有 Space 共享、重启保留。
- **密码库**：工具栏 `🔑` 打开独立密码库窗口：按站点/用户名过滤、点行载入表单、`Fill` 填入当前标签、`Del` 删除、`Save` 新增或更新。凭据整体用 AES-256-GCM 加密存于 `<数据目录>/vault.json`；随机 256 位主密钥用 Windows DPAPI（当前用户范围）包裹后存 `<数据目录>/vault.key`，换 Windows 用户或换机器无法解密，启动时静默解锁。
- **自动填充**：http/https 页面加载完成时按域名匹配凭据（精确主机优先，其次父子域），注入脚本填用户名与密码并派发 `input`/`change` 事件，不覆盖用户已输入的密码；也可随时在密码库点 `Fill` 手动填入当前标签。

```sh
cd shell && cargo build --release
./rmb-shell.exe --url=https://example.com/
curl http://127.0.0.1:9222/json/version
```

然后把 MCP 服务指向它：`RMB_CDP_PORT=9222 rust-mcp-browser.exe`。详细构建/运行时文件复制说明见 [`shell/README.md`](shell/README.md)。

附着模式（`RMB_CDP_PORT` / `RMB_CDP_WS`）不经过 chromiumoxide，改用自带的轻量 CDP 客户端（`src/cdp.rs`，单条浏览器级 WebSocket + `Target.attachToTarget { flatten: true }`），因此能完整驱动 CEF 里的页面：导航、快照、点击/填表、eval、截图、多标签都已在 `rmb-shell` 上通过冒烟测试，与默认启动模式等价。附着模式下退出服务不会关闭被附着的浏览器。

## 构建

需要 Rust 1.85+（edition 2024）。

```bash
cargo build --release
# 产物: target/release/rust-mcp-browser(.exe)
```

- Windows 推荐装 MSVC 生成工具，直接 `cargo build --release` 即可。
- 没有 MSVC 时可用 gnu 工具链，但需要 `dlltool.exe` 在 `PATH`（`windows-sys` 的 `raw-dylib` 需要它）以及纯 ASCII 工程路径。
- Linux / macOS 需要本机有 Chromium 系浏览器（或设置 `RMB_BROWSER_PATH`）。

## 接入 MCP 客户端

```json
{
  "mcpServers": {
    "rust-mcp-browser": {
      "command": "C:\\path\\to\\rust-mcp-browser.exe",
      "env": { "RMB_HEADLESS": "1" }
    }
  }
}
```

`command` 指向构建产物（Windows 用 `rust-mcp-browser.exe`，Linux/macOS 用 `rust-mcp-browser`）；可把产物目录加入 `PATH` 后直接写 `rust-mcp-browser`。

服务走 stdio（`rmcp`，MCP 协议 2025-11-25），stdout 只输出 JSON-RPC，日志全部走 stderr。可用环境变量 `RMB_HEADLESS=1` 让它跑在后台。

## 冒烟测试

```bash
python tests/smoke.py [target/debug/rust-mcp-browser.exe]
```

会启动 MCP 进程 → `tools/list` → 在无头 Edge 打开 `tests/fixture.html` → 快照 / 填表 / 点击 / eval / 截图 / 滚动 / 标签页增删切换，任一断言失败即非零退出。`RMB_HEADLESS=0 python tests/smoke.py` 可验证有头模式。

附着模式回归（先启动 `rmb-shell.exe`）：

```bash
RMB_CDP_PORT=9222 python tests/smoke.py target/release/rust-mcp-browser.exe
```

## 已知限制（P0）

- 未处理页面自己弹出的新窗口 / `target=_blank` 新标签；只管理 `browser_tabs` 创建的标签。
- 没有 `press`（回车等按键）、下载、Cookie、网络拦截、文件上传工具——用 `browser_eval` 兜底。
- 单进程单会话模型，工具调用在进程内串行执行；还没做多 Space 隔离和 MCP 端口鉴权（stdio 本地通信）。
- Chrome 扩展（`--load-extension` / Chrome Web Store）在 CEF 合金运行时下不受支持，`rmb-shell` 的扩展能力暂未实现（P2 仅评估）。
- 密码库目前为自动解锁模式（DPAPI 绑定当前 Windows 用户），尚未提供主密码二次校验与导入/导出界面。

## 参考与致谢

- 工具形态与调用循环参考了 ego / ego-browser 的 MCP 工作方式。
- 传输层：[`rmcp`](https://crates.io/crates/rmcp)（官方 Rust MCP SDK）
- 浏览器控制：启动模式用 [`chromiumoxide`](https://crates.io/crates/chromiumoxide)（CDP）；附着模式用自带的轻量 CDP 客户端（`src/cdp.rs`，基于 `async-tungstenite` + `base64`）

## License

Copyright (c) 2026 rust-mcp-browser contributors

本项目以 **GNU AGPL-3.0-or-later** 发布，全文见 [LICENSE](LICENSE)。

- 个人使用、修改、自用、开源分发免费；按 AGPL，分发修改版或把修改版作为网络服务提供给他人时，须向相应接收者提供对应源码（AGPL 第 13 条）。
- **闭源商业使用**（闭源集成 / 闭源分发、白标转售、托管服务不公开源码等）须另行取得商业许可，见 [COMMERCIAL-LICENSE.md](COMMERCIAL-LICENSE.md)。
- 提交贡献前请阅读 [CLA.md](CLA.md)；第三方组件许可见 [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt)。
- 商标（RMB Browser 名称、图标等）不在开源许可授权范围内。
