# Agent 调用规范（rmb-browser / rmb-shell）

给 agent、自动化脚本和视觉走查用的调用约定。目标：**不弹窗**、不抢鼠标、不碰用户主实例的数据。

## 调用顺序（从优到次）

1. **MCP 工具 `rmb-browser`**（`browser_open` / `browser_snapshot` / `browser_screenshot` 等）：默认已静默——有运行中的 `rmb-shell` 就附着，没有就用 `--hidden` 拉起，找不到壳才回退无头 Edge/Chrome。
2. **统一 CLI**：`python tools/rmb-browser.py open <url>`（安装后可直接用技能目录里的 `rmb-browser.py`）。只复用本 CLI 自己管理的隐藏常驻实例（状态文件 `agent-cli-state.json`），没有就拉起一个（独立 `RMB_AGENT_DATA_DIR`，端口从 9222 起找空闲对，用户的 9222/9223 主实例被占用时自动落到 9224/9225）；**默认不会附着用户自己开着的 9222 实例**，要复用其它实例（如视觉走查的 9345）须显式设 `RMB_CDP_PROBE_PORTS=9345` 或 `--cdp-port 9345`。
3. **直启 `rmb-shell.exe`**：必须带 `--hidden`，且**不要**带 `--show`：

   ```sh
   rmb-shell.exe --hidden --url=https://example.com/
   ```

agent 永远不带 `--show`。只有用户明确要求看到窗口时才用 `--show`（或 `RMB_SHOW_WINDOW=1`）。

## 窗口可见性规则（0.7.12 起）

| 启动方式 | 窗口 |
|---|---|
| 普通双击 / 快捷方式（无下列参数） | 可见（照旧） |
| `--hidden` | 隐藏 |
| `RMB_HIDDEN=1` | 隐藏 |
| `--remote-debugging-port=9345 ...`（无 `--show`） | **自动隐藏** |
| `--user-data-dir=<dir> ...`（无 `--show`） | **自动隐藏** |
| 环境变量 `RMB_REMOTE_DEBUG_PORT` / `RMB_CONTROL_PORT` 非空（无 `--show`） | **自动隐藏** |
| 以上任一 + `--show` 或 `RMB_SHOW_WINDOW=1` | 可见（逃生口，优先级最高） |

判定式：`show_explicit = RMB_SHOW_WINDOW || --show`；`automation = --remote-debugging-port || --user-data-dir || 非空 RMB_REMOTE_DEBUG_PORT || 非空 RMB_CONTROL_PORT`；`hidden = !show_explicit && (--hidden || RMB_HIDDEN || automation)`。
因 automation 隐藏时 `rmb-shell` 往 stderr 写一行 `hidden launch for automation (...); pass --show or RMB_SHOW_WINDOW=1 to show the window`（只列触发的参数/变量名，不打印数值）。

## 参数

| 参数 | 说明 |
|---|---|
| `--hidden` | 隐藏主窗口：不进任务栏、不抢焦点，但 CEF 照常渲染，CDP 截图 / 快照 / 求值可用 |
| `--show` | 强制可见（覆盖 `--hidden` / `RMB_HIDDEN` / automation 规则）；未知 switch，仅由本程序读取 |
| `--remote-debugging-port=N` | CDP 端口；单独出现即视为自动化启动（默认隐藏） |
| `--user-data-dir=<dir>` | 独立 profile 目录；单独出现即视为自动化启动（默认隐藏） |
| `--url=<url>` / 位置参数 | 启动时打开的地址 |

## 环境变量

| 变量 | 说明 |
|---|---|
| `RMB_HIDDEN` | `1` / `true` / `yes` 等价于 `--hidden` |
| `RMB_SHOW_WINDOW` | `1` / `true` / `yes` 强制可见，覆盖 `--hidden` 与 automation 默认隐藏 |
| `RMB_REMOTE_DEBUG_PORT` | CDP 端口（默认 `9222`）；脚本/自动化里非空即视为自动化启动特征 → 默认隐藏 |
| `RMB_CONTROL_PORT` | 控制口端口（默认 `9223`）；非空即视为自动化启动特征 → 默认隐藏 |
| `RMB_CDP_PROBE_PORTS` | 显式指定要探测 / 复用的 CDP 端口（逗号分隔，控制口必须是 `CDP+1`）；不设时 CLI 不探测任何外部端口（只复用状态文件里的实例），仅用 `9222` 作新实例端口选择的起点 |
| `RMB_SHELL_EXE` / `RMB_SHELL_PATH` | 指定 `rmb-shell(.exe)` 路径（`rmb-browser.py` 找不到时优先用它） |
| `RMB_AGENT_DATA_DIR` | agent 专用数据目录（默认 Windows `%LOCALAPPDATA%\RMB Browser\agent-data`，其它 `~/.local/share/rmb-browser/agent-data`）；与用户主 profile 隔离 |

