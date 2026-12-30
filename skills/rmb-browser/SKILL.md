---
name: rmb-browser
description: 用 RM浏览器（rmb-shell）打开网页、截图、视觉走查或跑自动化脚本时使用。0.7.20 起不再有 hidden 模式：主窗口可见，并为每个 AI 任务新建独立空间（TaskSpace，按任务命名），AI 标签都开在这个空间里，不混进用户当前空间、不碰用户主 profile；0.7.37 起 AI 任务窗在后台静默（默认隐藏，不弹前台、不进任务栏），用户从 Space 列表/总览点开才显示。触发词：rmb 浏览器、rmb-shell、打开网页、截图、走查、自动化浏览器。
---

# RM浏览器（可见窗口 + 任务空间）

用 RM浏览器打开网页 / 截图 / 走查时，按下面顺序选方式。0.7.20 起**主窗口没有隐藏模式**（`--hidden` 仅作为显式调试开关保留，AI 不要用），AI 在**自己的新空间**里操作，不污染用户正在用的空间。0.7.37 起 AI 任务窗**后台静默**：默认隐藏、不弹前台、不抢焦点、不进任务栏；用户从主窗 Space 列表/总览选中该任务空间（`/control/space?op=use`）时才显示成普通窗口。

1. **优先 MCP `RMBrowser` 工具**（ego 式用法）：
   - 第一步调用 `browser_task action=start title=<任务名>`：它确保 `rmb-shell` 运行，并**新建一个同名的空间（TaskSpace）**（同名活跃空间已存在时直接复用）作为当前空间，之后 `browser_open` 的标签都开在这个空间；返回 `space: {id, name}`。0.7.37 起任务窗默认隐藏（静默后台），不需要为了「不挡用户」而绕开 MCP。缺省标题取 `RMB_TASK_TITLE` → 壳当前 taskTitle → `AI 任务 <日期 时间>`，不再是「Agent 任务」。MCP 进程重启后会从壳的 `/control/state` 接管既有任务空间（不新建、不关旧标签）。
   - 然后 `browser_open` / `browser_snapshot` / `browser_screenshot` / `browser_act` 等照常使用。
   - 需要用户手动完成一步（扫码登录、短信验证等）时调用 `browser_task action=handoff`：空间卡片显示「需要你处理」、主窗 ▦ 出现红点、Agent 底栏写「需要你处理」；此后除同标题 `action=start` 外的工具调用与 `action=end` 都会被拒 `user_handoff`。用户处理完后用**同一个标题** `browser_task action=start` 恢复（复用原空间，页面还在）。
   - 结束时调用 `browser_task action=end`：默认关掉本任务开的标签并移除任务空间；要让用户接着看某几页，传 `keep: [下标…]`（下标看 `browser_tabs`，0 起）保留这些标签与空间。不要用 `browser_tabs close` 逐个关，也不要去动用户自己的空间。
   - 0.7.33 起 AI 控制期间（Busy）Agent 任务窗的页面区对人上锁（点击/滚轮/页面键盘输入被吞，主窗和底栏/地址栏/标签栏不锁）：
     用户点「接管」后所有工具返回 `user_takeover`，必须等用户点「交还给 Agent」才能继续，别绕过；
     `browser_task action=handoff` 后页面**不锁**（用户可直接扫码/填表/点选）；用户此时点「接管」会进入「你正在控制」（`takenOver=true, needsUser=false`），
     同标题 `start` 被拒 `user_takeover`；用户直接操作完页面后让你继续时，同标题 `start` 清 `needsUser` 回 Busy（两条恢复路径见 `docs/task-semantics.md` §10）。
     锁定期间用户在 Agent 窗地址栏导航/后退/前进/刷新也算用户接管。
   - 0.7.34：Agent 任务窗底部又变回原生胶囊任务条（0.7.27 样式），并加了状态色窗口光晕与 AI 指针旁的动作气泡（都是纯视觉、点击穿透，不改任何工具语义）；`browser_task action=handoff` 时胶囊与光晕变琥珀色「需要你处理」。
   - 0.7.36：AI 控制期间（Busy）Agent 任务窗页面的**字符输入**（WM_CHAR / 中文输入法上屏 / 粘贴）也一并拦住，
     锁定期间用户打字不会混进 AI 正在填的表单（地址栏/标签栏/胶囊与主窗照常可用；接管后正常输入；交还给 Agent 立即重锁）。
   - 0.7.35：主窗 ▦ Space 悬停预览卡改成 ego 样式——圆角卡片 + 阴影 + 圆角边框的真实页面缩略图（抓当前空间活动标签页的视图；抓不到降级为圆角站点卡），纯展示、点击穿透，不改任何工具语义与接口。
   - 0.7.37：AI 任务窗后台静默（默认隐藏、不进任务栏、不抢焦点；用户点开 Space 时才显示）；`browser_key` 修复（输入锁只拦人类真实按键，CDP 注入的 Enter/Tab/方向键/文本在 Busy 锁定页上照常生效）；全页截图不再因窗口被遮挡/隐藏停帧而超时；`browser_open` 打不开地址会报错；`browser_downloads list` 默认只列本次会话期间出现的文件；网络日志 URL 截断 140 字；`browser_act` 返回的 url/title 同步取同一时刻。
   - 0.7.45：微信登录小窗（「微信登录 - RM浏览器」WebView2 小窗）在已登录后自动关闭：扫码/快捷登录完成、标签页主框架到达微信 OAuth 回调地址时即关，不再挂在已登录页面上；小窗里的「微信快捷登录」卡片保留显示。只是浏览器自身 UI 行为，工具接口与语义不变。
   - 0.7.44：关窗语义修正——用户在 AI 任务窗点 ×（或 Alt+F4）只会**隐藏**任务窗、主窗回到「我的空间」总览，任务、标签、页面状态与卡片角标都保留，从卡片点开还是同一个窗口、页面不重载；主窗在 Space 视图点 × 改为回总览（在总览页点 × 才退出）；总览卡片小图的 × 仍是彻底关闭空间（AI 操作中被拒并提示、最后一个空间不可关）。不要靠「用户关窗」推断任务结束——任务照常运行，`browser_task action=end` / `browser_task end` 才回收空间。工具栏「AI 任务弹出」开关提示改为「AI任务弹出」/「AI任务隐藏」，眼睛（收藏栏开关）按钮尺寸修正为与开关、空间按钮一致。
   - 0.7.43：支持网页视频播放——内置自编译 CEF 158 开启 H.264/AAC 专有编解码器（MP4/H.264 视频与 AAC 音频可直接播放、MSE H.264/AAC 可用；DRM/Widevine 加密流仍不支持）。
   - 0.7.42：修复点下载提示卡片的「打开」「打开文件夹」导致整个浏览器卡死白屏（下载的 exe 触发系统安全警告时 UI 线程持锁调 ShellExecuteW 自死锁）；现在按钮动作在后台线程执行，卡片立即收起，安全警告照常弹出、界面不再卡。
   - 0.7.41：下载提示参考 360 浏览器——下载/完成时主窗口右下角弹出浮动卡片（下载中=进度环+进度条；完成=绿勾「下载完成」+「打开」「打开文件夹」，10 秒自动收起、悬停暂停、✕ 立即收起）；工具栏下载按钮下载中/有新下载未读时变蓝，打开下载窗口后恢复；0.7.40 的底部下载栏保留。
   - 0.7.40：下载可见反馈——网页触发下载时主窗口底部弹出下载栏（「正在下载：文件名（进度%）」→「已下载：文件名（大小）」，带「打开」「文件夹」「✕」）；下载目录已有同名文件时自动存为「文件名 (1).扩展名」不覆盖。
   - 0.7.39：主窗口标签栏「显示收藏」与「▦ 空间」之间新增「AI 任务弹出」开关（火花图标，蓝=开/灰=关），对应 `/control/space?op=use`：开=op=use 直接弹出 Agent 任务窗（默认，同 0.7.37/0.7.38）；关=Agent 不能弹出、任务全部在空间内静默（`op=use` 返回 `silent:true`，用户从空间总览手动点开仍可查看）。设置 `settings.json` → `agent_popout` 持久化。
   - 0.7.38：启动时自动清掉旧的 `spaces.bak-*` 旧空间备份（只留本次升级迁移刚生成的那份，下次启动自动清掉），安装新版清旧 exe 备份；工具行为与 0.7.37 相同（全页截图/键盘/后台静默那套开关保留未改）。
   - 每个工具结果都带 `state` 一行（如 `[space 2 "查天气" ready; tabs 1 active 0]`）：`user_control` = 用户已接手、`stopped` = 用户已终止、`finished` = 任务已结束。看到 `user_control` / `stopped` 就停下报告，不要绕过去重试（工具会返回 `user_takeover` / `task_stopped` 拒绝）。
   - 快照 `ref` **绑定元素**（0.7.37 起）：同一元素跨多次 `browser_snapshot` 与 `browser_eval` 保持同一编号，不用担心中间调 eval 就作废；只有元素脱离文档才报 `stale_ref`，页面跳转后旧 ref 报 `unknown_ref`——遇到就重新 `browser_snapshot`，不要猜下标。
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

