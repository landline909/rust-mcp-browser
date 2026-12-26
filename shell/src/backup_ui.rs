//! Account-backup window (0.4.0): "收藏夹网址的账号密码 → 邮箱 / 一键导出到本地".
//!
//! UI layer for [`crate::backup`]. One window with three cards:
//!   ① 邮箱验证 — send a 6-digit code through the RMB Mail relay, verify it, remember the
//!      address + token in `<profile>/backup-account.json` (30 days);
//!   ② 导出 — "发送到我的邮箱" (same CSV as email attachment) and "一键导出到本地"
//!      (write that exact file into the download folder without overwriting older backups);
//!   ③ 会员方案 — placeholder pricing ¥1 / 年 · ¥9.9 / 终身. Picking a plan only records
//!      `license.json`; nothing is charged and nothing is ever locked ("付不付费都不影响使用").
//!
//! Network calls for the relay run on worker threads and post a `RmbBackup*DoneTask` back to
//! the UI thread, mirroring the startup update check.

use super::*;
use crate::{dbg_ui, rmb_log};
use cef::*;
use std::cell::{Cell, RefCell};

struct BackupUi {
    window: Option<Window>,
    email: Textfield,
    code: Textfield,
    send_code_button: LabelButton,
    verify_button: LabelButton,
    email_status: LabelButton,
    summary: LabelButton,
    list: Panel,
    email_button: LabelButton,
    local_button: LabelButton,
    action_status: LabelButton,
    plan_year_button: LabelButton,
    plan_life_button: LabelButton,
    plan_status: LabelButton,
}

thread_local! {
    static BACKUP_UI: RefCell<Option<BackupUi>> = const { RefCell::new(None) };
    /// One relay request at a time: double-clicking must not send two codes / two mails.
    static BACKUP_BUSY: Cell<bool> = const { Cell::new(false) };
}

fn backup_try_begin() -> bool {
    BACKUP_BUSY.with(|b| {
        if b.get() {
            false
        } else {
            b.set(true);
            true
        }
    })
}

fn backup_finish() {
    BACKUP_BUSY.with(|b| b.set(false));
}

// ------------------------------------------------------------------ helpers

wrap_button_delegate! {
    struct RmbBackupTextLabel {
        w: i32,
        h: i32,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: self.w, height: self.h }
        }
    }
    impl ButtonDelegate {}
}

fn backup_label(text: &str, w: i32, h: i32, color: u32, left: bool) -> Option<LabelButton> {
    let mut d = RmbBackupTextLabel::new(w, h);
    let b = label_button_create(Some(&mut d), Some(&CefString::from(text)))?;
    if left {
        b.set_horizontal_alignment(HorizontalAlignment::LEFT);
    }
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        b.set_text_color(state, color);
    }
    Some(b)
}

fn set_backup_email_status(text: &str) {
    dbg_ui!("[rmb-backup-ui] email_status={text}");
    BACKUP_UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            ui.email_status.set_text(Some(&CefString::from(text)));
        }
    });
}

fn set_backup_action_status(text: &str) {
    rmb_log!("[rmb-backup-ui] action={text}");
    BACKUP_UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            ui.action_status.set_text(Some(&CefString::from(text)));
        }
    });
}

fn set_backup_plan_status(text: &str) {
    dbg_ui!("[rmb-backup-ui] plan_status={text}");
    BACKUP_UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            ui.plan_status.set_text(Some(&CefString::from(text)));
        }
    });
}

fn backup_profile_dir() -> Option<PathBuf> {
    UI.with(|ui| ui.borrow().as_ref().map(|h| h.profile_dir.clone()))
}

/// Snapshot the bookmark list + unlocked vault and join them.
fn backup_snapshot() -> Option<(PathBuf, backup::Collection)> {
    let dir = backup_profile_dir()?;
    let _ = ensure_vault_data();
    let bookmarks = UI.with(|ui| ui.borrow().as_ref().map(|h| h.bookmarks.clone()).unwrap_or_default());
    let entries = VAULT_DATA.with(|d| d.borrow().as_ref().map(|v| v.entries.clone()).unwrap_or_default());
    let col = backup::collect(&bookmarks, &entries);
    Some((dir, col))
}

fn backup_loaded_count() -> usize {
    VAULT_DATA.with(|d| d.borrow().as_ref().map(|v| v.entries.len()).unwrap_or(0))
}

// ------------------------------------------------------------------ preview

