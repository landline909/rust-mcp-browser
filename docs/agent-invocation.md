# Agent 调用规范（RMBrowser / rmb-shell · 0.7.34）

给 agent、自动化脚本和视觉走查用的调用约定。0.7.20 起**取消 hidden 模式**：AI 调用和用户一样在可见窗口里工作，仿 ego-browser 的 TaskSpace——**每个任务新建一个独立空间**（按任务命名）并激活，AI 打开的标签全部落在这个空间里，不混进用户当前空间、不碰用户主 profile。0.7.24 起标签列表由壳的 `/control/tabs?space=` 白名单 + CDP page target 唯一匹配双重过滤，AI 只能看到自己任务空间里的标签；启动不再自动导入其它浏览器数据、不再自动联网检查更新。0.7.25 起安装器升级时会把运行中的旧 `rust-mcp-browser.exe` 改名让位，AI 工具开着也能升级。0.7.26 起品牌统一为 RM浏览器 / RMBrowser，安装目录改为 `%LOCALAPPDATA%\Programs\RMBrowser`（旧 `Programs\RMB Browser` 的用户资料自动迁移后清理旧目录）。0.7.27 修复工具栏检查更新图标并给空间总览卡片加关闭按钮（×，AI 操作中拒绝并提示）。0.7.28 起 AI 任务改用独立 Agent 窗口：页面上方 + 底部常驻任务条（Agent 正在控制 / 你正在控制 / 任务已终止 / 任务已完成；接管 / 交还给 Agent / 恢复 AI / 终止任务），不再切换用户空间、不遮挡主窗口、不锁鼠标键盘；MCP 改名 RMBrowser（旧键自动迁移）。0.7.32 起任务空间对齐 ego：`window.open`/`target=_blank` 弹窗留在来源空间（Agent 空间的弹窗进同一 Agent 窗口）；所有普通空间共享同一 profile 登录态（cookie 共享，仅无痕隔离）；启动清理历史空空间并只展示有内容的卡片；MCP 以壳的 `/control/state` 为真源（`taskSpace/taskTitle/needsUser`），重启接管既有任务空间、同名 `start` 复用、默认标题不再是「Agent 任务」；新增 `browser_task action=handoff`「需要你处理」交接态（`/control/task?op=handoff|resume`，handoff 期间其它工具拒 `user_handoff`）。0.7.33 起 Agent 任务窗人机互斥：AI 控制期间（mode 1）只锁该 Agent 窗的页面内容区（鼠标点击/滚轮 + 页面键盘输入），主窗、Agent 窗底栏/地址栏/标签栏照常可点，被吞的点击会弹提示气泡并在底栏闪示；用户点「接管」进入「你正在控制」（AI 调用拒 `user_takeover`），「需要你处理」时点「接管」也是进入「你正在控制」而不是回到 Busy；handoff（mode 5）页面不锁；锁定期间用户在 Agent 窗用地址栏导航/后退/前进/刷新视为用户接管。

## 安装目录与连接器配置（0.7.21 起，现行 0.7.25）

- 安装包（`RMBrowser-Setup-0.7.34.exe`）把 **`rmb-shell.exe` + `rust-mcp-browser.exe`（MCP 服务端）+ `ocr/`（离线取字）+ CEF runtime** 装在同一个目录：`%LOCALAPPDATA%\Programs\RMBrowser`。
- 安装器主段末尾自动执行 `rmb-shell.exe --write-mcp-config`：往 `%USERPROFILE%\.workbuddy\mcp.json` 合并 `"RMBrowser": {"command":"<安装目录>\\rust-mcp-browser.exe"}`（保留其它 server / 顶层字段 / 条目其它字段；改前备份 `mcp.json.bak-rmb-<YYYYMMDD-HHMMSS>`、原子写、重跑幂等；没有 `.workbuddy` 目录时打印 `WorkBuddy not found; skip` 并跳过；坏 JSON 不覆盖并报错退出非 0）。
- 手工重跑（在安装目录或任意位置）：`rmb-shell.exe --write-mcp-config`（`--force` 才在缺失时创建 `.workbuddy` 目录）；`rmb-shell.exe --version` / `--help` 同样在 CEF 启动前处理，不开窗口。
- MCP 找壳：显式 `RMB_SHELL_PATH` / `RMB_BROWSER_PATH` 之后，**优先取与 `rust-mcp-browser.exe` 同目录的 `rmb-shell.exe`**，同目录没有才回退开发构建候选（取最新修改的）；`browser_ocr` 从 MCP 同目录的 `ocr/` 或 `RMB_OCR_ENGINE` 定位。
- **升级（0.7.25 起）**：AI 工具开着也能装。安装器先 `Rename` 运行中的旧 `rust-mcp-browser.exe` → `*.old` 再写入新版（当前 AI 会话不中断，下次拉起连接器即新版；重启 AI 工具立即生效）；只有改名被拒才 `taskkill /F /IM rust-mcp-browser.exe` 重试，仍失败会提示先完全退出 AI 工具。装完尝试删 `.old`（旧进程还在则留到下次升级 / 卸载）。
- **首启隐私（0.7.24）**：启动不自动导入其它浏览器的书签 / 密码，也不自动联网查更新。导入只在用户点书签管理器的「⇣ 导入其它浏览器」（只导书签）或密码库的 Import（只导密码）时发生；`browser_import` 是显式工具调用（`what=bookmarks|passwords|all`）。无痕空间的新标签页不显示书签与常用站点。

