# 任务语义：状态行 · 快照作用域引用 · `finish({ keep })`

> 状态：**已在工作区实现**（0.7.21 之上，源码 `src/browser.rs` / `src/main.rs` / `shell/src/main.rs`，文档更新与测试同批）。
> 依据：ego lite 0.6.5.39 实测（`D:/AI/workbuddy/电脑/ego运行态实测-20261227/README.md`，2026-12-27）与官方指南 v2.3.1（`../ego浏览器吃透-20261226/_raw/ego-browser-skill-guide.txt`）。
> 护栏：`tests/task_semantics.py`（起独立临时 profile 的 `rmb-shell`，端口 9345/9346，不碰用户实例），2026-12-27 实跑 **`TASK SEMANTICS OK`**。

## 0. 差距（0.7.20 旧行为）

| 项 | 0.7.20 旧行为 | ego 实测行为 | 本次落地 |
|---|---|---|---|
| 任务状态 | 工具结果里没有任务状态；任务条/空间状态只能看 UI 或 `/control/state` | 每脚本末行 `[space N "标题" ready\|finished\|user_control\|closed]` | 每个对象结果带 `state` 一行 |
| ref | `SNAPSHOT_JS` 按 `items.length+1` 编号：每次快照从 `e1` 重新数，`__rmbEls` 被整体替换；旧 ref 若撞上新号会**命中新元素**；`eval`/导航后不做任何失效 | `@N` 单调发号、跨快照保号；脱离节点 / `page.cdp` / 导航后报 `Stale ref` / `Unknown ref`，不静默命中 | 每次快照发**新的单调号**，上一批全部作废；`browser_eval` 后主动作废；`stale_ref` / `unknown_ref` 明确拒绝 |
| 结束任务 | `browser_task action=end` 只 `POST /control/task?op=end` 收任务条，**任务空间和标签留在浏览器** | `finish({keep})`：`keep` 为空 → 关本任务标签并关空间；`keep` 非空 → 保留标签与空间、归属交用户 | 对齐，并加越界校验与用户接管/终止守卫 |

## 1. 契约 A：状态行 `state`

**位置**：`browser_task`（start / end）、`browser_open`、`browser_snapshot`、`browser_act`、`browser_tabs` 的返回对象新增字符串字段 `state`（其余字段不变）。

**格式**：

```
[space <id|none> "<任务名>" <state>[; tabs <N> active <M>]]
```

- `space <id>`：当前 AI 任务空间 id；任务已结束或尚未建立空间时为 `space none`。
- `"任务名"`：任务标题（`browser_task start title`），`"` / 换行替换为空格，最多 40 字符。
- `<state>` 取值（**优先级从高到低**，取第一个成立的）：
  1. `finished` —— 本会话已 `browser_task action=end`（`AI_TASK_FINISHED`）；
  2. `stopped` —— 控制口 `/control/state` 报 `stopped`（用户点了「终止任务」）；
  3. `user_control` —— 控制口报 `takenOver`（用户点了「接管」）；
  4. `ready` —— 其他。
- `; tabs N active M`：仅当 MCP 会话手里有标签句柄时追加；`N` 为本任务标签数，`M` 为当前活动标签下标（0 起）。任务空间刚建、或 `end` 之后不带此段。

**示例**（`tests/task_semantics.py` 实测输出）：

```
[space 2 "sem-task-a" ready]
[space 2 "sem-task-a" ready; tabs 1 active 0]
[space none "sem-keep" finished]
```

**说明**：
- 这是**观测字段**，不是状态机入口；恢复仍走控制口 `/control/resume`（用户点「交还给 Agent」/「恢复 AI」）或技能约定。
- 状态行本身不做任何拒绝；拒绝仍由既有守卫完成（接管 → `-32600 user_takeover`，终止 → `-32600 task_stopped`）。
- 每次调用现查控制口（失败按未接管/未终止处理），所以用户点「接手」后的下一次结果就显示 `user_control`。

## 2. 契约 B：元素绑定引用（0.7.37 起）

**一句话**：ref 绑定到元素本身；同一元素跨多次 `browser_snapshot` 与 `browser_eval` 保持同一个 `eN`，只有元素脱离文档或页面跳转才作废。

规则：

1. **单调发号**：页面上下文维护 `__rmbRefSeq`；首次见到的元素分配下一个 `e<seq>`，用 `__rmbRefOf`（WeakMap 元素→ref）记住；已见过的元素沿用旧号。`__rmbEls`（Map ref→元素）保留当前文档里仍有效的 ref，快照时清掉已 `!isConnected` 的项。
2. **快照不再重编号**：再拍快照，同一元素仍是原来的 ref；新出现的元素拿新号（`e(N+1)` …）。
3. **`browser_eval` 不再作废**：执行页面表达式后不销毁 ref 表（0.7.36 及以前会跑 `INVALIDATE_REFS_JS`）。任意页面 JS 改了 DOM 也没关系——动作使用 ref 时检查 `el.isConnected`。
4. **解析判定树**（`click` / `fill` / `upload` 目标；`^e\d+$` 形态才按 ref 走，其余一律当 CSS 选择器）：

| 情况 | 结果 |
|---|---|
| 在 `__rmbEls` 且 `el.isConnected` | 正常使用 |
| 在 `__rmbEls` 但 `!el.isConnected`（快照后 / JS 后元素被移除或替换） | `{ok:false, error:"stale_ref: eN 元素已脱离文档（页面已变化），请重新 browser_snapshot"}` |
| 不在 `__rmbEls`（从未发过号，或页面已导航到新文档丢了表） | `{ok:false, error:"unknown_ref: eN（请重新 browser_snapshot）"}` |
| 非 ref 形态且 `querySelector` 找不到 | `{ok:false, error:"element not found: <target>"}`（旧行为不变） |

5. **导航**：新文档没有 `__rmbEls`，旧 ref 落到 `unknown_ref`（测试 B 段断言）。
6. **新任务**（`browser_task start` 成功新建空间后）清空会话标签表（`reset_for_new_task`），新任务从 `tabs 1` 重新计，旧任务标签句柄不沿用。

错误以**步骤结果** `{ok:false, error}` 返回（不抛协议错误），与「element not found」同一层；`browser_act` 中该步失败后后续步骤是否执行沿用既有语义。

**与 ego 的对比**：

| 场景 | ego 实测 | RMB（0.7.37） |
|---|---|---|
| 再拍一次快照 | 旧 ref 仍可用（元素保号） | 同一元素保号、旧 ref 仍可用；新元素取新号 |
| 页面 JS | `page.evaluate` 不清 ref | `browser_eval` 不清 ref |
| 脱离节点 | 等 3 s 后报 `element is not connected` | 立即 `stale_ref` |

## 3. 契约 C：`finish({ keep })` —— `browser_task action=end`

**参数**：`action:"end"`；`keep?: number[]` —— **0 起**的标签下标，与 `browser_tabs` 列出的 `index` 一致，省略等于 `[]`。`title` 在 `end` 时忽略（回显当前任务名）。

**前置校验**：
- `keep` 先排序去重；任一下标 `>= 任务标签数` → 返回错误 `keep index <i> out of range (task has <N> tab(s): 0..<N-1>)`，**任何标签/空间都不动，任务仍为进行中**（可改 keep 重试或直接 `end`）。
- 用户已接管 / 已终止 → 既有守卫先拒绝（`user_takeover` / `task_stopped`），**绝不在用户手里关标签**。

**分支**：

| 条件 | 动作 | 空间 | 归属（之后） |
|---|---|---|---|
| `keep` 为空（缺省 / `[]`） | `POST /control/space?op=close&id=<任务空间>`：壳关闭空间内所有标签并移除该空间（**永不删最后一个空间**；另一空间若为空先补开 NTP 再切过去，窗口不会关） | **关闭并从 `spaces.json` 移除** | —（空间已无） |
| 老壳没有 `op=close`（返回非 `closed:true`） | 回退：`op=use` 切到任务空间 + 逐个 CDP 关任务标签（空间条目留在壳里） | 关闭 `false` | — |
| `keep` 非空 | `op=use` 切到任务空间，逐个关闭**不在 keep 里**的任务标签；keep 的标签与其空间保留 | **保留**（`closed:false`），留在 `spaces.json`，页面仍在 | 交给用户（ego 侧对应观测为 `ownership -> user`；RMB 壳的 `spaces.json` 无 ownership 字段，保留的空间即普通空间，脚本不再跟踪） |

**收尾（所有成功分支共同）**：`POST /control/task?op=end` 收任务条（失败忽略）→ 清空会话标签表与活动下标 → `AI_SPACE_ID=0` → `AI_TASK_FINISHED=true`（状态行 `finished`、`space none`）。

**返回**：

```json
{
  "ok": true, "action": "end", "task": "sem-keep",
  "space": {"id": 3, "closed": false},
  "kept": [0], "closed_tabs": [1],
  "state": "[space none \"sem-keep\" finished]"
}
```

`space.id` 在从未建立空间时为 `null`；`closed` 表示任务空间是否已从壳移除。

**壳侧端点**（新）：`POST /control/space?op=close&id=N` → 成功 `200 {"ok":true,"id":N,"closed":true}`；`id` 不存在或仅剩最后一个空间 → `409 {"ok":false,"id":N,"closed":false}`。`close_space_now(id)` 只在 UI 线程跑：先保证有**另一个**空间且它有标签（没有就先 `switch_space_now` + 开 `ntp::NEWTAB_URL`），切到待关空间逐个 `close_tab_now`，再从 `ui.spaces` 移除、修正 `active_space`、`save_spaces` / `rebuild_tab_bar` / `update_tab_styles` / `session_save_now`，最后切到存活空间并 `dbg_ui!` 记 `[rmb-space] removed finished AI task space id=<id>`。**不碰用户自己的任何空间和标签**（任务只跟踪自己开的标签）。

**已知边界（如实记录）**：
- 未先 `end` 直接 `start` 新任务：旧任务空间与标签留在浏览器不动，MCP 不再跟踪旧标签（句柄随 `reset_for_new_task` 清空）；建议按「一个任务 `start` → `end`」闭环使用。
- 从未 `start` 直接 `end`（`space=0`）：按 `keep` 分支逐个关本会话开过的标签，不涉及空间，`space.closed=false`；无专门断言。
- `keep` 只接受下标（与 `browser_tabs` 一致），不支持按 URL / label 选；ego 的 `keep` 是托管标签名（`p1`…），语义等价（留哪些交给用户）。

## 4. 护栏断言（`tests/task_semantics.py`，全部已通过）

| 段 | 断言 |
|---|---|
| A | `start` 返回 `space.id>0`、`name`、`state == [space <id> "sem-task-a" ready]`；`open` 后 `state` 带 `; tabs 1 active 0`；`snapshot` 返回 ref 为 `e` 开头（实测 `e1,e2,e3`）；`act`（fill+click）后步骤全 `ok`、DOM 生效、`state` 仍 `ready` |
| B | `eval` 后旧 ref → `stale_ref`；新快照 ref 集合与上一批**不相交**；跨快照旧 ref → `stale_ref`；再快照后导航 → 旧 ref `unknown_ref`；自删按钮（`onclick=this.remove()`）点一次成功、复用其 ref → `stale_ref` |
| A2 | `POST /control/takeover` 后调用 → `user_takeover`；`resume` 后 `state` 回到 `ready`；`POST /control/stop` 后 `browser_task end` → `task_stopped`；`resume` 恢复 |
| C1 | `start sem-keep`（新 id ≠ 旧）→ 开两标签（`tabs 2 active 1`）→ `end keep=[0]` → `kept=[0] closed_tabs=[1] space={id,closed:false} state finished`；`spaces.json` 仍含 `sem-keep`；CDP `/json/list` 仍有该页；`POST /control/space?op=close&id=<id>` → `closed:true` 且 `spaces.json` 移除 |
| C2 | 默认 `end`：`space={id,closed:true}`、`closed_tabs=[0]`、`state finished`；`spaces.json` 无该空间；CDP `/json/list` 中无该 fixture URL 残留 |
| C3 | `end keep=[9]` → 错误含 `keep index 9 out of range`；随后 `snapshot` 的 `state` 仍 `[space <id> "sem-badkeep" ready; tabs 1 active 0]`、空间仍在；再默认 `end` 成功关闭 |
| C4 | 新任务 `start sem-newtask`：`state == [space <new> "sem-newtask" ready]`（无残留 tabs 段）；`open` 后 `tabs 1 active 0`；空间 id 与之前所有 id 不同；`end` 关闭 |

复跑：

```sh
cd D:/AI/workbuddy/rust-mcp-browser
python tests/task_semantics.py \
  target/x86_64-pc-windows-msvc/release/rust-mcp-browser.exe \
  D:/AI/workbuddy/tools/cef-probe/target/x86_64-pc-windows-msvc/release/rmb-shell.exe
# 末行：TASK SEMANTICS OK
```

## 5. 变更文件

| 文件 | 改动 |
|---|---|
| `src/browser.rs` | `AI_TASK_FINISHED`；`SNAPSHOT_JS` 元素绑定 ref（`__rmbRefOf` WeakMap + 单调 `eN`，跨快照/`browser_eval` 保持）；`CLICK_JS` / `FILL_JS` / `UPLOAD_CHECK_JS` / `UPLOAD_HANDLE_JS` 的 ref 判定树（`isConnected` → `stale_ref`，缺表 → `unknown_ref`）；`state_line()` / `reset_for_new_task()` / `finish_task(keep)` |
| `src/main.rs` | `TaskParams.keep`；`with_state` 给 `task/open/snapshot/act/tabs` 结果附 `state`；`browser_task end` 切到 `finish_task` 并加守卫；`start` 成功后 `reset_for_new_task`；工具描述同步 |
| `shell/src/main.rs` | `RmbAiSpaceTask` 增 `op=close`；`close_space_now(id)`；`/control/space` 路由注释 |
| `tests/task_semantics.py` | 新增端到端护栏（A / B / A2 / C1–C4） |
| `docs/task-semantics.md` | 本任务书 |
| `README.md` / `docs/agent-invocation.md` / `skills/rmb-browser/SKILL.md` | 工具表、控制口表、技能规则同步三项语义 |

## 6. 未做 / 后续

- 已随 `0.7.22` 发布（2026-12-27）：生产安装目录（`%LOCALAPPDATA%\Programs\RMBrowser`）已覆盖安装 0.7.22，0.7.22 包含 `0.7.21+` 任务语义代码；版本号、`update.json`、安装包随 0.7.22 同步，仓库提交与推送见交接说明。
- 已随 `0.7.23` 发布（2026-12-27）：§7 AI 任务控制态（任务条常驻/四态/输入屏蔽/空间图标与总览徽标/关空间 409 守卫）随 0.7.23 安装包发布，本机已 `/S` 覆盖安装 0.7.23（哈希一致）。
- 已随 `0.7.26` 发布（2026-12-27）：账号备份改为本机加密转发（服务器只转发、不保存不备份）、品牌统一「RM浏览器 / RMBrowser」、安装目录迁移 `Programs\RMBrowser`；任务语义无变化。
- 已随 `0.7.25` 发布（2026-12-27）：安装升级修复（运行中的旧 `rust-mcp-browser.exe` 改名让位再写新版，AI 工具开着也能升级且不打断会话；改名被拒才结束旧进程），任务语义无变化。
- 已随 `0.7.24` 发布（2026-12-27）：§8 四位专家验收项修复（标签隔离 `/control/tabs`、快照 role/name/截断标记、不静默导入/更新、无痕 NTP、地址栏同步、空间 ownership、任务条重做与「结束任务」、完成闪示 4 s）。
- 未覆盖：多任务并行（同时跟踪两个任务空间）；无 `start` 直接 `end` 的专门用例；`state` 在 `browser_screenshot` / `browser_ocr` 等其余工具上的附加以外的统一化（本次只加在任务/标签/页面读写这 5 个高频工具）。

---

## 7. 补章（0.7.23，2026-12-27）：AI 任务控制态（任务条 / 输入屏蔽 / 空间图标 / 关空间守卫）

> 依据：RM浏览器「AI 任务控制态」吃透（`D:/AI/workbuddy/电脑/rmb浏览器吃透-20261227/`、`ego运行态实测-20261227/`）+ 隔离实例实测 `tools/_tmp/ui_check_0723.py`（`UI CHECK OK`）。

### 7.1 状态模型（驱动源：任务，不是租约）

`ControlState`（`shell/src/main.rs`）：`last_activity_ms` 10 s 租约（安全网）、`taken_over`、`stopped`、`tool`、`task_title`、`task_active`（`POST /control/task?op=start|end`）、`completed_until_ms`（`end` 时有标题则 `now + 2500ms`）。`GET /control/state` 返回 `{busy, takenOver, stopped, taskActive, completed, task, tool}`；`completed` 为 `completed_until_ms > now`。

