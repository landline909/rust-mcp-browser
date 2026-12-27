# rmb-mail — 账号备份的邮件中继（OEC 自建，Python 标准库）

RM浏览器（0.7.26 起）的「账号备份」用它做两件事：给邮箱发 6 位验证码、把**本机加密后的**备份容器（`.rmbenc`）作为附件转发到已验证邮箱。
纯 Python 标准库（`http.server` + `sqlite3` + `smtplib` + `email`），无第三方依赖。当前线上版本 **1.1.0**。

> **1.1.0 隐私承诺（服务端零留存）**：`/api/backup/send` 只接受 `RMBENC1` 密文容器（客户端用用户备份密码 AES-256-GCM + PBKDF2-HMAC-SHA256 在本机加密，服务器没有密码、解不开），校验、转发完毕后不在磁盘留下任何邮件/附件/明文；占位（outbox）模式改为只把邮件构建在内存里，不再写 `outbox/*.eml`，启动时还会清掉旧版本遗留的 `outbox/` 目录。

## 接口

| 方法 | 路径 | 请求 | 成功响应 |
|---|---|---|---|
| GET | `/health` | — | `{ok, service:"rmb-mail", version, mode:"smtp"\|"outbox", smtp_configured, backup_encrypted_only:true, backup_retention:"none", time}` |
| POST | `/api/verify/send` | `{email}` | `{ok, mode, ttl_min:10, interval_sec:60, dev_code?}`（仅 outbox 模式带 `dev_code`） |
| POST | `/api/verify/check` | `{email, code}` | `{ok, token, email, expires_in_days:30}` |
| POST | `/api/backup/send` | `{email, token, filename, content_b64, count}`（`content_b64` **必须是** `RMBENC1` 加密容器） | `{ok, id, mode, delivered, count, encrypted:true, retained:false, eml_b64?}`（仅 outbox 模式带 `eml_b64`，同样只在内存里） |

业务错误统一 `{ok:false, code, error}`（`error` 为中文，可直接显示在客户端状态行）：

| HTTP | code | 含义 |
|---|---|---|
| 400 | `bad_email` | 邮箱格式不正确（与客户端 `backup::is_valid_email` 同一规则：ASCII 本地部、域名标签、字母 TLD 2–63 位） |
| 400 | `bad_json` / `bad_request` | 请求体不是 JSON 对象 / 为空或超过 8 MB |
| 400 | `bad_code` | 验证码不对（**最多 6 次**，每次剩余次数递减） |
| 400 | `code_expired` | 验证码过期（10 分钟）或不存在 |
| 400 | `bad_content` | `content_b64` 不是合法 base64、为空或解码后超过 **2 MB** |
| 400 | `encrypted_required` | `content_b64` 解码后不是 `RMBENC1\0` 开头的加密容器（或不足 60 字节）；服务器拒收明文账号密码 |
| 401 | `token_invalid` | 邮箱尚未验证 / token 无效 / token 版本与当前模式不符 |
| 401 | `token_expired` | 验证已超过 30 天 |
| 429 | `rate_limited` | 同邮箱 60 秒内只能发 1 条（带 `retry_after` 秒数） |
| 429 | `too_many_today` | 同邮箱滚动 24 小时内验证码 > 12 条，或备份邮件 > 20 封 |
| 429 | `too_many_attempts` | 同一条验证码输错达 6 次，需重新发送 |
| 429 | `too_many_requests` | 来源 IP 或全站超过每小时配额（见下） |
| 502 | `smtp_failed` | 上游 SMTP 发信失败；**不扣额度**（占位记录回滚），可稍后重试 |
| 500 | `server_error` | 未预期异常（只记服务端日志，不回传堆栈） |

请求里的 `email/token/code/filename/content_b64` 非字符串一律按空值处理（400），不会触发 500。

## 两种模式