## 调用顺序（从优到次）

1. **MCP 工具 `RMBrowser`**（`browser_task` / `browser_open` / `browser_snapshot` / `browser_screenshot` 等）：
   - `browser_task action=start title=<任务名>`：确保一个可见的 `rmb-shell`（复用已运行的，或 `--show` 拉起新实例），随后 `POST /control/task?op=start` 并在同名活跃任务空间已存在时复用它（否则 `POST /control/space?op=new&title=<任务名>` 新建），返回 `{ok, action:"start", task, space:{id, name, origin:"agent", ownership:"agent"}, state}`；缺省标题依次取 `RMB_TASK_TITLE` → 壳当前 taskTitle → `AI 任务 <yyyy-MM-dd HH:mm>`。`action=handoff` 暂停等用户处理手工步骤（扫码/核验），返回 `{ok, action:"handoff", task, needsUser:true, space:{id,name}}`；`action=end` 结束任务条并清理任务空间（见下条）。
   - 之后 `browser_open` 走的控制口请求自动带 `space=<id>`，新标签开在该任务空间；若跳过 `browser_task start`，首个 AI 标签会先 adopt 壳里既有任务空间，没有才用首个 URL 域名短名新建任务空间（不再叫「Agent 任务」）。MCP 进程重启后首个调用同样 adopt 既有任务空间，不新建、不关旧标签。
   - 附着 rmb-shell 时**不再把用户已有标签吸进来**（AI 只看到自己在任务空间里开的标签）。弹窗（`target=_blank`/`window.open`）按来源视图归位到打开它的空间（Agent 空间弹窗留在同一 Agent 窗口），不会再落进主窗当前空间。
   - **handoff 守卫**：`browser_task action=handoff` 后 `/control/state` `needsUser=true`；其它工具与 `browser_task end` 返回 `-32600 user_handoff`，直到用同标题 `browser_task action=start` 恢复（壳复用原空间，页面保留，`needsUser` 清零）。
   - `browser_task action=end [keep:[下标…]]`（ego `finish({keep})` 语义）：`keep` 为 0 起标签下标（同 `browser_tabs`）；省略或 `[]` → 调壳 `POST /control/space?op=close&id=N` 关闭任务标签并移除任务空间（永不删最后一个空间）；`keep` 非空 → 只关其余任务标签，保留标签与空间交给用户（`space.closed=false`）；越界报 `keep index N out of range` 且不关任何东西；用户接管/终止时 `end` 被 `-32600` 拒绝。返回 `{ok, action:"end", task, space:{id,closed,ownership}, kept, closed_tabs, state}`；保留空间时 `ownership` 为 `agentDelegatedToUser`。MCP 先 `POST /control/task?op=end` 再 `POST /control/space?op=close`：壳在 `stopped` / 用户已接管 / `busy||taskActive` 时对 close 返回 `409`（`{"ok":false,"closed":false,"error":"…"}`），不会在用户手里或 AI 运行中关任务空间。
   - **人机互斥 / 输入锁（0.7.33）**：AI 控制期间（Busy）Agent 任务窗的页面内容区被锁——鼠标点击/滚轮与页面键盘输入都被吞（主窗、底栏「接管/终止任务」、地址栏、标签栏照常可用），被吞的点击会显示提示气泡并在底栏状态闪示「Agent 正在控制 · 点「接管」解锁」。用户点「接管」→ `takenOver=true`，所有工具返回 `-32600 user_takeover`，直到用户点「交还给 Agent」。`browser_task action=handoff`（需要你处理）时页面**不锁**（可让用户扫码/填表）；用户此时点底栏「接管」会进入「你正在控制」（`takenOver=true, needsUser=false`），AI 的 `start` 被拒 `user_takeover`，需用户点「交还给 Agent」后才能同标题 `start` 继续；用户若直接操作页面后让你继续，同标题 `browser_task action=start` 会清 `needsUser` 回 Busy（两条恢复路径见 `docs/task-semantics.md` §10）。锁定期间用户在 Agent 窗地址栏导航/后退/前进/刷新同样视为用户接管。别为了绕过锁去刷新/重启窗口——看到 `user_takeover` / `user_handoff` 就停下告诉用户。
   - **任务条与特效（0.7.34）**：Agent 任务窗底部是原生胶囊任务条（0.7.27 样式），状态文案/按钮与 `state` 一致；新增「需要你处理」琥珀态。窗口四边有状态色光晕（Busy 蓝呼吸、NeedsUser 琥珀慢呼吸、Stopped 红、Taken 冷灰蓝、Completed 绿），AI 指针旁的动作气泡会显示 `label`（`/control/pointer`，空 → 「正在浏览网页」）。两者都是纯视觉、点击穿透，不改变任何工具语义；`GET /control/dev/aura`（`RMB_DEBUG_UI=1`）可查光效状态。
   - **状态行 `state`**：`browser_task` / `browser_open` / `browser_snapshot` / `browser_act` / `browser_tabs` 的返回对象带 `state`，形如 `[space 2 "任务名" ready; tabs 1 active 0]`；状态词 `ready` / `user_control` / `stopped` / `finished`，任务结束或未建空间时 `space none` 且不带 `tabs` 段。
   - **快照字段（0.7.24）**：`browser_snapshot` 顶层含 `elements_total`、`text_len_total`、`text_truncated`、`refs_note`、`count`（本次返回元素数）；每个元素含 `role`（可访问角色推断）、`name`（aria-label/placeholder/label/title/value/文本，≤80 字）、`text`（元素文字，长页面按总长截断并标 `text_truncated`）。
   - **标签隔离（0.7.24）**：`browser_tabs list` 只返回本任务空间里由 AI 打开的标签（壳 `/control/tabs?space=<id>` 白名单 × 未知 CDP page target 按 URL 唯一匹配）；`browser_tabs close` 越界先报 `out of range`，只剩一个标签报 `refusing to close the last tab`。
   - **快照作用域 ref**：`browser_snapshot` 每次发新的单调号 `eN`，上一批立即作废；`browser_eval` 后同样作废；`browser_act` / `browser_upload` 用旧 ref 会返回 `stale_ref`（元素已脱离文档 / 来自旧快照）或 `unknown_ref`（从未发过号 / 页面已导航），照提示重新 `browser_snapshot`。细则见 [`task-semantics.md`](task-semantics.md)。
   - 找不到壳时回退可见的 Edge/Chrome（`RMB_HEADLESS=1` 才无头）。