| 态 | 判据（`control_snapshot`） | 任务条文案 / 按钮（`pill.rs`） | 页面输入 |
|---|---|---|---|
| Busy | `task_active || busy`（且未 taken/stopped/completed） | `Agent 正在控制`（蓝旋转环 + 白星）｜`接管`｜`终止任务` | 页面区鼠标/键盘被屏蔽（`shield` + `on_pre_key_event`），任务条/地址栏/标签栏可用 |
| Taken | `taken_over` | `你正在控制`（灰静止环）｜`交还给 Agent`｜`终止任务` | 页面恢复正常 |
| Stopped | `stopped` | `任务已终止`（红静止环）｜`恢复 AI` | 页面恢复正常 |
| Completed | `completed_until_ms > now`（2.5 s） | `任务已完成`（绿星，**无按钮、不可点**） | 页面正常；到期清标题、收条、图标/徽标复位 |

- `/control/activity`：在 `taken_over` 时只记 `last_activity_ms` 不延租；否则续租 10 s。
- `/control/takeover`：仅 `task_active || busy` 时置 `taken_over=true`（否则 409 语义不变：`{ok:false}`）。
- `/control/stop`：只置 `stopped=true`（不动页面/空间/窗口）；`/control/resume`：清 `taken_over`/`stopped`，`task_active` 时 `last_activity_ms=now`（回到 Busy、标题保留），否则回空闲。
- `/control/task?op=end`：`stopped`/`taken_over` 时不动任务条；否则清 `task_active` 与租约，若有 `task_title` 置 `completed_until_ms=now+2500`（完成闪示），否则立即隐藏。
- `control_input_locked() = (task_active || busy) && !taken_over && !stopped && !completed`。

### 7.2 鼠标 / 键盘屏蔽（`shell/src/shield.rs`）

- **为什么不是透明子窗**：本机 CEF 顶层窗下 `CreateWindowExW(WS_EX_LAYERED…)` 返回 NULL（`GetLastError=0`），创建后再 `SetWindowLong`/`SetLayeredWindowAttributes` 也失败 → 改为 `SetWindowsHookExW(WH_MOUSE_LL)`。
- **拦截范围**：仅当 `locked`（上表 Busy）时 armed；`blocked_at(pt)` = `ScreenToClient(parent)` 落在 page rect（`tab_bar` 以下到 content 底，按客户区比例换算）且 `WindowFromPoint(pt)` 类名 ∈ `Chrome_RenderWidgetHostHWND / Chrome_WidgetWin_1 / Chrome_WidgetWin_0 / Intermediate D3D Window` → 吞掉 button/wheel 消息（返回 1），其余放行（任务条、地址栏、标签栏、其它进程）。
- **提示**：光标在被锁页面时气泡 `Agent 正在控制 · 点「接管」可自己操作`（复用 `bubble.rs` 位置跟随）。
- **键盘**：`RmbKeyboardHandler::on_pre_key_event` 末尾 `if control_input_locked() { return 1; }`（Esc 关总览、Ctrl 快捷键、F11 仍先处理）。
- 非 Busy 时 `shield::update(false, …)` 立刻 unhook；`apply_control_ui` 每 200 ms 由 poller 重算并调用。

### 7.3 任务条与图标

- `pill.rs`：`PillMode::{Busy,Taken,Stopped,Completed}`；文案常量 `Agent 任务 / Agent 正在控制 / 你正在控制 / 任务已终止 / 任务已完成`，按钮 `接管 / 交还给 Agent / 恢复 AI / 终止任务`；`show_stop = matches!(mode, Busy|Taken)`；主按钮宽度取三个文案最大值（`primary_button_text_width`），条宽恒定；`Busy` 时 `SetTimer(80ms)` 推进 `anim_phase 0..8` 重绘旋转环，其他态 `KillTimer`；`GDI` 用 `GetStockObject(NULL_PEN)` 去黑框；`Completed` 时 `interactive=false` 不绘分隔线/按钮、`hit_button → 0`；`pill::raise()` 每次显示置顶。
- 顶栏空间图标 ▦（`update_space_button`）：停止红 `#F28B82` / 接管灰 / 控制中 `#1A73E8`↔`#8AB4F8` 320 ms 脉冲 / 完成绿 `#81C995`（新图标 `shell/src/icons/e8a9_{1a73e8,8ab4f8,f28b82,81c995}_16.png`）。
- 总览页（`overview_page.rs`）：`render_with_status(spaces, ai_status)` → 顶部 `.ai-state.{busy|taken|stopped|completed}` 徽标（CSS `@keyframes aiPulse`，暗色覆盖）。

### 7.4 关空间 / 关标签守卫

- `POST /control/space?op=close`：`stopped` / `taken_over` / `task_active || busy` → `409 {"ok":false,"closed":false,"error":"…"}`；成功 `200 {"ok":true,"id":N,"closed":true}`（`N` 不存在或仅剩最后空间仍 409）。
- MCP `finish_task`：先 `POST /control/task?op=end`，再 `POST /control/space?op=close`（顺序反了会被 409 拒）。
- `finish_removed_tab`：顺序 `next_active → next_space → fallback_space（switch_space_now，必要时开一个新标签页）→ 仅单空间且无其它空间才关窗`（删除原无条件 `window.close()` 兜底）。
- `switch_space_now`：目标空间 `active_id` 为空但 `tabs` 非空 → 取首个标签；`close_space_now` 不再补开新标签页（修复关闭空空间双开 New Tab）。
- 护栏：`tests/task_semantics.py` A2 段（busy 关空间 409、接管/终止/恢复语义、`browser_task end` 与 `browser_snapshot` 报 `task_stopped`）+ UI 探针 `tools/_tmp/ui_check_0723.py`。

### 7.5 变更文件（0.7.23）

| 文件 | 改动 |
|---|---|
| `shell/src/shield.rs`（新） | `WH_MOUSE_LL` 低级钩子 + 命中区白名单 + 气泡提示 + `init/update/is_visible/hide` |
| `shell/src/pill.rs` | 四态、文案/按钮、旋转计时器、恒宽主按钮、图标重绘、`Completed` 不可点、`raise()` |
| `shell/src/main.rs` | `task_active`/`completed_until_ms`、`/control/task`、`takeover/stop/resume/activity` 语义、`/control/space` 409 守卫、`update_space_button` 脉冲、`on_pre_key_event` 吞键、总览徽标 `overview_ai_status`、`switch_space_now`/`close_space_now`/`RemovePlan.fallback_space` |
| `shell/src/overview_page.rs` | `render_with_status` + `.ai-state` 样式/暗色 + 单测 `status_chip_only_for_known_states` |
| `src/browser.rs` | `finish_task` 先 `task?op=end` 再 close space；文案「交还给 Agent」；拉起壳 `CREATE_BREAKAWAY_FROM_JOB` |
| `tests/task_semantics.py` | A2 段新增控制态断言（409 守卫、`taskActive`/`completed`、stop 后 CDP 标签不变） |
| `shell/src/icons/e8a9_*.png` ×4 | 空间图标脉冲/状态色 |

---

## 8. 补章（0.7.24，2026-12-27）：四位专家验收项修复

> 依据：交付验收官 / 测灵 / 露娜 / 验真真四份验收报告 + 《任务书 · RM浏览器缺陷与债（2026-12-27）》T1–T8；隔离实测 `tests/task_semantics.py`（`TASK SEMANTICS OK`）、`tests/smoke.py`（`SMOKE OK`）、`tools/_tmp/ui_check_0723.py`（`UI CHECK OK`）、壳单测 68 passed。

### 8.1 T1 / D-01：标签隔离（`/control/tabs` 白名单 + 唯一匹配）

- **根因**：CDP `Target.getTargets` 只按浏览器进程返回全部 page target，没有 Space 概念；`browser_tabs list` 原来把「未绑定到 AI 标签表的 page target」全部当 AI 标签吸进来，用户当前空间 / 其它空间的标签因此泄漏给 AI。
- **壳只读路由**：`GET /control/tabs?space=<id>`（UI 线程 `RmbSpaceTabsTask`，4 s 超时）返回 `{ok, space, name, origin, ownership, tabs:[{index,id,url,title,active}]}`。`url` 取 `browser.main_frame().url()`（真实地址，不用 `TabEntry.url` 缓存）；`space` 缺省取当前空间；空间不存在 / 非当前 404；任务超时 504。
- **MCP 认领规则**（`src/browser.rs` `control_space_tabs` + `tab_urls_match`）：`browser_tabs list` 与 `create_attached_tab` 先取壳返回的本空间 URL 名单（`RMB_SHELL_PATH` 同位壳的 `/control/tabs`，2 s 超时），只对「未知 page target 中 URL 与名单相等（trim、去尾 `/`、非空）」的目标 attach，且**必须唯一匹配**——0 个或 >1 个都不认领；已绑定标签按所属空间归属。用户其它空间 / 手动打开的标签永不进入 AI 标签表。
- `browser_tabs close index=N`：先判 `i >= len → out of range`，再判最后标签 `refusing to close the last tab`。
- **回归**：`tests/task_semantics.py` D 段（隔离实例开两个空间/手动标签，断言 `browser_tabs list` 只见本任务标签）；`tests/smoke.py` 覆盖 15 个工具。

### 8.2 UX-03 / 04 / 05：快照契约补强

`SNAPSHOT_JS` 输出（`src/browser.rs`）：

- 顶层新增 `elements_total`（实际可交互元素总数，不受 `limit` 影响）、`text_len_total`（页面文本总长）、`text_truncated`（文本是否被截断）、`refs_note`（说明 ref 在下次快照 / eval / 导航后作废）；原 `count` 语义不变（本次返回的元素数）。
- 每个元素新增 `role`（可访问角色推断：button / link / textbox / checkbox / radio / combobox / heading / img / generic 等，取显式 role / 标签名 / type）与 `name`（按 aria-label → aria-labelledby → placeholder → label → title → value → 文本的顺序取，截 80 字）；指针式 `ref`（`eN`）规则不变。
- 空间名口径统一（D-04 / UX-02）：`browser_task` 状态行 `state_line` 的标题截 24 字（`.take(24)`），与壳 `clamp_space_name` / `space.name` 一致。

### 8.3 T5 / T6 / T7：启动、隐私与地址栏

- **启动不静默导入 / 不静默联网**：`on_context_initialized` 不再调用 `start_update_check()` / `start_import_check()`（两函数已删除）；更新检查只由手动入口（工具栏「检查更新」、标签栏 `▾` 菜单、总览顶栏、设置窗口）触发。
- **导入分项授权**：书签管理器的 `⇣ 导入其它浏览器` → `run_import_now("bookmark-manager", true, false)` 只导书签；密码库的 `Import` → `run_import_now("vault-button", false, true)` 只导密码；MCP `browser_import` 显式调用（`what=bookmarks|passwords|all`）。首启不再自动读 Edge 书签 / 明文密码。
- **无痕新标签页**：`ntp::prepare_private` 生成 `newtab-private.html`（不渲染「常用站点」书签卡片，只显示「无痕浏览中：不显示你的书签与常用站点。」）；`prepare_variant(profile_dir, incognito)` + `resolve_nav_url` 按当前空间 `is_incognito` 选择 variant；`is_ntp_file_url` 同时识别 normal / private 两件。
- **地址栏**：新标签页的本地 `file:///…/newtab.html?v=…` 在地址栏显示为空（`show_tab_in_content` / `handle_address_change` / `visible_url`）；`on_load_end` 主帧新增 `sync_address_bar_from_frame(browser, &frame_url)`，在 CDP / 外部导航（含错误页）后同步 `tab.url`、地址栏文本与星标状态且不重复记历史（实测 CDP 导航 `http://127.0.0.1:9/` 后地址栏回显该地址、标签保持）。

### 8.4 UX-06：空间归属 ownership

- `SpaceState` / `SavedSpace` 增 `origin`（`user` / `agent`）与 `ownership`（`user` / `agent` / `agentDelegatedToUser`；旧 `spaces.json` 缺字段反序列化为默认 `user`）。
- `POST /control/space?op=new&title=…`（agent 任务）建 `origin=agent, ownership=agent`；用户新建 / 重命名为 `user/user`。
- `POST /control/space?op=keep&id=N`（新增）：把空间置 `ownership=agentDelegatedToUser` 并持久化；MCP `finish_task(keep:[…])` 后若空间保留（`closed=false`）即调用，返回 `space:{id,closed,ownership}`；`browser_task start` 返回 `space:{id,name,origin,ownership}`；`GET /control/tabs` 同带。
- 总览页（`overview_page.rs`）`OverviewSpace` 增 `ownership`，卡片左下渲染 `.badge.owner`：`agentDelegatedToUser` → 「AI 留下」、`agent` → 「AI 任务」。

### 8.5 T8 界面小项 + 任务条重做

- ① 工具栏「检查更新」由文字按钮改为图标按钮（文案空、tooltip 保留），1280 宽不再截断。
- ② 模式按钮 `⌄` 提示缩短，历史面板打开时 tooltip 置空，不再压地址栏不消失。
- ③ 历史 & 搜索面板新增「空间」分区（`hist_space_rows`：名称 + 标签数 + 无痕/当前标记，`HistAction::SwitchSpace` 点击切换）；0 历史时显示明确空态「还没有历史记录」。
- ④ 任务条 Stopped 态新增「结束任务」按钮（`PillAction::Dismiss` → `pill_dismiss_action()` 清 `stopped/taken_over/task_active/last_activity_ms/pointer/completed_until_ms/task_title` 并刷新 UI，标签 / 空间保留）；Stopped 布局 = `任务已终止｜结束任务｜恢复 AI`。
- ⑤ 完成闪示 `COMPLETED_FLASH_MS` 4000 ms（原 2500 ms）。
- **任务条视觉重做（纯 GDI，`shell/src/pill.rs`）**：深色垂直渐变胶囊底（`GradientFill` + 1 px 冷色描边 + 进度条裁切圆角）；图标 = 外发光 + 渐变圆盘 + 1 px 亮边 + 8 点环（Busy 3 点彗尾旋转 80 ms 重绘）+ 四角星；按钮改为实心药丸：接管 = 中性灰渐变、交还给 Agent / 恢复 AI = 蓝色渐变 `(86,150,246)→(44,104,224)`、终止任务 = 暗红描边红字、结束任务 = 中性灰，hover 提亮；按钮高度 30 px（随 DPI 缩放），主按钮宽取三个文案最大值、任务条总宽恒定不跳位。

### 8.6 变更文件（0.7.24）

| 文件 | 改动 |
|---|---|
| `shell/src/pill.rs` | `GradientFill` / 圆角 / 渐变药丸重绘；`PillAction::Dismiss`、`show_dismiss`、`debug_rects()` |
| `shell/src/main.rs` | 新路由 `/control/tabs`、`/control/dev/ui`、`/control/dev/pill`；`sync_address_bar_from_frame`；删启动更新/导入；`op=keep`；`hist_space_rows` / 空态；`update_mode_button` tooltip；工具栏检查更新图标按钮；`COMPLETED_FLASH_MS=4000`；`pill_dismiss_action`；`SpaceState/SavedSpace` origin/ownership |
| `shell/src/ntp.rs` | 无痕 `newtab-private.html`、`prepare_variant`、`is_ntp_file_url` 双件 |
| `shell/src/overview_page.rs` | `OverviewSpace.ownership` + `.badge.owner` |
| `src/cdp.rs` / `src/browser.rs` | `PageTarget` / `page_target_infos`；`control_space_tabs` + 唯一匹配；`create_attached_tab`；`close` 越界优先；`finish_task` keep → `op=keep` + `space.ownership`；`SNAPSHOT_JS` role/name/总数/截断标记；`state_line` `.take(24)` |
| `src/main.rs` | 工具描述同步（snapshot 字段、import 非自动、tabs list 仅 AI 空间）；`browser_task` 返回 origin/ownership |
| `tests/smoke.py` / `tests/task_semantics.py` | 15 工具、`free_port`、临时 profile、`RMB_CDP_PROBE_PORTS` 死端口、`RMB_UPDATE_URL=""`、`kill_tree`、settle；D 段隔离与长标题断言；ownership 断言 |
| `README.md` / `docs/*` / `shell/README.md` / `site/README.md` | 0.7.24 口径同步 |



---

## 9. 补章（0.7.32，2026-12-28）：任务空间对齐 ego（弹窗归位 / 共享登录态 / 空空间清理 / 需要你处理 / MCP 对齐壳）

> 依据：`桌面高地/ICP备案-rmbuddy-20261228/对比分析-RM浏览器vs-ego-窗口与空间-20261228.md`、`任务书-0.7.32-任务空间对齐ego-20261228.md`。

### 9.1 弹窗归位（P0-1）

- `on_popup_browser_view_created` 不再无条件 `register_new_tab`：用父 `BrowserView` 的 browser id（及视图指针兜底）在全部 Space 的标签里查来源 Space（纯函数 `resolve_popup_owner`）。
- 来源是 Agent Space → `register_agent_tab(space_id, popup, url)`（进该 Agent 窗、标题/地址同步）；来源是用户 Space → 新 `register_new_tab_in_space_ex(space_id, …)`（主窗当前 Space 才加标签条并激活，其它 Space 只加 tab 条目 + `session_save`，不切主窗）；查不到来源才回退主窗 `active_space`。
- 回调里 UI 正被借用（重入）时投递 `RmbPopupRegisterTask` 延后一个 UI turn，不直接可变借用。

