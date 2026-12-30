# rust-mcp-browser

用 Rust 写的本地浏览器 MCP 服务器：把 Edge / Chrome / Chromium 通过 CDP 变成一组标准 MCP 工具，任何 MCP 客户端（Claude Code、Codex、WorkBuddy 等）都能直接驱动它。

## Linux 版（进行中）

RM浏览器（RMBrowser）Linux 版沿用本仓库原结构：主 crate（MCP 服务）+ `shell/`（CEF 桌面壳）。当前 `shell/` 在 Linux 上以 **CEF 158 Views** 编译运行（无需 GTK 开发包），X11（Xvfb 1440x900）下已验证：CEF Views 主窗渲染新标签页、`/control/open` 加载网页并新增标签、`/control/task`、`/control/state`、CDP `/json/list` 正常。

已做最小适配：`shell/src/platform_linux.rs`（bubble no-op）+ `main.rs` / `ui_windows.rs` / `backup_ui.rs` / `headless.rs` / `import.rs` 的 `cfg(windows)` 收敛（Windows 行为不变）。Linux 暂缺：hover/光标轮询与拖窗拖标签（X11 `XQueryPointer`/XI2）、pill / aura / bubble / space_preview / dl_toast / shield / char_lock 原生浮层、wx_login（WebView2）、update 安装器、DPAPI（恒等 stub）、离线 OCR。估日常可用 10–15 人日；移植笔记见 `.6:~/rmb/LINUX_PORTING_NOTES.md`（本轮另附）。

Linux 构建/运行（`.6`，用户态，无 root）：
```
. ~/work/bin/xenv.sh && xstart                  # Xvfb :99
cd ~/rmb && CEF_PATH=~/cef/cef_linux_x86_64 cargo build --release --offline
~/rmb-run/run_shell.sh                          # 启动 shell（CEF_PATH + LD_LIBRARY_PATH + DISPLAY）
```
CEF 158.0.7 Linux minimal 解包布局按 `download-cef` 约定（`Release/`、`Resources/`、`include/`、`cmake/`、`libcef_dll/`、`archive.json`）；离线 crate 在 `~/rmb/vendor/`（`shell/.cargo/config.toml`）。

## 当前状态（0.7.45：微信登录小窗在已登录后自动关闭——标签页主框架到达微信 OAuth 回调地址（小窗 qrconnect URL 的 `redirect_uri` 前缀）时，RMB 自动关闭「微信登录 - RM浏览器」WebView2 小窗，不再出现「已登录了、角落还挂着微信登录小窗」；扫描页面自己的二维码登录、小窗自己走完回调两条路径都会关；小窗里的「微信快捷登录」卡片恢复显示；含 0.7.44：空间/任务窗「×」语义修正——点 AI 任务窗的 ×（含 Alt+F4）不再销毁窗口和回收空间，改为隐藏窗口、保留 BrowserView/页面状态/任务态/标签与卡片角标，主窗回到「我的空间」总览，点卡片恢复同一个任务窗且页面不重载；主窗在 Space 视图点 × 改为回到总览（不退出浏览器），在总览页点 × 才真正退出；总览卡片小图的 × 仍是「彻底关闭空间」的唯一 UI 入口（AI 正在操作时拒绝并提示、最后一个空间不可关，守卫不变）；程序化销毁（`close_space_now` / `op=close` / `browser_task end` / 退出）、拖拽撕出的独立窗 ×、任务条「终止任务」语义不变；工具栏「显示收藏」眼睛按钮尺寸修正为与火花开关/▦ 空间按钮一致（`drag_idx = n+3` + chip 内边距 2,2），开关提示改为「AI任务弹出」/「AI任务隐藏」；含 0.7.43：支持网页视频播放——内置自行编译的 CEF 158 开启 `proprietary_codecs=true ffmpeg_branding=Chrome`，含 H.264（Baseline/Main/High）与 AAC 解码，网页里的 MP4 视频（H.264 画面 + AAC 音频）可直接播放、MSE H.264/AAC 可用；含 0.7.42：修复点下载气泡卡死——0.7.41 里点右下角下载提示卡片的「打开」/「打开文件夹」时，遇到系统「打开文件 - 安全警告」（下载的 exe 带 Zone.Identifier）会把整个浏览器卡成白屏无响应（`dl_toast.rs` 持 `TOAST` 锁调 `ShellExecuteW`，系统弹安全警告泵嵌套消息，回到同线程 `wnd_proc` 再 `TOAST.lock()` 自死锁）；现改为锁内只做命中测试并先收起卡片、`ShellExecute`/`reveal_in_explorer` 放后台 STA 线程执行，`ACTING` 原子量防重入，锁用 `unwrap_or_else(|e| e.into_inner())` 防毒化，鼠标移动/定时器在动作期间短路；含 0.7.41：下载提示参考 360 浏览器——下载/完成时主窗口右下角弹出提示卡片（下载中=蓝色进度环+进度条，完成=绿勾「下载完成」+「打开」「打开文件夹」），10 秒自动收起（鼠标悬停暂停），工具栏下载按钮下载中/有新下载未读时变蓝，打开下载窗口后恢复灰色；含 0.7.40：修复「点下载模板没反应」——网页触发下载时主窗口底部弹出下载栏（正在下载：文件名（进度%）→ 已下载：文件名（大小）+「打开」「文件夹」「✕」），同名文件不再覆盖自动改名 (1)/(2)；含 0.7.39：工具栏新增「AI 任务弹出」开关——位于「显示收藏」与「空间」按钮之间，控制 `/control/space?op=use` 是否可弹出 Agent 任务窗（开=蓝色火花，op=use 直接弹出；关=灰色，Agent 不能弹出、任务全部在空间内静默，空间总览里手动点开仍可查看；默认开保持 0.7.37/0.7.38 行为，开关持久化到 settings.json 的 `agent_popout`）；含 0.7.38：启动清理旧 spaces.bak 备份与旧 exe 备份（性能 A/B 实测后 0.7.37 防节流开关保持不动）；含 0.7.37：AI 任务后台静默 + browser_key 修复 + 全页截图/细节修复——Agent 任务窗默认**隐藏不弹前台**（不进任务栏、不抢焦点），用户从 Space 列表/总览点开才显示（`/control/space?op=use` → `focus_agent_window` 恢复普通窗口样式并 ShowWindow；隐藏时不布防盾/光效）；`browser_key` 恢复可用（`RmbKeyboardHandler` 输入锁只吞 OS 原生按键 `os_event.is_some()`，放行 CDP 注入，Busy 锁定的 Agent 页上 Enter/Tab/方向键/文本都生效；人类键盘锁不变）；全进程常开 `disable-backgrounding-occluded-windows` 等 + `CalculateNativeWinOcclusion` 防止隐藏/遮挡窗口停帧（全页截图 `captureBeyondViewport` 不再卡）；快照 ref 绑定元素、跨快照与 `browser_eval` 保持稳定编号；`browser_open` 打不开时报错；网络日志 URL 截断 140 字；`browser_downloads list` 默认只列本次会话出现的文件；`browser_act` 返回 url/title 防一拍滞后；修复不同名 `browser_task start` 误复用旧任务空间；含 0.7.36：Agent 任务窗键盘锁补齐**字符输入**——AI 控制期间（mode 1）发往 Agent 任务窗页面的字符输入全部拦住（`WM_CHAR` / `WM_IME_*` / 粘贴 / 中文输入法上屏；0.7.33 只吞了 keydown，打字仍会漏进 AI 正在填的输入框），主窗页面与 Agent 窗地址栏/标签栏/胶囊不受影响，接管/需要你处理/停止时输入正常，交还后立即重锁；含 0.7.35：Space 按钮悬停预览卡改 ego 样式——新 `shell/src/space_preview.rs` 分层窗口自绘大圆角白卡（22 DIP 圆角 + 柔和投影）+ 圆角边框的**真实页面缩略图**（`PrintWindow(PW_RENDERFULLCONTENT)` 抓当前空间活动标签页的 CEF 视图，150×88 DIP 缩略图、按 2x 抓图；按 空间/标签/URL/标题 缓存；黑图/超 150ms/抓不到降级为「空间色渐变 + 放大 favicon/地球 + host」圆角站点卡，不再退回纯色方块）；含 0.7.34：Agent 任务窗恢复原生 GDI 胶囊任务条（`pill.rs` 接回，新增「需要你处理」琥珀态）+ ego 式特效（`aura.rs` 窗口光晕：贴边蓝雾 + 弧形亮带游走 + 呼吸；`bubble.rs` 顶层可穿透动作气泡「正在浏览网页」）；含 0.7.33：Agent 任务窗人机互斥——AI 控制期间只锁 Agent 任务窗的页面内容区（鼠标点击/滚轮/键盘，主窗与 Agent 窗底栏/地址栏/标签栏永不锁），被吞的点击有禁止提示气泡 + 底栏状态闪示「Agent 正在控制 · 点「接管」解锁」；「需要你处理」点底栏「接管」进入「你正在控制」（mode 3，AI 调用拒 `user_takeover`）而不是回到「Agent 正在控制」；锁定期间用 Agent 窗地址栏导航 / 后退前进刷新即视为用户接管；`docs/task-semantics.md` 写清两条恢复路径；含 0.7.32：任务空间对齐 ego——弹窗按来源归位（Agent 空间弹窗留在同一 Agent 窗口，不落主窗当前空间）；所有普通空间共用同一 profile/CEF 全局 context（登录态/cookie 共享，仅无痕隔离；旧 `space-*` 目录启动时挪进 `spaces.bak-<时间>`）；启动清理历史空空间（先备份 `spaces.json`，总览只画有内容/活跃/委托空间）；关最后一个标签自动回收空间；MCP 以壳为真源（`/control/state` 对齐 `taskSpace/taskTitle`，MCP 重启接管既有任务空间、同名 `start` 复用、默认名不再叫「Agent 任务」）；新增「需要你处理」交接态（`browser_task action=handoff` + `/control/task?op=handoff|resume`，总览卡片黄标/主窗 ▦ 红点/Agent 底栏文案，handoff 期间其它工具拒 `user_handoff`）；含 0.7.31：Agent 任务窗口补齐浏览器顶栏（标签条 + 后退/前进/刷新 + 地址栏，标题/地址/favicon 随页面同步）；新标签页「常用站点」改为先显示最近打开的网站（历史去重，按时间新→旧）再由书签补齐；拆出的独立窗口默认尺寸收小到能放进屏幕；含 0.7.30：标签拖拽加滑动动画（拖动跟手、邻位平滑让位）；拆出的独立窗口补齐浏览器外观（标签条 + 后退/前进/刷新 + 地址栏，标题随页面更新）；修复工具栏「检查更新」提示「没有配置更新地址」；含 0.7.29：标签页可拖拽换位、拖出成独立窗口（页面原样保留）、单标签或空白条拖窗；标签标题自适应不再挤扁网站图标；亮色标签底色对调（选中白 / 未选灰）；微信登录小窗 356×563 去掉滚动条；含 0.7.28：AI 任务改为独立 Agent 窗口（不切用户空间、不遮挡主窗口、不锁鼠标键盘），底栏四态常驻任务条（Agent 正在控制 / 你正在控制 / 任务已终止 / 任务已完成），任务结束或关窗自动回收任务空间，MCP 改名 RMBrowser（旧键自动迁移）；含 0.7.27：修复工具栏「检查更新」图标不显示（补 16px 四主题色图标 + 按钮宽 30px）+ 空间总览每张卡片加关闭按钮（×，AI 正在操作时拒绝并顶部提示；仅一个空间时不显示）；含 0.7.26：账号备份改本机加密转发（服务器只转发、不保存不备份）+ 品牌文案统一为「RM浏览器 / RMBrowser」；含 0.7.25：安装升级修复——AI 工具开着也能升级（运行中的旧 MCP exe 改名让位，不打断当前会话）；含 0.7.24 四位专家验收项修复——AI 标签只认本空间（`/control/tabs` 唯一匹配）+ 测试隔离/进程树清理 + 启动不再静默导入/联网 + 地址栏不显 NTP 文件路径与导航同步 + 快照 role/name/截断标记 + 空间归属 ownership + 任务条重做（ego 科技感渐变药丸/发光图标）；含 0.7.23 任务控制态、0.7.22 窗口拖拽修复、0.7.21 安装包内置 MCP 服务端等）

- **微信登录小窗已登录后自动关闭（0.7.45）**：
  - 现象：在管理控台等带微信登录的页面上扫页面里的二维码登录成功后，「微信登录 - RM浏览器」小窗（WebView2，356×563）一直挂在右下角不消失；12-29 曾在站点侧误加 `fast_login: 0` 试图关窗，实际关不掉小窗、只把小窗里的快捷登录卡片也关掉了（登录页出现两个二维码）。
  - 根因：`shell/src/wx_login.rs` 的小窗只在**它自己**的 WebView2 走完 OAuth 回调（`deliver()` → `WM_CLOSE`）或被手动关闭时才关；扫页面自带二维码时回调发生在 CEF 标签页（如 `https://gkl.supay.tech/es-wx/callback` → 303 → 管理控台 `/`），小窗不知道已登录。该小窗 0.7.8 引入时就没有这条联动（0.7.13/14/15/26/29 只改图标、显示时机与尺寸）。
  - 修复：新增 `WX_HWND`（当前小窗句柄）、`WX_PREFIX`（从 qrconnect URL 的 `redirect_uri` 解出的回调前缀）；`close_if_callback(url)` 在主框架 URL 命中该前缀时 `PostMessageW(hwnd, WM_CLOSE)`；`main.rs` 的 `on_address_change`（`frame.is_main()` 之后）调用它；`WM_DESTROY` / 线程退出清理状态。`fast_login: 0` 撤回（文本同 0.7.44/0.7.43 恢复）。
  - 验证：单测 `wx_login::tests::callback_prefix_matches_the_oauth_callback_url`，shell 单测 **111 passed**；腾讯云登录页（`https://cloud.tencent.com/login`，内嵌 `open.weixin.qq.com/connect/qrconnect` iframe）隔离实例实测：小窗弹出可见（`RmbWxLoginWnd`，`callback prefix = Some("https://cloud.tencent.com/login/callback")`）→ CDP 让标签页主框架导航到回调地址 → 0.3 秒内小窗消失，日志 `[rmb-wx] tab reached oauth callback; closing login window` / `login window closed`；安装包 `RMBrowser-Setup-0.7.45.exe` 152,264,788 B（sha256 `58c86955…8af3`）。
- **空间/任务窗「×」语义修正（0.7.44）**：
  - 现象：在 AI 任务窗（独立顶层窗，`origin=agent`）标题栏点 × / Alt+F4 会把窗口和空间一起销毁——任务被强行结束、标签全没、空间从总览消失；主窗停在某个 Space 视图时点 × 会直接退出整个浏览器。
  - 根因：Agent 窗的 × 走 CEF `on_window_closing`（不可取消）→ `Window::close()` 销毁 BrowserView 并触发空间回收，「用户关窗」与「程序化销毁」共用一条路径；主窗自绘关闭按钮无条件 `win.close()`，不看是否在总览。
  - 修复：新增 `shell/src/space_close.rs`（纯函数 `main_close_action` / `agent_window_close_decision` + Win32 子类化钩子），在 CEF 关闭前拦截 `WM_CLOSE` / `SC_CLOSE`：Agent 窗若所属 space 仍在 `AGENT_WINDOWS` 且应用未退出 → 投递 `RmbAgentUserCloseTask`，`ShowWindow(SW_HIDE)` 隐藏窗口（绝不 `win.close()`，页面和 BrowserView 原样保留）并让主窗回到总览；主窗不在总览 → 回总览，在总览才放行退出；`close_space_now` 先移除空间再关窗、退出时 `set_quitting()`、关最后一个标签退出时 `allow_main_close()`，这些程序化关闭照旧销毁。
  - 另：工具栏眼睛（收藏栏开关）按钮此前被拉成占满 tab 条的长条——`compute_tab_bar_geom` 里拖拽占位索引写成了 `n + 4`（实际是 `n + 3`，`n + 4` 是眼睛 chip），弹性宽度给错了项，且眼睛 chip 用了 `pad_h=5`；现改回 `drag_idx = n + 3`、chip 内边距 `(2,2)`，实测 28×28 与火花、空间按钮一致；开关提示改为「AI任务弹出」/「AI任务隐藏」。
  - 验证：新增 `tests/space_close_semantics.py`（真实 `PostMessageW(WM_CLOSE)`，A1/A2/D1/A3/F1/E1/B1/B2 全过，`SPACE CLOSE SEMANTICS OK`）；shell 单测 **110 passed**（新增 2 条）；工具栏截图 `tests/out/space-close-0.7.44-toolbar.png`；安装包 `RMBrowser-Setup-0.7.44.exe` 152,257,914 B（sha256 `dbb776c8…448d517`）。
- **支持网页视频播放（0.7.43）**：
- 现象：0.7.42 及更早版本打开带 MP4 视频的网页放不出来（`video.canPlayType('video/mp4; codecs="avc1…"')` 为空）。
- 根因：官方预编译 CEF 158 默认 `proprietary_codecs=false`，不含 H.264/AAC。
- 修复：自行编译 CEF 158（Chromium 158.0.8127.108，`is_official_build=true proprietary_codecs=true ffmpeg_branding=Chrome`），替换内置 `libcef.dll`（319,895,552 B）及同批 `chrome_elf.dll`、`*.pak`、`icudtl.dat`、`v8_context_snapshot.bin`、`locales/*.pak`。
- 验证：隔离实例实测 `avc1.42E01E`/`avc1.4D401E`/`avc1.64001F` 与 `mp4a.40.2` 全部 `probably`，`MediaSource` H.264/AAC 为 `true`；本地 H.264+AAC 测试视频（640×360/3s）`loadedmetadata→canplay→playing→ended`、画布取帧非黑；AAC 经 `decodeAudioData` 解码成功（2s / 44.1kHz / 88200 样本）；shell 108 + MCP 6 单测、四回归全过。
- **修复点下载气泡「打开」卡死无响应（0.7.42）**：
  - 现象：0.7.41 下载完成气泡上点「打开」（或「打开文件夹」）后，整个浏览器窗口变白、Windows 报「应用程序没有响应」；点下载的 exe 必现，文件夹/文档不触发。
  - 根因：`shell/src/dl_toast.rs` 的 `wnd_proc` 在 `WM_LBUTTONDOWN` 里持 `TOAST` 互斥锁调用 `shell_open`（`ShellExecuteW`）；下载的 exe 带 `Zone.Identifier`（ZoneId=3），系统弹出「打开文件 - 安全警告」并泵嵌套消息循环，消息回到同线程的 `wnd_proc` 再次 `TOAST.lock()` → 自死锁（dbghelp 栈：`NtWaitForAlertByThreadId ← …Mutex::lock_contended ← dl_toast::win::wnd_proc ← DispatchMessageW ← CoWaitForMultipleHandles ← window.storage(CheckSmartScreenWithAltFile) ← ShellExecuteExW ← ShellExecuteW ← shell_open ← dl_toast::win::wnd_proc`）。
  - 修复：锁内只做命中测试（`take_click`：先把卡片 `hide_toast`，返回动作与路径），出锁后再派发；`Open`/`Reveal` 在 `spawn_shell` 新建的 STA 线程（`CoInitializeEx(COINIT_APARTMENTTHREADED)`）里执行 `shell_open` / `reveal_in_explorer`，不再阻塞 UI 线程；`ACTING: AtomicBool` 防重入（点击、`WM_MOUSEMOVE`、`WM_TIMER` 在动作期间短路）；全部 `TOAST.lock()` 改为 `.unwrap_or_else(|e| e.into_inner())`。
  - 验证：shell 单测 **108 passed**、MCP **6 passed**；四回归全过；隔离实例三场景 PASS（txt 打开 → 新 notepad 进程 + 卡片收起 + UI 线程 `WM_NULL` 有响应；打开文件夹 → 新资源管理器窗口 + 收起；无 MOTW 场景同样通过；日志无 `UpdateLayeredWindow failed`）。
- **下载提示 360 风格：右下角气泡 + 下载按钮高亮（0.7.41）**：
  - 新增 `shell/src/dl_toast.rs`：主窗口右下角浮动卡片（`WS_POPUP` 分层窗，owner=主窗口，`WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`，不抢焦点/不进任务栏，随主窗口最小化）；
    `on_before_download` → `dl_toast::notify` 弹出，下载中显示进度环 + 「正在下载」+ 文件名 + `45% · 1.2 MB / 2.4 MB` + 进度条；
    完成后切换为绿勾 + 「下载完成」+ 文件名 + 「2.0 KB · 已保存到下载文件夹」+「打开」（主按钮）「打开文件夹」；中断/取消显示红叹号 + 「查看下载」；
    卡片 10 秒后自动收起（鼠标悬停期间暂停），点 ✕ 立即收起；点「打开」/「打开文件夹」执行后收起；旧下载的延迟回调不会顶替新下载的卡片（按下载 id 判定）。
  - 工具栏下载按钮（`UiHandles.download_button`）下载中 / 有新下载未读时变蓝（`e896_1a73e8_16.png` / 暗色 `e896_8ab4f8_16.png`），打开下载窗口（`clear_download_unread`）后恢复灰色。
  - 0.7.40 的底部下载栏保留不变（持久状态显示）；新图标 `e896_1a73e8_16.png` / `e896_8ab4f8_16.png` 由 `e896_5f6368_16.png` 重新着色。
  - 验证：shell 单测 **108 passed**（新增 `dl_toast::tests::content_maps_each_state`）、MCP **6 passed**；四个核心回归全过；
    隔离实例实测：点下载 → 0.2s 内右下角出现气泡（下载中 20% 截图 → 完成绿勾 + 两按钮截图）；点「打开文件夹」打开 Explorer 并收起；
    ✕ 点击收起；完成 10 秒无操作自动收起；二次下载生成 `模板 (1).xlsx`；暗色主题渲染正常；无 `UpdateLayeredWindow` 失败日志。