2. **统一 CLI**：`python tools/rmb-browser.py open <url> [--title <任务名>]`（安装后可直接用技能目录里的 `rmb-browser.py`）。只复用本 CLI 自己管理的可见常驻实例（状态文件 `agent-cli-state.json`），没有就可见拉起一个并在其中新建任务空间（独立 `RMB_AGENT_DATA_DIR`，端口从 9222 起找空闲对，用户的 9222/9223 主实例被占用时自动落到 9224/9225）；**默认不会附着用户自己开着的 9222 实例**，要复用其它实例（如视觉走查的 9345）须显式设 `RMB_CDP_PROBE_PORTS=9345` 或 `--cdp-port 9345`。
3. **直启 `rmb-shell.exe`**：普通命令行就是可见窗口（无需 `--show`）：

   ```sh
   rmb-shell.exe --remote-debugging-port=9345 --user-data-dir=D:\tmp\rmb-agent --url=https://example.com/
   ```

## 窗口可见性规则（0.7.20 起）

| 启动方式 | 窗口 |
|---|---|
| 普通双击 / 快捷方式 / 无参数 | 可见 |
| `--show` 或 `RMB_SHOW_WINDOW=1` | 可见（显式，优先级最高） |
| `--remote-debugging-port=9345` / `--user-data-dir=...` / 非空 `RMB_REMOTE_DEBUG_PORT` / `RMB_CONTROL_PORT` | 可见（不再自动隐藏） |
| `--hidden` 或 `RMB_HIDDEN=1`（且未给 `--show`/`RMB_SHOW_WINDOW`） | 隐藏（仅保留作显式调试开关，AI 不用） |