### 9.2 登录态共享（P0-2）

- 普通 Space 不再 `create_space_context`（`space_cache_dir` 一并移除），`SpaceState.context` 恒为 `None` → `create_browser_view(url, None)` 用 CEF 全局 context：同一 profile 下所有 Space 共享 cookie / localStorage / 登录态；启动时对 `request_context_get_global_context()` 调 `grant_loopback_network`。
- 无痕仍用 `create_incognito_context`（内存 context），不共享。
- 启动一次性迁移：旧 `<profile>/space-<id>` 与 `<profile>/spaces/` 目录挪进 `<profile>/spaces.bak-<stamp>/`（先写 `spaces.json.bak-<stamp>`，不删除，主 profile 数据不动）。

### 9.3 空空间清理（P0-3）

- 启动过滤 `spaces.json`（纯函数 `filter_saved_spaces` + `session.json` 标签计数）：`origin=user && name="Agent 任务"` 且 0 标签 → 丢；其它 0 标签且非当前、非 agent/委托、非唯一空间 → 丢；`agent&&agent` 仍按原逻辑在恢复循环丢弃；`agentDelegatedToUser` 保留；至少留 1 个空间。丢弃前备份 `spaces.json.bak-<stamp>`，`rmb_log!` 列出被清理 id/name。
- 运行期：非当前、非 agent 的 Space 关掉最后一个标签 → `should_recycle_space` 为真 → `close_space_now(id)` 回收；Agent Space 仍由 end/关窗回收。
- 总览只渲染有标签 / 当前活跃或 needsUser 的 AI 任务 Space / 「AI 留下」Space；`OverviewSpace.index` 保留原 `ui.spaces` 槽位做 `rmb-overview://space|close/<index>` 链接。

### 9.4 MCP 对齐壳（P0-4）

- `AI_SPACE_ID` 只是缓存：`ensure_started`（attach/launch 后）与 `create_attached_tab` 开头读 `GET /control/state`（`taskSpace/taskTitle/taskActive/needsUser`），空间仍存在（`/control/tabs?space=` 200）且任务活跃时 adopt；MCP 重启不新建、不关旧标签。
- `browser_task start`：缺省标题依次取 `RMB_TASK_TITLE` → 壳当前 taskTitle → `AI 任务 <yyyy-MM-dd HH:mm>`（不再「Agent 任务」）；同名活跃任务空间复用（`/control/space?op=new` 前先查壳状态），新空间才清空会话标签表；`op=new` 才新建并清理 stale 任务空间。
- 首个 `browser_open` 无任务空间时，用 URL 域名短名（≤24 字）新建任务空间。
- 壳 `create_ai_space_now` 缺省名 fallback 改为 `AI 任务 HH:MM`（本地时间）。
- `browser_task end` 在 needsUser 时被守卫拒绝 `user_handoff`（不在用户手里关空间）。

### 9.5 「需要你处理」交接态（P1）

- `ControlState.needs_user`；`POST /control/task?op=handoff`（置 true，task_active 保持）、`op=resume`（清回 Busy）；`start`/`end`/`stop`/`takeover`/`/control/resume`/关 Agent 窗/关任务空间也清。`GET /control/state` 增 `needsUser`（并带 `taskSpace`/`taskTitle` 别名）。
- 四态矩阵（含 handoff）：
  | 态 | 判据 | Agent 窗底栏 | 总览卡片 | ▦ Space 按钮 |
  |---|---|---|---|---|
  | Busy | `task_active` 或 `busy`，且未 taken/stopped/needs_user | Agent 正在控制｜接管｜终止任务 | Agent 正在控制（蓝标） | 蓝色脉冲 |
  | Taken | `taken_over` | 你正在控制｜交还给 Agent｜终止任务 | — | 灰 |
  | Stopped | `stopped` | 任务已终止｜恢复 AI | — | 红 |
  | NeedsUser | `needs_user` | 需要你处理｜接管｜终止任务 | 需要你处理（黄标） | 红色 + ● 红点 |
  | Completed | `completed_until_ms > now` | 任务已完成 | — | 绿 |
- 总览页头去掉全局「Agent 正在控制」徽标；卡片 `state`：`needs_user` → 「需要你处理」，`agent` → 「Agent 正在控制」，否则沿用 ownership 徽标（「AI 留下」/「AI 任务」）。
- MCP：`browser_task action=handoff`（返回 `{ok, action:"handoff", task, needsUser:true, space:{id,name}}`）；handoff 期间除同标题 `start` 外的工具调用与 `end` 返回 `-32600 user_handoff: …`；工具描述与 `state` 行同步。

### 9.6 变更文件（0.7.32）

| 文件 | 改动 |
|---|---|
| `shell/src/main.rs` | 弹窗归属（`resolve_popup_owner` / `popup_owner_lookup` / `register_popup_tab` / `register_new_tab_in_space_ex` / `RmbPopupRegisterTask`）；共享全局 context + `grant_loopback_network`；`migrate_space_dirs` / `backup_spaces_json`；`filter_saved_spaces` / `session_tab_counts` / `session_active_space`；`should_recycle_space`；`needs_user` 状态机（`apply_control_task_op`）与 `/control/task?op=handoff|resume`；总览过滤与 `state`；`update_space_button` 红点；Agent 底栏 needsUser 文案；`create_ai_space_now` 默认名 |
| `shell/src/overview_page.rs` | `OverviewSpace.index/state`；去掉页头全局 chip；卡片状态徽标（需要你处理 / Agent 正在控制）；单测更新 |
| `shell/src/backup.rs` | `local_stamp()` / `local_hhmm()` |
| `src/browser.rs` | `USER_HANDOFF_MSG`；`ControlAck.needs_user`；`ShellTaskState` / `shell_task_state` / `adopt_shell_task_space`；`default_start_title` / `derive_task_title_from_url` / `current_task_title` 新缺省；`new_ai_space` 复用；`create_attached_tab`/`ensure_started` adopt；`control_block`/`finish_task` needsUser 守卫 |
| `src/main.rs` | `guard_takeover` needs_user；`browser_task action=handoff`；`start` 默认标题与复用不重置标签；描述/instructions 同步 |
| `tests/task_space_isolation.py` | 新端到端回归（A 迁移 / B 弹窗同空间 / C cookie 共享 / D handoff / E MCP 重启 adopt） |
| `README.md` / `shell/README.md` / `docs/agent-invocation.md` / `docs/RMB浏览器-安装与使用.txt` / `skills/rmb-browser/SKILL.md` | 空间模型、共享登录态、弹窗同空间、空空间回收、handoff/needsUser 口径同步 |

---

## 10. 补章（0.7.33，2026-12-28）：人机互斥（输入锁）与「需要你处理」真接管

> 依据：`任务书-0.7.33-人机互斥与真接管-20261228.md`、`回报-0.7.32-任务空间对齐ego-20261228.md`（用户验收 0.7.32 指出 Agent 窗底栏写着「Agent 正在控制」但人照样能点页面/打字/滚轮）。
> 口径：ego TaskSpace ownership —— 同一时刻只有一个控制者；`user_control` 期间 Agent 必须等用户交还。

### 10.1 锁定条件（纯函数 `agent_owns_input(snap)`）

`ControlSnap` 五态（`task_mode` 单一来源：2 Stopped / 3 Taken / 5 NeedsUser / 4 Completed / 1 Busy）：

| mode | 判据 | 底栏 | 页面输入 |
|---|---|---|---|
| 1 Busy | 默认（`task_active` 或租约热，且未 taken/stopped/needs_user/completed） | Agent 正在控制｜接管｜终止任务 | **锁**（仅 `task_space` 的 Agent 窗页面区） |
| 2 Stopped | `stopped` | 任务已终止｜恢复 AI | 不锁 |
| 3 Taken | `taken_over` | 你正在控制｜交还给 Agent｜终止任务 | 不锁 |
| 4 Completed | `completed && !task_active && !busy` | 任务已完成（无按钮） | 不锁 |
| 5 NeedsUser | `needs_user` | 需要你处理｜接管｜终止任务 | **不锁**（要能扫码/填表/选复选框） |

`agent_owns_input(snap) = task_space != 0 && (task_active || busy) && !taken_over && !stopped && !needs_user && !(completed && !task_active && !busy)`；**无 Agent 任务窗（`task_space == 0`）时不锁任何窗口**。

### 10.2 鼠标盾（`shell/src/shield.rs`，0.7.27 复活但限定 Agent 窗）

- **作用范围**：只锁 `task_space` 对应 Agent 窗的**页面内容区** —— 该窗 `content` 视图的 `bounds_in_screen()` 换算成物理屏幕像素（每次 `apply_control_ui()` 现算；控制 poller 把该窗物理矩形纳入变更键，移动/缩放/最大化/DPI 变化 ≤1 tick 跟随；窗口销毁/最小化即 disarm）。**底栏「接管 / 终止任务」、顶栏标签条/地址栏、主窗、其它应用一律不挡。**
- **命中判定**（纯函数 `shield::blocks_point(pt, rect, owner, hit_root, hit_class)`，Linux 也可单测）：`pt` 在 rect 内 **且** `GetAncestor(WindowFromPoint(pt), GA_ROOT) == owner`（命中属于被锁 Agent 窗的顶层 HWND，主窗命中永不拦）**且** class ∈ `PAGE_CLASSES`（`Chrome_RenderWidgetHostHWND` / `Chrome_WidgetWin_1` / `Chrome_WidgetWin_0` / `Intermediate D3D Window`）。
- **拦截范围**：左/右/中键 down/up/dblclick、横/纵滚轮、X 键 → 返回 1 丢弃；`WM_MOUSEMOVE` 放行（hint 跟随）。
- **反馈（不静默）**：
  1. 顶层可穿透提示气泡（`bubble::show_hint` / `hide_hint`，独立 `RmbAgentHint` 顶层 `WS_POPUP` + `WS_EX_TOOLWINDOW|NOACTIVATE|TOPMOST|TRANSPARENT|LAYERED`，`WM_NCHITTEST → HTTRANSPARENT`）跟随光标显示 `Agent 正在控制 · 点「接管」可自己操作`（主窗子气泡跨不了顶层窗，故新建独立弹窗；不是会吞整窗输入的 CEF Views overlay）；
  2. 同时 Agent 底栏状态闪示 `Agent 正在控制 · 点「接管」解锁` 约 1.6 s（`note_shield_block` → `ControlState.shield_hint_until_ms`，同一波点击不续期）。
  （0.7.33 未做「禁止光标」：CEF 页面每次移动会发 `WM_SETCURSOR` 覆盖 hook 里的 `SetCursor`，不可靠；改用 1+2。）
- **日志**：`[rmb-shield] arm rect=(x,y,w,h) owner=0x…`（变化时限频）、`[rmb-shield] disarm`、`[rmb-shield] blocked at (x,y) msg=0x…`（≤1 次/秒）。调试口 `GET /control/dev/shield`（仅 `RMB_DEBUG_UI=1`）返回 `{ok, armed, rect, owner}`。
- **即时切换**：`apply_control_ui()` 每次动作后调用（接管/终止/交还/handoff/resume/end/关窗/关空间），状态一变立即 arm/disarm。

### 10.3 键盘锁（按 browser 归属）

- `page_key_locked(browser_id) = agent_owns_input(snap) && space_of_browser(browser_id) == snap.task_space`；`RmbKeyboardHandler::on_pre_key_event` 用事件 `browser.identifier()` 判定，锁定时 `return 1`。
- **主窗页面永远不吞**；地址栏 / 标签栏 / 底栏按钮是 CEF Views 控件，不受页面 keyboard handler 影响，锁定时照常可用（能点「接管」、Tab 焦点可走到底栏）。
- 壳快捷键仍先处理：`Esc` 关总览、`Ctrl+F/H/J/P/N`、`Ctrl+Shift+T`、缩放 `Ctrl+=/-/0`、`F11`。**锁定时连 `F5` / `Ctrl+R` / `F12` / `Ctrl+Shift+I` 一起吞**（防止误刷新冲掉 Agent 正在填的表单）。
- **0.7.36 补充**：这条只锁了 keydown。Windows 每个按键另发 `WM_CHAR`（输入法走 `WM_IME_*`），字符仍会漏进页面 —— 字符路径的拦截见 **§13**（CEF 统一输入处理器 + 页面子窗子类化）。

### 10.4 接管状态矩阵（纯函数 `apply_primary_action(st, busy, now)`）

| 当前 mode | 状态文字 / 主按钮 | 点主按钮后 |
|---|---|---|
| 1 Busy | Agent 正在控制 / 接管 | `taken_over=true` → mode 3「你正在控制｜交还给 Agent」；AI 调用拒 `user_takeover` |
| 3 Taken | 你正在控制 / 交还给 Agent | `taken_over=false` → 回 mode 1（任务仍 active，租约刷新）；AI 可继续 |
| 5 NeedsUser | 需要你处理 / 接管 | **`taken_over=true, needs_user=false` → mode 3「你正在控制」**；AI 调用拒 `user_takeover`（修 0.7.32 缺陷：曾清 needsUser 回到 Busy） |
| 2 Stopped | 任务已终止 / 恢复 AI | 清 `stopped`，任务仍 active → 回 Busy 并刷新租约；无任务 → 清标题/租约 |
| 4 Completed | 任务已完成 / 无主按钮 | 无操作 |

- `POST /control/takeover` 与底栏「接管」共用 `apply_takeover(st, busy)`（`!stopped && (task_active || busy)` → `taken_over=true, needs_user=false`）。
- `POST /control/task?op=resume` 仍清 `needs_user` 回 Busy（MCP 语义不变，用于恢复路径 A）。

### 10.5 两条恢复路径（handoff → 继续）

- **A. 用户直接操作后 AI 同标题 `start`**：Agent `browser_task action=handoff`（`needsUser=true`，页面**不锁**）→ 用户直接操作页面（扫码/填表/点选）→ 用户告诉 AI 好了 → AI `browser_task action=start`（同标题）→ 壳清 `needs_user` 回 Busy，原页面保留。`/control/task?op=resume` 等价于壳侧这条路径。
- **B. 用户点底栏「接管」**：Agent `handoff` → 用户点底栏「接管」→ **mode 3「你正在控制」**（`takenOver=true, needsUser=false`）→ AI 的 `start`（以及其它工具）被拒 `user_takeover` → 用户点「交还给 Agent」→ 回 Busy → AI 才能继续（ego 口径：用户接管的控制权要用户自己交还）。

### 10.6 绕过盾的入口（P1）

- 锁定期间用户在 Agent 窗**地址栏回车导航 / 点后退、前进、刷新** → `agent_chrome_takeover(dw_id)` 视为用户接管：置 `taken_over`（mode 3），盾立刻解除，AI 调用拒 `user_takeover`（直到用户点「交还给 Agent」）。地址栏不会绕过盾让 Agent 盲跑。
- Agent 窗只有一个标签 chip（`build_detached_chrome` 单标签条，无「+」/多标签切换），点它只把焦点还给页面视图，不构成绕过；右键菜单（页面内）被盾/键盘锁挡住。
- 用户点 Agent 窗关闭按钮 / 主窗 ▦ Space 总览：允许（最终控制权在用户）；关 Agent 窗按既有逻辑清任务/解锁。
- 多 Agent 窗（历史遗留）：只锁 `task_space` 对应的那个；无痕窗 / 普通用户空间不受影响。

### 10.7 变更文件（0.7.33）

| 文件 | 改动 |
|---|---|
| `shell/src/shield.rs` | 去掉 `#![allow(dead_code)]` 与「kept for reference」注释；跨平台纯函数 `blocks_point` + `PAGE_CLASSES` / `HINT_TEXT`；Windows 实现改为「物理屏幕 rect + 归属顶层 HWND」的 `WH_MOUSE_LL` 钩子（`armed()` / `update(show, rect, owner)`）、限频日志、hint 跟随与 `note_shield_block` |
| `shell/src/bubble.rs` | 顶层可穿透提示弹窗 `RmbAgentHint`（`show_hint` / `hide_hint` / `ensure_hint`，`state_for` 同时服务主窗子气泡与顶层 hint） |
| `shell/src/main.rs` | `task_mode` / `agent_mode` / `control_mode` / `agent_owns_input` / `space_of_browser` / `page_key_locked` / `apply_takeover` / `apply_primary_action`；`ControlState.shield_hint_until_ms`、`ControlSnap.shield_hint`；`agent_shield_target`、`SHIELD_TARGET_HWND`、`shield_target_window_rect`、poller 变更键、`apply_control_ui` arm/disarm、`sync_agent_windows` hint 状态；`note_shield_block` + `RmbShieldBlockedTask`；`pill_primary_action` / `/control/takeover` 走纯函数；`agent_chrome_takeover` + `RmbAgentChromeTakeoverTask`（地址栏回车/后退/前进/刷新）；`on_pre_key_event` 按 `browser.identifier()` 判 `page_key_locked`；删除 `control_input_locked()` 与 `control_shield_rect()`；`GET /control/dev/shield`；3 条新单测 |
| `tests/agent_input_lock.py`（新） | Windows 真机端到端：A 设防/rect 边界、B 锁定时点页面无效+日志、C 接管 +1 / 交还再锁、D 键盘锁（含焦点输入框）、E handoff 页面可点 + 接管进 mode 3 + `start` 被拒 `user_takeover` + 交还后成功、F 主窗不锁、G 移动窗口 rect 跟随、Z end 解防 |
| `README.md` / `shell/README.md` / `docs/agent-invocation.md` / `docs/RMB浏览器-安装与使用.txt` / `skills/rmb-browser/SKILL.md` | 0.7.33 人机互斥口径同步 |