- **下载栏反馈 + 同名不覆盖（0.7.40）**：
  - 现象：点网页「下载模板」时文件其实已存进下载目录，但界面没有任何提示，看起来像没反应。
  - 主窗口底部新增下载栏（`download_bar` / `download_label` / `download_open_btn` / `download_reveal_btn`，默认隐藏）：
    `on_before_download` 时弹出并显示「正在下载：文件名（进度%）」，`on_download_updated` 刷新进度；
    完成后显示「已下载：文件名（大小）」，带「打开」「文件夹」「✕」按钮（`download_bar_action`：1=打开 2=文件夹 3=收起）；
    下载中隐藏「打开」按钮；收起后工具栏下载按钮（Ctrl+J）仍可查看全部下载记录。
  - 同名文件不再覆盖：`unique_download_path`（`模板.xlsx` → `模板 (1).xlsx` → `模板 (2).xlsx`），重试下载前先删掉上次残留的未完成分片。
  - 验证：shell 单测 **107 passed**（新增 `downloads::tests::bar_text_covers_every_state`、`tests::unique_download_path_never_overwrites`）、MCP **6 passed**；
    四回归全过；隔离实例实测：点击下载后底部出现下载栏（截图确认「正在下载 100%」→「已下载：模板.xlsx（2.0 KB）」+ 打开/文件夹/✕）、
    二次下载生成 `模板 (1).xlsx`、真实点击 ✕ 收起下载栏恢复全高。
- **AI 任务弹出开关（0.7.39）**：
  - 主窗口标签栏在「显示收藏栏」与「▦ 空间」之间新增一个火花图标按钮（`shell/src/main.rs` `agent_popout_button` / `agent_popout_chip`，图标 `e8a7_*` 取自 V4 精工 `ai` 图标）。
  - **开（蓝色）**：`/control/space?op=use` 可以弹出/聚焦 Agent 任务窗（`switch_space_now` → `focus_agent_window`，同 0.7.37/0.7.38）；点开时若已有隐藏的 Agent 任务窗会一并弹出。
  - **关（灰色）**：`op=use` 对 Agent 空间不再弹出（返回 `{ok:true, silent:true}`，任务窗保持隐藏静默）；用户从空间总览/历史手动点开仍可查看；非 Agent 普通空间不受影响。
  - 设置项 `settings.json` → `agent_popout`（默认 `true`，旧配置缺省为开）；点击即保存并重绘按钮，重启保留。
  - 标签栏子视图数由 `n + 9` 变为 `n + 10`（`compute_tab_bar_geom` 的 `drag_idx` 顺延为 `n + 4`）。
  - 验证：shell 单测 105、MCP 6；`mcp_cold_start` / `task_semantics` / `task_space_isolation` / `smoke` 全过；隔离探针实测「默认开 op=use 弹出 → 点按钮关（settings.json=False）op=use 返回 silent 且窗不弹 → 再点开 op=use 恢复弹出」。
- **旧备份自动清理（0.7.38）**：
  - **`spaces.bak-*` 只留最新一份**：启动时后台线程运行 `prune_spaces_backups(profile_dir, fresh_backup)`（`shell/src/main.rs`）：只保留「本次启动刚做迁移生成的那份」`spaces.bak-<时间戳>`，其余旧备份全删；没做迁移的启动（`fresh_backup=None`）连残留的也清掉。它们每个都是旧版「每空间独立 profile」的完整副本（本机实测 **585 MB**），真正的数据是 `spaces.json` + 共用 profile，备份只是一次性安全网。新增单测 `prune_spaces_backups_keeps_only_the_fresh_backup`（只留指定的新建备份，其余删；不碰 `Default`、`space-*`、无关目录）。
  - **安装器清旧 exe 备份**：`installer/rmb-browser.nsi` 覆盖安装后 `Delete` 掉 `rmb-shell.exe.*.bak` / `rust-mcp-browser.exe.*.bak`（0.7.31 时代残留，本机 27 MB）。
  - **性能 A/B 结论（不改代码）**：临时 `RMB_THROTTLE_SKIP` 钩子测了 4 种组合（隐藏 Agent 窗 + 本地 rAF/setInterval 探针页 + `full_page` 截图）：① 0.7.37 现状：页面始终 `visible` 全速（rAF 180/3s、10ms 定时器 300/3s），截图 0.88s；② 全部去掉三个 `disable-backgrounding-*` + 不关 `CalculateNativeWinOcclusion`：截图 **3/3 成功**（0.85–0.93s），但只有 **1/3 次** 页面进入 `hidden` 完全节流（rAF 0、定时器 1Hz），另 2/3 仍 `visible` 全速——节流不稳、收益没保证；③ 仅去掉三个开关：仍全速；④ 改用 CEF `window.hide()`（不管开关）：`full_page` 截图 **4/4 在 20.01s 超时**，复现 0.7.36 原始问题（已回退）。结论：**0.7.37 的防节流开关保留原样**，不做节流优化（不稳且伤截图）。其余确认已是最优：locales 仅 3 个（1.8 MB）、无每页注入脚本、胶囊/aura 定时器仅显示或 Busy 时运行、无 `--in-process-gpu`/合并进程等冒险做法。
  - **验证**：shell 单测 **105 passed**（新增 1 条）；MCP **6 passed**；`mcp_cold_start` / `task_semantics` / `task_space_isolation` / `smoke` 全过。
- **AI 任务后台静默 + browser_key / 全页截图 / 细节修复（0.7.37）**：
  - **后台静默 Agent 窗**：`create_agent_window_now` 创建的 Agent 任务窗默认隐藏（`prepare_hidden_window_style` → `window.show()` → `hide_main_window_native`，不弹前台、不进任务栏、不抢焦点）；用户在 Space 列表/总览选择该空间（`/control/space?op=use` → `switch_space_now` → `focus_agent_window`）时 `restore_shown_window_style` 恢复普通窗口样式并显示；`focus_agent_window` 对被最小化的窗口用 `SW_RESTORE`。隐藏窗口不布防鼠标/键盘盾与窗口光效（`agent_shield_target` 检查 `IsWindowVisible`/`IsIconic`；指针动作气泡原本就有可见性检查）。
  - **browser_key 修复（根因：输入锁连 CDP 注入一起吞）**：`RmbKeyboardHandler::on_pre_key_event` 与 `RmbInputHandler::on_pre_keyboard_event` 的 `page_key_locked` 拦截改为只在 `os_event` 为 `Some(MSG)`（真实键盘 / IME 的 Windows 消息）时生效；CDP `Input.dispatchKeyEvent` 的 `os_event` 为 `None` → 放行。Busy（mode 1）锁定的 Agent 页上 `browser_key`（Enter / Tab / 方向键 / 组合键 / text）恢复生效，人类真实按键仍由 CEF 锁 + `WH_KEYBOARD_LL` 盾 + `char_lock` 三层拦住。
  - **全页截图/遮挡窗口出帧**：`--disable-background-timer-throttling`、`--disable-backgrounding-occluded-windows`、`--disable-renderer-backgrounding` 从「仅隐藏启动」改为全进程常开，`--disable-features` 恒含 `CalculateNativeWinOcclusion`（`disable_features_value`）；隐藏或被他窗遮挡的窗口不再停止出帧，`browser_screenshot full_page:true`（`captureBeyondViewport`）不再因等不到新帧而 20s 超时。
  - **快照 ref 稳定化**：ref 绑定到元素（`__rmbEls` Map + `__rmbRefOf` WeakMap，`__rmbRefSeq` 单调递增），同一元素跨多次快照保持同一 `eN`；`browser_eval` 不再调用 `INVALIDATE_REFS_JS` 作废旧 ref；元素脱离文档才返回 `stale_ref`，页面跳转（新文档）仍是 `unknown_ref`；`refs_note` 同步更新。
  - **`browser_open` 打不开报错**：导航后最终 URL 为 `chrome-error://` / `edge-error://` / `about:neterror` 时返回错误 `failed to open <url>: the page could not be loaded (browser error page)`，不再成功返回错误页。
  - **网络日志 URL 截断**：`Network` 日志 `push_log` 对超过 140 字符的 `url` 只保留前缀 + `…` 并附 `url_len`（完整 URL 仍用于匹配/拦截）。
  - **下载列表按会话隔离**：`browser_downloads list` 不传 `dir` 时只列出本次 MCP 会话开始（`session_start_ms`，留 1.5s 余量）之后出现、或 `wait` 返回过的文件，结果带 `scope:"session"` / `session_since_ms`；显式传 `dir` 时 `scope:"dir"` 列全目录；`wait` 超时返回的 `files` 同样过滤。
  - **`browser_act` 返回防滞后**：结束状态改为一次 eval 同时取 `location.href` 与 `document.title`，`readyState === "loading"` 时最多再等 8×150ms，避免导航进行中「title 已是新页、url 还是旧页」。
  - **不同名新任务不再误复用旧任务空间**：`browser_task action=start` 先做 stopped/taken_over 预检，再 `new_ai_space` 建/复用空间，最后才 `/control/task?op=start` 写标题（此前先写标题导致同名判定命中旧任务空间）。
  - **验证**：shell 单测 **104 passed**、MCP 单测 **6 passed**；`tests/task_semantics.py`（含新的稳定 ref 语义）、`tests/task_space_isolation.py`、`tests/smoke.py`、`tests/mcp_cold_start.py` 通过；隔离探针：隐藏 Agent 窗 `IsWindowVisible=False`、隐藏状态下 MCP `browser_open` + `browser_key(Enter)` + `browser_key(a)` → 页面 `K=2, value='a'`、`/control/space?op=use` 后 `IsWindowVisible=True`；隐藏与显示下 `browser_screenshot full_page:true` 均 <1s 成功（bing/百度结果页/40000px 长页）；打不开的地址 `browser_open` 报错、`downloads list` 返回 `count:0 scope:session`。`tests/agent_window_lifecycle.py` / `tests/agent_input_lock.py` 已更新为先断言隐藏、再走 `/control/space?op=use` 显示（当前执行环境无交互桌面 `GetForegroundWindow()==0`，真鼠标/真键盘段未在本机复跑）。
- **键盘锁补齐字符输入（0.7.36）**：
  - **根因（0.7.33 真机实测）**：锁定期间用真实按键向 Agent 页面输入 `xyz`，页面标题从 `LOCK:agent N=1 K=3 V=abc` 变成 `LOCK:agent N=1 K=3 V=abcxyz` —— `K`（页面 `keydown` 计数）没变说明 `on_pre_key_event` 吞掉了 keydown，但 `V`（`input.value`）多了 `xyz`：Windows 每个按键还会单独产生 `WM_CHAR`（中文输入法走 `WM_IME_*`），这条字符路径 0.7.33 没拦，文本静默漏进 AI 正在填的表单。
  - **CEF 层（`RmbInputHandler`）**：接上 CEF 158 的**统一输入处理器**（`cef_input_handler_t::on_pre_keyboard_event`，先于 `RmbKeyboardHandler` 被调用）：对锁定页面的 `CHAR` / `KEYUP` 返回 1 直接吞掉，keydown 仍交回 0.7.33 的 `RmbKeyboardHandler`（壳快捷键先处理、再上锁的顺序不变）；`RmbKeyboardHandler::on_pre_key_event` 里非 keydown 事件也改成「锁定 → 1，否则 0」。
  - **Win32 层（`shell/src/char_lock.rs`，新）**：对 Agent 任务窗里**页面渲染子窗**（类名 ∈ `shield::PAGE_CLASSES`、且不越过页面内容区顶边、至少一半与页面内容区重叠）做窗口过程子类化（`SetWindowLongPtrW` + `CallWindowProcW` 链回原过程，不用 comctl32）：锁定时丢弃 `WM_CHAR` / `WM_SYSCHAR` / `WM_DEADCHAR` / `WM_SYSDEADCHAR` / `WM_UNICHAR` / `WM_IME_STARTCOMPOSITION` / `WM_IME_COMPOSITION` / `WM_IME_ENDCOMPOSITION` / `WM_IME_CHAR` / `WM_PASTE`（`WM_IME_SETCONTEXT` 等 IME 状态消息**不**动，否则会破坏输入法状态机）；锁解除（`apply_control_ui` 传 `false`）立即还原窗口过程。子类化可重入、每次 `apply_control_ui` 重枚举子窗（导航/切标签/换窗口自动重绑、已销毁的自动解绑），锁与鼠标盾共用同一目标 `(页面 rect, Agent 窗 hwnd)`，即「锁住」只有一处真源。
  - **范围红线**：Agent 窗的**顶层 HWND 永不子类化** —— 地址栏 / 标签栏 / 胶囊（CEF Views 控件）照常可用、地址栏中文输入不受影响；主窗页面按 `browser_id` 判定永不吞；接管（mode 3）/ 需要你处理（mode 5）/ 停止（mode 2）不锁，交还给 Agent 后立刻重锁。
  - **纯函数与单测**：`char_lock_decision(is_locked, is_agent_page_window)` / `is_char_input_message(msg)` / `drops_char_message(...)` / `child_is_page_window(child, page)`，`rustc --test shell/src/char_lock.rs` 4 条单测（锁定丢/非锁定放行/非 Agent 窗放行、字符消息白名单、keydown/鼠标/IME 状态消息不受影响、页面子窗判定）。
  - **测试脚本修正**：`tests/agent_input_lock.py` 的 `MAIN_TITLE_HINT` 改 `LOCK:main`（主窗标题就是标签页标题，没有 ` - RMBrowser` 后缀）；`tests/agent_harness.py::agent_button_xy` 兜底分支按 `GetDpiForWindow/96` 缩放 + 客户区 `GetClientRect/ClientToScreen` 取距右下角（primary 168 DIP / solo 68 DIP、stop 58 DIP、y 23 DIP）；`tests/task_space_isolation.py` 三条（`Default/Cookies` 假文件被 Chromium 自己删 → 改 marker 文件；`/control/tabs?space=13` 改成断言返回体 `ok:false` + `not found`；`window.open` 表达式改成返回字符串）。
  - **验证**：`.6` 上 `rustc --test shell/src/char_lock.rs` 4 passed、`python3 -m py_compile tests/*.py` 通过、Windows 分支用同签名替身做过类型检查；真机见 0.7.36 回报清单（`tests/agent_input_lock.py` A–G+Z 全量，[D] 需 K 与 V 都不变 + 中文输入法验证）。**Windows 真机补正（0.7.36-fix）**：输入法（TSF）激活时按键以 `VK_PROCESSKEY(0xE5)` 到达且文本由输入法直接提交（无 `WM_CHAR`/`WM_IME_*`、keydown 不到窗口过程），前两层拦不住；新增第三层 `WH_KEYBOARD_LL`（`shield.rs`，与鼠标盾同址布防）：锁定 + 前台是被锁 Agent 窗 + 地址栏未聚焦时在消息投递前吞掉非快捷键按键（修饰键/Esc/F1–F24/Ctrl·Alt 组合放行；地址栏聚焦时全放行，`agent_chrome_text_focused()`），单测 + `tests/agent_input_lock.py` 新增 [D2]（锁定时地址栏打字照常放行）；详见 `docs/task-semantics.md` §13.7。
- **Space 悬停预览卡改成 ego 样式（0.7.35）**：
  - **大圆角卡片 + 真实缩略图**：Space 按钮（▦）悬停 110 ms 弹出的预览卡不再是 CEF Views 的「直角白卡 + 纯色方块」——改由新模块 `shell/src/space_preview.rs` 用 Win32 分层弹窗自绘（`WS_POPUP` + `WS_EX_LAYERED | TRANSPARENT | NOACTIVATE | TOOLWINDOW | TOPMOST`，`UpdateLayeredWindow` 逐像素 alpha，点击穿透、不抢焦点、不进任务栏/Alt-Tab）：440×108 DIP 白色大圆角卡片（22 DIP）+ 柔和投影，左侧 150×88 DIP 圆角缩略图（10 DIP 圆角 + 1 px 浅色描边），右侧 16 px 粗体空间名 + 13 px 灰色「站点图标 + 当前标签标题」。浅/深主题沿用 `ui_theme`。
  - **缩略图怎么来的**：对当前空间活动标签页的 CEF 视图窗口（枚举主窗子窗，按 `Chrome_RenderWidgetHostHWND` → `Chrome_WidgetWin_0` → `Chrome_WidgetWin_1` → `Intermediate D3D Window` 排序、要求与页面内容区重叠过半；都不行再整窗抓主窗兜底）调 `PrintWindow(hwnd, dc, PW_RENDERFULLCONTENT)`，采样 7×5 网格判黑图/单色（失败就试下一个候选），按 DPI 缩放后 box 下采样（1x 150×88、2x 300×176）缓存；缓存键 `(space_id, tab_id, url, title)`，换空间/换标签/换 URL 或标题才重抓。
  - **降级（必须）**：抓不到、全黑、超 150 ms 预算都不退回纯色方块——圆角缩略图框内画「空间色 14%→4% 渐变底 + 放大 favicon（没有就用地球图标）+ host 小字」，新标签页显示地球图标 + 「新标签页」；同一页面失败后不再重试（卡住不闪）。
  - **兼容**：hover 触发/隐藏时序（`SPACE_PREVIEW_SINCE` 110 ms / 130 ms、移出隐藏）与卡片定位逻辑照旧；0.7.33 输入盾/键盘锁/接管状态机、0.7.34 胶囊/光环/动作气泡一条没动；弃用的 `RmbPreviewBox` / `RmbPreviewWindowDelegate` / `ensure_space_preview` / `apply_space_preview_content` 已删干净。
  - **验证**：`shell/src/space_preview.rs` 自带 11 条纯逻辑单测（几何与 DPI 换算、缓存键与失效、黑图判定、降级内容选择、box 下采样、抓图候选排序、整卡栅格化/圆角/描边/缩略图）。真机验收见 0.7.35 回报清单。
- **任务条恢复原样式 + ego 式特效（0.7.34）**：
  - **原生胶囊任务条接回 Agent 窗**：删掉 0.7.28 起 Agent 窗里的 CEF Views 通栏平条（`AGENT_BAR_*` / `RmbAgent*Button` / `RmbAgentStatusLabel` / `post_agent_action` / `style_agent_window` / `post_agent_restyle`），`root` 只剩 `chrome.root`（页面占满窗底）；窗口创建时 `pill::init(hwnd, pill_action)`（重复 init 换父窗并销毁旧子窗、关窗 `pill::detach(hwnd)` 解绑，随后 `rebind_pill_to_main()` 让 `pill::dpi_scale()` 仍有值）；`sync_agent_windows()` 用纯函数 `agent_pill_view(snap)` 驱动 `pill::update(visible, mode, title, status)`（胶囊只绑 `task_space` 那个 Agent 窗），`apply_control_ui()` 在盾之后补 `pill::raise()`，`restyle_agent_windows()` 改 `pill::refresh()`（主题切换重绘）。0.7.33 的「点「接管」解锁」闪示改到胶囊 status 行（`pill::STATUS_SHIELD_HINT` 单一真源；Busy 布局预留该文案宽度，闪示时胶囊不跳位）。
  - **胶囊五态**：`PillMode::NeedsUser`（0.7.34 新增）——「需要你处理」琥珀 #FDD663 + 琥珀环/星 + [接管][终止任务]，点接管走现有 `apply_primary_action`（mode 5 → `taken_over=true, needs_user=false` → mode 3），与 0.7.33 状态机一致；Stopped 仍是 [恢复 AI][结束任务]；标题为空回退 `pill::TITLE_BUSY`「Agent 任务」。
  - **窗口光效（新 `shell/src/aura.rs`）**：`WS_POPUP` 分层窗（`WS_EX_LAYERED | TRANSPARENT | NOACTIVATE | TOOLWINDOW` + `WM_NCHITTEST → HTTRANSPARENT`，`UpdateLayeredWindow` 逐像素 alpha）覆盖 Agent 窗页面内容区（外扩 4px 画外沿亮边）：贴四边蓝雾（底部最厚最亮、左右次之、顶部最薄）+ 底部 3 条 / 左右各 1 条起伏亮带（极光/水波，缓慢游走 + 呼吸），页面中心 alpha 0 保持文字清晰；`aura_state(snap)` 五态映射（Busy 蓝 #4C9AFF 3.6s 循环 / 1.8s 呼吸、Taken 冷灰蓝 #7C8CF8 静止、NeedsUser 琥珀 #FDD663 2.8s 循环 / 1.4s 呼吸、Stopped 红 #F28B82 静止、Completed 绿 #81C995 静止并随胶囊收起）。z-order 放在 Agent 窗**正上方且不 topmost**（主窗盖住它时一起被盖住，不会有鬼影画到主窗上；气泡是 topmost 所以永远在光效之上），胶囊是子窗 → 光效在胶囊矩形处开羽化孔，胶囊颜色与点击都不受影响。60ms 跟随 tick 贴窗（移动/缩放/最大化/DPI 实时跟随，最小化即隐藏），静息态不重绘；alpha 图预生成 8+1 帧（≤960×720，按窗口尺寸降采样）每帧只做查表合成，缩放拖动时先拉伸旧帧、停手 180ms 再重算。
  - **动作气泡接回 Agent 窗**：`show_pointer_bubble` 不再对 Agent 窗直接 `return`——新增 `show_agent_pointer_bubble`，按 `/control/pointer` 的 (x,y) 视口 CSS 坐标 × 窗口 DPI 与页面内容区（`agent_shield_target`）换算屏幕坐标，用第三个顶层可穿透弹窗 `bubble::show_action`（类名 `RmbAgentBubble`，与 `RmbAgentHint` 同款绘制）显示，沿用 `POINTER_BUBBLE_MS`、边缘收进、连续动作替换不闪烁；与 0.7.33 盾提示并存（重叠时上下让位 8px）；最小化/隐藏的 Agent 窗直接跳过；`/control/pointer` 空 label 兜底由「Working」改「正在浏览网页」。
  - **验证**：壳单测新增 `agent_pill_view_matrix`（五态 + 空标题 + Completed 条件 + 闪烁覆盖）与 `aura_state_matrix`（五态配色/动效），`shield_blocks_point_rules` 增 `RmbAgentBubble` / `RmbAuraWindow` 放行断言；`tests/agent_harness.py::agent_button_xy` 改为找 `RmbControlPill` 子窗 + `/control/dev/pill` 真按钮坐标（旧的平条公式留作回退），`tests/agent_input_lock.py` 的底栏断言按「页面占满到窗底」更新；新增 `GET /control/dev/aura`（`RMB_DEBUG_UI=1`）。