- **`outbox`（占位模式，默认）**：没有配置发件邮箱（`RMB_MAIL_SMTP_HOST/USER/PASS/FROM` 任一为空）时不真实发信：
  - 完整 RFC 822 邮件只在**内存里**构建后原样放进响应（`eml_b64`），**不写磁盘**；`outbox/` 目录不再使用，旧版本遗留的 `outbox/*.eml` 在服务启动时被 `purge_legacy_outbox()` 删除（`RMB_MAIL_OUTBOX_RETENTION_DAYS` 已废弃）。
  - 响应里回传 `dev_code` / `eml_b64`；RM浏览器把验证码显示在窗口状态行、把整封邮件保存成下载文件夹里的 `.eml`（`eml_b64` 是唯一一份副本，服务端不留）。
  - **安全边界**：outbox 模式下任何能访问 8096 的人都能为任意邮箱拿到 `dev_code` 并铸出 token——所以 8096 只能开在可信网络（EasyTier `10.126.126.0/24`）或回环，禁止暴露公网。
  - **token 模式隔离**：outbox 签发的 token 以 `v0.` 开头，只在本模式被接受；配置 SMTP 重启后服务只认 `v1.`，所有 `v0.` token 立即失效，无需手动清库。
- **`smtp`（真实发信）**：在 `/etc/rmb-mail.env` 填好发件邮箱后 `systemctl restart rmb-mail` 自动切换，客户端不用改：
  ```ini
  RMB_MAIL_SMTP_HOST=smtp.qq.com
  RMB_MAIL_SMTP_PORT=465
  RMB_MAIL_SMTP_USER=your@qq.com
  RMB_MAIL_SMTP_PASS=授权码          # QQ/163 邮箱在网页端「设置 → 账户」开启 SMTP 后生成
  RMB_MAIL_FROM=your@qq.com
  ```
  端口 465 走 `SMTP_SSL`，587/25 走 `SMTP + STARTTLS`，超时 20 秒。smtp 模式下不再回传 `dev_code` / `eml_b64`，邮件不落盘。
  OEC 实测可达：`smtp.qq.com` / `smtp.163.com` / `smtp.exmail.qq.com` 的 465/587，以及 `api.resend.com` / `api.brevo.com` / `api.sendgrid.com` 的 443；`smtp.gmail.com` 与 25 端口不通。
  **企业微信邮箱（自有域名，如 rmbuddy.com）**：先在管理后台验证域名并配好 MX（`mxbiz1.qq.com` 优先级 5、`mxbiz2.qq.com` 优先级 10；建议同时加 SPF `v=spf1 include:spf.exmail.qq.com ~all`），再在邮箱网页版「设置 → 客户端设置」开启 SMTP 并生成**客户端专用密码**（不要用登录密码）；填 `RMB_MAIL_SMTP_HOST=smtp.exmail.qq.com`、`RMB_MAIL_SMTP_PORT=465`、`USER`/`FROM` 为 `账号@rmbuddy.com`。域名尚无 MX 时无法收发，配好前别切 smtp 模式。
  切真实发信前请先读文末「安全与合规前置条件」。

## 反滥用与限流

| 维度 | 规则 | 配置 |
|---|---|---|
| 验证码-同邮箱 | 60 秒 1 条；滚动 24 小时 12 条；同邮箱新码使旧码失效 | 常量 `CODE_INTERVAL` / `MAX_SENDS_PER_DAY` |
| 验证码-校验 | 6 位数字、10 分钟有效、最多试 6 次 | `CODE_TTL` / `CODE_MAX_ATTEMPTS` |
| 备份邮件-同邮箱 | 滚动 24 小时 20 封；**发信前先在同一事务里占位**，失败回滚，不计额度、不占额度 | `MAX_BACKUPS_PER_DAY` |
| 来源 IP | 每小时最多 30 次 `verify/send` + `backup/send`（内存滑窗，按 TCP 对端地址） | `RMB_MAIL_IP_HOURLY`（`0` 关闭） |
| 全站 | 每小时最多 120 次（同上） | `RMB_MAIL_GLOBAL_HOURLY`（`0` 关闭） |

发送验证码失败（SMTP 502）时验证码行与 `code_sent` 占位一起回滚——不会白扣 60 秒冷却和每日 12 次额度。

## 数据与安全