## 11. 补章（0.7.34，2026-12-28）：原生胶囊任务条接回 + 窗口光效 + 动作气泡

> 依据：`任务书-0.7.34-任务条恢复原样式-20261228.md`（用户 0.7.32/0.7.33 真机对比 ego：① 底栏不如 0.7.27 的悬浮胶囊好看；② ego 有窗口光效和动作气泡，RM 太素）。
> 口径：0.7.33 的状态机、输入锁结论一条不改；只是把「画在哪」换回原生胶囊，并补上纯视觉的特效。

### 11.1 任务条回到原生 GDI 胶囊（`shell/src/pill.rs`）

- Agent 任务窗里 0.7.28 起用的 CEF Views 通栏平条（`AGENT_BAR_*` / `RmbAgent*Button` / `RmbAgentStatusLabel` / `post_agent_action` / `style_agent_window` / `post_agent_restyle`）已删除；`root` 只剩 `chrome.root`，页面占满窗底。
- 胶囊是 `WS_CHILD` 子窗，`pill::init(agent_hwnd, pill_action)` 由 Agent 窗的 `on_window_created` 调用（重复 init 会先销毁旧子窗再绑新父窗）；窗口销毁时 `pill::detach(hwnd)` 解绑并 `rebind_pill_to_main()` 把隐藏胶囊挂回主窗（保持 `pill::dpi_scale()` 有值）。
- 位置：父窗口客户区底部居中、14 DIP 边距（原样式，会盖住页面最底一小条）；`sync_agent_windows()` 每次同步按客户区重算，`pill::update` 只在几何/文案真变时才 `SetWindowPos`。
- z-order：CEF 渲染子窗会压住胶囊 → `update` 里 `SetWindowPos(HWND_TOP)`，`apply_control_ui()` 在盾之后补 `pill::raise()`；poller 仍用 `pill::covered_by_sibling()` 兜底。
- 唯一真源：状态文案/颜色 token 在 `pill.rs`（`STATUS_*` / `status_color()` / `primary_label()` / `primary_accent()`）；`STATUS_SHIELD_HINT`（0.7.33 的「点「接管」解锁」）也搬进 `pill.rs`，Busy 布局按它预留宽度，闪示时胶囊不跳位。

### 11.2 五态映射（纯函数 `agent_pill_view(snap) -> (visible, PillMode, title, status)`）

| 状态 | visible | PillMode | title | status（配色） | 按钮 |
|---|---|---|---|---|---|
| 无任务 / 空闲 | 隐藏 | — | — | — | — |
| Busy（mode 1） | 显示 | Busy | `snap.title`，空 → `Agent 任务` | `Agent 正在控制` 蓝 #8AB4F8（闪示时改 `Agent 正在控制 · 点「接管」解锁`） | [接管] 中性 → `apply_primary_action`；[终止任务] 暗红描边 → `pill_stop_action` |
| Taken（mode 3） | 显示 | Taken | 同上 | `你正在控制` 灰 #A0A8B2 | [交还给 Agent] 蓝 → `apply_primary_action`；[终止任务] |
| Stopped（mode 2） | 显示 | Stopped | 同上 | `任务已终止` 红 #F28B82 | [恢复 AI] 蓝 → `apply_primary_action`；[结束任务] 灰 → `pill_dismiss_action` |
| Completed（mode 4） | 显示（4 s 闪示） | Completed | 同上 | `任务已完成` 绿 #81C995 | 无（闪示，不可点） |
| NeedsUser（mode 5） | 显示 | **NeedsUser** | 同上 | `需要你处理` 琥珀 #FDD663（环/星同色） | [接管] 中性 → `apply_primary_action`（mode 5 → `taken_over=true, needs_user=false` = mode 3）；[终止任务] |

- 胶囊只绑 `task_space` 那个 Agent 窗（`sync_agent_windows` 里按 `w.space_id == snap.task_space && ownership == "agent"` 判定），其它 Agent 窗不显示任务条。
- 按钮回调仍是 `pill_action` → `apply_primary_action` / `pill_stop_action` / `pill_dismiss_action`，不另起状态机；`agent_owns_input` / `page_key_locked` 完全没动。

### 11.3 窗口光效（`shell/src/aura.rs`，仅 windows）

- 形态：`WS_POPUP` 分层窗（`WS_EX_LAYERED | TRANSPARENT | NOACTIVATE | TOOLWINDOW`，`WM_NCHITTEST → HTTRANSPARENT`），`UpdateLayeredWindow` 逐像素 alpha；覆盖 Agent 窗 `content` 视图的物理屏幕矩形并外扩 4px（外沿亮边）。内容是**贴四边的蓝雾**（底部最厚最亮、左右次之、顶部最薄）+ **底部 3 条 / 左右各 1 条起伏亮带**（正弦中心线 + 高斯截面，像极光/水波），页面中心 alpha 0 保证文字清晰。
- 配色/动效 `aura_state(snap) -> Option<AuraStyle>`（= `agent_pill_view` 可见时取 `aura::style_for_mode(agent_mode(snap))`）：

| 状态 | 光环色 | 动效 |
|---|---|---|
| Busy | 蓝 #4C9AFF（亮带 #8CBEFF） | 3.6 s 循环：亮带游走 1 圈 + 呼吸 2 次（1.8 s，0.45↔0.92） |
| Taken | 冷灰蓝 #7C8CF8，低亮度 | 静止（不重绘） |
| NeedsUser | 琥珀 #FDD663 | 2.8 s 循环（呼吸 1.4 s） |
| Stopped | 红 #F28B82 | 静止 |
| Completed | 绿 #81C995 | 静止，随胶囊一起收起 |

- z-order：**不 topmost**，由 `SetWindowPos(hwnd, agent_hwnd, ..)` 插在 Agent 窗正上方（主窗盖住 Agent 窗时一起被盖住，不会把光晕画到主窗上）；0.7.33/0.7.34 的提示气泡与动作气泡是 `HWND_TOPMOST`，永远在光效之上。胶囊是 Agent 窗的子窗、位于光效之下，所以合成时在胶囊矩形处开**羽化孔**（10px），胶囊颜色和点击都不受影响（光效本身 `WS_EX_TRANSPARENT` 点击穿透）。
- 跟随：60 ms tick 用 `GetClientRect` + `ClientToScreen` + 缓存的 content 内边距重算位置（不碰 CEF），移动/缩放/最大化/还原/DPI 实时跟随；最小化/隐藏即隐藏，恢复后由 `apply_control_ui` 重新 `sync`。缩放拖动时先拉伸旧 alpha 图，停手 180 ms 后按新尺寸重算。
- 成本：alpha 图（8 帧动画 + 1 帧静止）按窗口尺寸降采样（≤960×720）一次生成；状态切换只重建 256 项颜色 LUT；每帧只是「查表 → 写 32 位 DIB → UpdateLayeredWindow」。静止状态不重绘，只有 60 ms 的位置 tick。纯 `windows-sys`，无 GDI+ 依赖。
- 与输入盾：aura 是独立顶层窗（`GetAncestor(WindowFromPoint) != owner`）且类名不在 `shield::PAGE_CLASSES`，`blocks_point` 永不挡它；它也不参与任何输入判定。

### 11.4 动作气泡接回 Agent 窗

- `show_pointer_bubble` 去掉「Agent 窗直接 return」；走 `show_agent_pointer_bubble(space_id, vx, vy, label)`：页面内容区取 `agent_shield_target(space_id)`（物理屏幕像素），坐标换算 `屏幕 = 内容区原点 + (vx,vy) × (窗口 DPI / 96)`，右下 +16/+20 并收进页面区。
- 绘制用 `bubble::show_action`（第三个顶层可穿透弹窗，类名 `RmbAgentBubble`，与 `RmbAgentHint` 同款配色/圆角/箭头/字体）：`WS_POPUP + WS_EX_TOOLWINDOW|NOACTIVATE|TOPMOST|TRANSPARENT|LAYERED`，不抢焦点、不挡点击、不进盾的 page 类。
- 与盾提示（`RmbAgentHint`）并存：两者若重叠，动作气泡向下（放不下则向上）让 8px，不叠罗汉。
- 时长沿用 `POINTER_BUBBLE_MS`（1.8 s）；`RmbPointerHideTask` 同时 `hide()` 与 `hide_action()`；连续动作替换文案不闪烁；Agent 窗最小化/隐藏时直接跳过；`/control/pointer` 空 label 兜底改为「正在浏览网页」。

### 11.5 变更文件（0.7.34）

| 文件 | 改动 |
|---|---|
| `shell/src/pill.rs` | 纯函数部分提到跨平台顶层（`PillMode` / `PillAction` / `STATUS_*` / `primary_label` / `status_color` / `primary_accent`），Win32 实现包进 `mod win`；新增 `PillMode::NeedsUser`；`init` 可重绑（先销毁旧子窗）、新增 `detach` / `parent_hwnd` / `screen_rect` / `refresh`；`update` 记住上次几何、无变化不重贴；Busy 预留闪示文案宽度 |
| `shell/src/aura.rs`（新） | 跨平台 `AuraStyle` / `style_for_mode` / `is_animated`；Windows 分层窗 + alpha 图生成 + LUT 合成 + 胶囊羽化孔 + 60 ms 跟随/动画 tick + `sync` / `hide` / `detach` / `debug_state` |
| `shell/src/bubble.rs` | 三个弹窗槽位（`Slot::Child / Hint / Action`）共用一套绘制；新增 `show_action` / `hide_action` / `measure_px`；`state_for` 认三个窗口；动作气泡与提示重叠时让位 |
| `shell/src/main.rs` | `mod aura;`；`agent_pill_view` / `aura_state` 纯函数；`sync_agent_windows` 改驱动胶囊；`apply_control_ui` 增 `pill::raise()` + aura sync/hide + `hide_action`；删 CEF 平条相关代码（`AGENT_BAR_*` / `RmbAgent*Button` / `RmbAgentStatusLabel` / `post_agent_action` / `style_agent_window` / `post_agent_restyle`）；`RmbAgentWindowDelegate` 存 hwnd、创建时 `pill::init`、销毁时 `pill::detach` + `aura::detach` + `rebind_pill_to_main`；`show_pointer_bubble` 走 `show_agent_pointer_bubble`；`/control/pointer` 空 label 兜底；`GET /control/dev/aura`；2 条新单测 + `shield_blocks_point_rules` 补断言 |
| `tests/agent_harness.py` | `agent_button_xy` 改为找 `RmbControlPill` 子窗 + `/control/dev/pill` 真按钮坐标（旧平条公式留作回退） |
| `tests/agent_input_lock.py` / `tests/agent_window_lifecycle.py` | 底栏断言按「页面占满到窗底」更新；点击按钮传 `ctl_port` |
| `README.md` / `shell/README.md` / `docs/agent-invocation.md` / `docs/RMB浏览器-安装与使用.txt` / `skills/rmb-browser/SKILL.md` | 0.7.34 口径同步 |

## 12. 补章（0.7.35，2026-12-28）：Space 悬停预览卡改 ego 样式（圆角卡片 + 真实页面缩略图）

> 依据：`任务书-0.7.35-Space预览卡圆角与真实缩略图-20261228.md`（用户 16:33 截图对比后原话「圆角 缩略图多好看」）。
> 口径：**只换「怎么画」**——hover 触发/隐藏时序、卡片定位、0.7.33 输入锁/键盘锁/接管状态机、0.7.34 胶囊/光环/动作气泡、`/control/*` 接口一条不改。

### 12.1 路线选择（路线 A：Win32 layered 窗口自绘）

- 0.7.32 的预览卡是 CEF Views 拼的 `LabelButton` 条（纯色方块 + 直角 + 1px 面板边框）；CEF Views 画不了圆角、投影和位图，所以整体重写为新模块 `shell/src/space_preview.rs`。
- 选**路线 A**（分层窗 `UpdateLayeredWindow` 逐像素 alpha 自绘），不选路线 B（独立 CEF 小窗渲染 HTML）：① 0.7.34 `aura.rs` 已有同款分层窗先例（`WS_POPUP` + `WS_EX_LAYERED|TRANSPARENT|NOACTIVATE|TOOLWINDOW` + DIB + `UpdateLayeredWindow`），`pill.rs`/`bubble.rs` 有 GDI 字体/圆角先例，照抄即可、零新依赖；② 不新增 CEF 窗口/子进程，hover 没有首帧闪烁和进程成本；③ 缩略图本来就要以位图形式贴进卡片，HTML 路线还得 base64 转 data URL，反而多一跳。

### 12.2 窗口与几何（纯函数 `geom(scale)` / `paint_card`）

- 窗口：`WS_POPUP` + `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST`，类名 `RmbSpacePreview`，`WM_NCHITTEST → HTTRANSPARENT`（点击穿透的第二道保险）。不抢焦点、不进任务栏/Alt-Tab。
- 卡片 440×108 DIP、圆角 22 DIP、1 px 描边；窗口 = 卡片四周各留 26 DIP 投影边（`SHADOW_PAD`），投影下移 6 DIP、~16 DIP 模糊（浅色 alpha 56 / 深色 150）。
- 缩略图 150×88 DIP、圆角 10 DIP、1 px 描边，卡片内垂直居中、左内边距 10 DIP；右侧文字列：空间名 16 px 半粗（行高 22） + 8 px 行距 + 副行 13 px（行高 18），副行 = 14 DIP 站点图标 + 6 DIP 间距 + 标签标题。全部按 `scale = 物理px/DIP` 换算（`geom()` 单测覆盖 1.0/1.25/1.5/2.0）。
- 颜色全部取自 `ui_theme::colors()`（背景/描边/正文/次要文字），深浅主题各一套；降级底 = 空间色 14%（上）→ 4%（下）叠在卡片背景上（`lerp_rgb`）。

### 12.3 缩略图抓取（仅 windows）

- 候选：`EnumChildWindows(主窗)` 收集类名在 `Chrome_RenderWidgetHostHWND`(0) / `Chrome_WidgetWin_0`(1) / `Chrome_WidgetWin_1`(2) / `Intermediate D3D Window`(3) 的可见子窗，再把**主窗本身**作为 (4) 兜底（整窗抓图连同顶栏，但好过没有）；`rank_capture_targets` 过滤「与页面内容区重叠不足一半」（排除工具栏/tab 条），按 (类名优先级, 重叠面积) 排序，最多试 4 个。
- 抓帧：`PrintWindow(hwnd, memdc, PW_RENDERFULLCONTENT=2)`（失败再试 flags=0），DIB 32 位自上而下；`PrintWindow` 不动 alpha，统一按不透明处理。
- 黑图判定 `frame_is_blank`：7×5 采样网格 → 最亮 ≤12（全黑）/ 最亮-最暗 ≤3（单色未绘制）/ 平均 <6（几乎全黑）任一成立即视为失败，换下一个候选。
- 缩放：`downscale_bgra` box 滤波到 `thumb_target_px(scale)`（1x 150×88、1.25x 188×110、1.5x 225×132、2x 300×176，封顶 2x）。
- 预算与缓存 `ThumbCache`：键 `(space_id, tab_id, url, title)`；同键且有帧 → `Reuse`（不重抓）；抓帧耗时 > `SLOW_CAPTURE_MS`(150 ms) → 丢帧并记 slow → 该页 `Fallback`（不再重试）；抓到但空白 → `Fallback`；换空间/标签/URL/标题 → `Capture`。
- 不给 `/control/*` 加接口、不改 `headless.rs`、不另起 CEF 实例、不引新 crate（`shell/Cargo.toml` 只给已有的 `windows-sys` 多开 `Win32_Storage_Xps` 特性，`PrintWindow` 在该模块下；`png` 解码用已有依赖）。

### 12.4 降级（`fallback_for`）

