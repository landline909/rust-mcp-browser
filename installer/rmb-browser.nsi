; ---------------------------------------------------------------------------
; RMB Browser installer (NSIS 3.x, Unicode, per-user, no admin required)
;
; Build:
;   makensis.exe /DPAYLOAD_DIR=<staged payload dir> /DOUT_FILE=<setup.exe> rmb-browser.nsi
;
; Installs to %LOCALAPPDATA%\Programs\RMB Browser (writable, so the browser
; profile lives in <install dir>\rmb-shell-data without elevation).
; Creates Desktop + Start Menu shortcuts and a per-user uninstall entry.
; ---------------------------------------------------------------------------

Unicode true
ManifestDPIAware true
RequestExecutionLevel user

!include "MUI2.nsh"
!include "FileFunc.nsh"

!define APP_NAME      "RMB Browser"
!define APP_ID        "RMBBrowser"
!define APP_EXE       "rmb-shell.exe"
!define MCP_EXE       "rust-mcp-browser.exe"
!define APP_VER       "0.7.25"
!define APP_PUBLISHER "RMB"
!define APP_URL       "https://www.bing.com/"
!define APP_ARGS      "--url=${APP_URL} --disable-gpu"

!ifndef PAYLOAD_DIR
  !define PAYLOAD_DIR "payload"
!endif
!ifndef OUT_FILE
  !define OUT_FILE "RMB-Browser-Setup-${APP_VER}.exe"
!endif

!define ICON_FILE "..\shell\icon\rmb.ico"

Name "${APP_NAME} ${APP_VER}"
Caption "${APP_NAME} 安装程序"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\RMB Browser"
InstallDirRegKey HKCU "Software\${APP_ID}" "InstallDir"
BrandingText "${APP_NAME} ${APP_VER}"

; Solid LZMA: libcef.dll (~300 MB) shrinks to roughly a third.
SetCompressor /SOLID lzma
SetCompressorDictSize 64

VIProductVersion "0.7.25.0"
VIAddVersionKey /LANG=2052 "ProductName" "${APP_NAME}"
VIAddVersionKey /LANG=2052 "FileDescription" "${APP_NAME} 安装程序"
VIAddVersionKey /LANG=2052 "FileVersion" "${APP_VER}"
VIAddVersionKey /LANG=2052 "ProductVersion" "${APP_VER}"
VIAddVersionKey /LANG=2052 "CompanyName" "${APP_PUBLISHER}"
VIAddVersionKey /LANG=2052 "LegalCopyright" "${APP_PUBLISHER}"

!define MUI_ICON "${ICON_FILE}"
!define MUI_UNICON "${ICON_FILE}"
!define MUI_ABORTWARNING
!define MUI_WELCOMEPAGE_TITLE "安装 ${APP_NAME} ${APP_VER}"
!define MUI_WELCOMEPAGE_TEXT "这是一个自带 Chromium 内核的桌面浏览器：$\r$\n$\r$\n· 左上角按钮一键切换 正常 / 无痕浏览$\r$\n· 历史记录 + 搜索面板（Ctrl+Shift+A）$\r$\n· 多空间（Space）+ 360 风格收藏夹$\r$\n$\r$\n装到当前用户目录，不需要管理员权限。$\r$\n点击「下一步」继续。"
!define MUI_FINISHPAGE_TITLE "${APP_NAME} 已安装完成"
!define MUI_FINISHPAGE_TEXT "${APP_NAME} 已装好，桌面和开始菜单都有快捷方式。$\r$\n本安装包已包含 AI 连接器 rmb-browser（含 ${MCP_EXE} 与离线 OCR），并已尝试写入 WorkBuddy 配置（检测到 WorkBuddy 时）。$\r$\n要让 AI 用上它，请按顺序做 3 步：$\r$\n1. 完全退出并重新打开 WorkBuddy、Claude Code、Cursor、Codex、Windsurf、Cline、Cherry Studio 等（升级前也请先完全退出这些 AI 工具）$\r$\n2. 打开「连接器」→ 右上角「自定义连接器」$\r$\n3. 找到 rmb-browser，点「信任」$\r$\n若没看到 rmb-browser：在安装目录运行 rmb-shell.exe --write-mcp-config 后重启 AI 工具。"
!define MUI_FINISHPAGE_LINK "访问 Bing"
!define MUI_FINISHPAGE_LINK_LOCATION "${APP_URL}"