- **人机互斥：输入锁 + 「需要你处理」真接管（0.7.33）**：
  - **鼠标盾复活，只锁 Agent 任务窗页面**：`agent_owns_input(snap)` 纯函数（mode 1 Busy 且 `task_space != 0` 才锁；mode 2/3/4/5 与无 Agent 窗不锁）；`shield::update(show, Some(rect), Some(owner_hwnd))` 只收 Agent 任务窗 `content` 视图的 `bounds_in_screen()`（物理屏幕像素，不含底栏/顶栏）；`blocks_point(pt, rect, owner, hit_root, hit_class)` 纯函数判定 = 在 rect 内 + `GetAncestor(WindowFromPoint, GA_ROOT) == owner` + page 类（`Chrome_RenderWidgetHostHWND` 等）；主窗命中一律放行；每次 `apply_control_ui()` 现算 rect，控制 poller 把 Agent 窗物理矩形纳入变更键（移动/缩放/最大化/DPI 变化 ≤1 tick 跟随）；`WH_MOUSE_LL` 吞左/右/中键 down/up/dblclick、横纵滚轮、X 键，`WM_MOUSEMOVE` 放行。
  - **反馈不静默**：被吞点击时光标旁显示顶层可穿透提示气泡「Agent 正在控制 · 点「接管」可自己操作」（`bubble::show_hint` / `hide_hint`，`WS_POPUP | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_TRANSPARENT | WS_EX_LAYERED`，`WM_NCHITTEST → HTTRANSPARENT`，跨窗可用；主窗子气泡不能跨顶层窗），同时 Agent 底栏状态闪示「Agent 正在控制 · 点「接管」解锁」约 1.6 s（`note_shield_block` + `ControlState.shield_hint_until_ms`）；日志 `[rmb-shield] arm rect=... owner=...` / `disarm` / `blocked at (...)`（限频）。
  - **键盘锁按 browser 归属**：`page_key_locked(browser_id)` = `agent_owns_input` 且 `space_of_browser(browser_id) == task_space`；`RmbKeyboardHandler::on_pre_key_event` 用事件 `browser.identifier()` 判定，锁定时连 F5 / Ctrl+R / F12 / Ctrl+Shift+I 一起吞（壳快捷键 Esc/Ctrl+F/H/J/P/N/Ctrl+Shift+T/缩放/F11 仍先处理）；主窗页面永不吞；地址栏/标签栏/底栏是 CEF Views 控件照常可用。
  - **「需要你处理」真接管**：`apply_primary_action(st, busy, now)` 纯函数（单测矩阵）——mode 1→`taken_over`(3)；mode 3→回 Busy；**mode 5→`taken_over=true, needs_user=false`(3)**；mode 2→恢复；mode 4 无主按钮；`/control/takeover` 复用 `apply_takeover`。mode 5 页面不锁（可扫码/填表）。
  - **绕过盾的入口 = 用户接管**：锁定期间在 Agent 窗提交地址栏 / 点后退、前进、刷新 → `agent_chrome_takeover` 置 `taken_over`（mode 3，AI 拒 `user_takeover`），盾不会被地址栏绕过。
  - **验证**：壳单测新增 `agent_owns_input_matrix` / `primary_button_state_matrix` / `shield_blocks_point_rules`；新 `tests/agent_input_lock.py`（Windows 真机：锁定时点页面计数不变 + 日志、接管后 +1、交还后再锁、锁定时打字无效/解锁可输入/再锁无效、handoff 页面可点 + 接管进 mode 3 + `start` 被拒 `user_takeover` + 交还后 `start` 成功、主窗不锁、移动窗口盾 rect 跟随）留给管家实机跑。
- **任务空间对齐 ego（0.7.32）**：
  - **弹窗归位**：`on_popup_browser_view_created` 用父 `BrowserView` 的 browser id 在全部空间里找来源空间：Agent 空间弹窗走 `register_agent_tab`（留在同一 Agent 窗口，标题/地址同步），用户空间弹窗走 `register_new_tab_in_space_ex`（进来源空间，不切主窗当前空间），找不到来源才回退 `active_space`；UI 借用中则延后一个 UI turn 注册（防重入）。
  - **共享登录态**：普通空间不再建 per-Space CEF `RequestContext`（`create_space_context`/`space_cache_dir` 移除），`create_browser_view(url, None)` 走 CEF 全局 context（同一 profile 共享 cookie/localStorage/登录态），启动对全局 context `grant_loopback_network`；无痕仍用内存 context。启动把旧 `<profile>/space-*` 与 `<profile>/spaces/` 目录整体挪进 `<profile>/spaces.bak-<时间>/`（先备份 `spaces.json`，不删主 profile 数据）。
  - **空空间清理**：启动按 `session.json` 过滤历史空空间（`origin=user && name="Agent 任务"` 且 0 标签，或其它空且非当前/非 agent/非委托空间；至少留 1 个；`agent&&agent` 仍按原规则在恢复时丢弃），先写 `spaces.json.bak-<时间>`；运行期非当前非 agent 空间关掉最后一个标签即 `close_space_now` 回收；总览只渲染有标签 / 活跃 AI 任务 / 「AI 留下」的空间（保留原空间索引做跳转链接）。
  - **MCP 对齐壳**：`AI_SPACE_ID` 只是缓存；`ensure_started`/`create_attached_tab` 先读 `/control/state`（`taskSpace/taskTitle/taskActive/needsUser`）adopt 壳里既有任务空间，MCP 重启不新建、不关旧标签；`browser_task start` 同名活跃空间复用（handoff 后同标题恢复原页面）；`op=new` 才新建并清理 stale；默认任务名依次取 `RMB_TASK_TITLE` → 壳当前 taskTitle → `AI 任务 <日期 时间>`，首个 `browser_open` 用域名短名，不再出现「Agent 任务」。
  - **「需要你处理」交接态**：`POST /control/task?op=handoff|resume`，`/control/state` 增 `needsUser` / `taskSpace` / `taskTitle`；总览去掉页头全局「Agent 正在控制」，改为卡片 per-space 状态（黄标「需要你处理」/ 蓝标「Agent 正在控制」/ 「AI 留下」）；主窗 `▦ Space` 按钮 needsUser 时红色 + `●` 红点；Agent 窗底栏显示「需要你处理」；MCP 新增 `browser_task action=handoff`，handoff 期间其它工具与 `end` 返回 `-32600 user_handoff`，同标题 `start` 恢复。
  - **验证**：壳单测新增迁移/弹窗归属/空空间回收/handoff 状态机/总览卡片徽标；新 `tests/task_space_isolation.py`（弹窗同空间、主窗不动、cookie 共享、迁移清空空间、MCP 重启 adopt、handoff/resume）留给管家 Windows 实机跑。
- **独立 Agent 任务窗口 + 常驻任务条 + MCP 改名 RMBrowser（0.7.28）**：
  - **白屏 / 空间空白根因修复**：0.7.27 让 AI 复用主窗口并切换 `active_space`、新空间首视图 `None` 回退 `navigate_active_tab` 落错空间、`about:blank` 两段开标签、MCP 不重连、代理环境变量注入。0.7.28 改为每个 AI 任务一个独立顶层 Agent 窗口（`AGENT_WINDOWS`，错位级联于主窗口旁并夹到屏幕内，显示后恢复原前台焦点不抢焦点）；AI 标签只在任务空间与 Agent 窗口中显示，主窗口当前空间完全不动；`open_new_tab_in_space` 对 agent 空间走 `open_new_tab_in_agent_space` 不再回退主窗口；`switch_space_now` 对 Agent 空间改为聚焦其窗口。
  - **常驻任务条（四态）**：Agent 窗口底部深色条由 `sync_agent_windows()` 按 `ControlState` 驱动，随任务存在而非随 MCP 调用出现/消失——Busy：`Agent 正在控制` + 接管/终止任务；Taken：`你正在控制` + 交还给 Agent/终止任务；Stopped：`任务已终止` + 恢复 AI；Completed：`任务已完成`（无按钮）。点击分别走 `pill_primary_action` / `pill_stop_action`；接管后 AI 调用被拒 `user_takeover`，终止后 `task_stopped`，恢复/交还后继续。
  - **不锁鼠标键盘**：`control_input_locked()` 恒 `false`，`apply_control_ui()` 关闭旧主窗口 pill/shield/气泡（`pill.rs`/`shield.rs` 仅留参考），Agent 调用动作气泡在独立窗口任务期间不再画到主窗口。
  - **空间生命周期**：`remove_tab` 支持跨空间（Agent 窗口视图 `detach` 后切下一标签）；`close_space_now` 先销毁 Agent 窗口再关标签和空间；`browser_task end` 与用户直接关闭 Agent 窗口都回收任务空间；启动跳过并清理历史遗留的未收尾 AI 任务空间（不再出现幽灵卡片）；隐式创建的 `Agent 任务` 空间也会置 `task_active` 使任务条常驻；`rename_space_now`/`RmbRestyleTask` 同步刷新 Agent 窗口标题与深色底栏样式（`style_agent_window`/`restyle_agent_windows`/`post_agent_restyle` 防 CEF 主题重置）。
  - **MCP 改名 RMBrowser**：`initialize` 返回 `name:"RMBrowser"`、`title:"RMBrowser MCP"`、本地自动化描述；`mcp_config.rs` `SERVER_KEY="RMBrowser"`，`write_mcp_config_in` 自动把旧 `"rmb-browser"` 键迁移为 `"RMBrowser"`（保留 env/args/disabled 等额外字段，其余连接器不动，幂等，`--write-mcp-config` 已写本机 `mcp.json`）。
  - **MCP 修复**：`resolve_control_port()`（`RMB_CONTROL_PORT` 未设时探测 CDP 端口+1 等并经 `/control/state` 校验）修复新 MCP 进程首个调用绕过接管/终止拒绝；`CdpClient::is_alive()` 让 `ensure_started` 在壳重启后自动丢弃死连接并重新附着；`launch_rmb_shell` 去除代理环境变量（壳 `main()` 也 `sanitize_proxy_env()`，`RMB_KEEP_PROXY_ENV=1` 保留）。
  - **验证**：壳单测 **72 passed**、MCP 单测 **6 passed**；完整 MCP 生命周期实测（`browser_task start` 淘宝 → 快照 → 点底栏接管 → 快照被拒 `user_takeover` → 点交还给 Agent → 快照恢复 → 点终止任务 → 被拒 `task_stopped` → 点恢复 AI → 快照恢复 → `browser_task end` → Agent 窗口消失、`/control/state` `space:0/taskActive:false`、主窗口仍 `Space 1`）；冷启动（无壳时 MCP 首个调用 2.5 s 自动拉起可见壳）实测通过；截图 `tools/_tmp/lc_1_busy.png`、`lc_{1,2,3}_agent.png`、`lc_4_ended.png`。
  - **版本**：五处升 0.7.28；`RMBrowser-Setup-0.7.28.exe` **152,794,319 B** sha256 `6a0df9d72d77bc5b2367d802119f20047d816cd2063e8bcd34bb09402c8f8fda`；公网 `update.json` = 0.7.28 / 152794319 / `6a0df9d7…f8fda`（无 `file`）；四处一致（`tools/rmb-setup/`、OEC `/opt/portal/` + 共享盘、118 `/var/www/rmb-download/`）；本机 `/S` 覆盖安装（exe 哈希一致）。
- **Agent 窗口补齐顶栏 + 新标签页常用站点接历史（0.7.31）**：
  - **Agent 任务窗口也有头栏了**：`create_agent_window_now()` 复用 `build_detached_chrome()` 的「标签条（网站图标 + 标题 + ×）+ 工具栏（后退/前进/刷新 + 地址栏）」挂在页面内容上方，原生标题栏保留（标题仍是任务空间名），底部保留「Agent 正在控制 / 接管 / 终止任务」任务条。`DetachedWindow` 增 `agent_space: Option<u64>`、`view: Option<BrowserView>`（Agent 窗初始还没有 tab）；`agent_chrome_sync()` 在 `show_tab_in_agent_window` 时同步当前标签的标题/URL/favicon 并绑定 BrowserView；`detached_dw_for_browser()` 让标题/地址回调按浏览器 id 找到 Agent 窗的 chrome；`detached_update_title` 对 Agent 窗不再覆盖窗口标题；`handle_address_change` 非主窗活动标签也调用 `detached_update_address`；`favicon::apply_host_ui` 新图标同步到 `DETACHED` 的标签图标（`update_chrome_favicon`）；`close_detached_window`/标签 × 关 Agent 窗走 `win.close()` 回收任务。
  - **新标签页「常用站点」= 最近打开的网站 + 书签补齐**：`ntp.rs::shortcut_cards()` 先取 `HIST_STORE`（空则读 `history.json`）里最近的 http/https 记录、按 `favicon::host_key` 去重后按新→旧取最多 8 个卡片（标题用历史标题，缺省用 `title_from_url`），不足 8 个再由书签（根目录优先、文件夹排后）补齐并去重；每次打开新标签页都重新生成 `newtab.html`，所以刚访问过的站点下一次新标签页就能看到；无痕模式仍不显示卡片；空态文案改为「最近打开的网站和收藏的书签会显示在这里。」。
  - **拆出窗口尺寸**：`RmbWindowDelegate::preferred_size` 对拆出窗返回 1040×700（主窗仍 1280×800），避免在 150% DPI 屏幕上开成 1920×1200 被裁出屏幕。
  - **验证**：壳单测 **73 passed**；debug + release 隔离探针：`/control/space?op=new` 建任务空间 → `/control/open?space=` 打开 example.com → 出现独立 Agent 窗口（标题=任务名，顶部有标签条「Example Domain」+ 后退/前进/刷新 + 地址栏，底部任务条在），点地址栏输入 `example.com/?probe=` 回车后 `/control/tabs?space=2` 的 url 变为 `https://example.com/?probe=`、地址栏同步；复制本机 `history.json`+`bookmarks.json` 的隔离 profile 打开 `rmb://newtab/`，卡片 8 个全为最近访问（登录-腾讯云 / 必应 / EasyShare 观客来 / 平台管理端 / 观客来·应用台 / 视频号 / 阿满英语 / 家里·入口）；拖标签拆出窗口仍正常（标题 `Example Domain - RMBrowser`，rect (190,484,1560,1050) 夹屏内）。
- **标签拖拽动画 + 拆出窗口 chrome + 检查更新修复（0.7.30）**：
  - **标签栏改手动布局**：`tab_bar` 不再用 BoxLayout，`compute_tab_bar_geom()` 按宽度算每个固定 chip 与每个标签槽位，`layout_tab_bar()` 手工 `set_bounds`；`TAB_ANIM_X` 记录每个标签当前左边缘，`RmbTabAnimTask` 约 60fps 以 0.42 系数插值（<0.8px 吸附），标签换位/落回时滑动动画；拖拽中 `drag_tab_follow()` 让被拖标签跟手（`grab_dx` 保持按下偏移，拖到条下轻抬 3px），`drag_tab_to()` 先按缓存起点复位动画再换位。
  - **CEF FillLayout 复位对手动布局的干扰**：带 delegate 的 Panel 默认 FillLayout，每次 CEF 布局（窗口缩放、地址/标题更新）会把子视图拉满整栏。改为 `TAB_BOUNDS` 线程局部缓存（child idx → 目标 rect），`RmbTabBarPanel::on_layout_changed` 里按缓存回填并带读回校验重试（不依赖 `UI` 借用，可在任意回调里执行）；`tab_drag_hit` / `drag_strip_contains` / 动画起点都改读缓存。
  - **拆出的独立窗口补 chrome**：`DETACHED` 列表 + `build_detached_chrome()` 构建「标签条（图标/标题/关闭）× + 工具栏（后退/前进/刷新 + 地址栏）× + 内容」根面板，挂在原生边框顶层窗口里（原生标题栏可拖动/缩放/关闭）；`RmbDw*` 代理实现关闭标签、聚焦页面、后退/前进/刷新、地址栏回车跳转/Esc 还原；`detached_update_title` / `detached_update_address` 同步窗口标题、标签标题与 favicon；拆窗的标签 X 或窗口关闭按钮都能关窗，主窗关闭时清理 `DETACHED`。
  - **「检查更新」修复**：MCP 启动壳（`src/browser.rs`）与 `tools/rmb-browser.py`、`skills/rmb-browser/rmb-browser.py` 不再把 `RMB_UPDATE_URL` 设为空串（空串在壳里等于「关闭检查」），手动检查更新恢复走内置清单地址。
  - **验证**：壳单测 **73 passed**（编译测试 exe 直接运行）；隔离实例 + release 二进制各一遍：4 标签拖末位到首位 `move 3->2/2->1/1->0`、中间滑行期间截图正常；拖标签到页面区拆出窗口（标题 `Example Domain - RMBrowser`、带标签条 + 工具栏 + 地址栏），点拆出窗标签 × 后窗口消失、主窗剩 3 标签；`overview` 模式顶栏手动布局正常；`RMBrowser-Setup-0.7.30.exe` **152,806,315 B** sha256 `33ad5afbab492d6b1cab6539aab12c7bdc0005a3a9b03696f58086647f2ee09b`；四端一致（`tools/rmb-setup/`、OEC `/opt/portal/`、共享盘 `Z:/AI工具推荐/rmb浏览器/`、公网 `/var/www/rmb-download/`）。
- **标签拖拽 / 拖出成新窗口 + 标签自适应（0.7.29）**：
  - **拖拽排序**：`RmbHoverTask` 指针轮询（40ms + `GetAsyncKeyState`）新增 `TAB_DRAG` 状态：按住标签移动 ≥4px 进入拖拽，`drag_tab_to()` 按光标越过其它标签中点的位置实时换位（`dragged_slot()` 纯函数 + 单测；固定标签只在固定区换位、普通标签只在普通区换位），松手 `session_save_now` 落盘。
  - **拖出独立窗口**：光标离开标签栏（向下拖进页面 >12px 或拖出窗口左右/上缘）时松手，`detach_tab_now()` 把该标签的**活 BrowserView** 拆出挂到新建顶层窗口（`window_create_top_level`，保留当前页面与状态、标题随标签），原窗口切到相邻标签；仅剩一个标签时拖标签或拖标签栏空白条/拖拽条移动窗口；拆出的窗口定位到光标附近并夹在屏幕内，关闭走 `RmbWindowDelegate::can_close`（`try_close_browser` 返回 0 时强制 `close_browser(1)`）。
  - **标签自适应（修网站图标被挤）**：四个标签按钮加 `minimum_size`（图标 20 / 音频 18 / 关闭 24 不可压缩）；`layout_tab_widths()` 按 `tab_bar` 宽度减去固定 chip、间距与拖拽条最小 100px 后均分给非 pinned 标签，标题宽 0..160 自适应截断；`rebuild_tab_bar` / 注册新标签即时重算，窗口缩放 `on_window_bounds_changed` 80ms 后重算。
  - **亮色标签配色对调**：`ui_theme.rs` LIGHT `tab_active=#FFFFFF`、`tab_inactive=#EBEBEB`（单测同步）。
  - **微信登录小窗**：默认外框 500×507 → **356×563**（客户区 334×507），CSS 隐藏页面滚动条（`scrollbar-width:none` + `::-webkit-scrollbar{display:none}`，不强制 `overflow:hidden`）；WebView2 首轮失败自动 `--no-sandbox` 重试。
  - **验证**：壳单测 **73 passed**（新增 `dragged_slot_follows_the_tabs_left_of_the_cursor`）；隔离实例实测（debug 与安装版 release 各一遍）标签换位、拖出成独立窗口（新窗口渲染 Example Domain、标题正确、关闭后主窗 4 标签正常）、单标签拖窗 `(0,0)→(40,48)`、宽 1280/1000/820/700 下图标/关闭齐全、激活白/未激活灰像素校验；`RMBrowser-Setup-0.7.29.exe` **152,803,976 B** sha256 `e99e699d8bb7802b1011e27396dce7e10c0114f4fa0905057a159917ddca16e8`；四处一致（`tools/rmb-setup/`、OEC `/opt/portal/`、共享盘 `Z:/AI工具推荐/rmb浏览器/`、公网 `/var/www/rmb-download/`）；本机 `/S` 覆盖安装（exe 哈希一致）。
- **检查更新图标 + 空间关闭按钮（0.7.27）**：
  - **工具栏「检查更新」图标**：0.7.26 把它改成 icon-only 后，`icon_png` 只有 14px 的 `0xE777` 资源，16px 取不到图 → 按钮空文本无图不可见（按钮宽还留着 76px）。补 `e777_*_16.png`（5f6368/1f1f1f/9aa0a6/e8eaed 四色，44×44 按原 14px 图形等比重绘）、`icon_png` 增 4 条映射、`RmbCheckUpdateButton` 宽改 30px（同 ☆/🔑/⬇），显示在下载按钮右侧。壳单测 **72 passed**。
  - **空间总览关闭按钮**：`shell/src/overview_page.rs` 卡片从 `<a>` 改为 `<div>` + 铺满的 `.hit` 跳转链接 + 右上角 `.x`（`rmb-overview://close/<i>`，× 图标；仅 `spaces.len() > 1` 时渲染），「当前」徽标左移 44px 让位；`RmbOverviewActionTask` 新增 `close/<i>`：读 `overview_space_close_blocked()`（与 `/control/space?op=close` 同口径：AI 任务进行中/正在操作时拒绝；用户点过终止或接管后允许用户自己关），拒绝时在页面顶部显示 `.notice` 提示条（`render_with` 第三参，转义渲染）并恢复上一行；成功调既有 `close_space_now(id)` 后刷新总览并清提示；最后一个空间保留不显示 ×。另修 `AI 任务` 徽标压住空空间 `尚未打开页面` 文案（`.mock.has-owner .mock-bar{padding-left:62px}`）。
  - **验证**：隔离实例（`RMB_DEBUG_UI=1`，CDP 9792/9793）开总览 → 2 张卡 2 个 ×；启动 AI 任务+活动后点 × → 空间数仍 2、顶部出现「AI 正在操作，暂时不能关闭空间…」；`/control/stop` 刷新后点第 2 张卡 × → 空间数 2→1、× 归 0；截图 `tools/_tmp/ov-check/01~03*.png`。
  - **版本**：五处升 0.7.27；`RMBrowser-Setup-0.7.27.exe` **152,779,080 B** sha256 `eeccf5338b1fa7167373943f7d60341165a30f0626767eb4aff3061d7018ea3e`；公网 `update.json` = 0.7.27 / 152779080 / `eeccf533…8ea3e`（无 `file`）；本机 `/S` 覆盖安装（exe 哈希一致），主实例重拉（9222/9223）。