判定式：`hidden = !(RMB_SHOW_WINDOW || --show) && (--hidden || RMB_HIDDEN)`。

## 任务空间（TaskSpace）控制口

| 请求 | 说明 |
|---|---|
| `POST /control/space?op=new&title=<名字>` | 新建任务空间并激活（名字最多 24 字，空则 `AI 任务 HH:MM`），返回 `{"ok":true,"id":N,"name":"…","origin":"agent","ownership":"agent"}` |
| `POST /control/space?op=keep&id=N` | 把空间归属交回用户（`ownership=agentDelegatedToUser` 并写 `spaces.json`），`finish({keep})` 保留空间时调用 |
| `GET /control/tabs?space=<id>` | 只读：该空间的标签白名单 `{ok,space,name,origin,ownership,tabs:[{index,id,url,title,active}]}`，`url` 取页面真实地址；MCP 的标签认领与 `create_attached_tab` 以此为准 |
| `POST /control/space?op=rename&id=N&name=<新名>` | 改名 |
| `POST /control/space?op=use&id=N` | 切换到已有空间 |
| `GET /control/state` | 增 `taskSpace` / `taskTitle` / `needsUser`（`space`/`task` 仍在）；MCP 用它在启动/首调时 adopt 壳的活跃任务空间 |
| `POST /control/task?op=handoff` / `op=resume` | 置 / 清 `needsUser`（任务保持 active，空间与页面不动）；`op=start` 也会清 `needsUser` |
| `POST /control/space?op=close&id=N` | 关掉该空间里剩余的标签并把空间从 `spaces.json` 移除（`finish({keep:[]})` 用；**永不删最后一个空间**；成功 `{"ok":true,"id":N,"closed":true}`，空间不存在或只剩一个 → `409 {"ok":false,"id":N,"closed":false}`） |
| `POST /control/open?url=<url>[&space=<id>]` | 在指定空间开新标签（`space` 省略或 0 = 当前空间），并激活该空间 |

## 参数

| 参数 | 说明 |
|---|---|
| `--hidden` | 显式隐藏主窗口（调试用；AI 调用不要传） |
| `--show` | 显式可见（覆盖 `--hidden` / `RMB_HIDDEN`）；默认已可见，可不传 |
| `--write-mcp-config` | 合并写入 `%USERPROFILE%\.workbuddy\mcp.json` 的 `RMBrowser` 条目（不启 CEF；安装器自动调用） |
| `--force` | 配合 `--write-mcp-config`：缺失时也创建 `.workbuddy` 目录 |
| `--version` / `--help` | 打印版本 / 帮助（不启 CEF） |
| `--remote-debugging-port=N` | CDP 端口 |
| `--user-data-dir=<dir>` | 独立 profile 目录 |
| `--url=<url>` / 位置参数 | 启动时打开的地址 |

## 环境变量

| 变量 | 说明 |
|---|---|
| `RMB_HIDDEN` | `1` / `true` / `yes` 等价于 `--hidden`（仅调试） |
| `RMB_SHOW_WINDOW` | `1` / `true` / `yes` 强制可见，覆盖 `--hidden` |
| `RMB_REMOTE_DEBUG_PORT` | CDP 端口（默认 `9222`） |
| `RMB_CONTROL_PORT` | 控制口端口（默认 `9223`） |
| `RMB_TASK_TITLE` | 任务空间默认名称（CLI `--title` 未给时用；再缺省取壳 taskTitle，最后 `AI 任务 <日期 时间>`） |
| `RMB_CDP_PROBE_PORTS` | 显式指定要探测 / 复用的 CDP 端口（逗号分隔，控制口必须是 `CDP+1`）；不设时 CLI 不探测任何外部端口（只复用状态文件里的实例），仅用 `9222` 作新实例端口选择的起点 |
| `RMB_SHELL_EXE` / `RMB_SHELL_PATH` | 指定 `rmb-shell(.exe)` 路径（`rmb-browser.py` 找不到时优先用它） |
| `RMB_AGENT_DATA_DIR` | agent 专用数据目录（默认 Windows `%LOCALAPPDATA%\RMBrowser\agent-data`，其它 `~/.local/share/rmb-browser/agent-data`）；与用户主 profile 隔离 |