fn backup_refresh_preview() {
    let Some((_dir, col)) = backup_snapshot() else {
        return;
    };
    let summary_text = format!(
        "收藏夹 {} 条（网页 {}）· 密码库 {} 个账号 · 可备份 {} 条，来自 {} 个收藏夹",
        col.bookmarks_total, col.bookmarks_web, col.vault_total, col.rows.len(), col.folders
    );
    BACKUP_UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return;
        };
        set_label_text(&ui.summary, &summary_text);
        clear_children(&ui.list);
        if col.rows.is_empty() {
            if let Some(btn) = backup_label(
                "还没有可备份的账号：先在密码库保存登录，再给这个网站加书签（Ctrl+D）。",
                700,
                24,
                ui_theme::colors().text_inactive,
                true,
            ) {
                let mut v = View::from(&btn);
                ui.list.add_child_view(Some(&mut v));
            }
            return;
        }
        for r in &col.rows {
            let folder = if r.folder.trim().is_empty() {
                "收藏栏".to_string()
            } else {
                format!("📁 {}", r.folder)
            };
            let user = if r.username.trim().is_empty() {
                "（无账号）".to_string()
            } else {
                truncate_label(&r.username, 22)
            };
            let label = format!(
                "{}  ·  {}  ·  {}  ·  ••••••",
                truncate_label(&folder, 34),
                truncate_label(&r.title, 24),
                user
            );
            if let Some(btn) = backup_label(&label, 720, 24, ui_theme::colors().text_active, true) {
                let mut v = View::from(&btn);
                ui.list.add_child_view(Some(&mut v));
            }
        }
    });
    dbg_ui!(
        "[rmb-backup-ui] preview rows={} bookmarks={} folders={} vault={}",
        col.rows.len(),
        col.bookmarks_total,
        col.folders,
        backup_loaded_count()
    );
}

fn backup_restore_state() {
    let Some(dir) = backup_profile_dir() else {
        return;
    };
    let lic = backup::load_license(&dir);
    set_backup_plan_status(&lic.status_line());
    let now = backup::now_unix();
    match backup::load_verified(&dir) {
        Some(v) if backup::verified_valid(&v, now) => {
            BACKUP_UI.with(|cell| {
                if let Some(ui) = cell.borrow().as_ref() {
                    ui.email.set_text(Some(&CefString::from(v.email.as_str())));
                }
            });
            set_backup_email_status(&format!(
                "✓ 已验证：{}（{} 天内有效）",
                v.email,
                backup::VERIFY_VALID_DAYS
            ));
        }
        Some(_) => {
            // Local hint expired (30 days). Drop the stale record and ask for a fresh code;
            // the relay is still the final authority on token validity.
            backup::clear_verified(&dir);
            set_backup_email_status("验证已过期：请重新点「发送验证码」并验证邮箱");
        }
        None => {
            set_backup_email_status("未验证：填邮箱 → 点「发送验证码」→ 填 6 位验证码 → 点「验证邮箱」");
        }
    }
}

// ------------------------------------------------------------------ relay calls

fn backup_api_json(r: Result<serde_json::Value, backup::ApiError>) -> String {
    match r {
        Ok(v) => v.to_string(),
        Err(e) => serde_json::json!({
            "ok": false,
            "code": e.code,
            "error": e.message,
            "status": e.status,
        })
        .to_string(),
    }
}

fn backup_parse_result(raw: &str) -> serde_json::Value {
    serde_json::from_str::<serde_json::Value>(raw)
        .unwrap_or_else(|_| serde_json::json!({"ok": false, "code": "internal", "error": "内部错误"}))
}

fn backup_send_code() {
    let Some(email_raw) = BACKUP_UI.with(|c| {
        c.borrow()
            .as_ref()
            .map(|ui| CefString::from(&ui.email.text()).to_string())
    }) else {
        return;
    };
    let email = backup::normalize_email(&email_raw);
    if !backup::is_valid_email(&email) {
        set_backup_email_status("请填正确的邮箱地址，例如 name@qq.com");
        return;
    }
    if !backup_try_begin() {
        return;
    }
    set_backup_email_status("正在发送验证码…");
    let email_t = email.clone();
    std::thread::spawn(move || {
        let base = backup::api_base();
        let payload = serde_json::json!({"email": email_t});
        let res = backup::post_json(&base, "/api/verify/send", &payload);
        let result = backup_api_json(res);
        let ok = backup_parse_result(&result)["ok"].as_bool().unwrap_or(false);
        rmb_log!("[rmb-backup] send-code email={} ok={ok}", backup::mask_email(&email_t));
        let mut task = RmbBackupCodeDoneTask::new(email_t, result);
        post_task(ThreadId::UI, Some(&mut task));
    });
}