- **账号备份加密转发 + 隐私承诺（0.7.26）**：
  - **客户端本机加密**：`shell/src/backup.rs` 新增 `RMBENC1` 容器（magic `RMBENC1\0` + KDF=PBKDF2-HMAC-SHA256 + cipher=AES-256-GCM，默认 210,000 次迭代；16 字节 salt + 12 字节 nonce；整段头部作为 GCM AAD，篡改迭代数/盐即验签失败；明文先压缩为 CSV 再加密）；`encrypt_backup` / `decrypt_backup` / `encrypted_filename`（`.csv → .rmbenc`）/ `restore_credentials`（按 `host|username` 去重）。备份窗口新增「备份密码」输入（至少 8 位，只在本机加解密）与「🔒 隐私承诺：备份先用你的备份密码在本机加密；服务器只做加密转发，不保存、不备份你的账号密码」；「发送到我的邮箱」只发密文容器（`filename=….rmbenc`、`enc:"rmb-aes-256-gcm-v1"`）；发送失败时把密文容器兜底存到下载文件夹（不再落明文 CSV）；新增「从加密备份恢复」（选 `.rmbenc` 输入密码解密导入密码库）。单测 +3（PBKDF2 已知向量、加密往返与篡改、去重恢复）→ 壳单测 **71 passed**。
  - **中转服务端零留存（`mail-relay/server.py` 1.1.0，已部署 OEC）**：`/api/backup/send` 解码 `content_b64` 后必须以 `RMBENC1\0` 开头且 ≥60 字节，否则 400 `encrypted_required`（拒收明文 CSV）；outbox 占位模式改为**只在内存里构建邮件**回传 `eml_b64`，不再写 `outbox/*.eml`；启动时 `purge_legacy_outbox()` 清除旧版遗留的 outbox 目录（本机 OEC 4 个旧 `.eml` 已清）；`events.detail` 只记 `mode=… bytes=… rows=… enc=1`（无文件名）；响应加 `encrypted:true, retained:false`；`/health` 加 `backup_encrypted_only:true, backup_retention:"none"`；`RMB_MAIL_OUTBOX_RETENTION_DAYS` 废弃；`RMB_MAIL_FROM_NAME=RM浏览器`。线上实测：明文 → 400 `encrypted_required`；密文 → 200、`retained:false`、`eml_b64` 中只有 `.rmbenc` 附件、无明文；`/var/lib/rmb-mail/` 无 `outbox` 目录。
  - **品牌与文案统一**：产品中文名统一为 **RM浏览器**、英文名 **RMBrowser**（去掉「RMB 浏览器 / RMB Browser / RMB-Browser / RMB 密码库 / RMB 加密备份 / RMB Mail」等混写）；代码/文档/官网/安装器/引导页/邮件模板同步。安装目录随之改为 `%LOCALAPPDATA%\Programs\RMBrowser`：安装器检测旧目录 `Programs\RMB Browser` → 先把用户资料 `rmb-shell-data`（收藏、空间、历史、密码库）**移动**到新目录再删旧程序目录（移动失败或新目录已有资料时保留旧目录，绝不删用户数据），并清掉旧版「RMB Browser」桌面/开始菜单快捷方式；卸载器同步清理。向导图 banner 去掉未兑现的「自研内核」表述，改为「无捆绑推荐 · 默认本地」；下载页/欢迎页按卖点重写（可控/接已有 AI/不注册不统计默认本地/独立任务空间/开源可查）。运行时标识（`rmb-shell.exe`、`rust-mcp-browser.exe`、`RMB_*` 环境变量、`RMBBrowser` 注册表项、`.rmbenc`）保持兼容不变。
  - **发布**：`RMBrowser-Setup-0.7.26.exe` 152,773,782 B sha256 `395bd0a7…7e7a5c`；`rmb-shell.exe` 3,313,152 B sha256 `600c57c1…989a324`；`rust-mcp-browser.exe` 11,824,640 B sha256 `2d819c71…bf241000`；公网 118 nginx 的 exe 匹配正则改为 `^/RM(B-)?Browser-Setup-[0-9.]+\.exe$`（兼容新旧文件名）；本机 `/S` 覆盖安装并迁移旧目录成功。
- **安装升级修复（0.7.25）**：AI 工具（WorkBuddy 等）运行中升级时，`rust-mcp-browser.exe` 被其 stdio 子进程占用，旧安装器 `File /r` 覆盖失败弹「无法打开要写入的文件」（重试 / 中止 / 忽略）。`installer/rmb-browser.nsi` 改为在 `File /r` 前先 `Rename "$INSTDIR\rust-mcp-browser.exe" → *.old`（Windows 允许重命名正在运行的 exe）：新版落到原路径、当前 AI 会话不被打断，下次 AI 工具拉起连接器即用新版；改名被拒才 `taskkill /F /IM` 一次再试，仍不行再 `Delete`，都失败才弹提示中止（静默安装直接 `Abort`）。装完 `Delete *.old`（旧进程还活着则残留，下次升级 / 卸载清理）。实测：持有一个运行中的 0.7.24 MCP 进程锁住 exe → 运行 0.7.25 `/S` 21 s 返回 0、无弹窗、旧进程存活、`rust-mcp-browser.exe --version` = 0.7.25 且 sha256 与 payload 一致。
  - **验收报告修复（0.7.24）**：
  - **T1 / D-01 标签隔离（P0）**：壳新增只读 `GET /control/tabs?space=<id>`（UI 线程 `RmbSpaceTabsTask`，返回该空间真实 `main_frame().url()`）；MCP `browser_tabs list` 与 `create_attached_tab` 只对「壳名单里的 URL 在未知 page target 中唯一匹配」的目标 attach（0 或 >1 不认领）；用户其它空间的标签永不进入 AI 标签表，`switch`/`close` 越界先报 `out of range`（再判最后标签）。
  - **T2 / D-02 / D-03 测试隔离**：`tests/smoke.py` 期望 15 工具、`free_port()`、临时 profile、`RMB_CDP_PROBE_PORTS` 死端口（不碰用户 9222/9223）、`RMB_UPDATE_URL=""`、`taskkill /T /F` 杀整棵进程树 + 清理 profile；`tests/task_semantics.py` 同样 `kill_tree` + 启动 settle + 新增 D 段隔离/长标题断言。
  - **D-04 / UX-02 空间名口径**：`state_line` 标题统一 24 字截断，与壳 `clamp_space_name` / `space.name` 一致。
  - **T5 / 隐私**：启动不再自动导入其它浏览器数据（`start_import_check`/`start_update_check` 已移除）；书签管理窗口按钮只导入书签、密码库按钮只导入密码（分别授权）；无痕空间的本地新标签页改用 `newtab-private.html`，不渲染书签派生「常用站点」卡片，只显示「无痕浏览中：不显示你的书签与常用站点。」。
  - **T6 / T7 地址栏与导航**：NTP 文件 URL（normal/private）在地址栏显示为空；`on_load_end` 主帧同步地址栏与标签 URL（CDP 导航/错误页也能正确回显，实测 `http://127.0.0.1:9/` 且同窗标签保持）；启动不再静默联网检查更新（仅手动「检查更新」/ 标签菜单 / 设置 / 总览）。
  - **UX-03/04/05 快照契约**：元素新增 `role`（可访问角色推断）与 `name`（aria-label/title/placeholder/label/value，截 80）；顶层新增 `elements_total`、`text_len_total`、`text_truncated`、`refs_note`（旧 ref 在下次快照/eval 后作废）。
  - **UX-06 空间归属**：`spaces.json` 增 `origin` / `ownership`（`user` / `agent` / `agentDelegatedToUser`）；`POST /control/space?op=keep&id=` 把 `keep` 留下的空间归用户并持久化；`GET /control/tabs` 与 `browser_task` 返回带 `ownership`；空间总览卡片新增「AI 留下」/「AI 任务」徽标。
  - **T8 界面小项**：① 工具栏「检查更新」改为图标按钮（1280 宽不再截断成「检查…」）；② 模式按钮提示缩短、历史面板打开时不再弹系统工具提示压地址栏；③ 历史/空间面板新增「空间」分区（名称+标签数+无痕/当前标记，点击切换）+ 0 历史明确空态文案；④ 任务条 Stopped 态新增「结束任务」出口（清任务态并收起任务条，标签/空间保留）；⑤ 完成闪示 2.5s → 4s（`COMPLETED_FLASH_MS=4000`）。
  - **任务条重做（ego 同款质感，`shell/src/pill.rs` 纯 GDI）**：深色垂直渐变胶囊底 + 1px 冷色描边；图标为外发光 + 渐变圆盘 + 1px 亮边 + 旋转 3 点彗尾 + 四角星；按钮改为实心药丸（接管=中性灰渐变、交还给 Agent/恢复 AI=蓝色渐变、终止任务=暗红描边、结束任务=中性灰），hover 提亮，按钮矩形与条宽恒定不跳位。
  - **验证**：壳单测 68 passed；`tests/task_semantics.py` → `TASK SEMANTICS OK`；`tests/smoke.py` → `SMOKE OK`；隔离 UI 探针 `tools/_tmp/ui_check_0723.py` → `UI CHECK OK`（截图见 `tools/_tmp/ui-check/`）；版本 0.7.24 产物见下方发布记录。

RM浏览器 = **CEF 158 外壳 `rmb-shell`** + **MCP 驱动层 `rust-mcp-browser`**，定位「无广告 · 无捆绑推荐 · 默认本地」。

- **AI 任务控制态对齐 ego（0.7.23）**：
  - **任务条常驻（`shell/src/pill.rs`）**：四态 `Agent 正在控制`（蓝，旋转点环 + 白星 + `接管` + `终止任务`）/ `你正在控制`（灰静止环 + `交还给 Agent` + `终止任务`）/ `任务已终止`（红静止环 + `恢复 AI`）/ `任务已完成`（绿星，无按钮、不可点，2.5 s 后自动收起）；主按钮宽度取三个文案最大值，任务条宽度恒定不跳位；Busy 时 80 ms 计时器推进旋转相位，非 Busy 停表。
  - **驱动源改「任务」**（`shell/src/main.rs`）：状态由 `task_active`（MCP `browser_task start/end`，控制口 `POST /control/task?op=start|end`）与 `completed_until_ms` 驱动，10 s `busy` 租约只做安全网——长任务不再因 10 s 无新活动导致任务条消失、图标静止；`GET /control/state` 增 `taskActive` / `completed` / `task`；`/control/takeover` 仅在 busy 或任务进行中生效；`/control/resume` 任务进行中回 Busy 并保留标题；`/control/activity` 在已接管时不再刷新租约；任务 `end` 时若有标题置 2.5 s 完成闪示并清标题。
  - **页面输入屏蔽（`shell/src/shield.rs` 新）**：仅 Busy（任务进行中且未接管/未终止/未完成）时 armed——`WH_MOUSE_LL` 低级钩子吞掉落在页面区（`ScreenToClient` 落 page rect 且 `WindowFromPoint` 类名为 CEF 渲染/顶层窗口）的按键与滚轮，任务条、地址栏、标签栏、其它进程窗口照常可点；鼠标停在被锁页面时气泡提示 `Agent 正在控制 · 点「接管」可自己操作`；键盘在 `on_pre_key_event` 末尾同样按 `control_input_locked()` 吞键（保留 Esc 关总览、Ctrl 快捷键、F11）。点「接管」后鼠标键盘立即可用；点「交还给 Agent」/「恢复 AI」再交回。注：透明 `WS_EX_LAYERED` 子窗遮罩在本机 CEF 顶层窗下创建失败（`CreateWindowExW` 返回 NULL、`GetLastError=0`），故改用低级钩子。
  - **空间图标与总览徽标**：顶栏 `▦` 空间图标按控制态上色（停止红 `#F28B82` / 接管灰 / 控制中 `#1A73E8`↔`#8AB4F8` 320 ms 脉冲 / 完成绿 `#81C995`；新增 4 张 `shell/src/icons/e8a9_*.png`）；空间总览页（`overview_page.rs` `render_with_status`）按 `overview_ai_status()` 显示顶部状态徽标 `.ai-state.{busy|taken|stopped|completed}`（含脉冲动画，暗色同步）。
  - **终止不关窗**：`/control/space?op=close` 在 `stopped` / `taken_over` / `busy||task_active` 时返回 `409 {"ok":false,"closed":false,"error":…}`；MCP `finish_task` 改为先 `POST /control/task?op=end` 再关空间；`remove_tab` 删掉无条件 `window.close()` 兜底，改为 `next_active → next_space → fallback_space`（都没有且仅剩单空间才关窗）；`switch_space_now` 目标空间 `active_id` 为空但有标签时取首标签；`close_space_now` 不再补开新标签页（修复关空空间双开 New Tab）。
  - **文档**：`docs/task-semantics.md` 新增「AI 任务控制态（0.7.23）」补章；本 README「用户接手（P5）」「AI 控制可视化」段已同步。
  - **实测**：壳单测 **68 passed**；`tests/task_semantics.py` → `TASK SEMANTICS OK`（新增 A2 段：busy 关空间 409、`taskActive`、接管后 `takenOver+taskActive`、resume 标题保留、stop 后 CDP 标签不变/空间仍在/关空间 409/`browser_task end` 与 `browser_snapshot` 报 `task_stopped`）；隔离实例 UI 探针 `tools/_tmp/ui_check_0723.py` → `UI CHECK OK`（任务条帧差 30 px、Busy 时真实点击页面标题仍 `LockPage`、接管后点击变 `CLICKED`、交还/终止/恢复/完成/到期后状态与窗口逐项核对，9 张截图 `tools/_tmp/ui-check/`）。
  - **版本与产物**：版本五处 + 根 `Cargo.toml` / `Cargo.lock` / `shell/Cargo.lock` 同步 `0.7.23`；`rmb-shell.exe` 3,183,616 B sha256 `627fa5d2f25324b83df127cb36cf3e420278c27cf61dc000607701861fb6a324`；`rust-mcp-browser.exe` 11,778,048 B（`--version` → `rust-mcp-browser 0.7.23`）；`RMBrowser-Setup-0.7.23.exe` **152,734,398 B**，sha256 `00e28cf6fc5e88bd322ddc8646d458d8799debd85edefd4dc907cab4fa929b30`；本机 `/S` 覆盖安装 rc=0，安装版 `rmb-shell.exe` / `rust-mcp-browser.exe` 哈希一致、FileVersion/ProductVersion 0.7.23，CDP 9222 / 控制口 9223 正常。

- **窗口拖拽修复（0.7.22）**：
  - **现象**：无边框主窗口在顶栏标签空白处按住拖不动、双击不能最大化/还原、最大化后拖出不能还原（0.7.2 / 0.7.4 曾修过一次，0.7.21 后又出现）。根因不是拖拽逻辑坏了：悬停/拖拽轮询用 `GetCursorPos` 拿到的**物理屏幕像素**，却除以任务条初始化时缓存的 `pill::dpi_scale()`（`GetDpiForWindow/96`，可为 1.5）当作 CEF 逻辑坐标；而 CEF Views 的 `bounds_in_screen()` 随窗口实际缩放（运行中实例 DPI=96、渲染进程 `--device-scale-factor=1`，窗口 1280×800 时 CEF 宽也是 1280）。两者比例一旦不一致（系统缩放变化 / 重连 / 分辨率切换 / 强制缩放），光标换算后的坐标整体偏移，`drag_strip_contains()` 判定永远落空，所有点击都落在标签栏空白无控件处。
  - **修法**：不再用缓存 DPI 做换算。UI 线程在每次处理时用实时几何换算：`ClientToScreen(hwnd)` 取客户区原点、`GetClientRect(hwnd)` 取客户区宽、`tab_bar.bounds_in_screen()` 取 CEF 逻辑原点与宽，按 `scale = cef_width / client_width` 把物理屏幕点映射到位：`cef_origin + round((p - client_origin) * scale)`；悬停判定、`LAST_CURSOR`、`apply_hover`、`cursor_dip()`（历史面板外点关闭）统一走该映射；最大化拖出还原的 `strip_off` 改用 `GetDpiForWindow(hwnd)/96`（0 时回退 `pill::dpi_scale`）。新增单测 `screen_point_maps_to_live_cef_space`（1.0 恒等与 0.853 比率两种）。
  - **实测**：单测 **67 passed**；`tests/task_semantics.py` 输出 `TASK SEMANTICS OK`；强制 `--force-device-scale-factor=1.5`（窗口 1920×1041、drag_strip=(296,5,808×28)）与 0.7.22 本机安装实例（1280×800、DPI 96）真实鼠标拖拽 `(0,0)→(60,80)` / `(0,0)→(40,48)`、双击最大化 `IsZoomed=true`、最大化拖出还原 `(346,109,1280×800)` 全部通过。
  - **版本与产物**：版本五处 + 根 `Cargo.toml` / `Cargo.lock` 同步 `0.7.22`；`rmb-shell.exe` 3,147,264 B sha256 `ab1cffe54c190fa162033cbc78d3733972c57e8d1d4264cbf63f1cf3d70d1322`；`rust-mcp-browser.exe` 11,776,000 B（`--version` → `rust-mcp-browser 0.7.22`）；`RMBrowser-Setup-0.7.22.exe` **152,711,991 B**，sha256 `e51194acd802a92841e22d9bf0e13f7cda84e5427e00fa7622b65ad82883da6c`；本机 `/S` 覆盖安装并实测可见窗口拖拽正常。

- **任务语义对齐 ego（0.7.21+，本地提交 `d8e725c`，随 0.7.22 一并发布）**：
  - **状态行 `state`**：`browser_task` / `browser_open` / `browser_snapshot` / `browser_act` / `browser_tabs` 的返回对象多一个 `state` 字段，形如 `[space 2 "任务名" ready; tabs 1 active 0]`；状态词 `ready` / `user_control`（用户点了接管）/ `stopped`（用户点了终止）/ `finished`（本次任务已 `end`），任务结束或未建空间时 `space none`、且不带 `tabs` 段。只是观测字段，拒绝仍走原守卫。
  - **快照作用域 ref**：每批 `eN` 只属于产出它的那次 `browser_snapshot`（`N` 单调递增不重号）；再拍快照、或 `browser_eval` 之后，上一批一律作废。`browser_act` / `browser_upload` 用到旧 ref 时按情况拒绝：元素被页面移除 → `stale_ref: eN 元素已脱离文档…`；上一批 / eval 之后 → `stale_ref: eN 来自旧快照…`；从未发过号或页面已导航 → `unknown_ref: eN…`。不再出现旧 ref 撞上新号、静默点到别处元素的情况（比 ego 的「跨快照保号、仅 cdp/脱离后失效」更严，理由见契约文档）。
  - **`finish({ keep })`**：`browser_task action=end` 新增 `keep?: number[]`（0 起标签下标，同 `browser_tabs`）。省略或 `[]` → 壳执行 `POST /control/space?op=close&id=N`：关闭任务空间里的标签并把该空间从 `spaces.json` 移除（**永不删最后一个空间**，别的空间没标签时先补开新标签页保窗）；`keep` 非空 → 只关不在 `keep` 里的任务标签，保留的标签和空间留在浏览器交给用户（`space.closed=false`）；下标越界直接报 `keep index N out of range`，标签与空间都不动、任务仍进行中；用户接管 / 终止时 `end` 仍被守卫拒绝（不会在用户手里关标签）。只动本任务自己开的标签，不碰用户空间。
  - 契约全文（含判定树、返回结构、护栏断言、与 ego 差异、已知边界）：[`docs/task-semantics.md`](docs/task-semantics.md)；端到端护栏 `tests/task_semantics.py`（独立临时 profile + 9345/9346 端口，2026-12-27 实跑 `TASK SEMANTICS OK`）；ego 运行态实测依据：`D:/AI/workbuddy/电脑/ego运行态实测-20261227/`。

- **安装包补齐 MCP 服务端 + 一键连接器 + 干净环境可证（0.7.21，P0 修复）**：
  - **安装包组成件**：`RMBrowser-Setup-0.7.21.exe` 装齐 `rmb-shell.exe`（外壳）+ `rust-mcp-browser.exe`（MCP 服务端，与壳装在同一个目录）+ `ocr/`（离线取字 RapidOCR-json + 模型）+ CEF runtime（`libcef.dll`、`.pak`、`locales/` 等）+ 许可证文件。此前 0.2.0–0.7.20 的安装包从未包含 `rust-mcp-browser.exe`（`build-installer.sh` 只拷壳与 CEF），开发机上能用只是因为旧 `mcp.json` 指向仓库构建产物。
  - **打包**：`installer/build-installer.sh` 从 `$REL_DIR` / `$MCP_REL_DIR`（默认同 `$REL_DIR`）拷贝 `rust-mcp-browser.exe` 到 `$PAYLOAD`，缺该 exe 立刻报错退出，并打印 `rmb-shell.exe` 与 `rust-mcp-browser.exe` 的 size / sha256 供验收对账。
  - **安装时自动写连接器**：NSIS 主段末尾执行 `rmb-shell.exe --write-mcp-config`（静默 `/S` 与交互安装都执行，失败不影响安装）。逻辑：目标 `%USERPROFILE%\.workbuddy\mcp.json`（其它平台 `$HOME/.workbuddy/mcp.json`）；无 `.workbuddy` 目录则打印 `WorkBuddy not found; skip` 直接退出 0（不建目录、不阻塞安装，`--force` 才创建）；无 `mcp.json` 则新建；已有则只把 `mcpServers.rmb-browser.command` 设为当前壳同目录的 `rust-mcp-browser.exe` 绝对路径，保留其它 server、未知顶层字段以及该条目其它字段（env/args…）；改前备份 `mcp.json.bak-rmb-<YYYYMMDD-HHMMSS>`，临时文件 + rename 原子写，重跑幂等（内容已对不写、不产生多余备份），坏 JSON / 结构不符绝不覆盖并明确报错返回非 0。
  - **壳新增 CLI**：`rmb-shell.exe --write-mcp-config [--force]`（手动重跑）、`--version`、`--help`，都在 CEF 启动前处理（不开窗口、不碰浏览器 profile）。完成页改为真实情况：安装包已含 `RMBrowser` 连接器并已尝试写配置，3 步为「完全退出并重新打开 AI 工具 → 连接器 → 自定义连接器 → 找到 `RMBrowser` 点信任」；看不到时在安装目录运行 `rmb-shell.exe --write-mcp-config` 后重启。0.7.25 起升级时若连接器进程仍在运行，安装器把旧的 `rust-mcp-browser.exe` 改名成 `.old` 让位再写入新版（当前 AI 会话不打断，重启 AI 工具即用新版）；改名被拒才结束旧进程。
  - **壳/MCP/OCR 同目录优先**：MCP 的 `find_rmb_shell()` 在显式 `RMB_SHELL_PATH` / `RMB_BROWSER_PATH` 之后，优先采用与当前 `rust-mcp-browser.exe` 同目录的 `rmb-shell.exe`（安装布局），同目录不存在才回退原有开发构建候选（按最新修改时间挑）；`browser_ocr` 也从 MCP 同目录的 `ocr/` 定位（`RMB_OCR_ENGINE` → MCP 同目录/上级 `ocr/` → `%LOCALAPPDATA%\Programs\RMBrowser\ocr`）。
  - **版本锚**：`shell/Cargo.toml`、`shell/Cargo.lock`、`shell/rmb.rc`、`installer/rmb-browser.nsi`、`installer/build-installer.sh` 五处 + 根 `Cargo.toml` / `Cargo.lock` 同步 `0.7.21`；MCP 新增 `--version` 输出 `rust-mcp-browser 0.7.21`。