4. **连接器 / 安装目录（0.7.21 起）**：安装包把 `rmb-shell.exe`、`rust-mcp-browser.exe` 和 `ocr/` 装在同一个目录（`%LOCALAPPDATA%\Programs\RMBrowser`），安装时自动跑 `rmb-shell.exe --write-mcp-config` 往 `%USERPROFILE%\.workbuddy\mcp.json` 合并 `RMBrowser` 条目（检测不到 WorkBuddy 时跳过）。WorkBuddy 里没看到 `RMBrowser` 时，在安装目录手工运行 `rmb-shell.exe --write-mcp-config` 后重启 AI 工具；升级安装包前先完全退出 WorkBuddy 等 AI 工具。`rmb-browser.py` 查找 `rmb-shell.exe` 也优先安装目录，再回退本脚本同目录 / 仓库构建产物。

规则：
- 不要再传 `--hidden` / 设 `RMB_HIDDEN=1`（用户明确要求隐藏调试除外；0.7.37 起任务窗本身默认就是静默后台的，不需要这个开关）。`--show` / `RMB_SHOW_WINDOW=1` 仍可强制可见，默认主窗口本来就可见。
- 每个任务用 `browser_task start title=<任务名>`（或 CLI `--title`）新建/复用同名空间；`POST /control/space?op=new&title=...` 返回 `{ok, id, name}`，`POST /control/open?url=...&space=<id>` 把标签开进指定空间。`op=rename` / `op=use` / `op=close` 可改名 / 切换 / 关闭任务空间（`op=close` 永不删最后一个空间）。所有普通空间共享同一 profile 登录态（cookie 共享，仅无痕隔离）；页面弹窗（`window.open`/`target=_blank`）留在打开它的空间，Agent 空间的弹窗仍在同一 Agent 窗口。
- 任务必须闭环：`start` 之后要么 `end`，要么 `end keep=[…]`（留页给用户）；不要一个任务没 `end` 就 `start` 下一个（旧空间和标签会留在浏览器里且不再受管）。`end` 的 `keep` 越界会被拒绝且不关任何标签，改对下标再调。handoff 后必须用同标题 `start` 恢复或等用户处理，不能 `end`。
- 用独立数据目录（`RMB_AGENT_DATA_DIR` 或 `RMB_USER_DATA_DIR`），不要碰用户主 profile。
- 端口上的浏览器若没有 rmb 控制口（`/control/state` 返回 `{busy,takenOver,stopped}`），不是 rmb-shell，别附着；控制口只认与 CDP 端口配对的 `CDP+1`。
- 默认不附着用户开着的 9222 主实例以外的东西；CLI 只复用自己状态文件里的实例，要复用其它实例（如视觉走查 9345）才设 `RMB_CDP_PROBE_PORTS=9345`。
- 完整参数 / 环境变量表见仓库 `docs/agent-invocation.md`。