!define MUI_WELCOMEFINISHPAGE_BITMAP "wizard-banner.bmp"
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_BITMAP "wizard-header.bmp"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH

!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

Function .onInit
  ; Default UI language follows the system; SimpChinese is first in the table.
FunctionEnd

Section "RMB Browser（必需）" SEC_MAIN
  SectionIn RO
  ; Upgrade in place: stop a running copy first, otherwise rmb-shell.exe / libcef.dll are locked.
  ; IMPORTANT: never pass /T here. When the running browser launched this installer (in-app
  ; update), the installer process is a child of rmb-shell.exe, so /T kills the installer
  ; itself mid-install (no finish page, no relaunch). CEF helpers are all rmb-shell.exe too,
  ; so /IM alone stops the whole browser.
  nsExec::Exec `"$SYSDIR\taskkill.exe" /F /IM ${APP_EXE}`
  Pop $0
  Sleep 700
  ; Second pass catches helpers that were still starting up.
  nsExec::Exec `"$SYSDIR\taskkill.exe" /F /IM ${APP_EXE}`
  Pop $0
  Sleep 500
  ; The MCP server (rust-mcp-browser.exe) is a stdio child spawned by AI tools, not by the
  ; browser, and the AI tool is usually still running during an in-place upgrade, so the exe is
  ; locked and File /r stops with "无法打开要写入的文件". Killing it would cut that live session;
  ; instead rename the running exe out of the way (allowed by Windows for a loaded image in the
  ; same folder) and write the new file at the normal path — the next MCP launch picks it up.
  ; If the rename is refused, taskkill once and retry; then plain Delete; only then stop with a
  ; clear message. The stale .old copy is removed after the payload (or by the next upgrade).
  IfFileExists "$INSTDIR\${MCP_EXE}" 0 mcp_ready
    Delete "$INSTDIR\${MCP_EXE}.old"
    Rename "$INSTDIR\${MCP_EXE}" "$INSTDIR\${MCP_EXE}.old"
    IfFileExists "$INSTDIR\${MCP_EXE}" 0 mcp_ready
    nsExec::Exec `"$SYSDIR\taskkill.exe" /F /IM ${MCP_EXE}`
    Pop $0
    Sleep 400
    Rename "$INSTDIR\${MCP_EXE}" "$INSTDIR\${MCP_EXE}.old"
    IfFileExists "$INSTDIR\${MCP_EXE}" 0 mcp_ready
    Delete "$INSTDIR\${MCP_EXE}"
    IfFileExists "$INSTDIR\${MCP_EXE}" mcp_stuck mcp_ready
  mcp_stuck:
    IfSilent mcp_stuck_silent
    MessageBox MB_ICONSTOP|MB_OK "无法更新 ${MCP_EXE}：它正被 AI 工具（WorkBuddy、Cursor 等）占用。$\r$\n请完全退出这些 AI 工具后重新运行安装程序。"
  mcp_stuck_silent:
    Abort
  mcp_ready:
  SetOutPath "$INSTDIR"
  SetOverwrite on
  File /r "${PAYLOAD_DIR}\*.*"
  Delete "$INSTDIR\${MCP_EXE}.old"

  ; Start Menu
  CreateDirectory "$SMPROGRAMS\${APP_NAME}"
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "${APP_ARGS}" "$INSTDIR\${APP_EXE}" 0
  CreateShortcut "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk" "$INSTDIR\Uninstall.exe"

  WriteUninstaller "$INSTDIR\Uninstall.exe"

  ; Per-user uninstall entry (Settings > Apps)
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "DisplayName" "${APP_NAME}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "DisplayVersion" "${APP_VER}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "Publisher" "${APP_PUBLISHER}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "DisplayIcon" "$INSTDIR\${APP_EXE}"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "UninstallString" "$\"$INSTDIR\Uninstall.exe$\""
  WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "QuietUninstallString" "$\"$INSTDIR\Uninstall.exe$\" /S"
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "NoModify" 1
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "NoRepair" 1

  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  WriteRegDWORD HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}" "EstimatedSize" $0

  WriteRegStr HKCU "Software\${APP_ID}" "InstallDir" "$INSTDIR"

  ; Default-browser registration (same layout as Edge/Chrome): Capabilities + RegisteredApplications
  ; + a ProgID for http/https/.htm/.html. Windows 10/11 does not allow silent default changes, so
  ; the user confirms once in Settings > Default apps (设置 → 默认应用 → RMB Browser).
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\${APP_ID}" "" "${APP_NAME}"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\${APP_ID}\Capabilities" "ApplicationName" "${APP_NAME}"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\${APP_ID}\Capabilities" "ApplicationDescription" "内置 Chromium 内核的轻量桌面浏览器"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\${APP_ID}\Capabilities" "ApplicationIcon" "$INSTDIR\${APP_EXE},0"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\${APP_ID}\Capabilities\FileAssociations" ".htm" "RMBHtml"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\${APP_ID}\Capabilities\FileAssociations" ".html" "RMBHtml"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\${APP_ID}\Capabilities\UrlAssociations" "http" "RMBHtml"
  WriteRegStr HKCU "Software\Clients\StartMenuInternet\${APP_ID}\Capabilities\UrlAssociations" "https" "RMBHtml"
  WriteRegStr HKCU "Software\RegisteredApplications" "${APP_NAME}" "Software\Clients\StartMenuInternet\${APP_ID}\Capabilities"

  WriteRegStr HKCU "Software\Classes\RMBHtml" "" "${APP_NAME} HTML Document"
  WriteRegStr HKCU "Software\Classes\RMBHtml" "FriendlyTypeName" "${APP_NAME} HTML Document"
  WriteRegStr HKCU "Software\Classes\RMBHtml\DefaultIcon" "" "$INSTDIR\${APP_EXE},0"
  WriteRegStr HKCU "Software\Classes\RMBHtml\shell\open\command" "" "$\"$INSTDIR\${APP_EXE}$\" --single-argument $\"%1$\""

  ; One-click connector registration (0.7.21): merge rmb-browser into
  ; %USERPROFILE%\.workbuddy\mcp.json (skipped cleanly when WorkBuddy is not installed).
  ; Best effort: a bad mcp.json or missing folder never fails the installation; the
  ; finish page tells the user how to re-run rmb-shell.exe --write-mcp-config manually.
  nsExec::ExecToLog `"$INSTDIR\${APP_EXE}" --write-mcp-config`
  Pop $0
SectionEnd

Section "桌面快捷方式" SEC_DESKTOP
  CreateShortcut "$DESKTOP\${APP_NAME}.lnk" "$INSTDIR\${APP_EXE}" "${APP_ARGS}" "$INSTDIR\${APP_EXE}" 0
SectionEnd

Section "Uninstall"
  Delete "$DESKTOP\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\${APP_NAME}.lnk"
  Delete "$SMPROGRAMS\${APP_NAME}\卸载 ${APP_NAME}.lnk"
  RMDir "$SMPROGRAMS\${APP_NAME}"

  ; Remove program files but keep nothing in the user profile.
  ; RMDir /r also removes rust-mcp-browser.exe, ocr/ and the CEF runtime.
  RMDir /r "$INSTDIR"

  DeleteRegKey HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}"
  DeleteRegKey HKCU "Software\${APP_ID}"
  DeleteRegKey HKCU "Software\Clients\StartMenuInternet\${APP_ID}"
  DeleteRegValue HKCU "Software\RegisteredApplications" "${APP_NAME}"
  DeleteRegKey HKCU "Software\Classes\RMBHtml"
SectionEnd
