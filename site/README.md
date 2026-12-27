# RM浏览器 · 下载引导页

`index.html` 是下载引导页（引导下载 + 自动升级说明），单文件、无外部依赖。页面运行时读取同源上一级的 `update.json`：
- `version` → 右上角版本号
- `url` → 下载按钮的直链
- `size` → 按钮上的安装包大小

## 当前部署（0.7.26）

- 公网入口：`https://rmb.supay.tech/rmb/`（`index.html` 下载引导页）、`https://rmb.supay.tech/update.json`（清单）、`https://rmb.supay.tech/RMBrowser-Setup-<版本>.exe`（安装包）
- 主机：`root@118.25.58.17`（腾讯云轻量，仅密钥登录），文件在 `/var/www/rmb-download/`：
  - `update.json`（公网版，无 `file` 字段）
  - `RMBrowser-Setup-<版本>.exe`
  - `rmb/index.html`、`rmb/rmb-256.png`
  - `rmb/kf.html`、`rmb/kf-qr.png`（在线客服页与微信客服二维码，客服账号「汇享数科客服」）
- nginx：`/etc/nginx/conf.d/rmb-download-https.conf`（80 → 301 https；443 证书 `/etc/nginx/ca/supay.tech_bundle.pem`，`*.supay.tech` 通配）：
  - `/rmb/` alias `/var/www/rmb-download/rmb/`
  - `= /update.json` → `/var/www/rmb-download/update.json`
  - `= /kf` → 302 `/rmb/kf.html`
  - `= /api/v1/webhooks/wechat-kf` → 反代 `http://127.0.0.1:18900`（SSH 隧道到 `.6` 的客服 bot `easycent-kf`，127.0.0.1:8900）
  - `~ ^/RM(B-)?Browser-Setup-[0-9.]+\.exe$` → `/var/www/rmb-download/`（0.7.26 起兼容 `RMBrowser-Setup-*.exe` 与旧 `RMB-Browser-Setup-*.exe`）
- 已撤：旧 IP 入口 `http://118.25.58.17/rmb/`（`rmb-download.conf` 已删，返回 404）。只保留 `rmb.supay.tech`。
- OEC 镜像：`/opt/portal/`（`update.json`、安装包）、`/opt/portal/rmb/index.html`；与共享盘 `Z:/AI工具推荐/rmb浏览器/` 三处一致。
- 客户端常量：`shell/src/main.rs` 的 `DOWNLOAD_GUIDE_URL = https://rmb.supay.tech/rmb/`，`UPDATE_MANIFEST_URLS` 首选 `https://rmb.supay.tech/update.json`（GitHub raw / jsDelivr 备用）。

## 发布

```bash
scp site/index.html site/kf.html site/kf-qr.png root@118.25.58.17:/var/www/rmb-download/rmb/
scp update.json root@118.25.58.17:/var/www/rmb-download/update.json
scp RMBrowser-Setup-<版本>.exe root@118.25.58.17:/var/www/rmb-download/
```

自检：`curl -s https://rmb.supay.tech/update.json`、`curl -sI https://rmb.supay.tech/RMBrowser-Setup-<版本>.exe`、`curl -s https://rmb.supay.tech/rmb/ | head`。