- 抓不到帧时**不退回纯色方块**：圆角缩略图框内画「空间色淡渐变底 + 居中 44 DIP 放大图标 + 下方 11 DIP host 小字」，缩略图 1 px 描边照旧。
- 选什么：有新标签页 → 地球图标 + 「新标签页」；无 host 有标题 → 地球 + 标题；有 host 且有缓存 favicon → favicon + host；有 host 无 favicon → 地球 + host。favicon 走 `favicon::host_key` / `favicon::bytes_for_url`（**只读复用**，抓取策略没动）。
- 副行图标：有 favicon 用 favicon，否则地球（两行都始终有站点元素）。

### 12.5 坐标与兼容

- 卡片位置照旧：Space 按钮（`ui.space_chip`）下方 8 DIP、右移 84 DIP、按主窗客户区收边；CEF 逻辑（DIP）→ 物理像素改走**实时**比例（`tab_bar.bounds_in_screen()` 宽 vs `GetClientRect` 宽，与 `map_screen_point_to_cef` 同一口径，DPI 变化后不会错位），取不到时回退 `pill::dpi_scale()`。`SPACE_PREVIEW_RECT` 仍是 DIP 卡片矩形，供 `update_space_preview` 判定「光标在卡片上」。
- hover 时序 `SPACE_PREVIEW_DELAY_MS`(110 ms) / `SPACE_PREVIEW_LEAVE_MS`(130 ms)、`SPACE_PREVIEW_SINCE`、`schedule_space_preview_tick`、`close_space_preview` 全部保留；关闭主窗时 `space_preview::destroy()`。
- 弃用清理：`SpacePreviewUi` / `ensure_space_preview` / `apply_space_preview_content` / `preview_text_label` / `truncate_chars` / `RmbPreviewBox` / `RmbPreviewWindowDelegate` 删除；`main.rs` 的 `CreateRoundRectRgn` / `SetWindowRgn` / `HWND_TOPMOST` / `WS_EX_TOPMOST` / `SWP_SHOWWINDOW` 导入随之移除。

### 12.6 变更文件（0.7.35）

| 文件 | 改动 |
|---|---|
| `shell/src/space_preview.rs`（新） | 跨平台纯逻辑（几何与 DPI、`ThumbKey`/`ThumbCache`、`frame_is_blank`、`class_rank`/`rank_capture_targets`、`fallback_for`、`downscale_bgra`、`resize_bilinear`、`paint_card`、`colorref`/`lerp_rgb`/`over`）+ `mod win`（分层窗、DIB、`PrintWindow` 抓帧、GDI 文字 + alpha 还原、`show`/`hide`/`destroy`）+ 11 条单测 |
| `shell/src/main.rs` | 删 CEF Views 预览卡全部代码；新增 `main_window_cef_transform` / `cef_to_physical_rect` / `space_preview_info`；`show_space_preview` / `hide_space_preview` / `close_space_preview_window` 改调 `space_preview::{show,hide,destroy}`；`mod space_preview;` |
| `shell/Cargo.toml` | `windows-sys` 加 `Win32_Storage_Xps` 特性（`PrintWindow`） |
| `README.md` / `shell/README.md` / `docs/RMB浏览器-安装与使用.txt` / `skills/rmb-browser/SKILL.md` | 0.7.35 口径同步（Space hover 预览：圆角卡片 + 页面缩略图） |
| `Cargo.toml` / `Cargo.lock` / `shell/Cargo.toml` / `shell/Cargo.lock` / `shell/rmb.rc` | 0.7.34 → 0.7.35 |

## 13. 补章（0.7.36，2026-12-28）：键盘锁补齐**字符输入**（WM_CHAR / IME / 粘贴）

> 依据：`任务书-0.7.36-键盘锁防字符泄漏-20261228.md`（0.7.33 真机 `tests/agent_input_lock.py` 实测：[A][B][C][E][F][G][Z] 全过，**[D] 失败**）。
> 口径：0.7.33 的「谁控制输入」结论一条不改——只是把「锁住」从「只锁 keydown」补成「keydown + 字符输入」，作用域仍只有 `task_space` 那个 Agent 窗的页面。

### 13.1 根因（真机数据，不是推测）

锁定（mode 1）下用 `keybd_event` 向 Agent 页面输入 `xyz`：

- 页面标题 `LOCK:agent N=1 K=3 V=abc` → `LOCK:agent N=1 K=3 V=abcxyz`；
- `K`（页面 `keydown` 计数）**没变** → `on_pre_key_event` 返回 1 确实吞掉了 keydown；
- `V`（`input.value`）**多了 `xyz`** → Windows 把同一次按键另外翻译成 `WM_CHAR`（中文输入法则是 `WM_IME_*` / 上屏结果），0.7.33 从未拦过这条**字符路径**。

### 13.2 两层拦截（同一次改动，范围都只有 Agent 任务窗页面）

**第一层：CEF 统一输入处理器（`shell/src/main.rs` → `RmbInputHandler`）**

- 接 `cef_input_handler_t`（`input_handler()`，CEF 158 里 `keyboard_handler` 已标 DEPRECATED，文档明确「统一处理器的键盘回调先于 `keyboard_handler` 调用」）。
- `on_pre_keyboard_event`：`KEYDOWN` / `RAWKEYDOWN` 一律返回 0（继续交给 `RmbKeyboardHandler`，保住 0.7.33「壳快捷键先处理，再上锁」的顺序）；**`CHAR` / `KEYUP` 且 `page_key_locked(browser.identifier())` → 返回 1**，渲染器收不到这条字符事件。
- `RmbKeyboardHandler::on_pre_key_event` 的早退分支（非 keydown 直接 `return 0`）改成「`page_key_locked` → 1，否则 0」：CHAR 没有壳快捷键，锁定时一律吞。
- 地址栏 / 标签栏 / 胶囊是 CEF Views 控件，**永远不会被「offered to the renderer」**，因此不进这两个回调，锁定期间照常输入。

**第二层：Win32 页面窗子类化（新 `shell/src/char_lock.rs`）**

- 中文输入法的组合/上屏走 `WM_IME_*` 消息而不是渲染器输入管线，第一层看不到，所以再拦一层原生消息：
- 每次 `char_lock::sync(locked, target)`（由 `apply_control_ui` 调用，`target` 与鼠标盾**同一个** `(页面内容 rect, Agent 窗 hwnd)` = 「锁住」唯一真源）：
  - `EnumChildWindows(Agent 窗)` → 类名 ∈ `shield::PAGE_CLASSES`（`Chrome_RenderWidgetHostHWND` / `Chrome_WidgetWin_0` / `Chrome_WidgetWin_1` / `Intermediate D3D Window`）**且** `child_is_page_window(child_rect, page_rect)`（不越过页面内容区顶边、至少一半与页面内容区重叠）的子窗 → 用 `SetWindowLongPtrW(GWLP_WNDPROC)` 装自己的窗口过程，原过程存进 `BOUND: Mutex<Vec<(hwnd, prev)>>`，子类过程用 `CallWindowProcW(prev, …)` 链回去；
  - 不在目标集合里的（锁解除、窗口已销毁、换标签/导航产生的新子窗、换了 Agent 窗）一律还原原过程并移出表；**幂等**，重复调用只会重新枚举 + 自愈（发现 wndproc 被覆盖就重新挂上）。控制 poller 在任务存活期约每 320 ms 重跑 `apply_control_ui`，所以新窗口最迟约 1/3 秒被绑上。
- 子类过程判定只有一个纯函数：`drops_char_message(LOCKED, true, msg)` → 锁定时丢弃并 `return 0`（每轮锁定只在日志里报一次 `[rmb-shield] char blocked at page window msg=0x…`）。
- **丢哪些消息**（`is_char_input_message`）：`WM_CHAR`(0x0102)、`WM_DEADCHAR`(0x0103)、`WM_SYSCHAR`(0x0106)、`WM_SYSDEADCHAR`(0x0107)、`WM_UNICHAR`(0x0109)、`WM_IME_STARTCOMPOSITION`(0x010D)、`WM_IME_ENDCOMPOSITION`(0x010E)、`WM_IME_COMPOSITION`(0x010F)、`WM_IME_CHAR`(0x0286)、`WM_PASTE`(0x0302)。
- **明确不丢**：keydown/keyup（0.7.33 键盘锁 + 壳快捷键管）、鼠标消息、以及 IME **状态**消息（`WM_IME_SETCONTEXT` / `WM_IME_NOTIFY` / `WM_IME_CONTROL` / `WM_IME_REQUEST` —— 丢了会破坏输入法状态机而不是文本）。

### 13.3 作用域红线（对照 0.7.33）

| 对象 | 锁定时 | 依据 |
|---|---|---|
| Agent 窗**页面**（`task_space` 的那个 Agent 窗） | 字符输入丢 | 两层拦截 |
| Agent 窗**顶层窗口**（地址栏 / 标签栏 / 胶囊所在） | **永不子类化**，字符照常 | 只对「子窗 + page 类 + 落在页面 rect 内」的窗口子类化 |
| 用户主窗页面 | 永不锁 | `page_key_locked` 按 `browser_id` 所属 Space 判定；Win32 层只枚举 Agent 窗 |
| mode 2 停止 / mode 3 你正在控制 / mode 5 需要你处理 | 不锁（输入正常） | `char_lock::sync(false, None)` 解除并还原 wndproc |
| 交还给 Agent 后 | 立即重锁 | `apply_control_ui` 立刻以 `locked=true` 同步 |

### 13.4 纯函数与单测

| 函数 | 语义 |
|---|---|
| `char_lock_decision(is_locked, is_agent_page_window)` | 只有「锁定 + Agent 页面窗」为真 |
| `is_char_input_message(msg)` | 字符/IME 文本/粘贴消息白名单（见 13.2） |
| `drops_char_message(is_locked, is_agent_page_window, msg)` | 上面两个的合取（子类过程唯一判据） |
| `child_is_page_window(child_rect, page_rect)` | 子窗是否属于页面（顶边不高于页面顶边 + 至少一半面积重叠） |

`rustc --test shell/src/char_lock.rs` → 4 passed（判定矩阵、字符消息三类组合、非字符消息放行、页面子窗几何规则）。

### 13.5 测试脚本修正（Windows 真机脚本问题）

- `tests/agent_input_lock.py`：`MAIN_TITLE_HINT` 由 `" - RMBrowser"` 改 `"LOCK:main"`（主窗标题就是当前标签页标题，无后缀）。
- `tests/agent_harness.py::agent_button_xy` 兜底分支（拿不到胶囊 / `/control/dev/pill` 时）：用 `GetDpiForWindow(hwnd)/96` 缩放 + `GetClientRect`/`ClientToScreen` 取客户区右下角；`primary` 距右 `12+92+8+56` DIP（solo `12+56`）、`stop` 距右 `12+46` DIP、y 距底 `23` DIP。
- `tests/task_space_isolation.py`：① 夹具不再手写 `Default/Cookies`（Chromium 当损坏文件删掉），改 `Default/rmb-main-profile-marker.txt` + profile 根 `rmb-main-profile-marker.txt` 并断言 `Default` 仍是目录；② `/control/tabs?space=13` 不再期望 `HTTPError`（`ctl_request` 对 4xx 返回解析后的 body），改断言 `gone["ok"] is False and "not found" in gone["error"]`；③ `window.open` 的 `browser_eval` 表达式改成返回字符串（Window 对象会触发 `Object reference chain is too long`）。

### 13.6 变更文件（0.7.36）

| 文件 | 改动 |
|---|---|
| `shell/src/char_lock.rs`（新） | 纯函数 `is_char_input_message` / `char_lock_decision` / `drops_char_message` / `child_is_page_window`；`mod win`（枚举页面子窗、`SetWindowLongPtrW`+`CallWindowProcW` 子类化、幂等 `sync`、`[rmb-shield] char lock …` 日志）+ 4 条单测 |
| `shell/src/main.rs` | `mod char_lock;`；`apply_control_ui` 在盾同址调 `char_lock::sync`；`RmbKeyboardHandler::on_pre_key_event` 非 keydown 分支按 `page_key_locked` 决定返回；新增 `RmbInputHandler`（`wrap_input_handler!`）+ `RmbClient::input_handler()` |
| `tests/agent_input_lock.py` | `MAIN_TITLE_HINT = "LOCK:main"` |
| `tests/agent_harness.py` | `agent_button_xy` 兜底分支：DPI 缩放 + 客户区右下角（`_dpi_scale` / `_client_bottom_right`） |
| `tests/task_space_isolation.py` | marker 文件、404 body 断言、`window.open` 表达式返回字符串；移除已不用的 `urllib.error` 导入 |
| `README.md` / `shell/README.md` / `docs/RMB浏览器-安装与使用.txt` / `skills/rmb-browser/SKILL.md` | 0.7.36 口径同步（输入锁含字符输入 / IME / 粘贴） |
| `Cargo.toml` / `Cargo.lock` / `shell/Cargo.toml` / `shell/Cargo.lock` / `shell/rmb.rc` | 0.7.35 → 0.7.36 |

### 13.7 Windows 真机补正（0.7.36-fix）：输入法（TSF）路径漏字符 → 第三层 `WH_KEYBOARD_LL`

13.2 的两层在 Windows 真机上只拦住了「无输入法」的按键。实测（150% DPI，输入框有焦点、系统中文输入法激活）：

- 锁定下输入 `abc`（页面页签获焦、无文本输入框）：`RmbKeyboardHandler` 拿到 `RAWKEYDOWN vk=0x41..0x43` 返回 1 → 页面 `K`/`V` 都不变（13.2 两层有效）。
- 输入框获焦后再锁定输入 `xyz`：CEF 各回调只收到 `RAWKEYDOWN vk=0xE5`（`VK_PROCESSKEY`），没有 `WM_CHAR`、`WM_IME_*`；Agent 顶层窗只收到 `WM_KEYUP`（keydown 没到窗口过程），`input.value` 仍然多出 `xyz`。
- 结论：Windows TSF（中文输入法）在浏览器进程里就把按键直接提交成文本送进渲染器（`ImeCommitText` / `TextInputClient::InsertText` 路径），**既不经过 CEF 的键盘回调，也不经过任何窗口消息**，所以 CEF 层与子类化都够不到。
- 试过且无效（不要再走）：① `RmbInputHandler` 对 `RAWKEYDOWN` 也返回 1（文本已由 TSF 提交）；② `ImmAssociateContextEx(hwnd, NULL, 0)`（TSF 不看 IMM 上下文）。不可取：线程级 `ITfThreadMgr::Deactivate`（会连带主窗/地址栏中文输入一起坏）；锁定时 `blur` 焦点或把 views 焦点移出页面（会破坏 AI 自己的 CDP 输入与 `document.hasFocus()`）。

**第三层（`shell/src/shield.rs` 的 `WH_KEYBOARD_LL`）**：与鼠标盾同一处布防/撤防（`shield::update`，UI 线程）。布防期间、前台窗口就是被锁的 Agent 顶层窗、且 Agent 窗的 CEF 文本控件（地址栏）**没有**焦点（`main.rs::agent_chrome_text_focused()` → `View::from(&dw.address).has_focus()`）时：在消息投递前吞掉按键（`key_swallowed_on_locked_page(vk, ctrl_or_alt)`），输入法根本收不到，也就不会提交文本。放行规则：修饰键本身、`Esc`、`F1–F24`、任何带 Ctrl/Alt 的组合键（壳快捷键照旧先处理，再由 CEF 键盘锁决定页面是否接收）；其余按键（字母/数字/空格/回车/退格/Tab/方向/小键盘/`VK_PROCESSKEY` 等）一律吞掉。**地址栏有焦点时全部放行**——锁定期间在 Agent 窗地址栏打字（含中文输入法）照常。

日志（节流 1 秒/条）：`[rmb-shield] key blocked at locked page vk=0x.. msg=0x..`、`[rmb-shield] key passed to chrome focus vk=0x.. msg=0x..`；被吞按键同时闪一次胶囊提示（复用 `note_shield_block`）。单测 `keyboard_shield_swallows_text_keys_but_keeps_shortcuts_and_modifiers`（`shield.rs` 内 1 条）。`tests/agent_input_lock.py` 新增 **[D2]**：锁定期间点 Agent 窗地址栏打字必须放行（日志出现 `key passed to chrome focus`，找不到地址栏或按键被吞即失败）；`[D]` 要求 `K` 与 `V` 都不变。Windows 真机：`AGENT INPUT LOCK OK`（A–G、D2、Z 全过），shell `cargo test` 104 passed。

## 14. 0.7.37：后台静默 Agent 窗 + browser_key 修复 + 全页截图/细节修复（2026-12-29）

依据：普通用户 18 项实测报告（2026-12-29）——`browser_key` 失效、`full_page` 截图超时、AI 任务时前台弹窗、以及 act url 滞后 / 快照 ref 重编号 / 网络 URL 过长 / downloads 混入用户文件 / 打不开的地址不报错。

### 14.1 browser_key 失效（根因与修复）