wrap_task! {
    struct RmbBackupCodeDoneTask {
        email: String,
        result: String,
    }
    impl Task {
        fn execute(&self) {
            backup_finish();
            let v = backup_parse_result(&self.result);
            if v["ok"].as_bool() == Some(true) {
                let mode = v["mode"].as_str().unwrap_or("outbox");
                let ttl = v["ttl_min"].as_i64().unwrap_or(10);
                if mode == "outbox" {
                    let code = v["dev_code"].as_str().unwrap_or("------");
                    set_backup_email_status(&format!(
                        "内测模式：邮件未真发 · 验证码 {code}（{ttl} 分钟内有效）"
                    ));
                } else {
                    set_backup_email_status(&format!(
                        "验证码已发到 {}（{ttl} 分钟内有效，60 秒内只能发一次）",
                        self.email
                    ));
                }
            } else {
                let msg = v["error"].as_str().unwrap_or("发送验证码失败，请稍后再试");
                set_backup_email_status(msg);
            }
        }
    }
}

fn backup_verify_code() {
    let Some((email_raw, code_raw)) = BACKUP_UI.with(|c| {
        c.borrow().as_ref().map(|ui| {
            (
                CefString::from(&ui.email.text()).to_string(),
                CefString::from(&ui.code.text()).to_string(),
            )
        })
    }) else {
        return;
    };
    let email = backup::normalize_email(&email_raw);
    let code = code_raw.trim().to_string();
    if !backup::is_valid_email(&email) {
        set_backup_email_status("请填正确的邮箱地址，例如 name@qq.com");
        return;
    }
    if code.is_empty() {
        set_backup_email_status("请填邮箱收到的 6 位数字验证码");
        return;
    }
    if !backup_try_begin() {
        return;
    }
    set_backup_email_status("正在验证…");
    let email_t = email.clone();
    std::thread::spawn(move || {
        let base = backup::api_base();
        let payload = serde_json::json!({"email": email_t, "code": code});
        let res = backup::post_json(&base, "/api/verify/check", &payload);
        let result = backup_api_json(res);
        let ok = backup_parse_result(&result)["ok"].as_bool().unwrap_or(false);
        rmb_log!("[rmb-backup] verify email={} ok={ok}", backup::mask_email(&email_t));
        let mut task = RmbBackupVerifyDoneTask::new(email_t, result);
        post_task(ThreadId::UI, Some(&mut task));
    });
}

wrap_task! {
    struct RmbBackupVerifyDoneTask {
        email: String,
        result: String,
    }
    impl Task {
        fn execute(&self) {
            backup_finish();
            let v = backup_parse_result(&self.result);
            if v["ok"].as_bool() == Some(true) {
                let token = v["token"].as_str().unwrap_or("").to_string();
                let days = v["expires_in_days"].as_i64().unwrap_or(backup::VERIFY_VALID_DAYS);
                let saved = (|| {
                    let dir = backup_profile_dir()?;
                    let rec = backup::Verified {
                        email: self.email.clone(),
                        token,
                        verified_at: backup::now_unix(),
                    };
                    if backup::save_verified(&dir, &rec) { Some(()) } else { None }
                })();
                BACKUP_UI.with(|cell| {
                    if let Some(ui) = cell.borrow().as_ref() {
                        ui.code.set_text(Some(&CefString::from("")));
                    }
                });
                if saved.is_some() {
                    set_backup_email_status(&format!("✓ 已验证：{}（{days} 天内有效）", self.email));
                    set_backup_action_status("邮箱已验证，可以发送备份了");
                } else {
                    set_backup_email_status("已验证，但保存验证状态失败");
                }
            } else {
                let msg = v["error"].as_str().unwrap_or("验证失败，请稍后再试");
                set_backup_email_status(msg);
            }
        }
    }
}

fn backup_stem(filename: &str) -> String {
    filename.strip_suffix(".csv").unwrap_or(filename).to_string()
}