## `tools/rmb-browser.py`

Python 3.8+ 标准库单文件，无第三方依赖。Windows 用 `python tools\rmb-browser.py ...`。

| 命令 | 作用 |
|---|---|
| `status [--json]` | 报告本 CLI 管理的实例（状态文件端口 + 配置的 `RMB_CDP_PROBE_PORTS`；CDP `/json/version` + 控制口 `/control/state` 的 `{busy,takenOver,stopped}` 指纹），输出 `{"running","cdp_port","control_port","exe","pid"}`；默认不探测用户 9222 实例 |
| `ensure [--show] [--exe PATH] [--cdp-port N] [--json]` | 复用状态文件里的实例（或 `RMB_CDP_PROBE_PORTS` / `--cdp-port` 指定的端口上的 rmb-shell，不新起窗口）；否则从 9222 起找空闲端口对（CDP / CDP+1，避开主实例占用的 9222/9223）、以 `--hidden` 拉起常驻隐藏实例并等 CDP + 控制口就绪（≤25 s），状态写入 `agent-cli-state.json` |
| `open URL [--show] [--new-window] [--exe PATH] [--json]` | 先 `ensure`，再 `POST /control/open?url=...` 在实例窗口里开新标签 |
| `stop [--json]` | 只结束本 CLI 起的实例：状态文件的 pid 仍存活且端口指纹匹配才结束，否则拒绝 |

示例：

```sh
python tools/rmb-browser.py status --json
# {"running": false, "cdp_port": null, "control_port": null, "exe": null, "pid": null}

python tools/rmb-browser.py ensure
# rmb-shell started (hidden)
# cdp: http://127.0.0.1:9224      # 用户主实例占用 9222/9223 时自动避开
# control: http://127.0.0.1:9225
# pid: 42440
# exe: C:\Users\...\rmb-shell.exe
# user-data: C:\Users\...\AppData\Local\RMB Browser\agent-data

python tools/rmb-browser.py open https://example.com/
# opened: https://example.com/
```

- exe 查找顺序：`--exe` → `RMB_SHELL_EXE` → `RMB_SHELL_PATH` → 安装目录 → 脚本同目录 / 仓库构建产物；全找不到时列出试过的每个路径。
- 拉起参数：`--hidden --url=about:blank --disable-backgrounding-occluded-windows --disable-features=CalculateNativeWinOcclusion`；环境变量 `RMB_USER_DATA_DIR`（agent 专用目录）、`RMB_REMOTE_DEBUG_PORT`、`RMB_CONTROL_PORT`、`RMB_UPDATE_URL=""`；Windows `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP`，stdio 全 DEVNULL。
- `--show` 只在**新起实例**时生效（此时改传 `--show`）；已有实例一律复用，不改变其可见性。
- `--new-window` 为兼容保留：壳的控制口只有 `/control/open`（在自有窗口里开新标签），不会另弹 CEF 默认窗口。
- 端口上是别的 Chrome/Edge（只有 CDP、没有 rmb 控制口返回）不会被当成 rmb-shell 复用，会继续找下一个端口。控制口只认与该 CDP 端口配对的 `CDP+1`（不回退 9223），避免「假 Chrome + 用户主实例控制口」被误配。
- 默认不探测 9222（用户自己开着的浏览器），`open` 不会往用户主窗口开标签。要复用视觉走查的实例：`RMB_CDP_PROBE_PORTS=9345 python tools/rmb-browser.py open <url>`。

## 视觉走查 / 自动化脚本

原命令现在不改也会自动隐藏，仍建议加 `--hidden` 明示：

```sh
rmb-shell.exe --hidden --remote-debugging-port=9345 --window-size=1440,900 about:blank
```

需要给用户看窗口时加 `--show`（或 `RMB_SHOW_WINDOW=1`）：

```sh
rmb-shell.exe --show --remote-debugging-port=9345 --window-size=1440,900 about:blank
```

数据目录仍用 `RMB_USER_DATA_DIR` 指到独立目录，避免与主实例共用 profile。
