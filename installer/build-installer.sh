#!/usr/bin/env bash
# Build the RMB Browser NSIS installer from a release build.
#
# Prerequisites:
#   - `cargo xwin build --release --target x86_64-pc-windows-msvc` output in $REL_DIR
#     (rmb-shell.exe + CEF runtime: libcef.dll, *.pak, locales, ...)
#   - `rust-mcp-browser.exe` (the MCP server built from the repo root) in $MCP_REL_DIR
#     (defaults to $REL_DIR)
#   - NSIS 3.x (makensis) on PATH (MSYS2: pacman -S mingw-w64-x86_64-nsis)
#
# Usage: bash installer/build-installer.sh
#   REL_DIR     (default D:/AI/workbuddy/tools/cef-probe/target/x86_64-pc-windows-msvc/release)
#   MCP_REL_DIR (default $REL_DIR; folder holding rust-mcp-browser.exe)
#   OUT_DIR     (default D:/AI/workbuddy/tools/rmb-setup)
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
REL_DIR="${REL_DIR:-D:/AI/workbuddy/tools/cef-probe/target/x86_64-pc-windows-msvc/release}"
MCP_REL_DIR="${MCP_REL_DIR:-$REL_DIR}"
OUT_DIR="${OUT_DIR:-D:/AI/workbuddy/tools/rmb-setup}"
PAYLOAD="${PAYLOAD_DIR:-D:/AI/workbuddy/tools/rmb-payload}"
VER="0.7.21"

rm -rf "$PAYLOAD"; mkdir -p "$PAYLOAD/locales" "$OUT_DIR"
for f in rmb-shell.exe libcef.dll chrome_elf.dll d3dcompiler_47.dll dxcompiler.dll \
         vk_swiftshader.dll vulkan-1.dll vk_swiftshader_icd.json \
         chrome_100_percent.pak chrome_200_percent.pak resources.pak icudtl.dat v8_context_snapshot.bin; do
  cp "$REL_DIR/$f" "$PAYLOAD/$f"
done
# MCP server (rust-mcp-browser.exe): must ship next to rmb-shell.exe so WorkBuddy's
# "rmb-browser" connector (and the installer's --write-mcp-config step) has a real exe to
# launch on a clean machine. Fail loudly instead of silently building a shell-only setup.
MCP_EXE="rust-mcp-browser.exe"
if [ ! -f "$MCP_REL_DIR/$MCP_EXE" ]; then
  echo "ERROR: $MCP_EXE not found in MCP_REL_DIR=$MCP_REL_DIR; build the MCP server (cargo build --release) or set MCP_REL_DIR" >&2
  exit 1
fi
cp "$MCP_REL_DIR/$MCP_EXE" "$PAYLOAD/$MCP_EXE"
for f in rmb-shell.exe "$MCP_EXE"; do
  size="$(wc -c < "$PAYLOAD/$f" | tr -d ' ')"
  if command -v sha256sum >/dev/null 2>&1; then
    hash="$(sha256sum "$PAYLOAD/$f" | awk '{print $1}')"
  else
    hash="$(shasum -a 256 "$PAYLOAD/$f" | awk '{print $1}')"
  fi
  echo "[payload] $f size=$size sha256=$hash"
done
# Only the locales the UI can use (en-US / zh-CN / zh-TW) — saves ~45 MB.
for f in en-US.pak zh-CN.pak zh-TW.pak; do cp "$REL_DIR/locales/$f" "$PAYLOAD/locales/$f"; done
# Third-party notices: CEF/Chromium binary redistribution requires their copyright notices,
# and Chromium's CREDITS.html carries all bundled component licenses (~5.6 MB).
cp "$REL_DIR/CREDITS.html" "$PAYLOAD/CREDITS.html"
cp "$HERE/../LICENSE" "$PAYLOAD/LICENSE"
cp "$HERE/../COMMERCIAL-LICENSE.md" "$PAYLOAD/COMMERCIAL-LICENSE.md"
cp "$HERE/../CLA.md" "$PAYLOAD/CLA.md"
cp "$HERE/../THIRD_PARTY_NOTICES.txt" "$PAYLOAD/THIRD_PARTY_NOTICES.txt"
# Offline OCR runtime (RapidOCR-json + PP-OCRv4 models, ~30 MB): extracted next to rmb-shell.exe
# as <install dir>\ocr\. The MCP server (browser_ocr) finds it there or at RMB_OCR_ENGINE.
cp -r "$HERE/../ocr" "$PAYLOAD/ocr"

export PATH="/d/AI/workbuddy/tools/msys64/mingw64/bin:$PATH"
cd "$HERE"
MSYS_NO_PATHCONV=1 makensis.exe -INPUTCHARSET UTF8 \
  "/DPAYLOAD_DIR=$(cygpath -w "$PAYLOAD")" \
  "/DOUT_FILE=$(cygpath -w "$OUT_DIR/RMB-Browser-Setup-$VER.exe")" \
  rmb-browser.nsi
ls -la "$OUT_DIR/RMB-Browser-Setup-$VER.exe"