fn backup_send_to_email() {
    let Some(email_raw) = BACKUP_UI.with(|c| {
        c.borrow()
            .as_ref()
            .map(|ui| CefString::from(&ui.email.text()).to_string())
    }) else {
        return;
    };
    let email = backup::normalize_email(&email_raw);
    if !backup::is_valid_email(&email) {
        set_backup_action_status("请先在「① 邮箱验证」填好邮箱");
        return;
    }
    let Some(dir) = backup_profile_dir() else {
        return;
    };
    let Some(v) = backup::load_verified(&dir) else {
        set_backup_action_status("请先验证邮箱：点「发送验证码」，填 6 位验证码，再点「验证邮箱」");
        return;
    };
    if v.email != email {
        set_backup_action_status("这个邮箱还没验证：先点「发送验证码」");
        return;
    }
    if !backup::verified_valid(&v, backup::now_unix()) {
        backup::clear_verified(&dir);
        set_backup_email_status("验证已过期：请重新点「发送验证码」并验证邮箱");
        set_backup_action_status("验证已过期，请重新验证邮箱");
        return;
    }
    let Some((_, col)) = backup_snapshot() else {
        return;
    };
    if col.rows.is_empty() {
        set_backup_action_status("没有可备份的账号：收藏夹里没有匹配到已保存的登录");
        return;
    }
    if !backup_try_begin() {
        return;
    }
    let rows_n = col.rows.len();
    let csv = backup::build_csv(&col.rows);
    let filename = backup::filename_now();
    let b64 = backup::b64_encode(csv.as_bytes());
    set_backup_action_status("正在把备份发送到邮箱…");
    let email_t = email.clone();
    let token = v.token.clone();
    let filename_t = filename.clone();
    std::thread::spawn(move || {
        let base = backup::api_base();
        let payload = serde_json::json!({
            "email": email_t,
            "token": token,
            "filename": filename_t,
            "content_b64": b64,
            "count": rows_n,
        });
        let res = backup::post_json(&base, "/api/backup/send", &payload);
        let result = backup_api_json(res);
        let ok = backup_parse_result(&result)["ok"].as_bool().unwrap_or(false);
        rmb_log!("[rmb-backup] send-email email={} rows={rows_n} ok={ok}", backup::mask_email(&email_t));
        let mut task = RmbBackupEmailDoneTask::new(email_t, filename_t, csv, result);
        post_task(ThreadId::UI, Some(&mut task));
    });
}

wrap_task! {
    struct RmbBackupEmailDoneTask {
        email: String,
        filename: String,
        csv: String,
        result: String,
    }
    impl Task {
        fn execute(&self) {
            backup_finish();
            let v = backup_parse_result(&self.result);
            let dir = downloads_dir();
            let written_name = |path: &std::path::Path, fallback: &str| {
                path.file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| fallback.to_string())
            };
            if v["ok"].as_bool() == Some(true) {
                let count = v["count"].as_i64().unwrap_or(0);
                if v["delivered"].as_bool() == Some(true) {
                    set_backup_action_status(&format!(
                        "✓ 已发送到 {}（{} 条账号）",
                        self.email, count
                    ));
                    return;
                }
                // Placeholder transport (no SMTP configured): keep the whole message locally.
                let eml_name = format!("{}.eml", backup_stem(&self.filename));
                match v["eml_b64"]
                    .as_str()
                    .and_then(backup::b64_decode)
                    .ok_or_else(|| "邮件内容缺失".to_string())
                    .and_then(|bytes| backup::write_unique(&dir, &eml_name, &bytes))
                {
                    Ok(path) => {
                        let actual = written_name(&path, &eml_name);
                        dbg_ui!("[rmb-backup-ui] outbox eml saved {}", path.display());
                        set_backup_action_status(&format!(
                            "内测模式：邮件未真发，已存到下载文件夹（{actual}）"
                        ));
                    }
                    Err(e) => {
                        set_backup_action_status(&format!("内测模式：邮件未真发，本地保存也失败：{e}"));
                    }
                }
                return;
            }
            let code = v["code"].as_str().unwrap_or("");
            if code == "token_invalid" || code == "token_expired" {
                if let Some(d) = backup_profile_dir() {
                    backup::clear_verified(&d);
                }
                set_backup_email_status("验证已失效，请重新验证邮箱");
            }
            let msg = v["error"].as_str().unwrap_or("发送失败，请稍后再试");
            // Never lose the export: keep a local copy even when the mail hop failed.
            match backup::write_unique(&dir, &self.filename, self.csv.as_bytes()) {
                Ok(path) => {
                    let actual = written_name(&path, &self.filename);
                    dbg_ui!("[rmb-backup-ui] fallback csv saved {}", path.display());
                    set_backup_action_status(&format!(
                        "发送失败：{msg}；CSV 已另存到下载文件夹（{actual}）"
                    ));
                }
                Err(_) => set_backup_action_status(&format!("发送失败：{msg}")),
            }
        }
    }
}