- **根因**：0.7.33 的页面输入锁 `page_key_locked(browser_id)` 在 `RmbKeyboardHandler::on_pre_key_event`（P0.7.36 又在 `RmbInputHandler::on_pre_keyboard_event`）把**所有**发往 Busy 状态 Agent 页面的按键都返回 1 吞掉；而 MCP 的 `browser_key` 走 CDP `Input.dispatchKeyEvent`，在 CEF 里同样会先经过这两个回调。实测（`tests/out/_probe_key3.py`）：Busy 下 Agent 页 session `K=0, value=''`，主窗未锁页 session `K=2, value='a'`；`POST /control/takeover` 后 Agent 页也 `K=2, value='a'` → 锁把 CDP 注入一并吞了。
- **修复**：CEF `KeyboardHandler::OnPreKeyEvent` 的 `os_event` 参数对真实键盘 / IME 事件是 Windows `MSG`（`Some`），对 CDP 注入是 `None`。`on_pre_key_event` 及非 keydown 分支只在 `os_event.is_some()` 且 `page_key_locked(bid)` 时返回 1；`RmbInputHandler::on_pre_keyboard_event` 保持原逻辑（CDP keyDown-with-text 不产生独立 CHAR，字符由 keydown 自身带入；实测放行后文本正常写入）。
- **验证**：`_probe_key3.py`（新 shell）Busy 下两个 session 均 `K=2, value='a'`；隐藏 Agent 窗下经 MCP `browser_open` + `browser_key(Enter)` + `browser_key(a)` → `K=2, value='a'`。人类真实按键路径未变：`WH_KEYBOARD_LL` 盾（`shield.rs`）与 `char_lock` 子类化只处理 OS 消息，`tests/agent_input_lock.py` 的锁定断言保持成立（脚本已更新为先显示任务窗）。

### 14.2 AI 任务后台静默（Agent 窗默认隐藏）

- `RmbAgentWindowDelegate::on_window_created`：`place_agent_window` 后 `prepare_hidden_window_style(hwnd)`（`WS_EX_TOOLWINDOW|WS_EX_NOACTIVATE`、去 `WS_EX_APPWINDOW`）→ `window.show()` → `hide_main_window_native(hwnd)`（`SW_HIDE`），并保持 `SetForegroundWindow(prev_fg)` 不抢焦点。
- 用户打开路径不变：Space 列表 / 总览选中该空间 → `switch_space_now` → `focus_agent_window(space_id)` → 新增 `restore_shown_window_style` 恢复普通窗口样式，最小化则 `SW_RESTORE`，再 `ShowWindow`+`SetForegroundWindow`。`/control/space?op=use` 是这条路径的控制口入口。
- `agent_shield_target` 增加 `IsWindowVisible(hwnd)==0 || IsIconic(hwnd)!=0` → 返回 `None`：隐藏/最小化时不布防鼠标盾、键盘盾/字符锁与窗口光效（`apply_control_ui` 既定分支自动 disarm）。指针动作气泡原本已检查 `IsWindowVisible`。
- **出帧保障**：`on_before_command_line_processing` 把 `disable-background-timer-throttling` / `disable-backgrounding-occluded-windows` / `disable-renderer-backgrounding` 改为全进程常开；`disable_features_value` 恒加 `CalculateNativeWinOcclusion`（单测同步改为断言恒含）。隐藏或被他窗遮挡的 Agent 窗仍持续产生新帧，CDP 视口/全页截图可用（隔离 MCP 探针：隐藏窗打开页面 + `browser_screenshot full_page:true` 0.35s/0.89s 成功；40000px 长页 4.75s 成功）。这同时针对用户报告的「`full_page:true` 在 `Page.captureScreenshot` 超时」：`captureBeyondViewport` 需要新帧，窗口被遮挡时 Chromium 停帧 → 20s 等不到响应（本机可见/前台窗口下无法复现，根因按遮挡停帧处理）。
- **测试适配**：`tests/agent_window_lifecycle.py` / `tests/agent_input_lock.py` / `tests/mcp_cold_start.py` 改为先断言任务窗隐藏，再 `POST /control/space?op=use&id=<taskSpace>` 显示后继续原 UI 步骤。

### 14.3 其余五项实测问题

- **act url 一拍滞后**：`BrowsingSession::act` 末尾改为单次 eval 同时取 `{u:location.href, t:document.title, r:document.readyState}`；`r === "loading"` 时最多再等 8×150ms 再返回，避免 url 与 title 来自不同页面。
- **快照 ref 稳定**：见 §2（元素绑定 ref，跨快照与 `browser_eval` 保持编号；元素脱离文档 `stale_ref`，跳转新文档 `unknown_ref`）；`tests/task_semantics.py` B 段同步更新。
- **network log URL 截断**：`src/cdp.rs::NetInner::push_log` 对 `url` 超过 `NET_LOG_URL_MAX`（140 字符）保留前缀 + `…`，并写 `url_len`。
- **downloads list 隔离**：`BrowserSession` 增 `session_start_ms`；`downloads()` 不传 `dir` 时 `scope:/"session/"`，只列 `mtime >= session_start_ms - 1500`（或 `wait` 返回过）的文件；`wait` 超时返回的 `files` 同样过滤；传 `dir` 时 `scope:/"dir/"` 列全目录。
- **打不开的地址报错**：`open()` 读取最终 url，命中 `chrome-error://` / `edge-error://` / `about:neterror` / `chrome://network-error` 时返回错误 `failed to open <url>: the page could not be loaded (browser error page)`（`is_browser_error_url`）。
- **附带修复**：`browser_task action=start` 改为先预检 stopped/taken_over → `new_ai_space` → 再 `/control/task?op=start`（原顺序先写 `task_title` 使同名判定命中旧空间，导致不同名新任务复用旧任务空间；`task_semantics.py` C1 断言 `sid_keep != sid_a` 暴露此问题）。

### 14.4 变更文件（0.7.37）

| 文件 | 改动 |
|---|---|
| `shell/src/main.rs` | `RmbKeyboardHandler::on_pre_key_event` 输入锁仅限 OS（`os_event.is_some()`）；Agent 窗默认隐藏 + `restore_shown_window_style` + `focus_agent_window` 恢复样式/SW_RESTORE；`agent_shield_target` 可见性检查；后台出帧开关常开 + `disable_features_value` 恒含 `CalculateNativeWinOcclusion`；相关单测更新 |
| `src/browser.rs` | 稳定 ref JS（`SNAPSHOT_JS` / 动作 JS / `eval` 不再作废）；`act` 状态读取防滞后；`open()` 错误页报错；`downloads` 会话范围（`session_start_ms`）；`is_browser_error_url` |
| `src/cdp.rs` | `NET_LOG_URL_MAX=140`；`push_log` URL 截断 + `url_len` |
| `src/main.rs` | `browser_task start` 预检/建空间/注标题顺序修复 |
| `tests/task_semantics.py` | B 段改为稳定 ref 语义（eval 不作废、快照不重编号） |
| `tests/agent_window_lifecycle.py` / `tests/agent_input_lock.py` / `tests/mcp_cold_start.py` | 先断言 Agent 窗隐藏，再 `/control/space?op=use` 显示 |
| `README.md` / `docs/task-semantics.md` / 版本文件 | 0.7.37 口径与版本号 |

### 14.5 验证（本机）

- shell 单测 **104 passed**；MCP 单测 **6 passed**。
- `tests/task_semantics.py` → `TASK SEMANTICS OK`；`tests/task_space_isolation.py` → `TASK SPACE ISOLATION OK`；`tests/smoke.py` → `SMOKE OK`；`tests/mcp_cold_start.py` → `COLD START OK`。
- 隔离探针 `tests/out/_probe_key3.py` / `_probe_hidden_agent.py` / `_probe_fixes.py` / `_probe_mcp_shot.py` / `_probe_shot.py`（均为临时文件，发布前清理）。
- 未跑：`tests/agent_input_lock.py` / `tests/agent_window_lifecycle.py` 的真鼠标/真键盘段——当前执行环境无交互前台（`GetForegroundWindow()==0`，截屏失败）；脚本已按新语义更新，需在有桌面的会话复跑。

## 15. 0.7.38：旧备份清理 + 启动参数 A/B 结论（2026-12-29）

### 15.1 `spaces.bak-*` 保留策略

- 0.7.32 迁移旧「每空间独立 profile」时把 `space-<id>` / `spaces/` 挪进 `<profile>/spaces.bak-<stamp>/`（不删）。每个备份是旧 profile 的完整副本（本机实测 `spaces.bak-20261229-095040/` = 585 MB），不会自动过期。
- 0.7.38：启动时在后台线程调用 `prune_spaces_backups(profile_dir, fresh_backup)`（`shell/src/main.rs`）。`fresh_backup` = 本次启动刚因迁移生成的那份 `spaces.bak-<startup_stamp>`（没迁移则 `None`）；除它以外的 `spaces.bak-*` 全部 `remove_dir_all`（失败只记日志）。即：迁移当次启动留下新备份当安全网，下一次启动（无迁移）连它一起清掉。不动 `Default/`、`space-*`、无关目录；`spaces.json.bak-*` 很小，未纳入。
- 单测 `prune_spaces_backups_keeps_only_the_fresh_backup`：传 `Some(新备份)` → 删旧留新；传 `None` → 删残留；再跑一次幂等；`Default` / `not-a-backup` / `space-3` 始终保留。

### 15.2 安装器旧 exe 备份

- `installer/rmb-browser.nsi` 覆盖安装后：`Delete "$INSTDIR\${APP_EXE}.*.bak"` / `Delete "$INSTDIR\${MCP_EXE}.*.bak"`（清 0.7.31 时代 `rmb-shell.exe.0.7.31.bak` 等残留；`.old` 原本已清）。

### 15.3 节流优化 A/B（未选，保持 0.7.37）

`shell/src/main.rs::on_before_command_line_processing` 在 0.7.37 恒开三个 `disable-backgrounding-*` 开关 + `disable_features_value` 恒关 `CalculateNativeWinOcclusion`。为压缩 CPU（用户实测 3 站稳定 3.5% 单核）做了临时钩子 `RMB_THROTTLE_SKIP`（已删除）跑 A/B：隐藏 Agent 窗 + 本地探针页（400 行、rAF 计数、10 ms / 100 ms 定时器）测 4.5 s 增量与 `browser_screenshot full_page:true`。

| 组合 | 页面 visibility | rAF / 3s | 10ms timer / 3s | full_page 截图 |
|---|---|---|---|---|
| 现状（0.7.37 全部开关） | visible | 180 | 300 | 0.88s ok |
| 去掉 `disable-background-timer-throttling` | visible | 180 | 300 | 0.90s ok |
| 再去掉 `disable-renderer-backgrounding` | visible | 180 | 300 | 0.88s ok |
| 全去（含不关 occlusion） | visible→hidden 不定 | 180 或 0 | 300 或 3 | 3/3 ok（0.85–0.93s） |
| 只留 occlusion 关闭 | visible | 180 | 300 | 0.89s ok |
| 改用 CEF `window.hide()`（任何开关） | visible | 180 | 300 | **4/4 超时 20.01s** |

- 全去后 3 次里仅 1 次页面真正进入 `hidden`（完全节流），另 2 次仍 `visible` 全速；节流不可靠。
- 用 CEF `window.hide()`（`Window::hide()`）把窗口从 CEF 视图层隐藏会让 `Page.captureScreenshot` 等不到新帧 → 20s 超时（正是 0.7.36 的原始症状）；`Win32 ShowWindow(SW_HIDE)` 的 0.7.37 路径不会。该实验已回退。
- 结论：**保持 0.7.37 的开关不动**，不发布节流改动。

### 15.4 变更文件与验证（0.7.38）

| 文件 | 改动 |
|---|---|
| `shell/src/main.rs` | `prune_spaces_backups` + 启动后台线程调用 + 注释；单测 `prune_spaces_backups_keeps_only_the_newest` |
| `installer/rmb-browser.nsi` | 覆盖后清 `rmb-shell.exe.*.bak` / `rust-mcp-browser.exe.*.bak` |
| 版本文件 | `Cargo.toml` / `shell/Cargo.toml` / `build-installer.sh` / `rmb-browser.nsi` / `shell/rmb.rc` / 两个 `Cargo.lock` → 0.7.38 |
| 文档 | `README.md`、本文件 §15、`docs/RMB浏览器-安装与使用.txt`、`skills/rmb-browser/SKILL.md`、`shell/README.md` |

- shell 单测 **105 passed**；MCP 单测 **6 passed**；`mcp_cold_start.py` → `COLD START OK`；`task_semantics.py` → `TASK SEMANTICS OK`；`task_space_isolation.py` → `TASK SPACE ISOLATION OK`；`smoke.py` → `SMOKE OK`。

## 16. 0.7.39：AI 任务弹出开关（`/control/space?op=use` 开关）

### 16.1 语义

- 主窗口标签栏在「显示收藏栏」按钮和「▦ 空间」按钮之间新增「AI 任务弹出」开关（火花图标，`0xE8A7`）。
- 设置项 `settings.json` → `agent_popout`（`bool`，默认 `true`；旧配置缺省为开，保持 0.7.37/0.7.38 行为）。
- **开（按钮蓝色）**：`/control/space?op=use` 对 Agent 任务空间照旧 `switch_space_now` → `focus_agent_window`（恢复普通窗口样式 + ShowWindow + 置前）；点击开关切到开时，当前已隐藏的 Agent 任务窗也会立即弹出。
- **关（按钮灰色）**：`/control/space?op=use` 对 `origin=="agent"` 的空间不再弹出，返回 `{"ok":true,"id":<id>,"silent":true}`，日志 `[rmb-space] op=use silent (agent_popout off)`；Agent 任务窗保持 0.7.37 的隐藏静默（不显示、不进任务栏、不抢焦点）。用户在空间总览 / 历史记录里手动点开该空间仍走 `switch_space_now`，不受此开关影响；普通（非 Agent）空间的 `op=use` 不受影响。

### 16.2 变更文件（0.7.39）

| 文件 | 改动 |
|---|---|
| `shell/src/settings.rs` | 新增 `agent_popout: bool`（`#[serde(default = "default_true")]`，默认 `true`） |
| `shell/src/main.rs` | `UiHandles` 加 `agent_popout_button/chip`；`RmbAgentPopoutButton` + `RmbToggleAgentPopoutTask` + `toggle_agent_popout()`；`update_agent_popout_button()`（蓝=开 / 灰=关 + tooltip）；`rebuild_tab_bar` 普通栏在 hide_bm 与 space 之间插入；`compute_tab_bar_geom` 子视图 `n+9 → n+10`、`drag_idx n+3 → n+4`；`RmbAiSpaceTask` 的 `use` 分支按 `origin=="agent" && !agent_popout` 静默返回；`icon_png` 加 `0xE8A7` 五套颜色（`icons/e8a7_*`，V4 精工 `ai` 图标） |
| 版本文件 | `Cargo.toml` / `shell/Cargo.toml` / `build-installer.sh` / `rmb-browser.nsi` / `shell/rmb.rc` / 两个 `Cargo.lock` → 0.7.39 |
| 文档 | `README.md`、本文件 §16、`docs/RMB浏览器-安装与使用.txt`、`skills/rmb-browser/SKILL.md`、`shell/README.md` |

### 16.3 验证（0.7.39）

- shell 单测 **105 passed**（`settings::tests::defaults_and_unknown_values` 补 `agent_popout` 默认 true）；MCP 单测 **6 passed**。
- `mcp_cold_start.py` / `task_semantics.py` / `task_space_isolation.py` / `smoke.py` 全过（默认开，既有 `op=use` 路径不变）。
- 隔离探针（临时，已删）：默认开 → 建任务空间（Agent 窗隐藏）→ `op=use` 返回 `{ok:true}` 且窗口可见；真实点击新按钮 → `settings.json` `agent_popout=false` → `op=use` 返回 `{ok:true, silent:true}`；再点 → `agent_popout=true` → `op=use` 恢复弹出。

## 17. 0.7.40：下载可见反馈（底部下载栏）+ 同名文件不覆盖

### 17.1 语义

- 网页触发下载（`<a download>` / 响应头 attachment / `start_download`）时，主窗口底部弹出**下载栏**（root BoxLayout 末尾的 `download_bar`，默认 `visible=0`）：
  - 下载中：`正在下载：<文件名>（<进度>%）`（未知总大小时显示已下载大小）；此时隐藏「打开」按钮；
  - 完成：`已下载：<文件名>（<大小>）`，显示「打开」「文件夹」「✕」；
  - 暂停 / 中断 / 取消：`已暂停：…` / `下载中断：…` / `已取消下载：…`；
  - 「打开」→ `shell_open(path)`；「文件夹」→ `platform::reveal_in_explorer(path)`；「✕」→ 仅收起下载栏（工具栏下载按钮 / Ctrl+J 仍打开完整下载记录窗口）。
- 下载栏只显示最近一次下载事件对应的条目（`RmbDownloadBarTask { id, show }`，`on_before_download` 传 `show=true` 强制显示，`on_download_updated` 传 `show=false` 只刷新内容）。
- **同名不覆盖**：`on_before_download` 用 `unique_download_path(dir, safe_name)` 选目标路径，已存在则依次尝试 `name (1).ext`、`name (2).ext`…；下载记录与下载栏显示最终文件名。下载窗口「重试」在重新下载前删除上次 `interrupted/canceled` 的残留分片，避免留下孤儿文件。
- 局限：下载栏在主窗口内，Agent 任务窗触发的下载仍需回到主窗口查看（下载记录窗口不变）。