## `tools/rmb-browser.py`

Python 3.8+ 标准库单文件，无第三方依赖。Windows 用 `python tools\rmb-browser.py ...`。

| 命令 | 作用 |
|---|---|
| `status [--json]` | 报告本 CLI 管理的实例（状态文件端口 + 配置的 `RMB_CDP_PROBE_PORTS`；CDP `/json/version` + 控制口 `/control/state` 的 `{busy,takenOver,stopped}` 指纹；0.7.23 起另有 `taskActive` / `completed` / `task`），输出 `{"running","cdp_port","control_port","exe","pid"}`；默认不探测用户 9222 实例 |
| `ensure [--title NAME] [--exe PATH] [--cdp-port N] [--json]` | 复用状态文件里的实例（或 `RMB_CDP_PROBE_PORTS` / `--cdp-port` 指定的端口上的 rmb-shell，不新起窗口）；否则从 9222 起找空闲端口对（CDP / CDP+1，避开主实例占用的 9222/9223）、以 `--show` 拉起可见常驻实例，等 CDP + 控制口就绪（≤25 s）并 `POST /control/space?op=new&title=<任务名>` 新建任务空间，状态写入 `agent-cli-state.json` |
| `open URL [--title NAME] [--new-window] [--exe PATH] [--json]` | 先 `ensure`，再 `POST /control/open?url=...&space=<任务空间 id>` 在实例窗口的任务空间里开新标签 |
| `stop [--json]` | 只结束本 CLI 起的实例：状态文件的 pid 仍存活且端口指纹匹配才结束，否则拒绝 |

示例：

```sh
python tools/rmb-browser.py status --json
# {"running": false, "cdp_port": null, "control_port": null, "exe": null, "pid": null}

python tools/rmb-browser.py ensure --title 查天气
# rmb-shell started (visible)
# cdp: http://127.0.0.1:9224      # 用户主实例占用 9222/9223 时自动避开
# control: http://127.0.0.1:9225
# pid: 42440
# exe: C:\Users\...\rmb-shell.exe
# task space: 查天气 (id 3)
# user-data: C:\Users\...\AppData\Local\RMBrowser\agent-data

python tools/rmb-browser.py open https://example.com/ --title 查天气
# opened: https://example.com/
```

- exe 查找顺序：`--exe` → `RMB_SHELL_EXE` → `RMB_SHELL_PATH` → 安装目录（`%LOCALAPPDATA%\Programs\RMBrowser`，同时放着 `rust-mcp-browser.exe` 与 `ocr/`）→ 脚本同目录 / 仓库构建产物；全找不到时列出试过的每个路径。连接器没出现在 WorkBuddy 时，在安装目录运行 `rmb-shell.exe --write-mcp-config` 后重启 AI 工具。
- 拉起参数：`--show --url=about:blank`；环境变量 `RMB_USER_DATA_DIR`（agent 专用目录）、`RMB_REMOTE_DEBUG_PORT`、`RMB_CONTROL_PORT`、`RMB_UPDATE_URL=""`、`RMB_SHOW_WINDOW=1`；Windows `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP`，stdio 全 DEVNULL。
- 已有实例一律复用，不改变其可见性；`--title` 只在**新起实例**时用于新建任务空间（复用已有实例时沿用状态文件里记录的空间）。
- `--new-window` 为兼容保留：壳的控制口只有 `/control/open`（在自有窗口里开新标签），不会另弹 CEF 默认窗口。
- 端口上是别的 Chrome/Edge（只有 CDP、没有 rmb 控制口返回）不会被当成 rmb-shell 复用，会继续找下一个端口。控制口只认与该 CDP 端口配对的 `CDP+1`（不回退 9223），避免「假 Chrome + 用户主实例控制口」被误配。
- 默认不探测 9222（用户自己开着的浏览器），`open` 不会往用户主窗口开标签。要复用视觉走查的实例：`RMB_CDP_PROBE_PORTS=9345 python tools/rmb-browser.py open <url>`。

## 视觉走查 / 自动化脚本

直接可见启动即可（不再需要 `--show`，也不要 `--hidden`）：

```sh
rmb-shell.exe --remote-debugging-port=9345 --window-size=1440,900 about:blank
```

数据目录仍用 `RMB_USER_DATA_DIR` 指到独立目录，避免与主实例共用 profile。