fn backup_export_local() {
    let Some((_dir, col)) = backup_snapshot() else {
        return;
    };
    if col.rows.is_empty() {
        set_backup_action_status("没有可导出的账号：收藏夹里没有匹配到已保存的登录");
        return;
    }
    let csv = backup::build_csv(&col.rows);
    let filename = backup::filename_now();
    let dir = downloads_dir();
    match backup::write_unique(&dir, &filename, csv.as_bytes()) {
        Ok(path) => {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| filename.clone());
            rmb_log!("[rmb-backup] local-export rows={} path={}", col.rows.len(), path.display());
            set_backup_action_status(&format!(
                "✓ 已导出 {} 条到下载文件夹：{name}",
                col.rows.len()
            ));
        }
        Err(e) => set_backup_action_status(&format!("导出失败：{e}")),
    }
}

fn backup_pick_plan(plan: &str) {
    let Some(dir) = backup_profile_dir() else {
        return;
    };
    match backup::activate_placeholder(&dir, plan, backup::now_unix()) {
        Some(lic) => {
            rmb_log!("[rmb-backup] plan={} price={} placeholder={}", plan, lic.price.as_deref().unwrap_or(""), lic.placeholder);
            set_backup_plan_status(&lic.status_line());
        }
        None => set_backup_plan_status("保存方案失败"),
    }
}

// ------------------------------------------------------------------ buttons / fields

wrap_button_delegate! {
    struct RmbBackupSendCodeButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 116, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            backup_send_code();
        }
    }
}

wrap_button_delegate! {
    struct RmbBackupVerifyButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 104, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            backup_verify_code();
        }
    }
}

wrap_button_delegate! {
    struct RmbBackupEmailButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 172, height: 34 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            backup_send_to_email();
        }
    }
}

wrap_button_delegate! {
    struct RmbBackupLocalButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 172, height: 34 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            backup_export_local();
        }
    }
}

wrap_button_delegate! {
    struct RmbBackupPlanYearButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 110, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            backup_pick_plan(backup::PLAN_YEAR);
        }
    }
}

wrap_button_delegate! {
    struct RmbBackupPlanLifeButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 180, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            backup_pick_plan(backup::PLAN_LIFETIME);
        }
    }
}

wrap_button_delegate! {
    struct RmbVaultBackupButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 88, height: 30 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            open_backup_window();
        }
    }
}

wrap_button_delegate! {
    struct RmbBmBackupButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 112, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            open_backup_window();
        }
    }
}

/// Button added to the vault header (`Backup`). Returns the label button for layout.
pub(crate) fn make_vault_backup_button() -> Option<LabelButton> {
    let mut d = RmbVaultBackupButton::new();
    let b = label_button_create(Some(&mut d), Some(&CefString::from("Backup")))?;
    b.set_tooltip_text(Some(&CefString::from(
        "Backup saved logins of bookmarked sites to your email or a local CSV (pricing placeholder: no payment needed)",
    )));
    Some(b)
}

/// Button added to the bookmark manager header (`✉ 备份账号`).
pub(crate) fn make_bm_backup_button() -> Option<LabelButton> {
    let mut d = RmbBmBackupButton::new();
    let b = label_button_create(Some(&mut d), Some(&CefString::from("备份账号")))?;
    b.set_tooltip_text(Some(&CefString::from(
        "把收藏夹网址的账号密码备份到邮箱，或一键导出 CSV 到本地",
    )));
    Some(b)
}

wrap_textfield_delegate! {
    struct RmbBackupEmailFieldDelegate {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 380, height: 30 }
        }
    }
    impl TextfieldDelegate {
        fn on_key_event(
            &self,
            _textfield: Option<&mut Textfield>,
            event: Option<&KeyEvent>,
        ) -> i32 {
            if let Some(ev) = event {
                let down = ev.type_ == KeyEventType::KEYDOWN || ev.type_ == KeyEventType::RAWKEYDOWN;
                if down && ev.windows_key_code == 13 {
                    backup_send_code();
                    return 1;
                }
            }
            0
        }
    }
}

wrap_textfield_delegate! {
    struct RmbBackupCodeFieldDelegate {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 200, height: 30 }
        }
    }
    impl TextfieldDelegate {
        fn on_key_event(
            &self,
            _textfield: Option<&mut Textfield>,
            event: Option<&KeyEvent>,
        ) -> i32 {
            if let Some(ev) = event {
                let down = ev.type_ == KeyEventType::KEYDOWN || ev.type_ == KeyEventType::RAWKEYDOWN;
                if down && ev.windows_key_code == 13 {
                    backup_verify_code();
                    return 1;
                }
            }
            0
        }
    }
}

// ------------------------------------------------------------------ geometry log (UI tests)

wrap_task! {
    struct RmbBackupHitLogTask {}
    impl Task {
        fn execute(&self) {
            log_backup_hits();
        }
    }
}