- **取消 hidden 模式 + AI 任务空间 + 清掉 Chromium 提示（0.7.20）**：
  - **AI 调用不再隐藏**：`rmb-shell` 只有显式 `--hidden` 或 `RMB_HIDDEN=1` 才隐藏（`--show` / `RMB_SHOW_WINDOW=1` 优先）；MCP `ensure_started` 附着或拉起都是可见窗口（去掉 `--hidden` 和隐藏专用参数，`RMB_HEADLESS=1` 才无头回退）。
  - **ego 式任务空间**：MCP 新增 / 重写 `browser_task`——`action=start title=<任务名>` 先确保可见实例，再 `POST /control/space?op=new&title=…` 新建并激活同名空间，之后 AI 开的标签都带 `&space=<id>` 落在这个空间（点 `browser_task end` 结束任务条）；附着已有 `rmb-shell` 时不再把用户当前标签吸进 AI 标签列表。壳新增 `/control/space`（`op=new|rename|use`）与 `/control/open?space=<id>`，CLI `rmb-browser.py` 同步改为可见启动、`--title` 新建任务空间并在其中开标签。
  - **清掉 Chromium 两个提示**：进程启动时改写 PEB 命令行追加 `--hide-crash-restore-bubble --test-type`，抑制「要恢复页面吗？Chromium 未正确关闭」气泡与「您使用的是不受支持的命令行标记：--no-sandbox」黄色信息栏；同时启动前把 `Default` 与各 `space-*/Preferences` 里 `profile.exit_type="Crashed"` 重置为 `"Normal"`（安装升级强杀进程后不再触发恢复提示）。
  - **安装完成页引导**：安装向导最后一页新增 3 步——完全退出并重新启动 WorkBuddy（或其他 AI 工具）→ 打开「连接器」右上角「自定义连接器」→ 在 `RMBrowser` 旁点「信任」，并提示不重启仍会按旧配置启动旧版本。
- **密码库窗口中文化（0.7.19）**：`shell/src/main.rs` 密码库（RMB Vault）窗口全部文案改中文——标题 `RM浏览器 密码库 — N 条登录`、筛选框「按网站或用户名筛选」、表头按钮 `导入/备份/新建`、行内按钮 `填入/删除`、表单标签 `网站/用户名/密码` 与占位提示（`example.com 或 https://example.com` / `用户名 / 邮箱` / `密码`）、操作按钮 `保存/新建/删除所选/生成随机密码`、底部状态（`显示 10 / 381 条 — 输入关键词筛选`、`匹配 N / M 条`、`共 N 条登录`、`正在编辑…`、`已保存…`、失败提示）及全部 tooltip；`shell/src/backup_ui.rs` 表头备份按钮 `Backup` → `备份`。
- **右键菜单中文 + 不强制 HTTPS + 在线客服 + 撤 IP 入口（0.7.18）**：
  - **右键菜单全中文**：CEF `Settings.locale="zh-CN"` + `accept_language_list="zh-CN,zh,en-US,en"`，Chromium 原生控件菜单（地址栏、网页原生输入框、JS 弹窗、错误页）从英文变简体中文；网页内容右键菜单继续走自研 `RmbContextMenuHandler` 中文菜单。
  - **不强制 HTTPS**：`main()` 开头改写本进程 PEB 命令行，把 `HttpsUpgrades / HttpsFirst* / HttpsOnlyMode` 等 9 个特性并入 `--disable-features=`，`http://` 站点原样打开（`on_before_command_line_processing` 仍保留合并逻辑供子进程用）；单测 `explicit_http_addresses_are_never_upgraded`、`chromium_https_upgrades_are_disabled`。
  - **在线客服**：`https://rmb.supay.tech/rmb/` 顶栏「在线客服」胶囊、页面 `#kf` 区与 `/rmb/kf.html` 展示微信客服二维码（扫码 → 汇享数科客服 → 回复人工），`/kf` 302 到 `/rmb/kf.html`；nginx 新增 `/api/v1/webhooks/wechat-kf` 反代到 `.6` 客服 bot（`127.0.0.1:18900` → `.6:8900`，systemd `easycent-kf.service` + `kf-tunnel.service`）。客服提示词已扩到同时回答 easycent 与 RM浏览器（安装/更新/使用/WorkBuddy 连接器信任）。
  - **入口收敛**：删除 `118:/etc/nginx/conf.d/rmb-download.conf`，`http://118.25.58.17/rmb/` 返回 404，只保留 `https://rmb.supay.tech/rmb/` 与 `https://rmb.supay.tech/update.json`。
- **更新源切公网（0.7.17）**：启动检查更新与下载引导页都改走公网 `https://rmb.supay.tech`（`update.json` 与 `/rmb/`，由 `supay.tech` 主机 118.25.58.17 上的 HTTPS 镜像提供，GitHub raw / jsDelivr 仍是后备）；不再访问内网 `10.126.126.2` 的更新清单和下载页。外网用户点「检查更新」也能找到新版本并自动升级。

- **账号备份窗口重做 + 深色滚动列表修复（0.7.16）**：账号备份窗改用 0.7.11 的 `ui_kit` 套件重做——收藏夹预览按文件夹分组、有缓存 favicon 才预留 16px 图标槽（不再出现空槽豆腐块）、主/次按钮分色、三张卡片内状态行按语气显示绿/红/灰，底部状态不再被裁切；同时修掉深色主题下次级窗口 `ScrollView` 内容区塌缩为 6×6 的 bug（根因是 `SetWindowTheme(hwnd,"DarkMode_Explorer")`，历史记录、账号备份等滚动列表在深色下原本为空白，现恢复正常）。
- **静默启动不弹微信登录小窗（0.7.15）**：`--hidden` / 自动化端口等后台静默启动时，访问带微信登录的页面不再自动弹出「微信登录 - RM浏览器」小窗（页面自带二维码照常可用；日志记 `[rmb-wx] hidden launch: auto popup skipped`）；要弹窗需显式 `--show` / `RMB_SHOW_WINDOW=1` 或用 `RMB_WX_LOGIN_SHOW=1` 单独放开；普通双击打开的窗口行为不变。
- **微信登录小窗修复（0.7.14）**：小窗改为等登录页真正加载完成后再显示；若 WebView2 的渲染进程在当前进程树里起不来（例如浏览器是由受限任务 / IDE / Agent 沙箱启动的），自动关掉本次尝试并以 `--no-sandbox` 重试一次，不再停在空白白屏——正常桌面启动不会触发重试、照旧保留 WebView2 沙箱。同步去掉「新开弹窗」回调事件里对 WebView2 的引用环。
- **次级窗口统一牛标（0.7.13）**：Vault（密码库）、账号备份、设置、下载内容、历史记录、收藏夹管理、新建空间、微信登录小窗与弹窗的标题栏 / 任务栏 / Alt+Tab 全部改用与主窗口相同的精工版牛标；此前只有主窗口在 `init_control_ui` 里设置了 exe 图标，其余窗口显示 CEF 默认的蓝色圆标。账号备份窗口「未填验证码」提示改为「请填邮箱收到的 6 位数字验证码」。
- **暗色主题（0.7.12）**：设置 → 「外观」可选 浅色 / 深色 / 跟随系统（写入 `settings.json` 的 `theme`，默认浅色；环境变量 `RMB_THEME=dark|light|auto` 优先，`auto` 跟随 Windows 应用浅色/深色设置），改后重启生效。整套界面走一份调色板（`shell/src/ui_theme.rs`：亮色与 0.7.11 逐值相等、深色顶栏/窗底 `#202124`、卡片 `#28292C`、输入框 `#303134`），工具栏图标配 55 张暗色变体，新标签页与空间总览输出 `html.dark` 暗色样式，次级窗口（设置/下载/历史/收藏夹管理/Vault/新建空间）的原生标题栏与菜单走系统暗色。亮色模式与 0.7.11 逐像素一致。已知缺口：CEF Views 滚动条在深色下仍为浅色。
- ~~AI 调用默认静默（0.7.12）~~（0.7.20 已取消，全部改为可见窗口）：agent 统一入口 `python tools/rmb-browser.py status|ensure|open|stop`，规范见 [`docs/agent-invocation.md`](docs/agent-invocation.md)，WorkBuddy 技能在 `skills/rmb-browser/`。
- **界面美观度精修（0.7.11）**：对照 ego 逐按钮、逐菜单走查后做的视觉升级——标签栏 38 / 工具栏 36 / 书签栏 30 DIP，活动标签改为带上下留白的 `#EBEBEB` 胶囊，地址栏改为白底药丸；新标签页去掉过重蓝块、改居中轻量排版（新徽标 + 搜索框 + 书签卡片）；收藏夹管理、历史、下载、设置四个次级窗口统一一套控件规格（填色卡片、行 hover、主/次/危险按钮、12px `#80868B` 状态行、空状态文案居中），设置窗首次修掉主题重置导致的白化。功能路径与文案不变。
- **界面与内核**：原生窗口、工具栏（后退/前进/刷新 + 地址栏）、多标签栏、Space 隔离（独立 Cookie / 缓存，`spaces.json` 持久化）、无痕浏览（内存上下文，不写历史）、历史与搜索面板（`Ctrl+Shift+A`）。
- ~~AI 调用静默不弹窗（0.7.10）~~（0.7.20 取消 hidden 模式，改为可见窗口 + 任务空间，见上）
- **工具栏图标换新（0.7.10，V4 精工版）**：顶栏 / 工具栏 / 标签栏上的文字与符号按钮整套换成 V4 图标（24 格网、1.5 线宽，27 个 glyph 素材 + 4 个音频状态图标），前进后退、刷新、收藏、密码、下载、空间、检查更新、标签操作等按钮全部对齐同一套画法；旧 `shell/tools/gen_icons.py` 已标注作废。
- **站点 favicon 与本地新标签页（0.7.10）**：标签、书签栏、收藏夹管理器、历史面板 / 历史窗口显示网站自己的图标（CEF 取图后自写 PNG 编码缓存在 `<profile>/favicons/`，离线重启仍显示，取不到回退地球）；新标签页改为本地生成的 `rmb://newtab/`（牛标 + 按设置引擎的搜索框 + 最多 8 个书签卡片带图标），`Ctrl+T` / `+` / 新窗口都走它，`about:blank` 语义保留。另加下载暂停 / 继续 / 取消 / 重试、标签静音（右键或点喇叭）、缩放提示。已知未做：标签拖动排序（CEF Views 无鼠标事件回调）、页面翻译。
- **无头离屏截图（0.7.10）**：`rmb-shell.exe --headless --screenshot=<out.png> --window-size=W,H <url>` 走 CEF OSR 离屏渲染，不建可见窗口、不转发单实例、不占 9222/9223、不启控制口，默认用独占临时目录（不碰主实例数据），退出码 0/1/2/3。详见下文「无头渲染 / 离屏截图」。
- **品牌图标换新（0.7.11，精工版）**：应用图标、任务栏/窗口图标、安装包与下载页换成**精工版牛标**（蓝紫渐变圆角方底 + 细线条白牛 + 浅色 RMB 水印，1024×1024 RGBA、圆角外透明）；母版图 `shell/icon/rmb-source.png` 已换成精工版母版，`shell/icon/make_icon.py` 由它缩出 `rmb.ico`（16–256 共 9 档）与 `rmb-256/32/16.png`，`site/rmb-256.png` 同步；安装向导位图 `installer/wizard-banner.bmp` / `wizard-header.bmp` 随新版 `rmb-256.png` 重出。
- **上一版图标（0.7.9，已在精工版替换）**：应用图标、任务栏/窗口图标、安装包、安装向导与下载页统一换成**蓝色牛标**（蓝色圆角方底 + 白色公牛，背后浅色 RMB 字样）；母版图 `shell/icon/rmb-source.png`（1024×1024，用户提供），`shell/icon/make_icon.py` 改为由母版缩出 `rmb.ico`（16–256 共 9 档）与 `rmb-256/32/16.png`；`installer/make_wizard_images.py` 用 `rmb-256.png` 重出向导位图；`site/index.html` 顶栏 logo 改为 `site/rmb-256.png`。
- **微信快捷登录（0.7.8）**：打开带微信登录框的网站（如腾讯云登录页）时，RMB 自动弹出一个「微信登录 - RM浏览器」小窗（系统 WebView2，独立窗口）：电脑微信已登录时显示头像与「微信快捷登录」卡片，点一下即授权；微信回调到页面登录地址后小窗自动关闭，RMB 当前标签页继续完成登录。原页面里的二维码照常显示，不点小窗也能扫码；系统没有 WebView2 运行时不弹窗、不影响页面。实现见 `shell/src/wx_login.rs`（CEF 请求钩子只读识别 `open.weixin.qq.com/connect/qrconnect`，回调地址交回 UI 线程导航当前标签）。
- **检查更新入口修复（0.7.7）**：0.7.2 顶栏改成 ego 布局后，原来的「空间菜单（`● ▾`）」不再显示（`RmbSpaceMenuButton` 成了没人实例化的死代码），里面的 `⟳ 检查更新…` 与 `⚙ 设置…` 跟着一起消失，设置窗口里的「检查更新」也没有入口可达。0.7.7 把入口接回并让它们指向同一个 `start_manual_update_check()`：① 工具栏最右端（`⇩` 右侧）新增文字按钮 **「检查更新」**；② 标签栏 `+` 右侧的 `▾` 菜单底部加回 **`⟳ 检查更新…`** 与 **`⚙ 设置…`**；③ 空间总览页顶栏（`N Space` 旁 `⟳` 右边）新增 **「检查更新」**；④ 设置窗口原有的「检查更新」按钮重新可达。同时清掉死掉的空间菜单/空间对话框模式代码（不再留两份互相打脸的入口）。
- **上一版图标（0.7.6，已在 0.7.9 换成蓝色牛标）**：应用图标、安装包、下载页与安装向导统一换成黑白**牛标**——小写 **r** 做牛头与长角（r 的竖是脸骨、右上钩拉成长角，低头前冲），小写 **m** 做身体（三根竖是三腿、两道拱是背，前高后低带肩峰），另加甩尾；近黑渐变圆角方底 + 白色字形剪影（斜切眼、鼻孔为镂空）；`shell/icon/make_icon.py` 改为纯几何自绘（2048px 超采样，无外部资源）生成 `rmb.ico`（16–256 共 9 个尺寸）与 `rmb-256/32/16.png`、`rmb-mark-white.png`，`installer/make_wizard_images.py` 同步出黑白向导位图；`site/index.html` 顶栏 logo 换成同一枚内联 SVG。
- **上一版图标（0.7.5，已在 0.7.6 替换）**：靛蓝→紫渐变方底 + 白色连体 RM + 金色牛角 + 金色 B 徽章。
- **窗口拖动修复（0.7.4）**：无边框窗口默认开在屏幕左上角 (0,0)，此前把拖动交给系统 `WM_NCLBUTTONDOWN/HTCAPTION` 移动循环，而这个 CEF 窗口在 (0,0)（以及负坐标）时该循环不生效，所以一启动就拖不动。0.7.4 改为由程序跟随光标调用 `SetWindowPos` 移动窗口，任意位置都能拖；最大化拖出还原、双击最大化/还原保持可用。
- **自动升级修复（0.7.3）**：旧版（0.7.1 及更早）应用内点「是」升级时，安装器开头用 `taskkill /F /IM rmb-shell.exe /T` 清旧进程；由于安装器是旧浏览器启动的子进程，`/T` 把安装器自己一起杀掉，导致升级没有「安装完成」页、不重启。安装器改为只按进程名结束旧浏览器（不再 `/T`，CEF 子进程与主进程同名会一并结束）并二次确认，升级会完整走完，完成页「立即运行 RMBrowser」默认勾选，点完成即打开新版本，书签/空间/历史/密码保留。
- **窗口与界面打磨（0.7.2）**：无边框主窗口顶栏空白处按住即可拖动（交给系统原生移窗，支持贴边停靠；最大化时拖动会先还原并跟随鼠标）；双击顶栏在最大化/还原间切换；顶栏/工具栏图标全部重绘为统一线宽的矢量图标（前进/后退/刷新、收藏星标、密码钥匙、下载、空间四宫格、最小化/最大化/关闭等）；窗口按钮悬停/按下配色重做；空间总览页重做为 HTML 卡片页（彩色预览卡 + 当前空间徽章 + 标签数 + 空空间提示 + 新建空间卡，支持 Esc 返回、刷新与点击切换空间）。
- **Ego 风格界面（0.7.0）**：内嵌 PNG 图标；顶栏圆角卡片、打开的页面无边框；空间按钮（四宫格）悬停弹出圆角预览卡、点击进入 `#F5F5F6` 画布的全边框空间总览页（新建空间卡 + 居中 `N Space ⟳`）；收藏栏行在空间按钮左侧加「藏」按钮，一键收起/展开收藏栏。
- **AI 控制可视化（0.7.0 初版；0.7.23 已重做，现行文案/行为以上方「AI 任务控制态」为准）**：AI 通过 MCP 操作页面时，窗口底部居中显示深色任务条（星形图标 + 任务名 + 状态 + 按钮），不抢鼠标（CDP 输入不移动系统光标）：
  - ~~`Agent 正在控制`（蓝）→ `[接管]` `[终止任务]`；点 `[接管]` → `你已接管 · AI 已暂停` + `[交还 AI]`；点 `[终止任务]` → `任务已终止 · AI 已暂停` + `[恢复 AI]`。~~（0.7.23 起：`Agent 正在控制` / `你正在控制` / `任务已终止` / `任务已完成`，按钮 `接管` / `交还给 Agent` / `恢复 AI` / `终止任务`）
  - MCP 侧守卫：接管后任何工具调用返回 `-32600 user_takeover`；终止后返回 `-32600 task_stopped`（进行中的 `browser_act` 在下一步前停下并注明「已在第 N 步前停止」），直到用户点 `[恢复 AI]`。
  - 动作气泡：`click` / `fill` 时在目标元素旁显示带鼠标箭头的白色圆角气泡 `Clicking element` / `Typing text`，1.8 秒自动消失；气泡点击穿透（`WM_NCHITTEST=HTTRANSPARENT`），不挡页面、不抢鼠标。
  - `browser_task`：AI 用 `action: start` + `title` 命名任务（任务条显示该名称），结束时 `action: end`。
