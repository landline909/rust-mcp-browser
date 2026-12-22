#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""RMB Mail relay — email verification codes and account-backup delivery for RMB Browser.

Stdlib only (http.server + sqlite3 + smtplib + email).  Endpoints (JSON, POST unless noted):

  GET  /health                -> {ok, service, version, mode, smtp_configured}
  POST /api/verify/send       {email}
       -> {ok, mode, ttl_min, interval_sec, dev_code?}   (dev_code only when mode=="outbox")
  POST /api/verify/check      {email, code}
       -> {ok, token, email, expires_in_days}
  POST /api/backup/send       {email, token, filename, content_b64, count}
       -> {ok, id, mode, delivered, count, eml_b64?}     (eml_b64 only when mode=="outbox")

Modes:
  smtp    — RMB_MAIL_SMTP_HOST / USER / PASS are configured: mail is really sent.
  outbox  — SMTP is not configured yet (placeholder): the full RFC 822 message is written to
            <data>/outbox/*.eml (mode 0600, pruned after RMB_MAIL_OUTBOX_RETENTION_DAYS, default
            7) and returned to the client as `eml_b64`; `dev_code` is echoed back for
            verification. Nothing leaves the box. Tokens minted in outbox mode are `v0.*` and
            are rejected by the relay once SMTP mode is enabled (`v1.*` only).

Abuse controls: per-email cooldown/daily cap, per-client-IP hourly cap
(RMB_MAIL_IP_HOURLY, default 30) and a global hourly cap (RMB_MAIL_GLOBAL_HOURLY, default 120).
Keep the port on a trusted network (the client speaks plain HTTP — see README security notes).
"""
import base64
from collections import deque
import hashlib
import hmac
import json
import os
import re
import secrets
import smtplib
import sqlite3
import ssl
import sys
import threading
import time
import traceback
from email.message import EmailMessage
from email.utils import formataddr, formatdate, make_msgid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

VERSION = "1.0.1"
SERVICE = "rmb-mail"


# ------------------------------------------------------------------ configuration
def load_env_file(path):
    try:
        with open(path, "r", encoding="utf-8") as f:
            for raw in f:
                line = raw.strip()
                if not line or line.startswith("#") or "=" not in line:
                    continue
                k, v = line.split("=", 1)
                k = k.strip()
                v = v.strip().strip('"').strip("'")
                if k and k not in os.environ:
                    os.environ[k] = v
    except OSError:
        pass


load_env_file(os.environ.get("RMB_MAIL_ENV", "/etc/rmb-mail.env"))

BIND = os.environ.get("RMB_MAIL_BIND", "0.0.0.0")
PORT = int(os.environ.get("RMB_MAIL_PORT", "8096") or "8096")
DATA = os.environ.get("RMB_MAIL_DATA", "/var/lib/rmb-mail")
OUTBOX = os.path.join(DATA, "outbox")
DB_PATH = os.path.join(DATA, "rmb-mail.db")
FROM_NAME = os.environ.get("RMB_MAIL_FROM_NAME", "RMB 浏览器")
SMTP_HOST = os.environ.get("RMB_MAIL_SMTP_HOST", "").strip()
SMTP_PORT = int(os.environ.get("RMB_MAIL_SMTP_PORT", "465") or "465")
SMTP_USER = os.environ.get("RMB_MAIL_SMTP_USER", "").strip()
SMTP_PASS = os.environ.get("RMB_MAIL_SMTP_PASS", "").strip()
FROM_ADDR = os.environ.get("RMB_MAIL_FROM", "").strip() or SMTP_USER
SMTP_MODE = bool(SMTP_HOST and SMTP_USER and SMTP_PASS and FROM_ADDR)

CODE_TTL = 600  # seconds a verification code stays valid
CODE_INTERVAL = 60  # seconds between two sends to the same address
CODE_MAX_ATTEMPTS = 6
MAX_SENDS_PER_DAY = 12
TOKEN_TTL = 30 * 86400  # verified email stays valid for 30 days
MAX_BACKUPS_PER_DAY = 20
MAX_BODY_BYTES = 8 * 1024 * 1024
MAX_ATTACH_BYTES = 2 * 1024 * 1024
OUTBOX_RETENTION_DAYS = max(0, int(os.environ.get("RMB_MAIL_OUTBOX_RETENTION_DAYS", "7") or "7"))
# Anti-abuse (mainly for when SMTP is switched on): per-client-IP and global hourly caps.
IP_HOURLY_LIMIT = max(0, int(os.environ.get("RMB_MAIL_IP_HOURLY", "30") or "0"))
GLOBAL_HOURLY_LIMIT = max(0, int(os.environ.get("RMB_MAIL_GLOBAL_HOURLY", "120") or "0"))

os.makedirs(DATA, mode=0o700, exist_ok=True)
os.makedirs(OUTBOX, mode=0o700, exist_ok=True)
for _d in (DATA, OUTBOX):
    try:
        os.chmod(_d, 0o700)
    except OSError:
        pass


def _read_secret():
    env = os.environ.get("RMB_MAIL_SECRET", "").strip()
    if env:
        return env.encode("utf-8")
    path = os.path.join(DATA, "secret")
    try:
        with open(path, "rb") as f:
            data = f.read().strip()
            if len(data) >= 16:
                return data
    except OSError:
        pass
    data = secrets.token_hex(32).encode("ascii")
    try:
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
        with os.fdopen(fd, "wb") as f:
            f.write(data)
        os.chmod(path, 0o600)
    except OSError:
        # Read-only data dir: keep running with an in-memory secret (tokens expire on restart)
        # instead of crash-looping under systemd.
        pass
    return data


SECRET = _read_secret()
_db_lock = threading.Lock()


def db():
    conn = sqlite3.connect(DB_PATH, timeout=10)
    conn.row_factory = sqlite3.Row
    return conn


def init_db():
    with _db_lock:
        conn = db()
        try:
            try:
                os.chmod(DB_PATH, 0o600)
            except OSError:
                pass
            conn.executescript(
                """
                CREATE TABLE IF NOT EXISTS codes (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    email TEXT NOT NULL,
                    code_hash TEXT NOT NULL,
                    created_at REAL NOT NULL,
                    expires_at REAL NOT NULL,
                    attempts INTEGER NOT NULL DEFAULT 0,
                    used INTEGER NOT NULL DEFAULT 0
                );
                CREATE INDEX IF NOT EXISTS idx_codes_email ON codes(email, id);
                CREATE TABLE IF NOT EXISTS events (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    kind TEXT NOT NULL,
                    email TEXT NOT NULL,
                    created_at REAL NOT NULL,
                    detail TEXT NOT NULL DEFAULT ''
                );
                CREATE INDEX IF NOT EXISTS idx_events_kind_email ON events(kind, email, created_at);
                """
            )
            conn.commit()
            # prune old rows (keep 60 days)
            cutoff = time.time() - 60 * 86400
            conn.execute("DELETE FROM codes WHERE created_at < ?", (cutoff,))
            conn.execute("DELETE FROM events WHERE created_at < ?", (cutoff,))
            conn.commit()
        finally:
            conn.close()


def prune_outbox(now=None):
    """Outbox messages carry the backup CSV (plaintext credentials): keep them only briefly."""
    if OUTBOX_RETENTION_DAYS <= 0:
        return
    cutoff = (now or time.time()) - OUTBOX_RETENTION_DAYS * 86400
    try:
        for name in os.listdir(OUTBOX):
            if not name.endswith(".eml"):
                continue
            path = os.path.join(OUTBOX, name)
            try:
                if os.path.getmtime(path) < cutoff:
                    os.remove(path)
            except OSError:
                pass
    except OSError:
        pass


def log(msg):
    sys.stdout.write("[%s] %s\n" % (time.strftime("%Y-%m-%d %H:%M:%S"), msg))
    sys.stdout.flush()


def mask_email(email):
    """Logs keep only a hint of the address (a***@domain), never the full mailbox."""
    local, _, domain = (email or "").partition("@")
    if not domain:
        return "***"
    return ("%s***@%s" % (local[:1], domain)) if local else ("***@%s" % domain)


_ip_log = {}
_ip_lock = threading.Lock()


def check_ip_quota(ip, now=None):
    """Raise ApiError(429) when this client IP or the whole relay exceeded the hourly send cap."""
    if IP_HOURLY_LIMIT <= 0 and GLOBAL_HOURLY_LIMIT <= 0:
        return
    now = now or time.time()
    since = now - 3600
    with _ip_lock:
        for k in list(_ip_log):
            q = _ip_log[k]
            while q and q[0] < since:
                q.popleft()
            if not q:
                del _ip_log[k]
        if IP_HOURLY_LIMIT > 0:
            q = _ip_log.setdefault(ip, deque())
            if len(q) >= IP_HOURLY_LIMIT:
                raise ApiError(429, "too_many_requests", "操作太频繁，请稍后再试")
        if GLOBAL_HOURLY_LIMIT > 0:
            total = sum(len(q) for q in _ip_log.values())
            if total >= GLOBAL_HOURLY_LIMIT:
                raise ApiError(429, "too_many_requests", "服务繁忙，请稍后再试")
        _ip_log.setdefault(ip, deque()).append(now)


def add_event(conn, kind, email, detail=""):
    conn.execute(
        "INSERT INTO events(kind, email, created_at, detail) VALUES(?,?,?,?)",
        (kind, email, time.time(), detail[:300]),
    )


def count_events(conn, kind, email, since):
    row = conn.execute(
        "SELECT COUNT(*) AS n FROM events WHERE kind=? AND email=? AND created_at>=?",
        (kind, email, since),
    ).fetchone()
    return int(row["n"] or 0)


def last_event_time(conn, kind, email):
    row = conn.execute(
        "SELECT MAX(created_at) AS t FROM events WHERE kind=? AND email=?", (kind, email)
    ).fetchone()
    return float(row["t"] or 0)


# ------------------------------------------------------------------ helpers
EMAIL_RE = re.compile(r"^[A-Za-z0-9.!#$%&'*+/=?^_`{|}~-]+@(?:[A-Za-z0-9](?:[A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z]{2,63}$")


def sget(body, key):
    """String field or '' — malformed JSON types must never reach .strip()/.replace() and 500."""
    val = body.get(key)
    return val if isinstance(val, str) else ""


def norm_email(raw):
    return sget({"email": raw}, "email").strip().lower()


def valid_email(email):
    return len(email) <= 254 and bool(EMAIL_RE.match(email))


def code_hash(email, code):
    return hmac.new(SECRET, ("code|%s|%s" % (email, code)).encode("utf-8"), hashlib.sha256).hexdigest()


def issue_token(email, now=None):
    """Outbox (placeholder) tokens are marked v0 and are rejected once SMTP is enabled: an
    unverified 'dev' token minted while dev_code was echoed must never work on the real relay."""
    exp = int((now or time.time()) + TOKEN_TTL)
    b64 = base64.urlsafe_b64encode(email.encode("utf-8")).decode("ascii").rstrip("=")
    sig = hmac.new(SECRET, ("verify|%s|%d" % (email, exp)).encode("utf-8"), hashlib.sha256).hexdigest()[:32]
    ver = "v1" if SMTP_MODE else "v0"
    return "%s.%s.%d.%s" % (ver, b64, exp, sig)


def check_token(email, token, now=None):
    """Returns (ok, code). Each mode only accepts its own token version: outbox mints v0
    (dev flow), SMTP mints v1 — so tokens minted in placeholder mode die when SMTP is enabled."""
    now = int(now or time.time())
    parts = (token or "").split(".")
    expected = "v1" if SMTP_MODE else "v0"
    if len(parts) != 4 or parts[0] != expected:
        return False, "token_invalid"
    try:
        b64 = parts[1] + "=" * (-len(parts[1]) % 4)
        temail = base64.urlsafe_b64decode(b64.encode("ascii")).decode("utf-8")
        exp = int(parts[2])
    except Exception:
        return False, "token_invalid"
    if temail != email:
        return False, "token_invalid"
    sig = hmac.new(SECRET, ("verify|%s|%d" % (email, exp)).encode("utf-8"), hashlib.sha256).hexdigest()[:32]
    if not hmac.compare_digest(sig, parts[3]):
        return False, "token_invalid"
    if exp < now:
        return False, "token_expired"
    return True, "ok"


def sanitize_filename(raw):
    name = (raw or "").replace("\\", "/").split("/")[-1].strip()
    bad = '<>:"/\\|?*'
    name = "".join("_" if (c in bad or ord(c) < 32) else c for c in name)
    if not name:
        name = "RMB账号密码备份.csv"
    low = name.lower()
    if not low.endswith(".csv"):
        name += ".csv"
    if len(name) > 120:
        stem, ext = name[:-4], name[-4:]
        name = stem[: 120 - len(ext)] + ext
    return name


# ------------------------------------------------------------------ mail
def build_message(to, subject, text, attachment=None):
    msg = EmailMessage()
    msg["Subject"] = subject
    msg["From"] = formataddr((FROM_NAME, FROM_ADDR or "rmb@rmb.local"))
    msg["To"] = to
    msg["Date"] = formatdate(localtime=True)
    msg["Message-ID"] = make_msgid(domain=(FROM_ADDR.split("@")[-1] if "@" in FROM_ADDR else "rmb.local"))
    msg.set_content(text, charset="utf-8")
    if attachment:
        name, data = attachment
        msg.add_attachment(data, maintype="text", subtype="csv", filename=name)
    return msg


def send_mail(to, subject, text, attachment=None):
    """Returns (mode, eml_bytes_or_None). Raises RuntimeError on SMTP failure."""
    msg = build_message(to, subject, text, attachment)
    if SMTP_MODE:
        ctx = ssl.create_default_context()
        try:
            if SMTP_PORT == 465:
                server = smtplib.SMTP_SSL(SMTP_HOST, SMTP_PORT, timeout=20, context=ctx)
            else:
                server = smtplib.SMTP(SMTP_HOST, SMTP_PORT, timeout=20)
                server.ehlo()
                if server.has_extn("starttls"):
                    server.starttls(context=ctx)
                    server.ehlo()
            try:
                server.login(SMTP_USER, SMTP_PASS)
                server.send_message(msg, from_addr=FROM_ADDR, to_addrs=[to])
            finally:
                try:
                    server.quit()
                except Exception:
                    pass
        except Exception as e:  # noqa: BLE001
            raise RuntimeError("%s: %s" % (type(e).__name__, e))
        return "smtp", None
    # outbox placeholder: persist the exact message that would be sent
    raw = msg.as_bytes()
    prune_outbox()
    name = "%d-%s.eml" % (int(time.time() * 1000), secrets.token_hex(3))
    path = os.path.join(OUTBOX, name)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "wb") as f:
        f.write(raw)
    return "outbox", raw


def verify_mail_text(code):
    return (
        "你好，\n\n"
        "你正在 RMB 浏览器中验证邮箱，验证码是：\n\n"
        "    %s\n\n"
        "验证码 10 分钟内有效。如果不是你本人操作，请忽略这封邮件。\n\n"
        "—— RMB 浏览器 · 账号备份\n" % code
    )


def backup_mail_text(count, filename):
    return (
        "你好，\n\n"
        "这是从 RMB 浏览器发送的账号密码备份：共 %d 条，来自收藏夹里已保存的网址账号。\n\n"
        "附件：%s\n"
        "（CSV，UTF-8 带 BOM，可用 Excel / WPS 直接打开）\n\n"
        "安全提示：附件包含明文账号与密码，请妥善保管本邮件；导入完成后建议删除这封邮件。\n\n"
        "—— RMB 浏览器 · 账号备份\n" % (count, filename)
    )


# ------------------------------------------------------------------ API
class ApiError(Exception):
    def __init__(self, status, code, error, **extra):
        super().__init__(error)
        self.status = status
        self.code = code
        self.error = error
        self.extra = extra


def api_verify_send(body):
    email = norm_email(body.get("email"))
    if not valid_email(email):
        raise ApiError(400, "bad_email", "邮箱格式不正确，请检查后重试")
    now = time.time()
    with _db_lock:
        conn = db()
        try:
            last = last_event_time(conn, "code_sent", email)
            if last and now - last < CODE_INTERVAL:
                wait = int(CODE_INTERVAL - (now - last)) + 1
                raise ApiError(429, "rate_limited", "发送太频繁，请 %d 秒后再试" % wait, retry_after=wait)
            if count_events(conn, "code_sent", email, now - 86400) >= MAX_SENDS_PER_DAY:
                raise ApiError(429, "too_many_today", "今天发送验证码的次数太多，请明天再试")
            code = "%06d" % secrets.randbelow(1000000)
            conn.execute("UPDATE codes SET used=1 WHERE email=? AND used=0", (email,))
            cur = conn.execute(
                "INSERT INTO codes(email, code_hash, created_at, expires_at, attempts, used) VALUES(?,?,?,?,0,0)",
                (email, code_hash(email, code), now, now + CODE_TTL),
            )
            code_id = cur.lastrowid
            # Reserve the rate-limit slot before the network call so concurrent requests cannot
            # both pass the checks; rolled back below when the mail could not be handed off.
            ev = conn.execute(
                "INSERT INTO events(kind, email, created_at, detail) VALUES(?,?,?,?)",
                ("code_sent", email, now, "pending mode=%s" % ("smtp" if SMTP_MODE else "outbox")),
            )
            event_id = ev.lastrowid
            conn.commit()
        finally:
            conn.close()
    subject = "【RMB 浏览器】邮箱验证码"
    try:
        mode, _ = send_mail(email, subject, verify_mail_text(code))
    except Exception as e:  # noqa: BLE001
        log("verify/send email=%s FAILED %s: %s" % (mask_email(email), type(e).__name__, e))
        with _db_lock:
            conn = db()
            try:
                conn.execute("DELETE FROM codes WHERE id=?", (code_id,))
                conn.execute("DELETE FROM events WHERE id=?", (event_id,))
                conn.commit()
            finally:
                conn.close()
        raise ApiError(502, "smtp_failed", "验证码邮件发送失败，请稍后再试")
    with _db_lock:
        conn = db()
        try:
            conn.execute("UPDATE events SET detail=? WHERE id=?", ("mode=%s" % mode, event_id))
            conn.commit()
        finally:
            conn.close()
    log("verify/send email=%s mode=%s" % (mask_email(email), mode))
    out = {"ok": True, "mode": mode, "ttl_min": CODE_TTL // 60, "interval_sec": CODE_INTERVAL}
    if mode == "outbox":
        # Placeholder transport: no real mailbox is configured, hand the code back so the
        # verification flow can still be exercised end to end.
        out["dev_code"] = code
    return out


def api_verify_check(body):
    email = norm_email(body.get("email"))
    code = sget(body, "code").strip()
    if not valid_email(email):
        raise ApiError(400, "bad_email", "邮箱格式不正确，请检查后重试")
    if not re.match(r"^\d{6}$", code):
        raise ApiError(400, "bad_code", "请输入邮件里的 6 位数字验证码")
    now = time.time()
    with _db_lock:
        conn = db()
        try:
            row = conn.execute(
                "SELECT * FROM codes WHERE email=? AND used=0 ORDER BY id DESC LIMIT 1", (email,)
            ).fetchone()
            if row is None or float(row["expires_at"]) < now:
                raise ApiError(400, "code_expired", "验证码已过期或不存在，请重新发送验证码")
            if int(row["attempts"]) >= CODE_MAX_ATTEMPTS:
                raise ApiError(429, "too_many_attempts", "验证码输错次数太多，请重新发送验证码")
            ok = hmac.compare_digest(row["code_hash"], code_hash(email, code))
            if not ok:
                attempts = int(row["attempts"]) + 1
                conn.execute("UPDATE codes SET attempts=? WHERE id=?", (attempts, row["id"]))
                conn.commit()
                left = CODE_MAX_ATTEMPTS - attempts
                if left <= 0:
                    raise ApiError(429, "too_many_attempts", "验证码输错次数太多，请重新发送验证码")
                raise ApiError(400, "bad_code", "验证码不对，请检查后重试（还可试 %d 次）" % left)
            conn.execute("UPDATE codes SET used=1 WHERE id=?", (row["id"],))
            add_event(conn, "verify_ok", email, "")
            conn.commit()
        finally:
            conn.close()
    token = issue_token(email, now)
    log("verify/check email=%s ok" % mask_email(email))
    return {"ok": True, "token": token, "email": email, "expires_in_days": TOKEN_TTL // 86400}


def api_backup_send(body):
    email = norm_email(body.get("email"))
    token = sget(body, "token").strip()
    if not valid_email(email):
        raise ApiError(400, "bad_email", "邮箱格式不正确，请检查后重试")
    ok, why = check_token(email, token)
    if not ok:
        if why == "token_expired":
            raise ApiError(401, "token_expired", "邮箱验证已过期，请重新验证邮箱")
        raise ApiError(401, "token_invalid", "邮箱尚未验证或验证信息无效，请先验证邮箱")
    filename = sanitize_filename(sget(body, "filename"))
    try:
        data = base64.b64decode(sget(body, "content_b64").encode("ascii"), validate=True)
    except Exception:
        raise ApiError(400, "bad_content", "备份文件内容无效")
    if not data or len(data) > MAX_ATTACH_BYTES:
        raise ApiError(400, "bad_content", "备份文件为空或超过 2MB 上限")
    try:
        count = int(body.get("count") or 0)
    except Exception:
        count = 0
    count = max(0, min(count, 100000))
    now = time.time()
    with _db_lock:
        conn = db()
        try:
            if count_events(conn, "backup_sent", email, now - 86400) >= MAX_BACKUPS_PER_DAY:
                raise ApiError(429, "too_many_today", "今天发送备份的次数太多，请明天再试")
            # Reserve the daily slot before the network call (concurrent requests cannot all pass).
            cur = conn.execute(
                "INSERT INTO events(kind, email, created_at, detail) VALUES(?,?,?,?)",
                ("backup_sent", email, now, "pending"),
            )
            event_id = cur.lastrowid
            conn.commit()
        finally:
            conn.close()
    subject = "【RMB 浏览器】账号密码备份 · %s" % time.strftime("%Y-%m-%d %H:%M")
    try:
        mode, eml = send_mail(email, subject, backup_mail_text(count, filename), attachment=(filename, data))
    except Exception as e:  # noqa: BLE001
        log("backup/send email=%s mode=smtp FAILED %s: %s" % (mask_email(email), type(e).__name__, e))
        with _db_lock:
            conn = db()
            try:
                conn.execute("DELETE FROM events WHERE id=?", (event_id,))
                conn.commit()
            finally:
                conn.close()
        raise ApiError(502, "smtp_failed", "邮件发送失败，请稍后再试")
    with _db_lock:
        conn = db()
        try:
            conn.execute(
                "UPDATE events SET detail=? WHERE id=?",
                ("mode=%s bytes=%d rows=%d file=%s" % (mode, len(data), count, filename), event_id),
            )
            conn.commit()
        finally:
            conn.close()
    log("backup/send email=%s mode=%s bytes=%d rows=%d" % (mask_email(email), mode, len(data), count))
    out = {"ok": True, "id": secrets.token_hex(6), "mode": mode, "delivered": mode == "smtp", "count": count}
    if eml is not None:
        out["eml_b64"] = base64.b64encode(eml).decode("ascii")
    return out


ROUTES = {
    "/api/verify/send": api_verify_send,
    "/api/verify/check": api_verify_check,
    "/api/backup/send": api_backup_send,
}


class Handler(BaseHTTPRequestHandler):
    server_version = "RmbMail/" + VERSION
    protocol_version = "HTTP/1.1"

    def _json(self, status, obj):
        raw = json.dumps(obj, ensure_ascii=False).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json; charset=utf-8")
        self.send_header("Content-Length", str(len(raw)))
        self.send_header("Cache-Control", "no-store")
        self.send_header("X-Content-Type-Options", "nosniff")
        self.end_headers()
        self.wfile.write(raw)

    def log_message(self, fmt, *args):  # noqa: A003
        pass

    def do_GET(self):  # noqa: N802
        path = self.path.split("?", 1)[0]
        if path == "/health":
            self._json(
                200,
                {
                    "ok": True,
                    "service": SERVICE,
                    "version": VERSION,
                    "mode": "smtp" if SMTP_MODE else "outbox",
                    "smtp_configured": SMTP_MODE,
                    "time": int(time.time()),
                },
            )
        elif path == "/":
            self._json(200, {"ok": True, "service": SERVICE, "version": VERSION, "endpoints": sorted(ROUTES)})
        else:
            self._json(404, {"ok": False, "code": "not_found", "error": "not found"})

    def do_POST(self):  # noqa: N802
        path = self.path.split("?", 1)[0]
        fn = ROUTES.get(path)
        if fn is None:
            self._json(404, {"ok": False, "code": "not_found", "error": "not found"})
            return
        try:
            length = int(self.headers.get("Content-Length") or "0")
        except ValueError:
            length = 0
        if length <= 0 or length > MAX_BODY_BYTES:
            self._json(413 if length > MAX_BODY_BYTES else 400, {"ok": False, "code": "bad_request", "error": "请求内容为空或过大"})
            return
        raw = self.rfile.read(length)
        try:
            body = json.loads(raw.decode("utf-8"))
            if not isinstance(body, dict):
                raise ValueError("not an object")
        except Exception:
            self._json(400, {"ok": False, "code": "bad_json", "error": "请求格式错误"})
            return
        try:
            if path in ("/api/verify/send", "/api/backup/send"):
                check_ip_quota(self.client_address[0])
            result = fn(body)
            self._json(200, result)
        except ApiError as e:
            payload = {"ok": False, "code": e.code, "error": e.error}
            payload.update(e.extra)
            self._json(e.status, payload)
        except Exception:  # noqa: BLE001
            log("ERROR %s\n%s" % (path, traceback.format_exc()))
            self._json(500, {"ok": False, "code": "server_error", "error": "服务暂时不可用，请稍后再试"})


def main():
    init_db()
    prune_outbox()
    srv = ThreadingHTTPServer((BIND, PORT), Handler)
    srv.daemon_threads = True
    log("rmb-mail %s listening on %s:%d mode=%s data=%s" % (VERSION, BIND, PORT, "smtp" if SMTP_MODE else "outbox", DATA))
    if not SMTP_MODE:
        log("NOTE outbox placeholder mode: no mail leaves this host; keep port %d on a trusted network" % PORT)
    try:
        srv.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
