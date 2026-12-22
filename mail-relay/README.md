# rmb-mail — 账号备份的邮件中继（OEC 自建，stdlib-only）

RMB 浏览器 0.4.0 的「账号备份」用它做两件事：给邮箱发 6 位验证码、把备份 CSV 作为附件发到已验证邮箱。
纯 Python 标准库（`http.server` + `sqlite3` + `smtplib` + `email`），无第三方依赖。

## 接口

| 方法 | 路径 | 请求 | 成功响应 |
|---|---|---|---|
| GET | `/health` | — | `{ok, service:"rmb-mail", version, mode:"smtp"\|"outbox", smtp_configured}` |
| POST | `/api/verify/send` | `{email}` | `{ok, mode, ttl_min:10, interval_sec:60, dev_code?}`（仅 outbox 模式带 `dev_code`） |
| POST | `/api/verify/check` | `{email, code}` | `{ok, token, email, expires_in_days:30}` |
| POST | `/api/backup/send` | `{email, token, filename, content_b64, count}` | `{ok, id, mode, delivered, count, eml_b64?}`（仅 outbox 模式带 `eml_b64`） |

业务错误统一 `{ok:false, code, error}`（`error` 为中文，可直接显示在客户端状态行）：`bad_email`、`rate_limited`（同邮箱 60 秒 1 条）、`too_many_today`（每天 12 条）、`bad_code`（最多试 6 次）、`code_expired`、`token_invalid`、`token_expired`、`too_large`（附件 > 2 MB）。

## 两种模式

- **`outbox`（占位模式，默认）**：没有配置发件邮箱（`RMB_MAIL_SMTP_HOST/USER/PASS` 为空）时不真实发信——完整 RFC 822 邮件（`.eml`）写到 `<数据目录>/outbox/`，并在响应里回传 `dev_code` / `eml_b64`。RMB 浏览器于是把验证码显示在窗口状态行、把整封邮件保存成下载文件夹里的 `.eml`，全流程可离线验证。**当前 OEC 部署就是这种模式。**
- **`smtp`（真实发信）**：在 `/etc/rmb-mail.env` 填好发件邮箱后 `systemctl restart rmb-mail` 自动切换，客户端不用改：
  ```ini
  RMB_MAIL_SMTP_HOST=smtp.qq.com
  RMB_MAIL_SMTP_PORT=465
  RMB_MAIL_SMTP_USER=your@qq.com
  RMB_MAIL_SMTP_PASS=授权码          # QQ/163 邮箱在网页端「设置 → 账户」开启 SMTP 后生成
  RMB_MAIL_FROM=your@qq.com
  ```
  端口 465 走 `SMTP_SSL`，587/25 走 `SMTP + STARTTLS`。OEC 到 `smtp.qq.com` / `smtp.163.com` / `smtp.exmail.qq.com` 的 465/587，以及 `api.resend.com` / `api.brevo.com` / `api.sendgrid.com` 的 443 均可达（`smtp.gmail.com` 与 25 端口不通）。

## 数据与安全

- 数据目录默认 `/var/lib/rmb-mail/`：`rmb-mail.db`（sqlite：`codes` 验证码 HMAC 哈希与过期时间、`tokens` 使用记录、`events` 只记 `code_sent / verify_ok / backup_sent` 的邮箱/时间/结果）、`secret`（HMAC 密钥，0600 自动生成）、`outbox/*.eml`。**不保存密码，也不保存邮件正文/附件**。
- `token = v1.<base64url(email)>.<过期 unix 秒>.<hmac_sha256(secret, "v1.<email_b64>.<exp>") 十六进制>`，有效期 30 天；`backup/send` 会同时校验邮箱与 token 匹配及未过期。
- 验证码 6 位数字，只存 `HMAC(secret, email|code)`，10 分钟有效，同邮箱 60 秒限 1 条。

## 部署（OEC，`ssh oec`）

```sh
mkdir -p /opt/rmb-mail /var/lib/rmb-mail /etc/rmb-mail
scp mail-relay/server.py oec:/opt/rmb-mail/server.py
scp mail-relay/rmb-mail.env.example oec:/etc/rmb-mail.env     # chmod 600，按需填 SMTP
scp mail-relay/rmb-mail.service oec:/etc/systemd/system/rmb-mail.service
ssh oec 'systemctl daemon-reload && systemctl enable --now rmb-mail && systemctl status --no-pager rmb-mail | head -5'
curl -s http://10.126.126.2:8096/health
```

服务监听 `0.0.0.0:8096`，`http://10.126.126.2:8096`；同步 `server.py` 后 `systemctl restart rmb-mail` 即可。清理测试数据：`systemctl stop rmb-mail && rm -rf /var/lib/rmb-mail/rmb-mail.db* /var/lib/rmb-mail/outbox/* && systemctl start rmb-mail`（`secret` 可保留，删掉会重新生成、已发出的 token 全部失效）。

## 与 RMB 浏览器的约定

- 客户端默认地址 `http://10.126.126.2:8096`，可用环境变量 `RMB_MAIL_API` 覆盖；`shell/src/backup.rs` 的 `post_json` 调用上面的接口。
- outbox 模式下客户端行为：验证码直接显示；`发送到我的邮箱` 成功后把 `eml_b64` 解码写成下载文件夹 `<附件同名>.eml` 并提示「占位模式未真实投递：整封邮件已存到下载文件夹（xxx.eml）」。
- smtp 模式下客户端行为：提示「验证码已发到 <email>」/「✓ 已发送到 <email>（N 条账号，附件 <文件名>）」。