### 17.2 变更文件（0.7.40）

| 文件 | 改动 |
|---|---|
| `shell/src/downloads.rs` | 新增 `bar_text(&Item)`（各状态一行文案）+ 单测 `bar_text_covers_every_state` |
| `shell/src/main.rs` | `UiHandles` 加 `download_bar/download_label/download_open_btn/download_reveal_btn/download_bar_path`；`RmbDlBarText`、`RmbDlBarBtn`、`download_bar_action`、`schedule_download_bar`、`RmbDownloadBarTask`；`unique_download_path` + 单测；`on_before_download`/`on_download_updated` 接入下载栏并改用最终文件名；`download_action` 重试前清残留分片；主窗口 root 布局末尾加入隐藏的下载栏 |
| 版本文件 | `Cargo.toml` / `shell/Cargo.toml` / `build-installer.sh` / `rmb-browser.nsi` / `shell/rmb.rc` / 两个 `Cargo.lock` → 0.7.40 |
| 文档 | `README.md`、本文件 §17、`docs/RMB浏览器-安装与使用.txt`、`skills/rmb-browser/SKILL.md`、`shell/README.md` |

### 17.3 验证（0.7.40）

- shell 单测 **107 passed**；MCP 单测 **6 passed**。
- `mcp_cold_start.py` / `task_semantics.py` / `task_space_isolation.py` / `smoke.py` 全过。
- 隔离实例（临时 profile + 本地 HTTP 页 + `RMB_DOWNLOAD_DIR`）：
  - 真实点击 `下载模板` → 底部下载栏出现（先「正在下载：模板.xlsx（100%）」、后「已下载：模板.xlsx（2.0 KB）」+ 打开/文件夹/✕，截图确认）；
  - 再点一次 → 生成 `模板 (1).xlsx`，原文件未被覆盖；
  - 真实点击 ✕ → 下载栏收起、页面恢复全高（截图确认）；
  - 日志 `[rmb-download] updated … state=done valid=1 in_progress=0 complete=1`（小文件完成回调约在数秒内到达）。

## 18. 0.7.41：下载提示 360 风格（右下角气泡 + 下载按钮高亮）

### 18.1 语义

- 主窗口右下角新增浮动的「下载提示卡片」（`dl_toast.rs`，分层窗 `RmbDlToast`，owner 为主窗口，`WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`，不抢焦点、不进任务栏；主窗口最小化时随之隐藏）：
  - 下载开始即弹出（0.7.40 的底部下载栏 `download_bar` 保持原样，作为持久状态条）；
  - 下载中：左侧进度环 + 标题「正在下载」+ 文件名 + `45% · 1.2 MB / 2.4 MB` + 进度条；
  - 完成：绿勾 + 「下载完成」+ 文件名 + `2.0 KB · 已保存到下载文件夹` + 主按钮「打开」+ 次按钮「打开文件夹」；
  - 中断 / 取消：红叹号 + 「下载中断」/「已取消下载」+ 次按钮「查看下载」（打开下载窗口）；
  - 自动收起：终态（完成/失败）10 秒后收起；鼠标悬停在卡片上时暂停计时（离开后约 1.4 秒收起）；点 ✕ 立即收起；
  - 点「打开」→ `shell_open(path)`；「打开文件夹」→ `reveal_in_explorer(path)`；动作后收起卡片。
- 更新顺序保护：气泡只接受当前下载或更新的下载记录（`notify` 里 `c.id < cur.id && visible` 直接忽略），CEF 对老下载的延迟 `done` 回调不会顶替屏幕上较新下载的卡片。
- 工具栏下载按钮（`UiHandles.download_button`）：下载中或「有新下载未查看」时蓝色（`0xE896` 蓝版图标），打开下载窗口（`open_downloads_window` → `clear_download_unread`）后恢复灰色。
- 与 0.7.40 底部下载栏的分工：气泡是即时提示（会消失），底部栏是持久状态（带 打开/文件夹/✕，可一直留到手动关闭）。

### 18.2 变更文件（0.7.41）

| 文件 | 改动 |
|---|---|
| `shell/src/dl_toast.rs`（新） | `content_for(&Item)` + 单测；`notify`；Win32 分层窗（SDF 圆角/阴影/进度环/进度条/按钮/✕，GDI 文本，200ms 定时器处理悬停暂停与自动收起，点击命中测试） |
| `shell/src/main.rs` | `mod dl_toast`；`RmbDownloadBarTask` 末尾更新 `DL_BUSY/DL_UNREAD` + `update_download_button()` + `dl_toast::notify(&it)`；`UiHandles.download_button` 字段；`clear_download_unread()`；`icon_png` 加 `(0xE896, ICON_BLUE/ICON_BLUE_SOFT, 16)` |
| `shell/src/ui_windows.rs` | `open_downloads_window` 开头 `crate::clear_download_unread()` |
| `shell/src/icons/e896_1a73e8_16.png`、`e896_8ab4f8_16.png`（新） | 蓝色下载图标（由 `e896_5f6368_16.png` 重新着色） |
| 版本文件 | `Cargo.toml` / `shell/Cargo.toml` / `build-installer.sh` / `rmb-browser.nsi` / `shell/rmb.rc` / 两个 `Cargo.lock` → 0.7.41 |
| 文档 | `README.md`、本文件 §18、`docs/RMB浏览器-安装与使用.txt`、`skills/rmb-browser/SKILL.md`、`shell/README.md`、`update.json` |

### 18.3 验证（0.7.41）

- shell 单测 **108 passed**（+1 `dl_toast::tests::content_maps_each_state`）；MCP 单测 **6 passed**。
- `mcp_cold_start.py` / `task_semantics.py` / `task_space_isolation.py` / `smoke.py` 全过。
- 隔离实例（临时 profile + 本地 HTTP 页 + `RMB_DOWNLOAD_DIR`）：
  - 点击下载后 0.2s 内右下角出现气泡；下载中卡片截图（进度环 20%、`20% · 58.6 KB / 293.0 KB`、进度条）；完成后卡片截图（绿勾、`下载完成`、`11.8 KB · 已保存到下载文件夹`、`打开`/`打开文件夹`）；
  - 真实点击「打开文件夹」→ Explorer 打开下载目录并收起卡片；真实点击 ✕ → 立即收起；
  - 完成态无操作 10 秒后自动隐藏（验证 21s 时已不可见）；二次下载生成 `模板 (1).xlsx`；暗色主题渲染正常；日志无 `UpdateLayeredWindow failed`。

## 19. 0.7.42：修复点下载气泡「打开」导致 UI 线程自死锁（无响应白屏）

### 19.1 现象

- 0.7.41 里在右下角下载完成气泡上点「打开」或「打开文件夹」后，整个浏览器窗口变白、不响应，Windows 报「应用程序没有响应」；被杀进程前主窗口标题仍在、下载卡片仍可见、UI 线程全部在 `Wait`。
- 触发条件是「打开」的目标是带 `Zone.Identifier`（ZoneId=3，来自网络的 exe 等）：`ShellExecuteW` 会弹出「打开文件 - 安全警告」对话框。

### 19.2 根因

`shell/src/dl_toast.rs` 的 `wnd_proc` 在 `WM_LBUTTONDOWN` 分支里持 `TOAST` 互斥锁调用 `on_click` → `crate::shell_open`（`ShellExecuteW`）。安全警告框在 `ShellExecuteExW` 内部泵嵌套消息循环，后续消息回到同一线程的 `wnd_proc`；任何需要 `TOAST.lock()` 的分支（再次 `WM_LBUTTONDOWN`、`WM_MOUSEMOVE`、`WM_TIMER`）都会在同一线程上等待这把锁 → **自死锁**。

dbghelp 栈（UI 线程 tid 34216，主窗 `Chrome_WidgetWin_1`）：
`NtWaitForAlertByThreadId ← RtlWaitOnAddress ← WaitOnAddress ← Mutex::lock_contended ← dl_toast::win::wnd_proc ← CallWindowProcW ← DispatchMessageW ← …CoWaitForMultipleHandles ← shdocvw ← windows.storage (CheckSmartScreenWithAltFile) ← SHELL32.ShellExecuteExW ← ShellExecuteW ← rmb_shell::shell_open ← dl_toast::win::wnd_proc ← CallWindowProcW ← DispatchMessageW ← libcef ← main`。

### 19.3 修复（语义）

- 点击命中与动作执行分离：`WM_LBUTTONDOWN` 在锁内只调用 `take_click(&mut Toast, x, y)`——命中则先 `hide_toast`（卡片立即消失）并返回 `(Action, path)`，出锁后再派发。
- 「打开」/「打开文件夹」不再在 UI 线程/持锁期间执行：投递到 `spawn_shell` 新建的工作线程（线程内 `CoInitializeEx(None, COINIT_APARTMENTTHREADED)` → 执行 → `CoUninitialize()`），由该线程弹安全警告并等用户确认；UI 线程保持消息泵运转、窗口不冻结。
- 「查看下载」仍直接 `open_downloads_window()`（不碰 Shell 对话框）。
- `ACTING: AtomicBool` 作为动作派发中的重入闸：动作期间新的 `WM_LBUTTONDOWN` 直接忽略，`WM_MOUSEMOVE` / `WM_TIMER` 开头短路。
- 所有 `TOAST.lock()` 用 `unwrap_or_else(|e| e.into_inner())`，即使某处 panic 毒化锁也不会连带把后续消息卡死。
- `WM_MOUSEMOVE` 锁内补 `if !t.visible { return 0; }`，隐藏态不做命中测试。

### 19.4 变更文件（0.7.42）

| 文件 | 改动 |
|---|---|
| `shell/src/dl_toast.rs` | `ACTING: AtomicBool`、`spawn_shell`（工作线程 STA + `CoInitializeEx`）、`take_click`（锁内命中 + 先隐藏）、`WM_LBUTTONDOWN` 锁外派发、`WM_MOUSEMOVE`/`WM_TIMER` 短路、锁毒化恢复 |
| 版本文件 | `Cargo.toml` / `shell/Cargo.toml` / `build-installer.sh` / `rmb-browser.nsi` / `shell/rmb.rc` / 两个 `Cargo.lock` → 0.7.42 |
| 文档 | `README.md`、本文件 §19、`docs/RMB浏览器-安装与使用.txt`、`skills/rmb-browser/SKILL.md`、`shell/README.md`、`update.json` |

### 19.5 验证（0.7.42）

- shell 单测 **108 passed**；MCP 单测 **6 passed**。
- `mcp_cold_start.py` / `task_semantics.py` / `task_space_isolation.py` / `smoke.py` 全过。
- 隔离实例探针（本地 HTTP 页 + `RMB_DOWNLOAD_DIR` + `RMB_USER_DATA_DIR`，按卡片实际 rect 反推缩放点按钮，`PostMessage(WM_LBUTTONDOWN)`）：下载完成态点击「打开」→ 系统默认程序新进程出现、卡片 `IsWindowVisible=false`、`SendMessageTimeout(main, WM_NULL, SMTO_ABORTIFHUNG)=True`；点击「打开文件夹」→ 新 `CabinetWClass` 资源管理器窗口出现、卡片收起；无 MOTW 的 txt 同样 PASS；日志无 `UpdateLayeredWindow failed`。

## 20. 0.7.43：自编译 CEF 158 开启 H.264/AAC，网页视频可播放

### 20.1 现象与根因

- 现象：0.7.42 及更早版本打开带 MP4 视频的网页无法播放；`document.createElement('video').canPlayType('video/mp4; codecs="avc1.42E01E"')` 与 `audio/mp4; codecs="mp4a.40.2"` 均返回 `""`，`MediaSource.isTypeSupported('video/mp4; codecs="avc1.42E01E, mp4a.40.2"')` 为 `false`；`video/webm`、`av01`、`audio/mpeg` 正常。
- 根因：内置的官方预编译 CEF 158（Chromium 158.0.8127.108）默认 `proprietary_codecs=false`，未编入 H.264 / AAC。该限制来自官方构建参数，无法用命令行开关补回。

### 20.2 修复（构建与载荷）

- 自行从源码编译 CEF 158（Chromium `158.0.8127.108` + CEF `8127` 分支，`cef/tools/gclient_hook.py` 生成工程），`args.gn` 关键项：`is_official_build=true`、`proprietary_codecs=true`、`ffmpeg_branding="Chrome"`、`is_component_build=false`、`chrome_pgo_phase=0`。
- 产物 `libcef.dll` 319,895,552 B（原官方 302,505,984 B）；同步替换 `chrome_elf.dll`、`chrome_100_percent.pak`、`chrome_200_percent.pak`、`resources.pak`、`icudtl.dat`、`v8_context_snapshot.bin`、`locales/*.pak`（REL_DIR 与安装载荷 `D:/AI/workbuddy/tools/rmb-payload` 由 `installer/build-installer.sh` 重建）。`d3dcompiler_47.dll`、`dxcompiler.dll`、`vk_swiftshader.dll`、`vulkan-1.dll` 沿用官方同版本文件。
- 包体未增反降：`RMBrowser-Setup-0.7.43.exe` 152,265,128 B（0.7.42 为 152,919,265 B）。
- 已知边界：不支持 DRM（Widevine/EME）加密流；HEVC/H.265 仍未启用。

### 20.3 验证（0.7.43）

- 隔离实例（独立 profile + 新 `libcef.dll` + 本地 HTTP 页）CDP 实测：
  - `avc1.42E01E` / `avc1.4D401E` / `avc1.64001F` / `video/mp4; codecs="avc1.42E01E, mp4a.40.2"` / `audio/mp4; codecs="mp4a.40.2"` 全部 `probably`；`MediaSource` H.264、H.264+AAC、AAC 均 `true`；WebM VP9/VP8 保持 `probably`。
  - 真实播放本地 H.264+AAC MP4（640×360，3s）：`loadedmetadata → loadeddata → canplay → playing → timeupdate… → ended`，`videoWidth=640/videoHeight=360`，无 error；`drawImage` 取帧平均亮度 ~378（非黑）；`currentTime` 回跳 2.5s 续播至 `ended` 正常。
  - AAC：`AudioContext.decodeAudioData(test.m4a)` 成功，`duration=2s`、`sampleRate=44100`、`length=88200`（单声道）。
- shell 单测 **108 passed**、MCP 单测 **6 passed**；`smoke.py` / `task_semantics.py` / `task_space_isolation.py` / `mcp_cold_start.py` 全过。
- `RMBrowser-Setup-0.7.43.exe` 152,265,128 B，sha256 `8b7f984ddf1c9217bf4c94a8d2b5e7fdbc57cec5d8b49b6e6d667cfca313856b`；本机 `/S` 覆盖安装 rc=0，安装目录 `libcef.dll` 哈希一致、`rmb-shell.exe` 哈希与 release 一致；四端（`tools/rmb-setup/`、共享盘、OEC `/opt/portal/`、公网 118 `/var/www/rmb-download/`）一致；公网 `update.json` 0.7.43。

### 20.4 变更文件（0.7.43）

| 文件 | 改动 |
|---|---|
| `libcef.dll` 等 CEF 运行库 | 自编译 CEF 158（`proprietary_codecs=true ffmpeg_branding=Chrome`）替换官方包 |
| 版本文件 | `Cargo.toml` / `shell/Cargo.toml` / `installer/build-installer.sh` / `installer/rmb-browser.nsi` / `shell/rmb.rc` / 两个 `Cargo.lock` / `update.json` → 0.7.43 |
| 文档 | `README.md`、本文件 §20、`docs/RMB浏览器-安装与使用.txt`、`skills/rmb-browser/SKILL.md`、`shell/README.md`、`update.json` |

## 21. 0.7.44：空间/任务窗「×」语义（点 × 不再误毁空间）+ 工具栏按钮尺寸修正

### 21.1 现象与根因

- 现象 1：在 AI 任务窗（独立顶层窗，`origin = agent` 的空间）标题栏点 × / Alt+F4，窗口和空间一起被销毁：任务被强行结束、标签全部消失、空间从总览里没了。用户只是想「先关掉这个窗口」，并不是要回收空间。
- 现象 2：主窗处于某个 Space 视图时点标题栏 ×，整个浏览器直接退出；用户本意通常是「离开这个空间，回总览」。
- 根因 1：Agent 窗的 × 走 CEF `WindowDelegate::on_window_closing`（**不可取消**）→ `Window::close()` 销毁窗口与 BrowserView，同时触发 `close_space_now` 回收空间——「用户关窗」与「程序化销毁空间」共用同一条销毁路径。
- 根因 2：主窗自绘关闭按钮 `RmbWinCloseButton` 无条件 `MAIN_WINDOW.close()`，不看当前是否在空间总览。
- 另（附带回传）：工具栏「显示收藏」眼睛按钮被拉成占满 tab 条的长条——`compute_tab_bar_geom` 里 `drag_idx = n + 4`（实际拖拽占位在 `n + 3`，`n + 4` 是眼睛 chip），弹性宽度给了错误项；加上眼睛 chip 用了 `pad_h = 5`，与其他 chip（2,2）不一致。