- 数据目录 `/var/lib/rmb-mail/`（**0700**，属主 `rmb-mail:rmb-mail`）：
  - `rmb-mail.db`（**0600**，sqlite）：只有 `codes`（验证码的 HMAC-SHA256 哈希、过期时间、尝试次数、是否已用）与 `events`（只记 `code_sent / verify_ok / backup_sent` 的邮箱、时间、结果摘要；**不存密码、不存验证码明文、不存邮件正文/附件**）两张表；启动时裁剪 60 天以前的 `codes` / `events`。
  - `secret`（**0600**，`RMB_MAIL_SECRET` 可覆盖）：HMAC 密钥，首次启动自动生成 64 位十六进制；数据目录只读时退回内存密钥（重启后旧 token 失效，服务不崩）。
  - 不再有任何存放邮件/附件的文件：备份附件只为 `RMBENC1` 密文，且只在内存里流转、转发后即丢弃；旧版 `outbox/*.eml` 会在启动时清除（`events.detail` 里历史 `file=` 记录也被抹掉）。
- token：`v1.<base64url(email)去填充>.<过期 unix 秒>.<hmac_sha256(secret, "verify|<email>|<exp>")[:32]>`；outbox 模式前缀为 `v0`，只在本模式有效。签名用 `hmac.compare_digest` 常量时间比较。30 天有效、无状态、不可单条吊销（轮换 `secret` 全部失效，用户重新验证即可）。
- 验证码：6 位数字，只存 `HMAC(secret, "code|<email>|<code>")`；主题只写「【RM浏览器】邮箱验证码」，**验证码只在正文里**（避免锁屏/通知栏泄露）。
- 日志：`journald`，地址一律脱敏为 `a***@domain`；SMTP 失败只记录异常类型与摘要，不记录 PASS/正文/附件；不向客户端回传 SMTP 原始错误；备份事件 detail 只记 `mode=… bytes=… rows=… enc=1`（无文件名、无内容）。
- 响应头带 `Cache-Control: no-store`、`X-Content-Type-Options: nosniff`。

## 部署（OEC，`ssh oec`，Armbian / Python 3.12）

```sh
# 1) 专用系统用户 + 数据目录（0700）
id rmb-mail >/dev/null 2>&1 || useradd --system --no-create-home --home-dir /var/lib/rmb-mail --shell /usr/sbin/nologin rmb-mail
mkdir -p /var/lib/rmb-mail /opt/rmb-mail /etc/rmb-mail
chown -R rmb-mail:rmb-mail /var/lib/rmb-mail && chmod 700 /var/lib/rmb-mail   # 1.1.0 起不再需要 outbox 目录（旧目录启动时自动删除）

# 2) 文件
install -m 755 mail-relay/server.py /opt/rmb-mail/server.py
install -m 644 mail-relay/rmb-mail.service /etc/systemd/system/rmb-mail.service
install -m 600 mail-relay/rmb-mail.env.example /etc/rmb-mail.env   # 首次部署；已有环境不要覆盖

# 3) systemd（单元自带 NoNewPrivileges / ProtectSystem=strict / PrivateTmp / 空 CapabilityBoundingSet / MemoryMax=128M）
systemctl daemon-reload && systemctl enable --now rmb-mail

# 4) 只允许回环与 EasyTier 网段访问 8096（占位模式尤其重要）；持久化为 oneshot 单元，开机在 rmb-mail 之前执行
mkdir -p /etc/systemd/system
cat > /etc/systemd/system/rmb-mail-firewall.service <<'EOF'
[Unit]
Description=Restrict rmb-mail port 8096 to loopback and the EasyTier network
After=network-online.target
Before=rmb-mail.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=/bin/sh -c 'iptables -C INPUT -i lo -p tcp --dport 8096 -j ACCEPT 2>/dev/null || iptables -I INPUT 1 -i lo -p tcp --dport 8096 -j ACCEPT; iptables -C INPUT -p tcp --dport 8096 ! -s 10.126.126.0/24 -j DROP 2>/dev/null || iptables -I INPUT 2 -p tcp --dport 8096 ! -s 10.126.126.0/24 -j DROP'
ExecStop=/bin/sh -c 'iptables -D INPUT -p tcp --dport 8096 ! -s 10.126.126.0/24 -j DROP 2>/dev/null || true; iptables -D INPUT -i lo -p tcp --dport 8096 -j ACCEPT 2>/dev/null || true'

[Install]
WantedBy=multi-user.target
EOF
systemctl daemon-reload && systemctl enable --now rmb-mail-firewall

# 5) 验收
curl -s http://127.0.0.1:8096/health
systemctl is-active rmb-mail rmb-mail-firewall
iptables -S INPUT | grep 8096
```