- **收藏与密码**：书签栏与 360 风格收藏夹管理（新建、重命名、移动、删除、搜索；Edge 同步会保留本地改动和删除记录）；AES-256-GCM + DPAPI 密码库（筛选、保存、删除、`填入`、登录页自动填充；0.5.1 起支持跨域登录 iframe）。
- **多账号选择与密码管理（0.6.2）**：同一站点保存了多个账号时，登录页不再擅自填某一个，而是在账号名输入框上方弹出「选择要填充的账号」列表（用户名 + 站点/备注，点一下填入该账号的账号密码；隐藏的跨域登录 iframe 也能用，列表显示在顶层页面不会被小 iframe 裁掉）。选择器右上角「管理」按钮直接打开密码库窗口并按当前站点过滤，可删除 / 修改已保存的账号密码。保存密码提示改为登录成功后才问：只在提交登录表单且主页面真的跳转 / 换页（URL 路径或域名变化）后提示保存或更新；登录失败留在原页面（如提示密码错误）不再弹提示。
- **渲染与崩溃修复（0.6.1）**：Windows 远程桌面 / 虚拟显示驱动（OrayIddDriver、Todesk、RDP）/ 部分显卡环境下 GPU 进程启动即崩（`GPU process exited unexpectedly` → 浏览器 `STATUS_BREAKPOINT 0x80000003` → Windows「应用程序错误」弹窗或黑框报错 / 窗口空白）。0.6.1 在 `RmbApp::on_before_command_line_processing` 里默认追加 `--disable-gpu`（软件渲染，不依赖显卡驱动）；需要 GPU 加速时设 `RMB_ENABLE_GPU=1`。并安装 VEH 崩溃护栏（`crash_guard`）：`STATUS_BREAKPOINT` 立即静默结束进程、访问违例等写入数据目录 `crash.log`（异常码 / 模块+偏移 / 进程类型），不再弹系统错误框；安装器快捷方式保留 `--disable-gpu` 作双保险。
- **桌面浏览器功能补齐（0.6.0）**：设为默认浏览器（安装器写入 `Capabilities` / `RegisteredApplications` / `RMBHtml`；设置页可打开系统默认应用并检测状态；系统转来的链接/`--single-argument` 交给已运行实例或新标签）；登录后询问保存 / 更新密码，可对网站选「从不保存」（无痕不提示）；设置中心（搜索引擎、启动页/主页、下载目录、书签栏开关、保存密码开关、清除浏览数据、默认浏览器、关于/版本）；`Ctrl+N` 新窗口、`Ctrl+Shift+T` 恢复关闭标签、标签操作菜单（固定/关闭其他/右侧/左右移动/恢复/新窗口）；页面右键菜单、`Ctrl+F` 查找、`Ctrl`+加/减/0 缩放、`Ctrl+P` 打印、`F11` 全屏；下载管理（进度/打开/所在文件夹）；历史记录窗口（搜索/删除单条/清除全部）；书签导出与导入 HTML（`bookmarks-YYYYMMDD.html`）；地址栏历史补全；启动恢复上次标签页；网站权限询问与记忆。已知缺口：标签拖动排序（用标签菜单左右移动替代）、下载暂停/取消、页面翻译未做。
- **自动填充修复（0.5.1）**：登录表单嵌在 iframe 的站点（如阿里云 `account.aliyun.com` 页里的 `passport.aliyun.com` 登录框）现在也会匹配并填入；SPA 晚渲染的输入框最多等待约 12 秒再填；密码库 `填入` 同样会填进同站登录 iframe。
- **内置导入（0.3.0）**：启动时自动、也可在按钮或 `browser_import` 工具里手动触发，在本机导入 Edge / Chrome / 360 / 夸克 / QQ / Brave / Vivaldi / Chromium / Opera 的收藏夹与已保存密码；`v20` 系统加密密码用浏览器导出的 CSV 补导。
- **账号备份（0.4.0，0.4.1 加固）**：把收藏夹网址对应的已存账号密码导出成同一份 CSV，可发到已验证邮箱（`rmb-mail` 中继，6 位验证码 / 30 天有效）或一键导出到本地；会员方案 ¥1 / 年、¥9.9 / 终身（推荐）为一次性、不自动续费的占位记录（不扣款、不限功能）。
- **MCP 工具**：`browser_open/snapshot/act/eval/screenshot/tabs/key/cookies/dialog/downloads/upload/network/import/ocr/task`；AI 驱动时窗口底部显示任务条（接管 / 终止任务 / 交还给 Agent / 恢复 AI）与动作气泡（本机控制口 `127.0.0.1:9223`，`RMB_CONTROL_PORT` 可改，`0` 关闭）。
- **更新与下载页（0.5.0）**：启动自动检查，工具栏最右「检查更新」文字按钮、标签栏 `+` 右侧 `▾` 菜单里的 `⟳ 检查更新…`（同菜单底部还有 `⚙ 设置…`）、空间总览页顶栏「检查更新」、设置窗口里的「检查更新」 都可手动检查；清单可带 `page`（下载页）、`sha256`、`size`，安装包下载后校验 SHA-256；没有直链或升级失败时打开下载引导页（`site/index.html`，占位地址 `http://10.126.126.2/rmb/`）。
- **分发**：GUI 子系统无黑框、自绘图标、NSIS 安装包（每用户安装，免管理员）；安装目录带 `CREDITS.html`、`LICENSE`、`COMMERCIAL-LICENSE.md`、`CLA.md`、`THIRD_PARTY_NOTICES.txt`。
- **已知限制**：CEF 不支持 Chrome 扩展；更新渠道与安装包还没有签名校验；备份发信仍走内网 HTTP 占位，真实发信 / 收费前必须补 HTTPS 与合规前置。

路线：P0 驱动层 ✓ → P1 外壳（工具栏 / 多标签 / Space）✓ → P2 书签 / 密码库 ✓ → P3 按键 / Cookie / 对话框 / 下载 ✓ → P4 上传 / 网络控制 ✓ → P5 用户接手 ✓ → 0.3 导入 ✓ → 0.4 账号备份 ✓ → 0.5 下载页 / 自动升级 ✓ → 0.7 静默启动 / V4 图标 / 站点图标与新标签页 / 无头截图 ✓。

> 仓库：<https://github.com/landline909/rust-mcp-browser>
>
> 仓库：<https://github.com/landline909/rust-mcp-browser>

## 使用说明（RMB 纯原浏览器）

> **无广告 · 无捆绑推荐 · 默认本地**：没有广告位、没有捆绑推荐、没有账号绑定；书签、空间、历史记录、密码库默认只存在你自己的电脑上。**唯一会把数据发到本机之外的出口**是你在「账号备份」里主动点击「发送到我的邮箱」时——备份 CSV 会经自建邮件中继 `rmb-mail` 发到你已验证的邮箱；「一键导出到本地」、导入、浏览都不经过它。

1. **安装**：打开下载页 `https://rmb.supay.tech/rmb/`，或直接双击 `RMBrowser-Setup-0.7.25.exe`，下一步 → 完成。每用户安装、不需要管理员权限；桌面和开始菜单会出现 RMBrowser。安装包已包含外壳 `rmb-shell.exe`、MCP 服务端 `rust-mcp-browser.exe`（与外壳同目录）和离线 `ocr/`，安装时自动运行 `rmb-shell.exe --write-mcp-config` 尝试把 `RMBrowser` 写入 `%USERPROFILE%\.workbuddy\mcp.json`（检测到 WorkBuddy 时）。旧版本在应用内点「是」升级（或点工具栏最右「检查更新」/ 标签栏 `▾` 菜单 → `⟳ 检查更新…`），书签 / 空间 / 历史 / 密码都保留；**0.7.25 起升级不必先退出 AI 工具**（安装器把被占用的旧 `rust-mcp-browser.exe` 改名让位再写新版，当前会话不打断）；升级后重启 AI 工具即用新版连接器（若安装器提示文件仍被占用，再完全退出后重试）。首次双击若弹出「Windows 已保护你的电脑」（SmartScreen 拦截未签名程序），点「更多信息」→「仍要运行」即可；从浏览器下载若提示不常见，在下载列表里选「保留」。
2. **接入 WorkBuddy**：完全退出并重新启动 WorkBuddy → 打开「连接器」→「自定义连接器」→ 在 `RMBrowser` 旁点「信任」即可。安装器通常已写好 `%USERPROFILE%\.workbuddy\mcp.json` 里的 `"RMBrowser": {"command": "…\\rust-mcp-browser.exe"}`；若列表里没有 `RMBrowser`，在安装目录（`%LOCALAPPDATA%\Programs\RMBrowser`）运行 `rmb-shell.exe --write-mcp-config` 后重启 AI 工具（见下方「接入 MCP 客户端」）。
3. **导入收藏和账号密码（内置，0.3.0 起；0.7.24 起不再静默自动导入）**：仅在用户明确点击时在本机读取 Edge / Chrome / 360 极速 / 360 安全 / 夸克 / QQ / Brave / Vivaldi / Chromium / Opera 的数据，且分开授权：书签管理窗口顶部 `⇣ 导入其它浏览器` 只导入收藏夹（按来源浏览器名归到独立文件夹，如 `360极速浏览器`；Edge 的仍按原目录结构同步为 `360收藏夹` / `观客来` 等），密码库窗口顶部 `导入` 只导入该窗口对应的密码进加密密码库；也可以由 AI 调 `browser_import`（可用 `what` 指定 `bookmarks` / `passwords` / `all`）。全程只在本机完成、不上传。Edge / Chrome 的 `v20`（App-Bound）加密密码第三方无法离线解密，导入报告会提示数量——在浏览器「设置 → 密码 → 导出密码」存成 CSV 放进下载目录（`%USERPROFILE%\Downloads`）后再点一次导入即可自动读入。
4. **账号备份（0.4.0 起，邮箱验证 + 一键导出本地）**：点工具栏 `🔑` 打开密码库 → 表头 `Backup`（或点书签栏 `✎ 管理收藏夹` → 表头 `备份账号`）打开「账号备份 · 邮箱 / 本地导出」窗口。窗口顶部列出可备份条目（`文件夹 · 标题 · 账号 · ••••••`，不显示明文密码）。① **验证邮箱**：填邮箱 → `发送验证码` → 填 6 位验证码 → `验证邮箱`（验证后 30 天内有效；未验证不能发邮件）；② **导出**：`发送到我的邮箱` 把备份 CSV 作为附件发到已验证邮箱；`一键导出到本地` 把同一份 CSV 写进下载文件夹（同名不覆盖，自动加 `-2`、`-3`…），可直接用 Excel / WPS 打开；③ **会员方案**：`¥1 / 年`、`¥9.9 / 终身（推荐）` 均为一次性付费、不自动续费；内测期间免费，点一下只记下选择，不扣款，全部功能照常可用。
5. **日常使用**：地址栏输入网址或搜索词回车；`Ctrl+L` 地址栏、`Ctrl+T` 新标签、`Ctrl+D` / `☆` 收藏、`🔑` 打开密码库、`Ctrl+Shift+A` 打开历史与搜索面板；点工具栏最右「检查更新」，或标签栏 `+` 右侧的 `▾` 菜单 → `⟳ 检查更新…`，可手动检查新版本。

> 给普通用户的纯文本版（安装步骤、Windows 拦截怎么点、日常用法）：[`docs/RM浏览器-安装与使用.txt`](docs/RM浏览器-安装与使用.txt)（与共享盘 `Z:/AI工具推荐/rmb浏览器/RM浏览器-安装与使用.txt` 同一份）。

## 工具

| 工具 | 作用 |
|---|---|
| `browser_open` | 打开 URL（复用当前标签或 `new_tab: true`），返回 `tab/url/title/state` |
| `browser_snapshot` | 抓取页面可交互元素（带本次快照专属 `ref`，如 `e3`）和最多 2000 字可见文本；返回 `state`。ref 只对本次快照有效，再快照或 `browser_eval` 后作废（`stale_ref` / `unknown_ref`） |
| `browser_act` | 按顺序执行步骤：`click`、`fill`、`scroll`、`wait`；`target` 用本次快照的 `ref` 或 CSS 选择器；返回逐步结果与 `state` |
| `browser_eval` | 在页面上下文执行 JS 表达式并返回 JSON 值；ref 与元素绑定，跨快照 / `browser_eval` 保持有效 |
| `browser_screenshot` | 截 PNG 存本地文件（可全页） |
| `browser_task` | **AI 任务条 + 任务空间**：`action: "start"` + `title` 开始一个命名任务（窗口底部任务条显示任务名与 `Agent 正在控制`，新建或复用同名活跃空间；缺省标题依次取 `RMB_TASK_TITLE` / 壳 taskTitle / `AI 任务 <日期 时间>`），`action: "handoff"` 暂停等用户处理手工步骤（总览「需要你处理」、▦ 红点、其它工具拒 `user_handoff`，同标题 `start` 恢复原页面），`action: "end"` 结束任务并可选 `keep: [下标…]` 留标签给用户（省略 = 关任务标签并移除任务空间，handoff 期间拒绝 `user_handoff`）；返回 `state`。任务被用户「终止」后返回 `-32600 task_stopped`，被「接管」后返回 `-32600 user_takeover`；用户点「交还给 Agent」/「恢复 AI」后恢复可用 |
| `browser_ocr` | **离线取字**（0.7.0 起）：内置 RapidOCR 识别图片文字，不联网。`image`（本地图片路径）/ `image_base64`（可带 `data:` 前缀）/ 都不给则对当前标签截图识字（`full_page: true` 整页）；返回 `{ok, source, engine, count, text, lines?}`，`include_boxes: true` 时带每行 `text/score/box` |
| `browser_tabs` | 标签页管理：`list` / `new` / `switch` / `close`；`list` 会自动纳入页面自己弹出的 `window.open` / `target=_blank` 新标签 |
| `browser_key` | 发送键盘按键或直接输入文本：`key`（如 `Enter` / `Control+A` / `Shift+B` / `ArrowLeft` / `Backspace`，或单字符）、`text`（逐字符键入，支持换行/制表）、`repeat`、`delay_ms` |
| `browser_cookies` | Cookie 管理：`list`（可按 `url` 过滤）、`set`（`name`+`value`，可带 `url`/`domain`/`path`/`secure`/`http_only`/`same_site`/`expires`；未给 `url`/`domain` 时用当前页面）、`delete`、`clear` |
| `browser_dialog` | 处理 alert / confirm / prompt：`info`（查看当前对话框，可 `wait_ms` 等待它出现）、`accept`（可带 `prompt_text`）、`dismiss` |
| `browser_downloads` | 下载：`wait`（轮询下载目录直到出现新完成文件，可按 `filename` 子串过滤，`timeout_ms` 默认超时保护）、`list`（不传 `dir` 时只列本次会话出现的文件，按修改时间倒序；传 `dir` 则列出该目录全部文件） |
| `browser_upload` | 给 `<input type=file>` 附加本地文件：`target`（快照 ref 或 CSS 选择器）+ `files`（绝对路径或相对服务 cwd 的路径，文件须存在）；走 CDP `DOM.setFileInputFiles`，触发原生 `input`/`change` 事件；`browser_act` 也支持 `{op:"upload", target, files}` 步骤 |
| `browser_import` | 让 `rmb-shell` 把本机其它浏览器的收藏夹与已保存密码导入 RM浏览器（等同于界面里的导入按钮；启动时不再自动导入，只在显式调用时执行）。`what` 可选 `all`（默认）/ `bookmarks` / `passwords`；返回 `{ok, report:{bookmarks_added, bookmarks_skipped, passwords_added, passwords_existing, passwords_app_bound, passwords_failed, notes}}` |
| `browser_network` | 网络控制与观测：`block`/`unblock`（URL 模式，`*`/`?` 通配，纯文本按子串匹配；`unblock` 省略 `urls` 清空全部）、`headers`/`clear_headers`（附加请求头）、`offline`/`online`（离线，所有请求失败）、`mock`/`unmock`（按 URL 模式本地回包：`pattern`/`status`/`body`/`content_type`/`response_headers`，自动补 CORS 头，并对 `OPTIONS` 预检回 204）、`log`/`clear_log`（最近请求/响应/失败/mock/blocked 事件，可按 `filter` 过滤、`limit` 截取）、`reset`、`info` |

典型循环：`browser_task`（`start`，给任务起名；Agent 任务窗在后台静默创建，不弹窗，用户从 Space 列表/总览点开才显示）→ `browser_open` → `browser_snapshot` → `browser_act`（只用**本次**快照里的 ref）→ `browser_snapshot` → … → `browser_task`（`end`；要留页面给用户就带 `keep:[下标]`）。
快照 ref **绑定到元素**：同一元素在多次 `browser_snapshot` 与 `browser_eval` 之间保持同一编号，元素脱离文档才报 `stale_ref`（页面跳转后为 `unknown_ref`），照提示重拍即可；每个结果都带 `state` 状态行可判断任务处于 `ready` / `user_control` / `stopped` / `finished`。点击使用真实鼠标事件（CDP `Input`），填表用原生 value setter 并派发 `input`/`change`。细则见 [`docs/task-semantics.md`](docs/task-semantics.md)。

### 离线取字 OCR（0.7.0 起）

- **`browser_ocr`**：读网页上的图片 / `<canvas>` / 验证码截图 / 整页截图里的文字。引擎是随包分发的 **RapidOCR-json 1.1.0**（PP-OCRv4 ONNX 模型，中文 + 英文 + 数字），在 `ocr/` 目录里离线运行，不联网、不上传。
- **参数**：`image`（本地图片路径）或 `image_base64`（可带 `data:image/png;base64,` 前缀）二选一；都不给就对当前标签页截图再识字（`full_page` 可选整页）；`include_boxes: true` 返回每行坐标与置信度。
- **返回**：`{ ok, source: "viewport"|"full_page"|"file:…"|"base64", engine, count, text, lines? }`，`text` 为按行拼接的纯文本。
- **引擎定位**：`RMB_OCR_ENGINE`（exe 或目录）→ 程序旁的 `ocr/`（安装后 `%LOCALAPPDATA%\Programs\RMBrowser\ocr`）→ 当前目录 / 仓库 `ocr/`。每次调用启动一次引擎（约 0.3 s 初始化 + 0.1 s 识别），超时 45 s；引擎缺失会明确报错提示修复安装。
- **许可**：RapidOCR-json 为 MIT，RapidOCR / PP-OCR 模型为 Apache-2.0，ONNX Runtime 为 MIT，详见 `THIRD_PARTY_NOTICES.txt` 与 `ocr/LICENSE-RapidOCR-json.txt`。

### 对话框、下载与弹窗（P3）

- **对话框**：页面弹 `alert`/`confirm`/`prompt` 时渲染进程会阻塞，此时 `browser_act` / `browser_open` 会直接返回 `dialog: {type, message, default_prompt}`，`browser_eval` / `browser_snapshot` / `browser_key` 会报错提示先用 `browser_dialog` 处理；`browser_dialog` 的 `info` 可查看当前对话框（含最近 10 条已处理记录），`accept`/`dismiss` 关闭它，`prompt` 可用 `prompt_text` 传入文本。
- **下载**：`rmb-shell` 自带下载处理器（`can_download` 允许，`on_before_download` 指定保存路径到下载目录）；launch 模式启动后通过 `Browser.setDownloadBehavior` 把下载目录指向同一位置。`browser_downloads wait` 只认「新出现的、大小已稳定的、非 `.crdownload/.part/.tmp/.download` 的」文件，并记住已返回过的文件避免重复命中。
- **弹窗标签**：`browser_tabs list` 会把页面 `window.open` / `target=_blank` 产生的 CDP target 纳入标签列表，可直接 `switch` / `eval` / `close`；`rmb-shell` 里关弹窗通过 `do_close` 调度 UI 线程移除标签并销毁 target，保证 CDP 侧也能正常关闭。
- **下载目录**：默认 `%USERPROFILE%\Downloads`，可用 `RMB_DOWNLOAD_DIR` 覆盖（MCP 服务与 `rmb-shell` 读取同一变量）；Windows 下传给 Chromium 的路径使用反斜杠（Chromium 对正斜杠 `downloadPath` 会静默不保存）。

### 文件上传与网络控制（P4）

- **上传**：`browser_upload`（或 `browser_act` 的 `{op:"upload", target, files}` 步骤）先校验目标是 `<input type=file>`、未被禁用、文件存在且多文件输入才允许传多个，然后用 `Runtime.evaluate` 拿到元素 `objectId`，调用 `DOM.setFileInputFiles` 把本地文件挂上去（浏览器按真实选择文件的行为派发 `input`/`change`，`input.files` 的 `name`/`size`/内容都可正常读取，`multiple` 输入支持一次多个文件）。
- **网络策略**：`browser_network` 的 `block` 走 `Network.setBlockedURLs`（命中请求直接失败，页面里 `fetch` 收到 `TypeError: Failed to fetch`）；`headers` 走 `Network.setExtraHTTPHeaders`；`mock`/`offline` 走 Fetch 域拦截（`Fetch.enable` 拦截所有请求，`Fetch.requestPaused` 时按规则 `Fetch.fulfillRequest` 返回本地响应或 `Fetch.failRequest` 让请求失败，其余 `Fetch.continueRequest` 放行）。mock 响应默认带 `Access-Control-Allow-Origin: *`、允许的方法/头，并对 `OPTIONS` 预检直接回 204，设置 `status`/`body`/`content_type`/`response_headers` 即可模拟任意 API。
- **请求日志**：`browser_network op=log` 返回最近 400 条事件的环形缓冲（`request` / `response` / `failed` / `mock` / `blocked`，含 `seq`、时间戳 `t`、`id`、`url`、`type`、`status`/`error`/`blocked` 等），启动/附着时会自动 `Network.enable` 并持续收集；`filter` 按 URL 或 kind 子串过滤，`limit` 取最近 N 条。
- **策略作用域**：网络策略保存在当前 MCP 会话（进程）内，对该会话里的所有标签生效，之后新开的标签/弹窗也会自动套用（`open_tab`/弹窗接入时重新下发）；MCP 进程退出后策略随之失效并恢复默认。`reset` 清空屏蔽/请求头/离线/mock（日志保留，`clear_log` 清空）。

### 用户接手（P5）

- **任务条（0.7.23 起，`shell/src/pill.rs`）**：`rmb-shell` 主窗口底部居中的原生 Win32 子窗口 `RmbControlPill`（GDI 绘制，不再用 CEF overlay——overlay 会挡住地址栏等页面上的鼠标事件）：任务进行中常驻显示 `任务名` + `Agent 正在控制`（蓝，旋转点环）｜`接管`｜`终止任务`；点「接管」→ `你正在控制`（灰静止环）｜`交还给 Agent`｜`终止任务`；点「终止任务」→ `任务已终止`（红静止环）｜`结束任务`｜`恢复 AI`；任务 `end` → `任务已完成`（绿星、无按钮）停留 4 s 后自动收起。0.7.24 起任务条重做为垂直渐变胶囊 + 1px 描边 + 发光渐变图标，按钮为实心药丸（接管=中性灰、交还给 Agent/恢复 AI=蓝色、终止任务=暗红描边），Stopped 态额外提供 `结束任务`（收起任务条并清任务态，标签/空间保留）。
- **控制端点**：`rmb-shell` 在 `127.0.0.1:9223` 起一个本地 HTTP 控制口（`RMB_CONTROL_PORT` 可改，设 `0` 关闭）：`GET /control/state` → `{busy,takenOver,stopped,taskActive,completed,task,taskTitle,tool,space,taskSpace,needsUser}`；`POST /control/activity?tool=<name>`（AI 活跃租约 10 s，已接管时不续租）；`POST /control/task?op=start|end|handoff|resume`（任务生命周期、完成闪示与「需要你处理」交接态）；`POST /control/takeover`（仅 busy/任务进行中生效）、`POST /control/stop`（仅置 stopped，不动页面/空间/窗口）、`POST /control/resume`（任务进行中回 Busy 并保留标题）；`POST /control/space?op=close` 在 stopped/takenOver/busy/taskActive 时返回 `409 {"ok":false,"closed":false,"error":…}`；`POST /control/import?what=all|bookmarks|passwords` → `{ok, report}`（20 秒内未完成返回 504）。
- **输入屏蔽（`shell/src/shield.rs`）**：仅 Busy 时 armed——`WH_MOUSE_LL` 钩子吞掉落在页面区的鼠标按键/滚轮（任务条、地址栏、标签栏、其它进程照常可点），悬停页面时气泡提示 `Agent 正在控制 · 点「接管」可自己操作`；`on_pre_key_event` 末尾同步吞键（保留 Esc 关总览、Ctrl 快捷键、F11）。接管/交还/终止/恢复即时切换。
- **MCP 侧**：每次工具调用先向控制口 `POST /control/activity` 续租并取回 `takenOver`；若为 `true`，工具直接返回 JSON-RPC 错误 `-32600 user_takeover: 用户已手动接手浏览器…`（不执行、不重试）。`browser_act` 在每一步执行前还会再 `GET /control/state` 检查一次，中途被接手会停在下一步之前。`browser_task action=end` 先 `POST /control/task?op=end` 再关任务空间（否则被 409 守卫拒绝）。
- **作用域**：仅附着模式（`RMB_CDP_PORT`/`RMB_CDP_WS` 指向 `rmb-shell`）有浮层；launch 模式（MCP 自己拉起 Edge/Chrome）没有控制口，调用直接放行。旧版壳没有控制口时同样放行（连接失败即忽略）。