fn schedule_backup_hit_log() {
    let mut task = RmbBackupHitLogTask::new();
    match task_runner_get_for_thread(ThreadId::UI) {
        Some(runner) => {
            runner.post_delayed_task(Some(&mut task), 350);
        }
        None => {
            post_task(ThreadId::UI, Some(&mut task));
        }
    }
}

fn log_backup_hits() {
    if !debug_ui() {
        return;
    }
    BACKUP_UI.with(|cell| {
        let borrow = cell.borrow();
        let Some(ui) = borrow.as_ref() else {
            return;
        };
        let fmt = |r: Rect| format!("({},{},{}x{})", r.x, r.y, r.width, r.height);
        dbg_ui!(
            "[rmb-bhit] email={} code={} sendcode={} verify={} emailbtn={} localbtn={} year={} life={} list={}",
            fmt(ui.email.bounds()),
            fmt(ui.code.bounds()),
            fmt(ui.send_code_button.bounds()),
            fmt(ui.verify_button.bounds()),
            fmt(ui.email_button.bounds()),
            fmt(ui.local_button.bounds()),
            fmt(ui.plan_year_button.bounds()),
            fmt(ui.plan_life_button.bounds()),
            fmt(ui.list.bounds())
        );
        dbg_ui!("[rmb-bhit] rows={}", ui.list.child_view_count());
    });
}

// ------------------------------------------------------------------ window

fn backup_hbox(spacing: i32) -> (Panel, BoxLayout) {
    let p = panel_create(None).expect("backup hbox");
    let l = p
        .set_to_box_layout(Some(&BoxLayoutSettings {
            horizontal: 1,
            between_child_spacing: spacing,
            inside_border_horizontal_spacing: 0,
            inside_border_vertical_spacing: 0,
            cross_axis_alignment: AxisAlignment::CENTER,
            default_flex: 0,
            ..Default::default()
        }))
        .expect("backup hbox layout");
    (p, l)
}

fn backup_card() -> (Panel, BoxLayout) {
    let p = panel_create(None).expect("backup card");
    p.set_background_color(ui_theme::colors().card_bg);
    let l = p
        .set_to_box_layout(Some(&BoxLayoutSettings {
            horizontal: 0,
            between_child_spacing: 5,
            inside_border_horizontal_spacing: 10,
            inside_border_vertical_spacing: 8,
            cross_axis_alignment: AxisAlignment::STRETCH,
            default_flex: 0,
            ..Default::default()
        }))
        .expect("backup card layout");
    (p, l)
}

fn backup_add<T>(parent: &Panel, layout: &BoxLayout, child: &T, flex: i32)
where
    for<'a> View: From<&'a T>,
{
    let mut v = View::from(child);
    parent.add_child_view(Some(&mut v));
    if flex > 0 {
        layout.set_flex_for_view(Some(&mut v), flex);
    }
}