同步新版 `server.py`：`install -m 755 server.py /opt/rmb-mail/server.py && systemctl restart rmb-mail`，再 `curl /health` 核对 `version`。
**依赖**：客户端默认 `http://10.126.126.2:8096`，这是 OEC 的 EasyTier 虚拟地址（`tun0`）；换机/重装 OEC 必须重新加入 EasyTier 网络，否则客户端全部连不上（客户端会自动把 CSV 兜底导出到下载文件夹，不丢数据）。

清理测试数据 / 重置：`systemctl stop rmb-mail && rm -rf /var/lib/rmb-mail/rmb-mail.db* /var/lib/rmb-mail/secret && systemctl start rmb-mail`（`secret` 删掉会重新生成，已发出的 token 全部失效）。

**回滚**：当前没有上一版 `server.py` 时，回滚 = `systemctl disable --now rmb-mail rmb-mail-firewall`；客户端会报网络错并自动把加密备份（`.rmbenc`）落到下载文件夹，不丢数据。之后可从 git 历史取回旧版 `server.py` 再 `restart`。`server.py` / `rmb-mail.service` / `update.json` / 已填好的 `/etc/rmb-mail.env` 应备份到 `/opt/rmb-backup/`（0700，不要在 80 端口的 web 根目录里留 `.bak`）。

## 与 RM浏览器的约定

- 客户端默认地址 `http://10.126.126.2:8096`，可用环境变量 `RMB_MAIL_API` 覆盖；`shell/src/backup.rs` 的 `post_json` 调用上面的接口。
- 客户端（0.7.26 起）发送前先用备份密码把 CSV 加密成 `RMBENC1` 容器（`enc:"rmb-aes-256-gcm-v1"`，文件名 `…rmbenc`），服务器拒绝明文；发送失败时客户端把密文容器兜底存到下载文件夹（不再落明文 CSV），并支持「从加密备份恢复」选择 `.rmbenc` 解密导入。
- outbox 模式下客户端：验证码直接显示；`发送到我的邮箱` 成功后把 `eml_b64` 解码写成下载文件夹 `<附件同名>.eml` 并提示「内测模式：邮件未真发，加密备份邮件已存到下载文件夹（…）」。
- smtp 模式下客户端：提示「验证码已发到 `<email>`」/「✓ 已加密发送到 `<email>`（N 条账号）」。
- 客户端本地校验 `is_valid_email`、`VERIFY_VALID_DAYS=30` 与这里保持同一口径（改动任一侧请同时改另一侧与单测）。

## 安全与合规前置条件（切真实 SMTP / 开放真实收费前必须完成）

1. **HTTPS**：当前客户端只支持 `http://`（`backup.rs::http_post` 显式拒绝 https），邮箱 token 在 EasyTier 之外是明文传输（备份附件本身已是 `RMBENC1` 密文，服务器与链路上都拿不到明文密码）。现在靠「只允许 `10.126.126.0/24` 访问 8096」把暴露面限制在私有组网内；**对外开放前必须**在 nginx 终止 TLS、客户端改用 https（并固定/校验证书），否则不得开启真实发信或收费。
2. **发件域名与额度**：配置专用发件邮箱/授权码（最低额度）、SPF/DKIM/DMARC、退信与投诉处理；观察 `RMB_MAIL_GLOBAL_HOURLY` 是否合适。
3. **隐私与协议**：上线前公示《RM浏览器隐私政策》《RM浏览器会员服务协议》（仓库 `docs/legal/`），明确收集项（邮箱、验证码哈希、事件记录、IP 短期限流）、第三方（发件邮箱服务商、收件邮箱服务商、支付渠道）、留存期与删除入口。
4. **删除与导出接口**：目前没有面向用户的「删除我的邮箱记录」API，需在收费前补（或通过客服人工处理并写明流程）；`events` 只在启动时裁剪，长期不重启会超 60 天，建议每日 timer 或在写入时限频清理。
5. **监控与告警**：外部每 5 分钟探测 `/health`，`journalctl -u rmb-mail -p err` 告警；`Restart=always` 已配 `StartLimitBurst=5`。
6. **支付**：见 `docs/legal/会员服务协议.md` 与 `docs/compliance/审查报告-0.4.1.md`——真实收费还需要服务端签名凭证/订单体系，不能只靠本地 `license.json`。