### 内置导入：从其它浏览器迁移书签与密码（0.3.0）

- **触发时机（0.7.24 起无启动自动导入）**：① 收藏夹管理窗口 `⇣ 导入其它浏览器`（trigger=`bookmark-manager`，只导入书签）；② 密码库窗口 `导入`（trigger=`vault-button`，只导入密码）；③ MCP 工具 `browser_import` / 控制口 `POST /control/import?what=all|bookmarks|passwords`（经 `RmbImportTask` 投递到 UI 线程同步执行并回传 JSON，trigger=`control-api`）。日志 `[rmb-import] trigger=… 书签 +A（跳过 B）；密码 +C（已存在 D，v20 跳过 E，失败 F）；…`。
- **扫描范围**（`shell/src/import.rs`）：`%LOCALAPPDATA%` 下的 `Microsoft\Edge\User Data`、`Google\Chrome\User Data`、`360ChromeX\Chrome\User Data`（360 极速）、`360Chrome\Chrome\User Data`、`Quark\User Data`（夸克）、`Tencent\QQBrowser\User Data`、`BraveSoftware\Brave-Browser\User Data`、`Vivaldi\User Data`、`Chromium\User Data`，以及 `%APPDATA%\Opera Software\Opera Stable`。每个浏览器的 `Default` 及额外 profile（跳过 `Guest Profile` / `System Profile`）只要含 `Bookmarks` 或 `Login Data` 就读取；文件被浏览器占用时 `Login Data` 先复制到 `%TEMP%` 再用系统自带的 `winsqlite3.dll`（`LoadLibraryW` + `GetProcAddress` 动态调用，无编译期依赖）只读打开，读完即删。
- **书签**：解析 Chromium `Bookmarks` JSON（`bookmark_bar` / `other` / `synced` / `mobile` 四个根），逐条按原文件夹层级归到以来源浏览器命名的顶层文件夹（如 `360极速浏览器/工作`），用与 Edge 同步相同的 URL 归一化去重；已存在或已删除（墓碑）的跳过，导入条目带 `edited: true`、`folder: "<来源>/<原路径>"`；结束后走现有保存 + 书签栏刷新。Edge 自身仍由原有 `sync_from_edge` 负责（按原目录结构）。
- **密码**：读 `Login Data` 的 `SELECT origin_url, username_value, password_value FROM logins`。`v10`/`v11` 为 AES-256-GCM（12 字节 nonce，密钥 = `Local State.os_crypt.encrypted_key` 去 `DPAPI` 前缀后经 Windows DPAPI `CryptUnprotectData` 解出的 32 字节）；更早的格式按纯 DPAPI blob 解；解出的密码用密码库主密钥重新 AES-256-GCM 加密写回 `vault.json`（note 记 `导入自 <浏览器>`）。去重键 `host|username`（`host_of` 去 `www`），同一凭据不会重复导入。
- **`v20`（App-Bound Encryption）**：Chromium 新版本（Edge / Chrome）把密钥交给以 SYSTEM 运行的提权服务保管，第三方离线进程无法解密。这类条目计入 `passwords_app_bound` 并在界面提示 `N v20 need CSV export`；在浏览器「设置 → 密码 → 导出密码」得到 `Edge Passwords.csv` 等文件后放进下载目录（`RMB_DOWNLOAD_DIR` 或 `%USERPROFILE%\Downloads`），再次导入（或下次启动）会自动扫描文件名含 `password` / `passwd` / `密码` 的 CSV：按表头（`url`/`网址`/`链接`、`username`/`用户名`/`账号`/`login`、`password`/`密码`/`pwd`，支持带引号、逗号、换行的 RFC 4180）解析并导入新条目。
- **状态与去重**：`<数据目录>/import-state.json` 记录 `seen_creds`（`<浏览器>|<host>|<username>`）与 `seen_csv`（`<文件名>|<字节数>|<mtime>` 指纹）；同一个 CSV 不重复扫，改动或换文件才会再读。`report` 字段：`bookmarks_added / bookmarks_skipped / passwords_added / passwords_existing / passwords_app_bound / passwords_failed / notes`；`Report::summary()` 生成界面状态栏短句 `已导入：书签 +N，密码 +M，已存在 X，Y 条系统加密需导出 CSV`。
- **本地完成**：导入只读本机文件、只写本机 `<数据目录>`，导入本身不发起任何网络请求（启动时的版本检查与账号备份的邮件功能是独立的两条链路；未验证邮箱、未点发送就不会上传任何备份数据）。

### 账号备份：收藏夹网址的账号密码 → 邮箱 / 一键导出本地（0.4.0 起）

- **入口**：密码库窗口表头 `Backup`（`make_vault_backup_button`）、收藏夹管理窗口表头「备份账号」（`make_bm_backup_button`）→ `backup_ui::open_backup_window()` 打开独立窗口「账号备份 · 邮箱 / 本地导出」（780×720，已在则前置刷新）。窗口三张卡片：① 邮箱验证 ② 导出备份（发送到我的邮箱 / 一键导出到本地）③ 会员方案（收款占位、一次性付费不自动续费）。顶部摘要 `收藏夹 N 条（网页 M）· 密码库 X 个账号 · 可备份 R 条，来自 F 个收藏夹`，下方为可滚动预览列表（`文件夹 · 标题 · 账号 · ••••••`，只显示掩码不显示明文密码）。服务端不可用/失败时 CSV 自动落下载文件夹，不丢数据。每次只允许一个网络请求（`BACKUP_BUSY` 防双击重复发信）。
- **匹配规则**（`shell/src/backup.rs::collect`）：只取 `http://` / `https://` 书签（协议大小写不敏感），凭据来自已解锁密码库；按 `vault::score_for_url(cred, url)` 打分——同一主机（忽略 `www.`，IPv6 字面量取括号内地址）2 分、父子域 1 分，0 分不匹配；每个凭据只取分数最高的那一个书签（同分取先出现的），每个凭据只出一行；行按 `folder → title(小写) → username` 排序。
- **备份 CSV（邮箱附件 = 本地导出的是同一份字节）**：UTF-8 带 BOM、`\r\n` 换行，表头 `收藏夹,标题,网址,账号,密码,备注,站点`；字段含 `,`、`"`、换行或首尾空格/制表符时按 RFC 4180 加引号并把 `"` 写成 `""`。**防表格公式注入**：仅展示列（`收藏夹/标题/备注`，可能来自网页标题）若以 `= + - @ \t \r` 开头，写出时前置一个 `'` 让 Excel/WPS 当纯文本（`csv_display_field`）；**账号/密码/网址/站点逐字节原样写出**（`+86…` 手机号、`-`/`@` 开头的密码不会被改动）。文件名 `RM浏览器账号密码备份-YYYYMMDD-HHMM.csv`（本地时间）；`write_unique` 以 `create_new` 写入，绝不覆盖已有文件，重名依次加 `-2`、`-3`…，写失败会删掉半成品文件。**自动导入明确排除 `RM浏览器账号密码备份-*`**（`import.rs::scan_csv_dir`）——备份放在下载目录不会被启动导入"吃回"密码库、不会复活已删除条目；如需用它恢复，请重命名为其它含"密码"的文件名（如 `restore.csv`）再点「导入」。
- **邮箱验证（先验证、后发信）**：`backup-account.json`（`<数据目录>`，原子写入：临时文件 + rename）保存 `{email, token, verified_at}`。流程：`发送验证码` → `POST /api/verify/send {email}`（同邮箱 60 秒 1 条、滚动 24 小时 12 条）→ `验证邮箱` → `POST /api/verify/check {email, code}`，通过返回 `token`（outbox 占位模式为 `v0.<b64url(email)>.<exp>.<hmac[:32]>`，smtp 模式为 `v1.…`，有效期 30 天），窗口状态显示 `✓ 已验证：<email>（30 天内有效）`；换邮箱需重新验证。验证码 6 位、10 分钟有效、最多试 6 次；客户端 `is_valid_email` 与中继 `EMAIL_RE` 同一规则（ASCII 本地部、字母 TLD 2–63 位）。本地 `verified_valid` 用 `verified_at + VERIFY_VALID_DAYS(30)` 提前判断过期；过期或无记录时发送按钮直接提示重新验证。
- **发送到我的邮箱**：需已验证且未过期、当前输入邮箱与已验证邮箱一致、且至少有 1 条可备份记录；把 CSV 字节 base64 后 `POST /api/backup/send {email, token, filename, content_b64, count}`（附件 ≤ 2MB）。成功（真实投递）显示 `✓ 已发送到 <email>（N 条账号，附件 <文件名>）`。`token_invalid` / `token_expired` 时自动清掉 `backup-account.json` 并提示重新验证，**同时把 CSV 兜底导出到下载文件夹**（提示里的文件名取实际落盘名，重名时是 `…-2.csv`），发送失败也不会丢数据。网络/服务错误时同样把 CSV 落到下载文件夹并在状态行说明原因。
- **一键导出到本地**：把同一份 CSV 写入下载目录（`RMB_DOWNLOAD_DIR` 或 `%USERPROFILE%\Downloads`），状态 `✓ 已导出 N 条到下载文件夹：<文件名>（可用 Excel/WPS 打开）`；日志 `[rmb-backup] local-export rows=4 path=…`。
- **收款占位与定价（最简模型）**：方案表只在一处——`backup::PLANS`：`year` → ¥1 / 年（`cents:100`、365 天、一次性）、`lifetime` → ¥9.9 / 终身（`cents:990`、无到期、一次性、推荐）；按钮文案、状态行、落盘价格全从它派生。`<数据目录>/license.json` 记录 `{plan:"year"|"lifetime", price:"1"|"9.9", activated_at, expires_at（年=+365 天，终身=null）, placeholder:true}`（原子写入）。`activate_placeholder` 只写记录、不联网、不扣款、无任何校验门槛；`License::is_active` 对占位许可恒为 `true`——**付不付费都不影响任何功能**。状态行：未选 `内测期间免费：未选方案，全部功能可用`；已选 `已选：¥1 / 年（内测占位，未扣款），全部功能可用` / `已选：¥9.9 / 终身（内测占位，未扣款），全部功能可用`。**两档都是一次性付费、不自动续费**（详见 `docs/legal/会员服务协议.md`）。建议的真实收费口径：浏览器本体与本地导出/导入永久免费，仅「发送到我的邮箱」为会员权益；上线真实支付前必须补服务端签名凭证与订单体系（本地 `license.json` 可被手改，不能当真实权益凭证）。
- **邮件中继服务 `rmb-mail`**（源码 [`mail-relay/`](mail-relay/)，部署在 OEC `http://10.126.126.2:8096`，版本 **1.0.1**，`/opt/rmb-mail/server.py`；systemd `rmb-mail.service` 以专用低权限用户 `rmb-mail` 运行并启用沙箱；`rmb-mail-firewall.service` 仅放行回环与 EasyTier `10.126.126.0/24` 访问 8096；数据 `/var/lib/rmb-mail/` 0700，数据库/邮件 0600）：API：`GET /health`；`POST /api/verify/send`、`POST /api/verify/check`、`POST /api/backup/send`（业务错误统一 `{ok:false, code, error}`，错误码表与限流/部署/加固步骤见 [`mail-relay/README.md`](mail-relay/README.md)）。**当前为占位模式（`mode:"outbox"`，未配置 SMTP）**：不真实发信，邮件原文写到 OEC `/var/lib/rmb-mail/outbox/*.eml`（默认 **7 天**自动清理，`RMB_MAIL_OUTBOX_RETENTION_DAYS`）并在响应里回传 `dev_code` / `eml_b64`——客户端因此把验证码直接显示在窗口里、把整封邮件存到下载文件夹 `<同名>.eml`（重名取实际名），全流程可离线验证。outbox 签发的 token 前缀 `v0`，配置 SMTP 后就失效（只认 `v1`）。在 `/etc/rmb-mail.env` 填入 `RMB_MAIL_SMTP_HOST/PORT/USER/PASS/FROM`（如 `smtp.qq.com` / `465` + 发件邮箱授权码）并 `systemctl restart rmb-mail` 即切换为真实发信（`smtp` 模式，响应不再回传验证码，邮件不落盘，客户端状态变为「验证码已发到 <email>」「✓ 已发送到 <email>」）。三种限流：同邮箱 60 秒 1 条 / 12 条每 24 小时（验证码）、20 封每 24 小时（备份）；来源 IP 与全站每小时配额（`RMB_MAIL_IP_HOURLY=30`、`RMB_MAIL_GLOBAL_HOURLY=120`）。发送前先占额度，SMTP 失败回滚，不白扣。
- **邮件内容**：主题「【RM浏览器】邮箱验证码」/「【RM浏览器】账号密码备份 · YYYY-MM-DD HH:MM」（验证码只在正文，不进主题/通知栏）；备份邮件正文含条数、附件名与安全提示，附件 `text/csv`，文件名 `RM浏览器账号密码备份-YYYYMMDD-HHMM.csv`。`rmb-mail` 的 `events` 表只记 `code_sent / verify_ok / backup_sent`（邮箱、时间、结果），不存密码也不存邮件正文；`codes` 表只存验证码 HMAC 与过期/尝试次数。outbox 的 `.eml` 是唯一会落盘明文备份内容的地方（仅占位模式、≤7 天、0600）；smtp 模式不落盘。
- **日志**：`[rmb-backup] send-code email=a***@example.com ok=true`、`[rmb-backup] verify email=…`、`[rmb-backup] send-email email=… rows=4 ok=true`（邮箱一律脱敏 `mask_email`）、`[rmb-backup] local-export rows=4 path=…`、`[rmb-backup] plan=… price=… placeholder=true`、`[rmb-backup-ui] …`（状态行文本，仅 `RMB_DEBUG_UI=1`）、`[rmb-bhit] …`（同上）。

## 环境变量

| 变量 | 说明 |
|---|---|
| `RMB_BROWSER_PATH` | 回退浏览器可执行文件；不设（或不是 `rmb-shell`）时自动找系统 Edge / Chrome / Chromium（以无头运行）；显式指向 `rmb-shell.exe` 时等同 `RMB_SHELL_PATH` |
| `RMB_SHELL_PATH` | 指定 `rmb-shell.exe` 的路径（优先于自动探测：与 `rust-mcp-browser.exe` 同目录的安装布局优先，其次开发构建产物、`%LOCALAPPDATA%\Programs\RMBrowser\rmb-shell.exe`、`Program Files\RMBrowser\`；同目录没有时才从回退候选取最新修改的一个） |
| `RMB_CDP_PROBE_PORTS` | 静默自动附着 / 启动 `rmb-shell` 时探测的 CDP 端口（逗号分隔，默认 `9222`；每个 CDP 端口的控制口取 `端口+1`） |
| `RMB_SHOW_WINDOW` | `1` 强制可见（等价于 `--show`，覆盖 `--hidden` / `RMB_HIDDEN`）；0.7.20 起默认已可见，可不设 |
| `RMB_HIDDEN` | `1` 等价于给独立启动的 `rmb-shell` 传 `--hidden`（仅调试；AI/MCP 不再使用，`--show` / `RMB_SHOW_WINDOW=1` 优先） |
| `RMB_SHELL_EXE` | `tools/rmb-browser.py` 指定 `rmb-shell(.exe)` 路径（优先于 `RMB_SHELL_PATH` 与自动探测；找不到会列出试过的路径） |
| `RMB_AGENT_DATA_DIR` | `tools/rmb-browser.py` 拉起 agent 实例用的独立数据目录（默认 Windows `%LOCALAPPDATA%\RMBrowser\agent-data`，其它 `~/.local/share/rmb-browser/agent-data`）；不与用户主 profile 共用 |
| `RMB_USER_DATA_DIR` | 浏览器 profile 目录，默认 `%LOCALAPPDATA%\rust-mcp-browser\profile`（Windows）或 `~/.local/share/rust-mcp-browser/profile`（Linux） |
| `RMB_HEADLESS` | `1`/`true` 强制无头回退浏览器；默认即无头（回退 Edge/Chrome 永不带 `--head`，除非 `RMB_SHOW_WINDOW=1`） |
| `RMB_CDP_PORT` | 附着到已运行的浏览器/`rmb-shell` 的 CDP 端口（如 `9222`），不再自己启动浏览器；不设时默认先探测本机已运行的 `rmb-shell` |
| `RMB_CDP_WS` | 直接给出浏览器级 CDP WebSocket 地址（优先于 `RMB_CDP_PORT`） |
| `RMB_DOWNLOAD_DIR` | 下载保存目录（MCP 服务与 `rmb-shell` 共用），默认 `%USERPROFILE%\Downloads`；内置导入也从这里扫描浏览器导出的 `*Passwords*.csv` / `*密码*.csv` |
| `RMB_REMOTE_DEBUG_PORT` | `rmb-shell` 的 CDP 端口（默认 `9222`）；0.7.20 起不再因自动化特征隐藏窗口 |
| `RMB_CONTROL_PORT` | `rmb-shell` 的本地 AI 控制/接手端口，默认 `9223`（自动附着/启动时取对应 CDP 端口 +1 并校验）；`0` 关闭浮层与控制口（不给 rmb-shell 发新标签请求）；非空即视为自动化启动特征 → 窗口默认隐藏（0.7.12） |
| `RMB_UPDATE_URL` | 覆盖 `rmb-shell` 启动时检查更新的 `update.json` 地址（分号分隔多个；空串 = 关闭检查），用于自建镜像或测试 |
| `RMB_DOWNLOAD_PAGE` | 覆盖更新失败 / 手动检查失败时打开的下载引导页地址（默认 `DOWNLOAD_GUIDE_URL`，`https://rmb.supay.tech/rmb/`；清单里的 `page` 优先于默认常量） |
| `RMB_THEME` | `rmb-shell` 外观覆盖：`dark` / `light` / `auto`（大小写、首尾空格容错；空或其它值忽略），优先于设置里的「外观」（默认 `light`）；`auto` 跟随 Windows「应用模式」的深浅色。改外观需重启浏览器（Batch 3，待发） |
| `RMB_MAIL_API` | 账号备份用的邮箱中继地址，默认 `http://10.126.126.2:8096`（OEC 上的 `rmb-mail`）；本机调试/换服务器时可覆盖。仅支持 `http://`（IPv4 / 主机名 / `[IPv6]` 均可带端口） |

## P1–P3：CEF 自研浏览器外壳（`shell/`）

