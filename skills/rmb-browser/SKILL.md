---
name: rmb-browser
description: 用 RMB 浏览器（rmb-shell）打开网页、截图、视觉走查或跑自动化脚本时使用。默认静默不弹窗（复用自己管理的隐藏常驻实例或拉起一个，不碰用户主窗口），不抢鼠标；只有用户明确要求看到窗口才用 --show。触发词：rmb 浏览器、rmb-shell、打开网页、截图、走查、自动化浏览器。
---

# RMB 浏览器（默认静默）

用 RMB 浏览器打开网页 / 截图 / 走查时，按下面顺序选方式，**永远不要弹出可见窗口**（用户明确要求看到窗口除外）。

1. **优先 MCP `rmb-browser` 工具**：`browser_open` / `browser_snapshot` / `browser_screenshot` 等。它会自动附着已运行的 `rmb-shell`，没有就用 `--hidden` 拉起，不会弹窗。
2. **没有 MCP 时用本目录脚本**：

   ```sh
   python <技能目录>/rmb-browser.py open <url>          # 复用自管隐藏实例或拉起一个，再开新标签
   python <技能目录>/rmb-browser.py ensure              # 只准备实例（隐藏常驻）
   python <技能目录>/rmb-browser.py status --json       # 看有没有运行中的实例
   python <技能目录>/rmb-browser.py stop                # 只停本脚本起的实例
   ```

   脚本与仓库 `tools/rmb-browser.py` 字节一致，由管家安装技能时拷贝到技能目录；无第三方依赖，Python 3.8+。
3. **不要裸起 `rmb-shell.exe`**：必须带 `--hidden`，且不要带 `--show`。例如：

   ```sh
   rmb-shell.exe --hidden --remote-debugging-port=9345 --window-size=1440,900 about:blank
   ```

规则：
- 默认永不传 `--show`；`--show` 只在用户明确说「我要看到窗口」时用（或由用户设 `RMB_SHOW_WINDOW=1`）。
- 带 `--remote-debugging-port` / `--user-data-dir`（或非空 `RMB_REMOTE_DEBUG_PORT` / `RMB_CONTROL_PORT`）的启动 0.7.12 起自动隐藏，但写 `--hidden` 更明确。
- 用独立数据目录（`RMB_AGENT_DATA_DIR` 或 `RMB_USER_DATA_DIR`），不要碰用户主 profile。
- 端口上的浏览器若没有 rmb 控制口（`/control/state` 返回 `{busy,takenOver,stopped}`），不是 rmb-shell，别附着；控制口只认与 CDP 端口配对的 `CDP+1`。
- 默认不附着用户开着的 9222 主实例（CLI 只复用自己状态文件里的隐藏实例），要复用其它实例（如视觉走查 9345）才设 `RMB_CDP_PROBE_PORTS=9345`。
- 完整参数 / 环境变量表与真值表见仓库 `docs/agent-invocation.md`。
