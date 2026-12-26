---
name: rmb-browser
description: 用 RMB 浏览器（rmb-shell）打开网页、截图、视觉走查或跑自动化脚本时使用。0.7.20 起不再有 hidden 模式：像 ego-browser 一样在可见窗口里工作，并为每个 AI 任务新建独立空间（TaskSpace，按任务命名），AI 标签都开在这个空间里，不混进用户当前空间、不碰用户主 profile。触发词：rmb 浏览器、rmb-shell、打开网页、截图、走查、自动化浏览器。
---

# RMB 浏览器（可见窗口 + 任务空间）

用 RMB 浏览器打开网页 / 截图 / 走查时，按下面顺序选方式。0.7.20 起**没有隐藏模式**（`--hidden` 仅作为显式调试开关保留，AI 不要用）：窗口始终可见，AI 在**自己的新空间**里操作，不污染用户正在用的空间。

1. **优先 MCP `rmb-browser` 工具**（ego 式用法）：
   - 第一步调用 `browser_task action=start title=<任务名>`：它确保 `rmb-shell` 以可见窗口运行，并**新建一个同名的空间（TaskSpace）**作为当前空间，之后 `browser_open` 的标签都开在这个空间；返回 `space: {id, name}`。
   - 然后 `browser_open` / `browser_snapshot` / `browser_screenshot` / `browser_act` 等照常使用。
   - 结束时调用 `browser_task action=end`：默认关掉本任务开的标签并移除任务空间；要让用户接着看某几页，传 `keep: [下标…]`（下标看 `browser_tabs`，0 起）保留这些标签与空间。不要用 `browser_tabs close` 逐个关，也不要去动用户自己的空间。
   - 每个工具结果都带 `state` 一行（如 `[space 2 "查天气" ready; tabs 1 active 0]`）：`user_control` = 用户已接手、`stopped` = 用户已终止、`finished` = 任务已结束。看到 `user_control` / `stopped` 就停下报告，不要绕过去重试（工具会返回 `user_takeover` / `task_stopped` 拒绝）。
   - 快照 `ref` 是**快照作用域**的：只对产出它的那次 `browser_snapshot` 有效，再拍快照或 `browser_eval` 之后旧 ref 全部作废；动作返回 `stale_ref` / `unknown_ref` 就重新 `browser_snapshot` 取新 ref，不要猜下标或沿用旧 ref。
2. **没有 MCP 时用本目录脚本**：

   ```sh
   python <技能目录>/rmb-browser.py open <url> --title <任务名>   # 可见实例 + 新建任务空间 + 在该空间开标签
   python <技能目录>/rmb-browser.py ensure --title <任务名>         # 只准备可见实例并新建任务空间
   python <技能目录>/rmb-browser.py status --json                   # 看有没有运行中的实例
   python <技能目录>/rmb-browser.py stop                            # 只停本脚本起的实例
   ```

   脚本与仓库 `tools/rmb-browser.py` 字节一致，无第三方依赖，Python 3.8+。
3. **不要裸起 `rmb-shell.exe`**：直接启动就是普通可见窗口；要独立 profile 与端口可这样：

   ```sh
   rmb-shell.exe --remote-debugging-port=9345 --user-data-dir=D:\tmp\rmb-agent --window-size=1440,900 about:blank
   ```

4. **连接器 / 安装目录（0.7.21 起）**：安装包把 `rmb-shell.exe`、`rust-mcp-browser.exe` 和 `ocr/` 装在同一个目录（`%LOCALAPPDATA%\Programs\RMB Browser`），安装时自动跑 `rmb-shell.exe --write-mcp-config` 往 `%USERPROFILE%\.workbuddy\mcp.json` 合并 `rmb-browser` 条目（检测不到 WorkBuddy 时跳过）。WorkBuddy 里没看到 `rmb-browser` 时，在安装目录手工运行 `rmb-shell.exe --write-mcp-config` 后重启 AI 工具；升级安装包前先完全退出 WorkBuddy 等 AI 工具。`rmb-browser.py` 查找 `rmb-shell.exe` 也优先安装目录，再回退本脚本同目录 / 仓库构建产物。

规则：
- 不要再传 `--hidden` / 设 `RMB_HIDDEN=1`（用户明确要求隐藏调试除外）。`--show` / `RMB_SHOW_WINDOW=1` 仍可强制可见，默认本来就可见。
- 每个任务用 `browser_task start title=<任务名>`（或 CLI `--title`）新建自己的空间；`POST /control/space?op=new&title=...` 返回 `{ok, id, name}`，`POST /control/open?url=...&space=<id>` 把标签开进指定空间。`op=rename` / `op=use` / `op=close` 可改名 / 切换 / 关闭任务空间（`op=close` 永不删最后一个空间）。
- 任务必须闭环：`start` 之后要么 `end`，要么 `end keep=[…]`（留页给用户）；不要一个任务没 `end` 就 `start` 下一个（旧空间和标签会留在浏览器里且不再受管）。`end` 的 `keep` 越界会被拒绝且不关任何标签，改对下标再调。
- 用独立数据目录（`RMB_AGENT_DATA_DIR` 或 `RMB_USER_DATA_DIR`），不要碰用户主 profile。
- 端口上的浏览器若没有 rmb 控制口（`/control/state` 返回 `{busy,takenOver,stopped}`），不是 rmb-shell，别附着；控制口只认与 CDP 端口配对的 `CDP+1`。
- 默认不附着用户开着的 9222 主实例以外的东西；CLI 只复用自己状态文件里的实例，要复用其它实例（如视觉走查 9345）才设 `RMB_CDP_PROBE_PORTS=9345`。
- 完整参数 / 环境变量表见仓库 `docs/agent-invocation.md`。
