# RMB 浏览器 · 下载引导页

`index.html` 是下载引导页（引导下载 + 自动升级说明），单文件、无外部依赖。页面运行时读取同源上一级的 `update.json`：
- `version` → 右上角版本号
- `url` → 下载按钮的直链
- `size` → 按钮上的安装包大小

## 当前部署（占位地址）

- 页面：OEC `/opt/portal/rmb/index.html` → `http://10.126.126.2/rmb/`
- 清单：`/opt/portal/update.json`，安装包：`/opt/portal/RMB-Browser-Setup-<版本>.exe`（同目录，`url` 取根路径）
- 客户端占位常量：`shell/src/main.rs` 的 `DOWNLOAD_GUIDE_URL`（清单 `page` 非空时以清单为准，`RMB_DOWNLOAD_PAGE` 可覆盖）

公网域名 / ICP 定下来后要换的地方只有三处：

1. `shell/src/main.rs` 的 `DOWNLOAD_GUIDE_URL`（下载页地址）
2. `shell/src/main.rs` 的 `UPDATE_MANIFEST_URLS`（把公网 `update.json` 放第一位）
3. `update.json` 的 `url` / `page` 改为公网地址（安装包传到哪里，就在哪里生成这份清单）

页面本身用的是相对路径 `../update.json`，换域名不用改 HTML。

## 发布

```bash
scp -O site/index.html oec:/tmp/rmb-index.html
ssh oec 'mkdir -p /opt/portal/rmb && install -m 644 /tmp/rmb-index.html /opt/portal/rmb/index.html && rm -f /tmp/rmb-index.html'
```

自检：`curl -s http://10.126.126.2/rmb/ | head`，或浏览器打开看按钮文案是否带上了版本、大小。