pub(crate) fn open_backup_window() {
    let existing = BACKUP_UI.with(|c| c.borrow().as_ref().and_then(|u| u.window.clone()));
    if let Some(win) = existing {
        if win.is_closed() == 0 {
            win.show();
            win.activate();
            backup_refresh_preview();
            backup_restore_state();
            return;
        }
    }
    if !ensure_vault_data() {
        return;
    }

    let title = backup_label(
        "账号备份 · 收藏夹网址的账号密码 → 邮箱 / 本地",
        730,
        26,
        ui_theme::colors().text_active,
        true,
    )
    .expect("backup title");
    let summary = backup_label("", 730, 22, ui_theme::colors().text_inactive, true).expect("backup summary");

    let list = panel_create(None).expect("backup list");
    list.set_background_color(ui_theme::colors().surface_alt);
    list.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        between_child_spacing: 1,
        inside_border_horizontal_spacing: 6,
        inside_border_vertical_spacing: 4,
        cross_axis_alignment: AxisAlignment::STRETCH,
        default_flex: 0,
        ..Default::default()
    }))
    .expect("backup list layout");
    let mut scroll_delegate = RmbScrollHostDelegate::new();
    let scroll = scroll_view_create(Some(&mut scroll_delegate)).expect("backup scroll");
    {
        let mut lv = View::from(&list);
        scroll.set_content_view(Some(&mut lv));
    }

    // ---- card ① email verification
    let (card1, card1_layout) = backup_card();
    let cap1 = backup_label(
        "① 邮箱验证（验证后 30 天内有效）",
        710,
        22,
        ui_theme::colors().text_active,
        true,
    )
    .expect("cap1");
    backup_add(&card1, &card1_layout, &cap1, 0);

    let email = textfield_create(Some(&mut RmbBackupEmailFieldDelegate::new())).expect("backup email");
    email.set_placeholder_text(Some(&CefString::from("你的邮箱，例如 name@qq.com")));
    let send_code_button = label_button_create(
        Some(&mut RmbBackupSendCodeButton::new()),
        Some(&CefString::from("发送验证码")),
    )
    .expect("backup send code");
    send_code_button.set_tooltip_text(Some(&CefString::from(
        "向这个邮箱发送 6 位验证码（60 秒内只能发一次）",
    )));
    let (row1, row1_layout) = backup_hbox(8);
    let l1 = backup_label("邮箱", 56, 30, ui_theme::colors().text_active, true).expect("l1");
    backup_add(&row1, &row1_layout, &l1, 0);
    backup_add(&row1, &row1_layout, &email, 1);
    backup_add(&row1, &row1_layout, &send_code_button, 0);
    backup_add(&card1, &card1_layout, &row1, 0);

    let code = textfield_create(Some(&mut RmbBackupCodeFieldDelegate::new())).expect("backup code");
    code.set_placeholder_text(Some(&CefString::from("6 位数字验证码")));
    let verify_button = label_button_create(
        Some(&mut RmbBackupVerifyButton::new()),
        Some(&CefString::from("验证邮箱")),
    )
    .expect("backup verify");
    verify_button.set_tooltip_text(Some(&CefString::from("验证这个邮箱")));
    let hint = backup_label("10 分钟内有效；收不到请检查垃圾邮件", 280, 30, ui_theme::colors().text_inactive, true)
        .expect("hint");
    let (row2, row2_layout) = backup_hbox(8);
    let l2 = backup_label("验证码", 56, 30, ui_theme::colors().text_active, true).expect("l2");
    backup_add(&row2, &row2_layout, &l2, 0);
    backup_add(&row2, &row2_layout, &code, 0);
    backup_add(&row2, &row2_layout, &verify_button, 0);
    backup_add(&row2, &row2_layout, &hint, 1);
    backup_add(&card1, &card1_layout, &row2, 0);

    let email_status = backup_label("", 710, 22, ui_theme::colors().text_inactive, true).expect("email status");
    backup_add(&card1, &card1_layout, &email_status, 0);

    // ---- card ② export
    let (card2, card2_layout) = backup_card();
    let cap2 = backup_label(
        "② 导出备份（邮箱附件和本地导出是同一份 CSV）",
        710,
        22,
        ui_theme::colors().text_active,
        true,
    )
    .expect("cap2");
    backup_add(&card2, &card2_layout, &cap2, 0);
    let email_button = label_button_create(
        Some(&mut RmbBackupEmailButton::new()),
        Some(&CefString::from("发送到我的邮箱")),
    )
    .expect("backup email button");
    email_button.set_tooltip_text(Some(&CefString::from(
        "把 CSV 发到已验证的邮箱（需先完成 ①）",
    )));
    let local_button = label_button_create(
        Some(&mut RmbBackupLocalButton::new()),
        Some(&CefString::from("一键导出到本地")),
    )
    .expect("backup local button");
    local_button.set_tooltip_text(Some(&CefString::from(
        "存到下载文件夹，不覆盖旧文件",
    )));
    let (row3, row3_layout) = backup_hbox(10);
    let l3 = backup_label("导出", 56, 34, ui_theme::colors().text_active, true).expect("l3");
    backup_add(&row3, &row3_layout, &l3, 0);
    backup_add(&row3, &row3_layout, &email_button, 0);
    backup_add(&row3, &row3_layout, &local_button, 0);
    backup_add(&card2, &card2_layout, &row3, 0);
    let action_status = backup_label("", 710, 24, ui_theme::colors().text_inactive, true).expect("action status");
    backup_add(&card2, &card2_layout, &action_status, 0);

    // ---- card ③ placeholder pricing
    let (card3, card3_layout) = backup_card();
    let cap3 = backup_label(
        "③ 会员方案（一次性付费，不自动续费；内测期间免费，全部功能可用）",
        710,
        22,
        ui_theme::colors().text_active,
        true,
    )
    .expect("cap3");
    backup_add(&card3, &card3_layout, &cap3, 0);
    let year_label = backup::plan(backup::PLAN_YEAR).expect("year plan").button_title();
    let life_label = backup::plan(backup::PLAN_LIFETIME).expect("life plan").button_title();
    let plan_year_button = label_button_create(
        Some(&mut RmbBackupPlanYearButton::new()),
        Some(&CefString::from(year_label.as_str())),
    )
    .expect("plan year");
    plan_year_button.set_tooltip_text(Some(&CefString::from(
        "年付 ¥1（一次性 365 天，不自动续费；内测占位：只记选择，不扣款）",
    )));
    let plan_life_button = label_button_create(
        Some(&mut RmbBackupPlanLifeButton::new()),
        Some(&CefString::from(life_label.as_str())),
    )
    .expect("plan life");
    plan_life_button.set_tooltip_text(Some(&CefString::from(
        "终身 ¥9.9（一次性买断，不自动续费；内测占位：只记选择，不扣款）",
    )));
    let (row4, row4_layout) = backup_hbox(10);
    let l4 = backup_label("方案", 56, 32, ui_theme::colors().text_active, true).expect("l4");
    backup_add(&row4, &row4_layout, &l4, 0);
    backup_add(&row4, &row4_layout, &plan_year_button, 0);
    backup_add(&row4, &row4_layout, &plan_life_button, 0);
    backup_add(&card3, &card3_layout, &row4, 0);
    let plan_status = backup_label("", 710, 22, ui_theme::colors().text_inactive, true).expect("plan status");
    backup_add(&card3, &card3_layout, &plan_status, 0);

    // ---- root
    let root = panel_create(None).expect("backup root");
    let root_layout = root
        .set_to_box_layout(Some(&BoxLayoutSettings {
            horizontal: 0,
            cross_axis_alignment: AxisAlignment::STRETCH,
            between_child_spacing: 8,
            inside_border_horizontal_spacing: 12,
            inside_border_vertical_spacing: 10,
            default_flex: 0,
            ..Default::default()
        }))
        .expect("backup root layout");
    backup_add(&root, &root_layout, &title, 0);
    backup_add(&root, &root_layout, &summary, 0);
    backup_add(&root, &root_layout, &scroll, 1);
    backup_add(&root, &root_layout, &card1, 0);
    backup_add(&root, &root_layout, &card2, 0);
    backup_add(&root, &root_layout, &card3, 0);

    BACKUP_UI.with(|cell| {
        *cell.borrow_mut() = Some(BackupUi {
            window: None,
            email: email.clone(),
            code: code.clone(),
            send_code_button: send_code_button.clone(),
            verify_button: verify_button.clone(),
            email_status: email_status.clone(),
            summary: summary.clone(),
            list: list.clone(),
            email_button: email_button.clone(),
            local_button: local_button.clone(),
            action_status: action_status.clone(),
            plan_year_button: plan_year_button.clone(),
            plan_life_button: plan_life_button.clone(),
            plan_status: plan_status.clone(),
        });
    });

    let mut delegate = RmbBackupWindowDelegate::new(RefCell::new(Some(root)));
    let win = window_create_top_level(Some(&mut delegate));
    if let Some(w) = win {
        BACKUP_UI.with(|cell| {
            if let Some(ui) = cell.borrow_mut().as_mut() {
                ui.window = Some(w);
            }
        });
        // restore state / preview / hit-log are run by on_window_created above.
        dbg_ui!("[rmb-backup-ui] window opened");
    }
}