`shell/` 是独立的 Rust 小工程，用 [CEF 158](https://github.com/tauri-apps/cef-rs) 打开原生窗口（Views，1280×800），带后退 / 前进 / 刷新按钮和地址栏（回车导航，裸域名自动补 `https://`，内网/本机地址如 `192.168.x.x`、`localhost`、`*.local`、单标签主机名自动用 `http://`，无协议内容走搜索，Esc 恢复当前网址，地址栏跟随页面导航自动更新）；顶部单行标签栏是 ego 风格布局 `[模式 ▾][标签…][+][标签菜单 ▾][拖拽区][藏][▦ Space][—][□][×]`（最左 `▾/▴/✕` 是模式按钮：历史与搜索面板 / 无痕；`+` 右侧 `▾` 是标签菜单，底部带 `⟳ 检查更新…` 与 `⚙ 设置…`；`▦ Space` 打开卡片式空间总览页，页顶 `N Space` 旁有 `⟳` 刷新与「检查更新」；空间名称与颜色存 `<数据目录>/spaces.json`，重启恢复）和标签栏，支持 `+` 新建标签、点击标题切换、点 `×` 关闭（关闭当前标签自动切到相邻标签，关掉某个 Space 的最后一个标签会跳到其他还有页面的 Space，全部关完才退出），快捷键 Ctrl+T / Ctrl+W / Ctrl+Tab / Ctrl+Shift+Tab / Ctrl+L / Ctrl+R / Ctrl+Shift+N（新 Space）/ Ctrl+1..9（切 Space），页面里 `target=_blank` / `window.open` 直接在标签栏新开标签（DevTools 才用独立窗口）；0.7.32 起普通 Space 共用同一个 CEF 全局 context / profile（登录态、Cookie、localStorage 全空间共享，只有无痕模式用内存 context 隔离）；旧版每空间独立 `space-<id>` 目录启动时会挪进 `spaces.bak-<时间>/`。`target=_blank` / `window.open` 弹窗留在打开它的 Space（Agent 空间的弹窗进同一 Agent 窗口）。同时同步页面标题，并在 `127.0.0.1:9222` 暴露标准 CDP 接口。

P2 能力：

- **书签**：工具栏星标 `☆/★`（或 Ctrl+D）切换当前页书签——只增删本浏览器添加的书签芯片（点标题在当前标签打开、点 `×` 删除），存入 `<数据目录>/bookmarks.json`，所有 Space 共享、重启保留。**Edge 收藏夹同步**：启动时（以及点书签栏末尾 `⟳ 同步收藏夹` 时）读取 `%LOCALAPPDATA%\Microsoft\Edge\User Data\Default\Bookmarks` 的「收藏夹栏 / 其他收藏夹 / 移动收藏夹」，把目录树按 `folder = "360收藏夹/易分钱"` 拍平写入（`folder` 为空或缺失的是本浏览器本地书签）；每次同步用 Edge 当前内容刷新未改动的同步条目、本地书签保留，按 文件夹+URL 去重，URL 仅保留 `http/https/ftp/file`。书签栏前部按顶层文件夹显示下拉芯片（当前：`▾ 360收藏夹`、`▾ 观客来`；共 198 条 / 18 个文件夹），点开为原生菜单（与芯片左缘对齐）：顶部是 `＋ 在此文件夹新建书签…` / `＋ 新建子文件夹…` / `✎ 管理收藏夹…`，随后是直接书签与子文件夹子菜单（最多 3 层），点任意条目在当前标签打开。**收藏夹管理（360 风格）**：点书签栏末尾 `✎ 管理收藏夹` 打开独立窗口——左侧是可搜索的文件夹树（缩进、带数量）与书签列表（标题·文件夹·网址），右侧表单统一覆盖全部编辑：新建书签、新建文件夹（可嵌套）、重命名书签/文件夹、改网址、改「文件夹」即移动、删除书签/文件夹（连同其中书签）；点「保存」或在输入框按回车生效。改过/新建到文件夹的条目带 `edited: true`、删除的同步条目记入 `<数据目录>/bookmarks-meta.json` 的墓碑，Edge 再次同步时不会覆盖修改或让删除的条目复活；空文件夹也记在该文件里，重启后保留。
- **密码库**：工具栏 `🔑` 打开独立密码库窗口：按网站/用户名筛选、点行载入表单、`填入` 填入当前标签、`删除` 删除、`保存` 新增或更新，表头 `导入` 一键从其它浏览器导入（0.3.0），`备份` 打开账号备份窗口（0.4.0）；0.7.19 起除用户名/站点等数据本身外，窗口全部文案与提示均为中文。凭据整体用 AES-256-GCM 加密存于 `<数据目录>/vault.json`；随机 256 位主密钥用 Windows DPAPI（当前用户范围）包裹后存 `<数据目录>/vault.key`，换 Windows 用户或换机器无法解密，启动时静默解锁。
- **导入其它浏览器（0.3.0）**：启动时自动把其它浏览器的书签与密码并入（详见上文「内置导入」小节）；收藏夹管理窗口顶部 `⇣ 导入其它浏览器`、密码库 `导入` 按钮可随时手动再导一次（幂等，只补新增），状态栏显示 `已导入：书签 +N，密码 +M…`。
- **账号备份（0.4.0 起；0.4.1 加固）**：收藏夹管理窗口顶部「备份账号」、密码库 `Backup` 打开「账号备份 · 邮箱 / 本地导出」窗口：验证邮箱后可把收藏夹网址对应的账号密码作为 CSV 附件发到邮箱，也可一键导出到本地下载文件夹（同一份 CSV）；会员方案 ¥1 / 年、¥9.9 / 终身 为一次性占位收费（不扣款、不自动续费、不影响使用）。详见上文「账号备份」小节与 `docs/compliance/审查报告-0.4.1.md`。
- **自动填充（0.5.1 修复 iframe）**：http/https 页面、以及同站登录 iframe（`frame_may_host_login`：URL 含 login/signin/passport/auth/account/sso；`same_site_for_frame` 要求与匹配凭据同主机、父子域或同一二级域）加载完成时按顶层页面域名匹配凭据（精确主机优先，其次父子域，多个同分取先出现的），注入脚本填用户名与密码并派发 `input`/`change` 事件，不覆盖用户已输入的密码。脚本对 SPA 晚渲染的密码框每 300ms 重试、最多 40 次（约 12 秒）；密码库 `填入` 会遍历标签页全部 frame，主框架无条件、子框架按同上规则注入。阿里云（`account.aliyun.com` → `passport.aliyun.com/havanaone/login`）已实测。

P3 能力（外壳侧）：

- **下载**：注册 CEF `DownloadHandler`，`on_before_download` 把文件保存到下载目录（`RMB_DOWNLOAD_DIR` 或 `%USERPROFILE%\Downloads`，文件名清理非法字符，Windows 路径统一反斜杠），`RMB_DEBUG_UI=1` 时可看到 `[rmb-download] updated …` 进度日志。
- **配色统一（0.2.0）**：不管 Windows 的应用是浅色还是深色主题，启动时（`on_before_command_line_processing`）都给 Chromium 追加 `force-light-mode`，原生控件（菜单、输入框、滚动条、错误页、书签栏/工具栏底色）与手绘部分保持同一套浅色调色板，不会出现「一半深一半浅 / 白底方块按钮」。
- **内网地址与自签名证书（0.2.0）**：`normalize_address` 对 IPv4 / IPv6 / `localhost` / 单标签主机名 / `.local`、`.lan`、`.internal` 等内网后缀默认补 `http://`（公网域名仍 `https://`）；很多路由器、NAS 会把 http 再 307 到 https 且用自签名证书，`RmbRequestHandler::on_certificate_error` 对本地主机的证书错误直接放行并加载页面（日志 `[rmb-cert] allow local self-signed cert`），公网域名的证书错误仍按默认拦截，不再卡在「Your connection is not private」。
- **手动检查更新（0.5.0；0.7.24 起取消启动自动检查）**：窗口出现不再自动检查（`start_update_check()` 已删除，仅手动入口触发；手动检查时后台线程用 WinINet 依次拉取 `update.json`（公网镜像 `https://rmb.supay.tech/update.json` → GitHub raw → jsDelivr；`RMB_UPDATE_URL` 可覆盖为分号分隔的地址列表，设为空关闭检查）；手动入口（工具栏最右「检查更新」文字按钮、标签栏 `+` 右侧 `▾` 菜单里的 `⟳ 检查更新…`（同菜单底部还有 `⚙ 设置…`）、空间总览页顶栏「检查更新」、设置窗口里的「检查更新」）立即检查一次（不做 24 小时去重，查到会提示已是最新版 / 连不上时可打开下载页）。发现新版本时弹窗询问，点「是」：① 清单 `file` 指向的本地安装包（如共享盘/映射盘）存在 → 复制到 `%TEMP%` 并运行；② 否则 `url` 是 `.exe` 直链 → 后台下载到 `%TEMP%`（清单带 `sha256` 时先校验，不一致就删掉并打开下载页），完成后启动安装程序（NSIS 先结束正在运行的 `rmb-shell.exe` 再覆盖安装，书签 / 空间 / 历史 / 密码保留）；③ `url` 是网页 → 新标签打开；④ 没有直链，或下载 / 启动失败 → 新标签打开下载引导页（清单 `page`，否则 `DOWNLOAD_GUIDE_URL`，`RMB_DOWNLOAD_PAGE` 可覆盖）。同一版本 24 小时内只提示一次（`<数据目录>/update-state.json`）。清单格式：`{"version":"0.5.1","url":"http://…/RMBrowser-Setup-0.5.1.exe","file":"可选本地路径","page":"http://…/rmb/","sha256":"可选 64 位十六进制","size":132726830,"notes":"更新说明"}`；`page` / `sha256` / `size` 可省略。发布新版本时同步仓库根目录 `update.json`、OEC `/opt/portal/update.json` 与下载页。下载页源码在 `site/`（见 `site/README.md`）。
- **弹窗/外部关闭**：`target=_blank` / `window.open` 已在标签栏开新标签；`do_close` 被外部（CDP `Target.closeTarget` / `Page.close`）触发时调度 `RmbExternalCloseTask` 在 UI 线程移除标签并销毁 target，避免残留空白标签。
- **对话框**：`Page.javascriptDialogOpening/Closed` 事件被 CEF CDP 透传，配合 `browser_dialog` 工具可 accept/dismiss/prompt。

```sh
cd shell && cargo build --release
./rmb-shell.exe --url=https://example.com/
curl http://127.0.0.1:9222/json/version
```

然后把 MCP 服务指向它：`RMB_CDP_PORT=9222 rust-mcp-browser.exe`。详细构建/运行时文件复制说明见 [`shell/README.md`](shell/README.md)。

### 无头渲染 / 离屏截图（headless screenshot，等价 Edge 无头 `--screenshot`）

`rmb-shell.exe --headless [--headless=new] --screenshot=<out.png> [--window-size=W,H] [--default-background-color=AARRGGBB] [--user-data-dir=<dir>] [--timeout-ms=<ms>] [--virtual-time-budget=<ms>] [--url=<url> | <url>]`

- 走 CEF **离屏渲染（OSR）**：`Settings.windowless_rendering_enabled=1` + `WindowInfo::set_as_windowless` + `RenderHandler::on_paint`（BGRA 预乘 → 反预乘 RGBA，按 `--default-background-color` 合成底色调色），`LoadHandler::on_load_end` 后再取完整视口帧，写 PNG（`png` crate，RGBA8）后退出。
- **不建可见窗口**、不转发单实例、不占 9222/9223、不启动控制口 / 悬浮轮询 / 主界面；主实例照常运行。`--headless` 开关在传给 CEF 前会被移除（避免 Chromium 自身的 headless 模式吞掉 OSR 绘制）。
- 参数对齐 Edge/Chrome 无头：`--disable-gpu`、`--hide-scrollbars`、`--no-first-run`、`--no-default-browser-check`、`--use-mock-keychain`、`--password-store=basic`、`--disable-extensions` 接受并忽略；未知 `--xxx` 开关也忽略。
- 背景：`--default-background-color=00000000` 透明底（alpha=0），`FFFFFFFF` 白底（默认），其它按 `AARRGGBB` 填充。
- 数据目录：不给 `--user-data-dir` 时用 `%TEMP%\rmb-headless-<pid>` 独占临时目录（内存缓存，不落盘 profile）并在退出前删除，**绝不写主实例的 `rmb-shell-data`**；给了就在该目录保留 profile/缓存。
- 输入：`http(s)://`、`file://`、`data:`、`rmb://` 或本地路径（自动转 `file:///` 并做中文 / 空格百分号编码，也可用 `--url=<url>`）。
- 超时与失败：`--timeout-ms`（默认 30000）覆盖加载+出图；`--virtual-time-budget` 在加载完成后额外等待指定毫秒再截（不是 Chromium 虚拟时间调度）。退出码 `0` 成功 / `1` 通用失败（加载错、CEF 初始化失败、写文件失败）/ `2` 参数错 / `3` 超时；失败原因写 stderr，PNG 先写 `.tmp-<pid>` 再改名，失败不留下半截文件。`--help` / `-h` 打印全部参数。

```sh
rmb-shell.exe --headless=new --screenshot=out.png --window-size=96,96 \
  --default-background-color=00000000 --timeout-ms=15000 "file:///C:/assets/render.html"
```

附着模式（`RMB_CDP_PORT` / `RMB_CDP_WS`）不经过 chromiumoxide，改用自带的轻量 CDP 客户端（`src/cdp.rs`，单条浏览器级 WebSocket + `Target.attachToTarget { flatten: true }`），因此能完整驱动 CEF 里的页面：导航、快照、点击/填表、eval、截图、多标签都已在 `rmb-shell` 上通过冒烟测试，与默认启动模式等价。附着模式下退出服务不会关闭被附着的浏览器。

**AI 调用：可见窗口 + 任务空间（0.7.20，取消 hidden 模式）**：MCP 服务不再隐藏窗口，流程为：

1. 显式 `RMB_CDP_WS` / `RMB_CDP_PORT` 仍最高优先（0.7.20 起附着只要是 `rmb-shell` 也走可见 + 任务空间语义）；
2. 探测本机已运行的 `rmb-shell`（`RMB_CDP_PROBE_PORTS`，默认 `9222`，用 `端口+1` 的 `/control/state` 返回 `{busy,takenOver,stopped}` 指纹确认）→ 直接附着；附着时**不接管用户已有标签**，AI 标签走控制口 `POST /control/open` 进自己的任务空间；
3. 没有已运行的实例 → 找到 `rmb-shell.exe` 后在空闲连续端口对（CDP / 控制口）上以 `--show` 拉起**可见**窗口（不再传 `--hidden` 及隐藏专用参数）；
4. 找不到 `rmb-shell`（或启动失败）→ 回退可见 Edge/Chrome（设 `RMB_HEADLESS=1` 才无头）；
5. `browser_task action=start title=<任务名>`：确保实例 → `POST /control/task?op=start` 并复用同名活跃任务空间（否则 `POST /control/space?op=new&title=…` 新建；MCP 重启会从 `/control/state` 接管壳里既有任务空间）→ 返回 `space:{id,name}`；随后 `browser_open` 自动带 `&space=<id>` 在任务空间开标签。`action=end [keep:[下标…]]` 结束任务条：不带 `keep` 时调壳的 `POST /control/space?op=close&id=N` 关任务标签并移除任务空间，带 `keep` 时保留指定标签与空间交给用户；返回 `space:{id,closed}`、`kept`、`closed_tabs` 与 `state`。壳还支持空间总览（`rmb-overview://`）、`Ctrl+Shift+N` 新建空间等手动管理。
6. 只有显式 `--hidden` / `RMB_HIDDEN=1`（且未给 `--show`/`RMB_SHOW_WINDOW=1`）才会隐藏窗口——保留作调试开关，AI 不用。

agent 统一入口 `python tools/rmb-browser.py {status|ensure|open|stop} [--json]`（Python 3.8+ 标准库，无第三方依赖）：`ensure` 复用自己管理的可见常驻实例（状态文件 `agent-cli-state.json`；默认不探测、不附着用户的 9222 主实例，控制口只认 `CDP+1`，`RMB_CDP_PROBE_PORTS` / `--cdp-port` 才显式指定复用端口）或可见拉起新实例并新建任务空间（`--title` / `RMB_TASK_TITLE`，默认「Agent 任务」），`open <url>` 走控制口在任务空间里开新标签。完整调用规范、参数/环境变量表与示例见 [`docs/agent-invocation.md`](docs/agent-invocation.md)；用户级技能模板见 `skills/rmb-browser/SKILL.md`。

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

服务走 stdio（`rmcp`，MCP 协议 2025-11-25），stdout 只输出 JSON-RPC，日志全部走 stderr。回退的 Edge/Chrome 可设 `RMB_HEADLESS=1` 走无头（`rmb-shell` 始终可见）。

**WorkBuddy 的入口**是「连接器 → 自定义连接器」：0.7.21 起安装器会自动在 `%USERPROFILE%\.workbuddy\mcp.json` 的 `mcpServers` 里写入 `"RMBrowser": { "command": "C:\\…\\Programs\\RMBrowser\\rust-mcp-browser.exe" }`（保留其它条目；没有 `.workbuddy` 时跳过并打印 `WorkBuddy not found; skip`）。手动/修复可在安装目录运行 `rmb-shell.exe --write-mcp-config`（加 `--force` 可在没有 `.workbuddy` 时创建目录）；坏 JSON 不会覆盖，会报错退出非 0。重启 WorkBuddy 后在「连接器 → 自定义连接器」里给 `RMBrowser` 点「信任」，接下来就可以直接让 AI 操作 RM浏览器（导入书签 / 密码、填表、截图等）。

## 冒烟测试

```bash
python tests/smoke.py [target/debug/rust-mcp-browser.exe]
```

会启动 MCP 进程 → `tools/list` → 在无头 Edge 打开 `tests/fixture.html` → 快照 / 填表 / 点击 / eval / 截图 / 滚动 / 标签页增删切换，任一断言失败即非零退出。`RMB_HEADLESS=0 python tests/smoke.py` 可验证有头模式。

附着模式回归（先启动 `rmb-shell.exe`）：

```bash
RMB_CDP_PORT=9222 python tests/smoke.py target/release/rust-mcp-browser.exe
```

### Agent 窗口与冷启动回归（0.7.28 起，需 Windows 桌面）

```bash
# 独立 Agent 窗口 + 底栏四态（自起隔离壳：临时 profile，CDP 9347 / control 9348；
# 会真实移动鼠标点击底栏按钮并落图 tests/out/agent-lifecycle-*.png）
python tests/agent_window_lifecycle.py [path-to-rust-mcp-browser.exe] [path-to-rmb-shell.exe] [--no-shots]

# 冷启动：无壳时 MCP 首个调用自动拉起可见壳（临时 profile + RMB_CDP_PROBE_PORTS=9，
# 不附着也不触碰用户正在用的 9222/9223 实例）
python tests/mcp_cold_start.py [path-to-rust-mcp-browser.exe] [path-to-rmb-shell.exe] [--out DIR]
```

- `agent_window_lifecycle.py`：`browser_task start` → `browser_open tests/fixture.html` → 快照 → 真实点击底栏「接管」（AI 调用被拒 `user_takeover`）→「交还给 Agent」→「终止任务」（`task_stopped`）→「恢复 AI」→ `browser_task end` → Agent 窗口消失、`/control/state` `space:0 taskActive:false`、主窗口仍 Space 1 / 地址栏不变、用户页仍在。成功输出 `AGENT WINDOW LIFECYCLE OK`。
- `mcp_cold_start.py`：断言 `initialize` 的 `serverInfo.name == "RMBrowser"`、从 MCP stderr 日志解析冷启动拉起的壳 pid / CDP / control 端口、可见主窗口与 Agent 窗口出现、本地 fixture 打开并快照、`end` 后 Agent 窗口消失但壳仍在主窗口 Space 1 存活。成功输出 `COLD START OK (launch …s, shell pid …, cdp …, control …)`。
- 两个脚本共用 `tests/agent_harness.py`（stdio JSON-RPC 客户端、`/control` HTTP、Win32 找窗 / 截图 / 真实点击）。2026-12-28 对 0.7.28 安装版实跑通过（lifecycle 全流程、cold start 1.5 s）。

## 已知限制

- 下载仅支持普通 HTTP(S) 文件；`browser_downloads wait` 以文件系统轮询判定完成（大小稳定 250ms 且非临时后缀），不跟踪进度百分比。
- 连续下载同名文件时由浏览器自行重命名（如 `report (1).txt`）或覆盖，`wait` 以（大小 + 修改时间）变化识别新文件，若两次下载大小且修改时间完全相同可能漏判。
- 网络策略只保存在当前 MCP 会话内（进程退出即恢复默认），不是持久化规则；mock 只覆盖响应，不改写发往真实服务器的请求/响应体；`offline` 会让所有经 Fetch 拦截的请求失败（含页面导航，导航会报 `net::ERR_INTERNET_DISCONNECTED`）。
- 上传仅支持 `<input type=file>`（含 `multiple`）；拖拽上传区域、`contenteditable` 富文本里的文件粘贴暂不支持——用 `browser_eval`/`DataTransfer` 兜底。
- Chrome 扩展（`--load-extension` / Chrome Web Store）在 CEF 合金运行时下不受支持——扩展能力暂未实现（P2 仅评估）。
- 单进程单会话模型，工具调用在进程内串行执行；还没做多 Space 隔离的 MCP 侧感知和 MCP 端口鉴权（stdio 本地通信）。
- 用户接手浮层只在附着到 `rmb-shell` 时存在（launch 模式无壳窗口、无浮层，也不拦截）；控制口仅监听 127.0.0.1 且无鉴权，只适合本机使用。
- 密码库目前为自动解锁模式（DPAPI 绑定当前 Windows 用户），尚未提供主密码二次校验与导出界面；已提供从其它浏览器导入（启动自动 + 界面按钮 + CSV）。
- Edge / Chrome 的 `v20`（App-Bound）加密密码无法离线解密（密钥由 SYSTEM 提权服务保管），只能由用户在浏览器里导出 CSV 后放进下载目录再导入；导入的 CSV 会留在原处，用完请自行删除。
- 账号备份的邮件服务 `rmb-mail` 当前是**占位模式**（`/etc/rmb-mail.env` 未配置 SMTP）：不会真的把邮件发到外部邮箱——验证码直接显示在窗口状态行里，点击「发送到我的邮箱」后整封邮件（含 CSV 附件）保存为下载文件夹里的 `.eml` 并提示路径；在 OEC 填好发件邮箱的 SMTP 授权码并重启服务后即变为真实投递，客户端无需升级。**切真实发信前必须先完成 HTTPS 与隐私/协议公示等前置条件**，见 `mail-relay/README.md` 与 `docs/compliance/审查报告-0.4.1.md`。
- **尚未 HTTPS**：客户端与中继之间目前是私有组网内明文 `http://`（8096 只放行 EasyTier 网段与回环），token 与备份 CSV 不在公网明文传输，但也未做端到端加密；如 EasyTier 被攻破或日后放开访问，应立刻升级 HTTPS。邮件本身也不是端到端加密的——**如不能接受明文账号密码经过邮件链路，请只用「一键导出到本地」**。
- 备份 CSV 的账密列为逐字节原样保留（避免破坏 `+86…`、`-`/`@` 开头的密码）；用 Excel/WPS 打开时请只查看、不要启用宏或外部数据。占位模式下载的 `.eml` 与本地 CSV 均为明文文件，用后请删除。
- 会员方案（¥1 / 年、¥9.9 / 终身）为**内测占位**：只写 `<数据目录>/license.json` 记录选择，没有支付流程、不扣款、不自动续费、也不做任何功能限制；`license.json` 没有签名，**不能当作真实付费凭证**。真实收费前需补齐服务端签名凭证/订单/回调与《会员服务协议》《隐私政策》公示（草案见 `docs/legal/`）。备份 CSV 与邮件附件均为明文账号密码，请妥善保管、导入完成后删除。

## 参考与致谢

- 工具形态与调用循环参考了 ego / ego-browser 的 MCP 工作方式。
- 传输层：[`rmcp`](https://crates.io/crates/rmcp)（官方 Rust MCP SDK）
- 浏览器控制：启动模式用 [`chromiumoxide`](https://crates.io/crates/chromiumoxide)（CDP）；附着模式用自带的轻量 CDP 客户端（`src/cdp.rs`，基于 `async-tungstenite` + `base64`）

## License

Copyright (c) 2026 rust-mcp-browser contributors

本项目以 **GNU AGPL-3.0-or-later** 发布，全文见 [LICENSE](LICENSE)。

- 个人使用、修改、自用、开源分发免费；按 AGPL，分发修改版或把修改版作为网络服务提供给他人时，须向相应接收者提供对应源码（AGPL 第 13 条）。
- **闭源商业使用**（闭源集成 / 闭源分发、白标转售、托管服务不公开源码等）须另行取得商业许可，见 [COMMERCIAL-LICENSE.md](COMMERCIAL-LICENSE.md)。
- 提交贡献前请阅读 [CLA.md](CLA.md)；第三方组件许可见 [THIRD_PARTY_NOTICES.txt](THIRD_PARTY_NOTICES.txt)。安装目录同样随附 `LICENSE`、`COMMERCIAL-LICENSE.md`、`CLA.md` 与 `THIRD_PARTY_NOTICES.txt`（0.7.1 起）。
- 商标（RMBrowser 名称、图标等）不在开源许可授权范围内。