### 21.2 行为矩阵（P0 契约）

| # | 操作 | 结果 |
|---|---|---|
| A | 点 Agent 任务窗的 ×（含 Alt+F4 / `WM_CLOSE` / `SC_CLOSE`） | 窗口**隐藏不销毁**：BrowserView/页面状态/任务态/标签/卡片角标全部保留；主窗回到「我的空间」总览；点卡片恢复同一个窗口，页面不重载 |
| A2 | 任务在 Busy / 需要你处理（handoff）时点 Agent 窗 × | 任务**不会**被终止（无 `task_stopped`、任务条不清），隐藏页仍可被 MCP 操作；handoff 角标跨越隐藏/重开保持不变 |
| B | 主窗在 Space 视图点 × | 回到「我的空间」总览，进程存活，标签保留；点卡片可回到该 Space |
| B2 | 主窗在总览页点 × | 真正退出浏览器（`rc=0`，隐藏的 Agent 窗随之销毁） |
| C | 总览卡片小图 × | 仍是「彻底关闭空间」的**唯一 UI 入口**；守卫不变：AI 正在操作时拒绝并顶部提示；最后一个空间不可关（提示「至少保留一个空间」）；卡片小 × 的 `title` 改为「彻底关闭这个空间（会关闭它里面的所有标签）」 |
| D | AI 操作中点卡片小 × | 拒绝 + 提示；空间与隐藏的 Agent 窗都还在；停止任务后再点才真删（隐藏窗一并销毁） |
| E | 拖拽撕出的独立窗（detached tab）点 × | 语义不变：只关这个独立窗/它的标签，主窗与空间不动 |
| F | 程序化销毁：`close_space_now` / `/control/space?op=close` / `browser_task end` / 退出 | 语义不变：真正销毁任务窗并回收空间 |
| G | 任务条「终止任务」 | 语义不变（只停任务，不关空间） |

不回退 0.7.37（AI 任务窗后台静默）与 0.7.39（「AI任务弹出」开关）的既有行为。

### 21.3 实现

- 新模块 `shell/src/space_close.rs`：
  - 纯函数决策（跨平台，单测覆盖）：
    - `main_close_action(overview_open: bool) -> MainCloseAction`（`BackToOverview` / `Quit`），L29；
    - `agent_window_close_decision(space_alive: bool, closing_for_destroy: bool) -> AgentCloseAction`（`HideAndOverview` / `ReallyClose`），L51。
  - Win32 子类化（`#[cfg(windows)] pub mod win`）：用 `SetWindowLongPtrW(GWLP_WNDPROC)` 替换主窗与 Agent 窗的 `WNDPROC`（同 `char_lock.rs` 写法），在 CEF `on_window_closing` 之前拦截：
    - 命中 `WM_CLOSE` 或 `WM_SYSCOMMAND & 0xFFF0 == SC_CLOSE`；
    - **Agent 窗**：`space_alive`（该 space 仍在 `AGENT_WINDOWS` 里，说明不是 `close_space_now` 先移除再关闭）+ 未 `QUITTING` → 调 `on_agent_user_close(space_id)`、返回 0（吞掉关闭）；否则 `CallWindowProcW` 放行原逻辑；
    - **主窗**：总览未打开 + 未 `FORCE_MAIN_CLOSE`（`allow_main_close()`）+ 未 `QUITTING` → `on_main_back_to_overview()`、返回 0；总览打开时放行真正退出；
    - `WM_QUERYENDSESSION` 置 `QUITTING`（系统关机永远不拦）；`WM_NCDESTROY` 时 `unhook` 恢复原 `WNDPROC`；
    - `hook_main` L169 / `hook_agent` L174 / `unhook` L179 / `set_quitting` L201 / `allow_main_close` L207 / `hook_wnd_proc` L211；`ENTRIES`/`CALLBACKS` 均在 UI 线程访问，不持锁回调。
  - 关键判断依据：`close_space_now` 先 `AGENT_WINDOWS.remove` 再 `win.close()`（`main.rs` L11927），所以钩子用「`AGENT_WINDOWS` 是否仍含该 space」区分「用户关窗」与「程序化销毁」。

- `shell/src/main.rs`：
  - `install_space_close_callbacks()`（L3781，`main()` 里在创建任何窗口前调用一次）：把 `agent_space_alive` / `main_overview_open` 状态查询与两个 post 到 UI 线程的 task 注入 `space_close::win::set_callbacks`；回调只投递任务，不做重活。
  - `hide_agent_window_to_overview(space_id)`（L3812）：`prepare_hidden_window_style(hwnd)` + `ShowWindow(SW_HIDE)`——**只隐藏，绝不 `win.close()`**（`win.close()` 会销毁 BrowserView，页面就丢了）；顺带隐藏 `bubble` / `aura`；延迟调用 `show_main_overview()`；只 `ShowWindow` 该 hwnd，不碰 `Window::close()` 与空间数据、任务状态。
  - `show_main_overview()`（L3840）：`restore_shown_window_style` + `ShowWindow(SW_RESTORE/SW_SHOW)` + `SetForegroundWindow` + `set_space_overview(true)`。
  - `RmbAgentUserCloseTask`（L3857）/ `RmbMainBackToOverviewTask`（L3868）：`wrap_task!` 包装，在 UI 线程执行上面两个函数。
  - Agent 窗：`RmbAgentWindowDelegate::on_window_created` 里 `space_close::win::hook_agent(hwnd, self.space_id)`（L3476）；`on_window_destroyed` 里 `space_close::win::unhook(h)`（L3509）。
  - 主窗：`init_control_ui` 在 `MAIN_WINDOW_HWND.store` 后 `space_close::win::hook_main(hwnd)`（L4205）；`on_window_closing`（main 分支）首行 `set_quitting()`（L14408），保证真正退出时 Agent 窗的关闭不被误拦成隐藏。
  - 自绘 × 按钮 `RmbWinCloseButton::on_button_pressed`（L8662）：`match space_close::main_close_action(overview)` → `BackToOverview` 投递 `RmbMainBackToOverviewTask`；`Quit` 才 `win.close()`。标题栏 tooltip 随 `set_space_overview` 在「退出浏览器」/「返回我的空间」之间切换。
  - `finish_removed_tab` 的 `plan.all_empty` 分支（关掉唯一空间的最后一个标签要退出）：`window.close()` 前 `allow_main_close()`（L12254），保证这条程序化关闭仍真正退出。
  - 工具栏修复：
    - `compute_tab_bar_geom`：`drag_idx = n + 3`（L5009，原 `n + 4`）——弹性宽度回到真正的拖拽占位（`[mode][tabs×n][+][tab menu][drag][hide bm][AI popout][Space][-][max][x]` = n+10）；
    - 眼睛 chip `make_bar_chip(&hide_bm_button, 2, 2, …)`（L16147，原 `pad_h = 5`），与其它 chip 等大（实测 28×28，与火花、▦ 空间按钮一致）；
    - `update_agent_popout_button`（L4808）：开关 tooltip 改为 `"AI任务弹出"` / `"AI任务隐藏"`；
    - `overview_page.rs` L383：卡片小 × 的 `title` 改为「彻底关闭这个空间（会关闭它里面的所有标签）」。
  - 调试 / 测试接口：`/control/spaces`（`RmbSpacesTask`，L3030：每个空间的 `id/name/origin/ownership/tabs/active/taskSpace/agentWindow/agentWindowVisible/agentWindowClosed` + `overviewOpen`）；`/control/dev/ui` 增 `overviewOpen`、`overviewNotice`、`windows`（`dev_windows_json()`，L2971：main / agents / detached 的 hwnd、visible、closed）；`/control/dev/overview` 支持 `op=link&arg=<route>`（走 `RmbOverviewActionTask`，与真实点卡片同一路径）；`/control/dev/open?what=detach`（对活动标签 `detach_tab_now`，L2851）。

### 21.4 验证（0.7.44）

- 新增回归 `tests/space_close_semantics.py`（隔离 profile：CDP 9357 / CTL 9358，用 `PostMessageW(hwnd, WM_CLOSE, 0, 0)` 走真实关闭路径）：A1 / A2 / D1 / A3 / F1 / E1 / B1 / B2 全过，输出 `SPACE CLOSE SEMANTICS OK`。
  - A1：Agent 窗 × 后窗口 `visible=false, closed=false`，主窗 `overviewOpen=true`，空间/标签/任务态不变；点卡片后同一 hwnd 重新可见，页面 `input` 值、`performance.timeOrigin`、运行中的计数器都保持（页面未重载）。
  - A2：Busy / handoff 时 × 不产生 `task_stopped`，隐藏页仍能被 MCP `eval`，handoff 角标状态保留。
  - D1 / A3：AI 操作中卡片小 × 被拒并提示，卡片与隐藏窗还在；停止后卡片小 × 真删（空间数 0、隐藏窗销毁）；最后一个空间不可关。
  - F1：`browser_task end` 仍回收任务空间与任务窗、状态清零。
  - E1：tear-off 窗 × 只关该窗，主窗存活。
  - B1 / B2：Space 视图点主窗 × 回总览（进程活、标签在、点卡片能回去）；总览点 × 进程退出 `rc=0`、隐藏 Agent 窗一并消失。
- shell 单测 **110 passed**（原 108 + `space_close::tests::main_close_action_matrix` / `agent_window_close_decision_matrix`）；因 wine 缺失，直接运行 `target/x86_64-pc-windows-msvc/release/build/rmb-shell/<hash>/out/rmb_shell-<hash>.exe` 得到 `110 passed; 0 failed`。
- 工具栏截图 `tests/out/space-close-0.7.44-toolbar.png`：眼睛按钮已缩回 28×28，与火花开关、▦ 空间按钮同尺寸。

### 21.5 已知问题与边界

- 测试中发现既有潜在竞态（**非本次引入、未改代码**）：连续打开两个 data-URL 标签且间隔为 0 秒时偶发 shell 崩溃（`0xC0000005`，ConnectionRefused）；间隔 ≥ 约 1 秒不出现。回归测试里用 `time.sleep(1.5)` 规避，后续单独排查。
- `space_close::win` 仅在 `#[cfg(windows)]` 编译，Linux 平台 `install_space_close_callbacks` 等为 no-op（`space_close.rs` 纯函数仍参与跨平台单测）。
- 用户关 Agent 窗只 `ShowWindow(SW_HIDE)`，窗口对象与页面常驻内存（这是「点回来不重载」的前提）。

### 21.6 变更文件（0.7.44）

| 文件 | 改动 |
|---|---|
| `shell/src/space_close.rs`（新） | `MainCloseAction` / `AgentCloseAction` 纯函数决策 + Win32 子类化钩子（`hook_main` / `hook_agent` / `unhook` / 回调）+ 2 条单测 |
| `shell/src/main.rs` | 关闭钩子接入（主窗 + Agent 窗）、`hide_agent_window_to_overview` / `show_main_overview`、关闭按钮按总览分派、`set_quitting` / `allow_main_close`、工具栏 `drag_idx` 与眼睛 chip 修正、开关 tooltip 改「AI任务弹出 / AI任务隐藏」、`/control/spaces` / `dev/ui` / `dev/overview?op=link` / `dev/open?what=detach` |
| `shell/src/overview_page.rs` | 卡片小 × 的 `title` 文案「彻底关闭这个空间（会关闭它里面的所有标签）」 |
| `tests/space_close_semantics.py`（新） | A1 / A2 / D1 / A3 / F1 / E1 / B1 / B2 回归 |
| 版本文件 | `Cargo.toml` / `shell/Cargo.toml` / `installer/build-installer.sh` / `installer/rmb-browser.nsi` / `shell/rmb.rc` / 两个 `Cargo.lock` / `update.json` → 0.7.44 |
| 文档 | `README.md`、本文件 §21、`docs/RMB浏览器-安装与使用.txt`、`skills/rmb-browser/SKILL.md`、`shell/README.md`、`update.json` |


## 22. 0.7.45：已登录后自动关闭「微信登录」WebView2 小窗

### 22.1 现象与根因

- 现象：在管理控台（`https://easyshare.supay.tech`）等内嵌 `open.weixin.qq.com/connect/qrconnect` 的登录页上，扫**页面里的二维码**登录成功后，「微信登录 - RM浏览器」小窗（独立 Win32 窗 `RmbWxLoginWnd`，WebView2 内核，356×563）仍挂在已登录页面上不消失；登录页上出现两个二维码（页面 iframe 一个 + 小窗一个）。
- 根因：`shell/src/wx_login.rs` 的小窗只在**它自己**的 WebView2 内走到 OAuth 回调（`NavigationStarting` / `NewWindowRequested` 命中 `callback_prefix` → `deliver()` → `WM_CLOSE`）或被用户手动关闭时才关。扫页面自带二维码时回调发生在 CEF 标签页（如 `https://gkl.supay.tech/es-wx/callback` → 303 → 管理控台），小窗不知道已登录。该行为自 0.7.8 引入小窗即存在；0.7.13（牛标图标）、0.7.14（加载完成才显示 + `--no-sandbox` 回退）、0.7.15（`--hidden` 静默启动不弹）、0.7.26、0.7.29（356×563）只改显示时机与尺寸。
- 12-29 的站点侧 `fast_login: 0` 属误修：关不掉小窗，只把小窗里的「微信快捷登录」卡片关掉；0.7.45 同步撤回。

### 22.2 修复

- `wx_login.rs`：新增 `WX_HWND: AtomicIsize`（当前小窗 HWND）、`WX_PREFIX: Mutex<Option<String>>`（= `callback_prefix(qrconnect_url)`，即 `redirect_uri` 的 scheme://host/path）。`open()` 记前缀；`run_host_inner` 建窗后记 HWND；`WM_DESTROY` / 线程退出清零。
- 新增 `close_if_callback(url: &str)`：前缀匹配（`is_callback_url`）且 `WX_HWND != 0` 时 `PostMessageW(hwnd, WM_CLOSE, 0, 0)`，日志 `[rmb-wx] tab reached oauth callback; closing login window`。
- `main.rs`：`RmbRequestHandler::on_address_change` 在 `frame.is_main() != 0` 之后 `#[cfg(windows)] wx_login::close_if_callback(&url.to_string());`。
- 小窗自身路径不变（`deliver()` 照常投递回调并关闭）；手动关闭照常。

### 22.3 验证（0.7.45）

- 单测 `wx_login::tests::callback_prefix_matches_the_oauth_callback_url`；shell 单测 **111 passed**。
- 腾讯云登录页（`https://cloud.tencent.com/login`，隔离 profile，`RMB_REMOTE_DEBUG_PORT=9360` / `RMB_CONTROL_PORT=9361` / `RMB_WX_LOGIN_SHOW=1`，release `rmb-shell.exe --show --url=https://cloud.tencent.com/login`，脚本 `D:/cef-build/escheck/wx_probe.py`）：
  - 页面载入后 `RmbWxLoginWnd` 弹出且可见（`IsWindowVisible=1`），日志 `callback prefix = Some("https://cloud.tencent.com/login/callback")`；首轮 WebView2 渲染进程失败后 `--no-sandbox` 重试成功（`navigation completed success=true`）。
  - CDP `Page.navigate` 让标签页主框架到 `https://cloud.tencent.com/login/callback?code=TESTCODE123&state=SYNTHETIC` → `FindWindowW("RmbWxLoginWnd")` 0.3 s 内为空，日志 `[rmb-wx] tab reached oauth callback; closing login window`、`[rmb-wx] login window closed`。
  - 截图 `D:/cef-build/escheck/tencent_tab.png`（腾讯云登录页，二维码正常渲染）。
- `RMBrowser-Setup-0.7.45.exe` 152,264,788 B，sha256 `58c86955490a3144309f6fc19421947b8c7a49caae8a22cf110bf113dbbe8af3`。

### 22.4 变更文件（0.7.45）

| 文件 | 改动 |
|---|---|
| `shell/src/wx_login.rs` | `WX_HWND` / `WX_PREFIX`、`close_if_callback`、`WM_DESTROY` 清理、单测 `callback_prefix_matches_the_oauth_callback_url` |
| `shell/src/main.rs` | `on_address_change` 主框架调用 `wx_login::close_if_callback` |
| 版本文件 | `Cargo.toml` / `shell/Cargo.toml` / `installer/build-installer.sh` / `installer/rmb-browser.nsi` / `shell/rmb.rc` / 两个 `Cargo.lock` / `update.json` → 0.7.45 |
| 文档 | `README.md`、本文件 §22、`docs/RMB浏览器-安装与使用.txt`、`skills/rmb-browser/SKILL.md`、`shell/README.md`、`update.json` |