wrap_window_delegate! {
    struct RmbBackupWindowDelegate {
        root: RefCell<Option<Panel>>,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 780, height: 720 }
        }
    }
    impl PanelDelegate {}
    impl WindowDelegate {
        fn on_window_created(&self, window: Option<&mut Window>) {
            let Some(window) = window else {
                return;
            };
            {
                let root = self.root.borrow();
                if let Some(root) = root.as_ref() {
                    let mut view = View::from(root);
                    window.add_child_view(Some(&mut view));
                }
            }
            crate::apply_window_icon(window);
            window.set_title(Some(&CefString::from("账号备份 · 邮箱 / 本地导出")));
            window.show();
            window.center_window(Some(&Size { width: 780, height: 720 }));
            BACKUP_UI.with(|cell| {
                if let Some(ui) = cell.borrow().as_ref() {
                    ui.email.request_focus();
                }
            });
            backup_restore_state();
            backup_refresh_preview();
            schedule_backup_hit_log();
            dbg_ui!("[rmb-backup-ui] window created");
        }
        fn on_window_destroyed(&self, _window: Option<&mut Window>) {
            BACKUP_UI.with(|cell| {
                cell.borrow_mut().take();
            });
            self.root.borrow_mut().take();
            dbg_ui!("[rmb-backup-ui] window destroyed");
        }
        fn can_resize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }
        fn can_maximize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }
        fn can_minimize(&self, _window: Option<&mut Window>) -> i32 {
            1
        }
        fn can_close(&self, _window: Option<&mut Window>) -> i32 {
            1
        }
    }
}
