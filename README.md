# rust-mcp-browser

用 Rust 写的本地浏览器 MCP 服务器：把 Edge / Chrome / Chromium 通过 CDP 变成一组标准 MCP 工具，任何 MCP 客户端（Claude Code、Codex、WorkBuddy 等）都能直接驱动它。

> 当前是 **P0 驱动层**（无自研浏览器壳）。路线：P0 Rust MCP + CDP → P1 CEF 内核 + Rust 外壳（多标签 / Space 隔离）→ P2 书签 / 密码库 / 扩展。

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

## 已知限制（P0）

- 未处理页面自己弹出的新窗口 / `target=_blank` 新标签；只管理 `browser_tabs` 创建的标签。
- 没有 `press`（回车等按键）、下载、Cookie、网络拦截、文件上传工具——用 `browser_eval` 兜底。
- 单进程单会话模型，工具调用在进程内串行执行；还没做多 Space 隔离和 MCP 端口鉴权（stdio 本地通信）。

## 参考与致谢

- 工具形态与调用循环参考了 ego / ego-browser 的 MCP 工作方式。
- 传输层：[`rmcp`](https://crates.io/crates/rmcp)（官方 Rust MCP SDK）
- 浏览器控制：[`chromiumoxide`](https://crates.io/crates/chromiumoxide)（CDP）

## License

Copyright (c) 2026 rust-mcp-browser contributors

本项目以 **GNU AGPL-3.0-or-later** 发布，全文见 [LICENSE](LICENSE)。

- 个人使用、修改、自用、开源分发免费；按 AGPL，分发修改版或把修改版作为网络服务提供给他人时，须向相应接收者提供对应源码（AGPL 第 13 条）。
- **闭源商业使用**（闭源集成 / 闭源分发、白标转售、托管服务不公开源码等）须另行取得商业许可，见 [COMMERCIAL-LICENSE.md](COMMERCIAL-LICENSE.md)。
- 提交贡献前请阅读 [CLA.md](CLA.md)；第三方组件许可见 [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt)。
- 商标（RMB Browser 名称、图标等）不在开源许可授权范围内。
