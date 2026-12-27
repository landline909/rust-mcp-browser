//! Account-backup window: "收藏夹网址的账号密码 → 加密转发邮箱 / 本地导出 / 加密恢复".
//!
//! UI layer for [`crate::backup`]. One window with a grouped preview list plus three cards:
//!   ① 邮箱验证 — send a 6-digit code through the RMBrowser Mail relay, verify it, remember the
//!      address + token in `<profile>/backup-account.json` (30 days);
//!   ② 导出 — with the user's backup password the CSV is sealed locally (AES-256-GCM) and
//!      "发送到我的邮箱" uploads only that ciphertext to the relay (encrypted forwarding: the
//!      server keeps no copy and never sees the passwords); "一键导出到本地" still writes the
//!      plain CSV locally; "从加密备份恢复" picks a `.rmbenc` attachment, decrypts it with the
//!      same password and merges the accounts into the vault. The window states the promise
//!      in a visible strip;
//!   ③ 会员方案 — ¥1 / 年 · ¥9.9 / 终身. While the checkout is a placeholder it only records
//!      `license.json`; nothing is charged and nothing is locked ("付不付费都不影响使用").
//!
//! Network calls for the relay run on worker threads and post a `RmbBackup*DoneTask` back to
//! the UI thread, mirroring the startup update check.
//!
//! Layout follows `ui_kit` (the 0.7.11 secondary-window kit): labelled fields, primary /
//! secondary plates, 36px list rows with favicons and hover plates, dark palette aware.

use super::*;
use crate::{dbg_ui, rmb_log};
use cef::*;
use std::cell::{Cell, RefCell};

struct BackupUi {
    window: Option<Window>,
    email: Textfield,
    code: Textfield,
    password: Textfield,
    // Button handles kept for the geometry log (`[rmb-bhit]`).
    send_code_button: LabelButton,
    verify_button: LabelButton,
    email_button: LabelButton,
    local_button: LabelButton,
    restore_button: LabelButton,
    plan_year_button: LabelButton,
    plan_life_button: LabelButton,
    // Labels mutated after creation.
    summary: LabelButton,
    list: Panel,
    email_status: LabelButton,
    action_status: LabelButton,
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

// ------------------------------------------------------------------ tiny widgets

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

wrap_button_delegate! {
    struct RmbBackupRowLabel {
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

/// Fixed-size text label painted on `surface` and remembered so a theme reset cannot turn it
/// into a white block (CEF wipes painted backgrounds on the first theme it receives).
fn kit_label(
    text: &str,
    w: i32,
    h: i32,
    font: &str,
    color: u32,
    surface: u32,
    left: bool,
) -> Option<LabelButton> {
    let mut d = RmbBackupTextLabel::new(w, h);
    let b = label_button_create(Some(&mut d), Some(&CefString::from(text)))?;
    b.set_font_list(Some(&CefString::from(font)));
    if left {
        b.set_horizontal_alignment(HorizontalAlignment::LEFT);
    }
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        b.set_text_color(state, color);
    }
    ui_kit::keep_surface(&View::from(&b), surface);
    Some(b)
}

fn surface_panel(surface: u32) -> Option<Panel> {
    let p = panel_create(None)?;
    ui_kit::keep_surface(&View::from(&p), surface);
    Some(p)
}

fn hrow(surface: u32, spacing: i32) -> Option<(Panel, BoxLayout)> {
    let p = surface_panel(surface)?;
    let l = p.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 1,
        between_child_spacing: spacing,
        inside_border_insets: Insets { top: 0, left: 0, bottom: 0, right: 0 },
        cross_axis_alignment: AxisAlignment::CENTER,
        default_flex: 0,
        ..Default::default()
    }))?;
    Some((p, l))
}

fn vpanel(surface: u32, spacing: i32, hpad: i32, vpad: i32) -> Option<(Panel, BoxLayout)> {
    let p = surface_panel(surface)?;
    let l = p.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        between_child_spacing: spacing,
        inside_border_insets: Insets { top: vpad, left: hpad, bottom: vpad, right: hpad },
        cross_axis_alignment: AxisAlignment::STRETCH,
        default_flex: 0,
        ..Default::default()
    }))?;
    Some((p, l))
}

fn add_view(parent: &Panel, layout: Option<&BoxLayout>, mut view: View, flex: i32) {
    parent.add_child_view(Some(&mut view));
    if flex > 0 {
        if let Some(l) = layout {
            l.set_flex_for_view(Some(&mut view), flex);
        }
    }
}

/// Wrap a button in its ui_kit hover plate when the plate could be created, else bare view.
fn plate_view(button: &LabelButton, plate: Option<Panel>) -> View {
    match plate {
        Some(p) => View::from(&p),
        None => View::from(button),
    }
}

// ------------------------------------------------------------------ status notes

#[derive(Clone, Copy, PartialEq, Eq)]
enum Note {
    Muted,
    Ok,
    Err,
}

fn note_color(tone: Note) -> u32 {
    let c = ui_theme::colors();
    match tone {
        Note::Ok => c.ok_green,
        Note::Err => c.danger,
        Note::Muted => c.text_muted,
    }
}

/// Keep the colour meaningful without threading a tone through every call site: confirmations
/// turn green, anything that asks the user to fix something turns red, progress stays muted.
fn note_tone(text: &str) -> Note {
    if text.starts_with('✓') || text.starts_with("已选：") {
        return Note::Ok;
    }
    if text.contains("失败")
        || text.contains("过期")
        || text.contains("还没")
        || text.contains("尚未")
        || text.contains("不可用")
        || text.starts_with("请")
        || text.starts_with("没有可")
    {
        return Note::Err;
    }
    Note::Muted
}

fn set_note(label: &LabelButton, text: &str) {
    let color = note_color(note_tone(text));
    for state in [ButtonState::NORMAL, ButtonState::HOVERED, ButtonState::PRESSED] {
        label.set_text_color(state, color);
    }
    label.set_text(Some(&CefString::from(text)));
}

fn set_backup_email_status(text: &str) {
    dbg_ui!("[rmb-backup-ui] email_status={text}");
    BACKUP_UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            set_note(&ui.email_status, text);
        }
    });
}

fn set_backup_action_status(text: &str) {
    rmb_log!("[rmb-backup-ui] action={text}");
    BACKUP_UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            set_note(&ui.action_status, text);
        }
    });
}

fn set_backup_plan_status(text: &str) {
    dbg_ui!("[rmb-backup-ui] plan_status={text}");
    BACKUP_UI.with(|cell| {
        if let Some(ui) = cell.borrow().as_ref() {
            set_note(&ui.plan_status, text);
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

fn backup_password_value() -> String {
    BACKUP_UI.with(|c| {
        c.borrow()
            .as_ref()
            .map(|ui| CefString::from(&ui.password.text()).to_string())
            .unwrap_or_default()
    })
}

/// Native "open file" picker for a `.rmbenc` attachment (Windows common dialog).
#[cfg(windows)]
fn pick_rmbenc_file() -> Option<PathBuf> {
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    let mut buf: Vec<u16> = vec![0; 1024];
    let filter: Vec<u16> = "RM浏览器加密备份 (*.rmbenc)\0*.rmbenc\0所有文件 (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "选择加密备份文件（.rmbenc）\0".encode_utf16().collect();
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = std::ptr::null_mut();
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    if end == 0 {
        None
    } else {
        Some(PathBuf::from(String::from_utf16_lossy(&buf[..end])))
    }
}

#[cfg(not(windows))]
fn pick_rmbenc_file() -> Option<PathBuf> {
    None
}

// ------------------------------------------------------------------ preview

fn folder_display(raw: &str) -> String {
    let f = raw.trim();
    if f.is_empty() {
        "收藏栏".to_string()
    } else {
        f.to_string()
    }
}

fn backup_row(title: &str, username: &str, url: &str, profile_dir: Option<&std::path::Path>) -> Option<Panel> {
    let user = if username.trim().is_empty() {
        "（无账号）".to_string()
    } else {
        truncate_label(username, 26)
    };
    let text = format!("{}  ·  {}  ·  ••••••", truncate_label(title, 46), user);
    let mut d = RmbBackupRowLabel::new(700, 28);
    let b = label_button_create(Some(&mut d), Some(&CefString::from(text.as_str())))?;
    b.set_tooltip_text(Some(&CefString::from(url)));
    // Only reserve the 16px icon slot when a cached favicon exists: an empty slot renders as a
    // tofu box in CEF's font.
    let icon = profile_dir.filter(|d| favicon::bytes_for_url(d, url).is_some());
    ui_kit::list_row(&b, icon, if icon.is_some() { Some(url) } else { None })
}

fn backup_refresh_preview() {
    let Some((dir, col)) = backup_snapshot() else {
        return;
    };
    let c = *ui_theme::colors();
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
        ui_kit::clear_dialog_rows_hover();
        if col.rows.is_empty() {
            if let Some(hint) = ui_kit::empty_hint(
                "还没有可备份的账号：先在密码库保存登录，再给这个网站加书签（Ctrl+D）。",
                680,
            ) {
                let mut v = View::from(&hint);
                ui.list.add_child_view(Some(&mut v));
            }
            return;
        }
        let profile = Some(dir.as_path());
        let mut i = 0;
        while i < col.rows.len() {
            let folder = folder_display(&col.rows[i].folder);
            let mut j = i;
            while j < col.rows.len() && folder_display(&col.rows[j].folder) == folder {
                j += 1;
            }
            let head = format!("📁 {}  ·  {} 条", truncate_label(&folder, 44), j - i);
            if let Some(h) = kit_label(&head, 700, 28, UI_FONT_SECTION, c.text_active, c.bg, true) {
                let mut v = View::from(&h);
                ui.list.add_child_view(Some(&mut v));
            }
            for r in &col.rows[i..j] {
                if let Some(row) = backup_row(&r.title, &r.username, &r.url, profile) {
                    let mut v = View::from(&row);
                    ui.list.add_child_view(Some(&mut v));
                }
            }
            i = j;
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
    filename
        .strip_suffix(".rmbenc")
        .or_else(|| filename.strip_suffix(".csv"))
        .unwrap_or(filename)
        .to_string()
}

fn backup_send_to_email() {
    let Some((email_raw, password)) = BACKUP_UI.with(|c| {
        c.borrow().as_ref().map(|ui| {
            (
                CefString::from(&ui.email.text()).to_string(),
                CefString::from(&ui.password.text()).to_string(),
            )
        })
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
    if let Err(e) = backup::validate_backup_password(&password) {
        set_backup_action_status(&e);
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
    let filename = backup::encrypted_filename(&backup::filename_now());
    set_backup_action_status("正在本机加密并发送到邮箱…");
    let email_t = email.clone();
    let token = v.token.clone();
    let filename_t = filename.clone();
    std::thread::spawn(move || {
        // Encrypt BEFORE anything leaves the process: the relay only ever receives ciphertext.
        let result = match backup::encrypt_backup(&csv, &password) {
            Ok(container) => {
                let base = backup::api_base();
                let payload = serde_json::json!({
                    "email": email_t,
                    "token": token,
                    "filename": filename_t,
                    "content_b64": backup::b64_encode(&container),
                    "count": rows_n,
                    "enc": "rmb-aes-256-gcm-v1",
                });
                let res = backup::post_json(&base, "/api/backup/send", &payload);
                backup_api_json(res)
            }
            Err(e) => serde_json::json!({"ok": false, "code": "encrypt_failed", "error": e}).to_string(),
        };
        let ok = backup_parse_result(&result)["ok"].as_bool().unwrap_or(false);
        rmb_log!(
            "[rmb-backup] send-email email={} rows={rows_n} enc=1 ok={ok}",
            backup::mask_email(&email_t)
        );
        let mut task = RmbBackupEmailDoneTask::new(email_t, filename_t, csv, password, result);
        post_task(ThreadId::UI, Some(&mut task));
    });
}

wrap_task! {
    struct RmbBackupEmailDoneTask {
        email: String,
        filename: String,
        csv: String,
        password: String,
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
                        "✓ 已加密发送到 {}（{} 条账号）",
                        self.email, count
                    ));
                    return;
                }
                // Placeholder transport (no SMTP configured): keep the encrypted message locally.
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
                            "内测模式：邮件未真发，加密备份邮件已存到下载文件夹（{actual}）"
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
            // Never lose the export: keep an ENCRYPTED local copy (never plaintext) when the
            // mail hop failed, so the user can still restore it with the same backup password.
            match backup::encrypt_backup(&self.csv, &self.password)
                .and_then(|enc| backup::write_unique(&dir, &self.filename, &enc))
            {
                Ok(path) => {
                    let actual = written_name(&path, &self.filename);
                    dbg_ui!("[rmb-backup-ui] fallback enc saved {}", path.display());
                    set_backup_action_status(&format!(
                        "发送失败：{msg}；加密备份已存到下载文件夹（{actual}），可用备份密码恢复"
                    ));
                }
                Err(_) => set_backup_action_status(&format!("发送失败：{msg}")),
            }
        }
    }
}

fn backup_restore_from_encrypted() {
    let password = backup_password_value();
    if let Err(e) = backup::validate_backup_password(&password) {
        set_backup_action_status(&format!("{e}（恢复需要输入当初设置的备份密码）"));
        return;
    }
    let Some(path) = pick_rmbenc_file() else {
        return;
    };
    if !backup_try_begin() {
        return;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "备份文件".to_string());
    set_backup_action_status(&format!("正在解密并导入 {name}…"));
    std::thread::spawn(move || {
        let res: Result<String, String> = (|| {
            let meta = std::fs::metadata(&path).map_err(|e| format!("无法读取备份文件：{e}"))?;
            if meta.len() > 4 * 1024 * 1024 {
                return Err("备份文件过大（超过 4 MB）".to_string());
            }
            let bytes = std::fs::read(&path).map_err(|e| format!("无法读取备份文件：{e}"))?;
            if !backup::is_encrypted_container(&bytes) {
                return Err("这不是 RM浏览器加密备份文件（.rmbenc）".to_string());
            }
            backup::decrypt_backup(&bytes, &password)
        })();
        let result = match res {
            Ok(csv) => serde_json::json!({"ok": true, "csv": csv}).to_string(),
            Err(e) => serde_json::json!({"ok": false, "error": e}).to_string(),
        };
        let mut task = RmbBackupRestoreDoneTask::new(name, result);
        post_task(ThreadId::UI, Some(&mut task));
    });
}

wrap_task! {
    struct RmbBackupRestoreDoneTask {
        name: String,
        result: String,
    }
    impl Task {
        fn execute(&self) {
            backup_finish();
            let v = backup_parse_result(&self.result);
            if v["ok"].as_bool() != Some(true) {
                let msg = v["error"].as_str().unwrap_or("解密失败，请检查备份文件和备份密码");
                set_backup_action_status(msg);
                return;
            }
            let csv = v["csv"].as_str().unwrap_or("");
            if !ensure_vault_data() {
                set_backup_action_status("密码库尚未加载，无法导入");
                return;
            }
            let mut added = 0usize;
            let mut existing = 0usize;
            let mut changed = false;
            VAULT_DATA.with(|d| {
                let mut borrow = d.borrow_mut();
                if let Some(v) = borrow.as_mut() {
                    let r = backup::restore_credentials(csv, &v.entries);
                    added = r.added.len();
                    existing = r.existing;
                    if !r.added.is_empty() {
                        v.entries.extend(r.added);
                        changed = true;
                    }
                }
            });
            if changed && !persist_vault() {
                set_backup_action_status("解密成功，但写入密码库失败");
                return;
            }
            if changed {
                let vault_open = VAULT_UI.with(|c| c.borrow().is_some());
                if vault_open {
                    vault_refresh_list();
                }
                rmb_log!(
                    "[rmb-backup] restore file={} added={added} existing={existing}",
                    self.name
                );
                set_backup_action_status(&format!(
                    "✓ 已解密并导入 {added} 个账号（{existing} 个已存在）"
                ));
            } else if existing > 0 {
                set_backup_action_status(&format!(
                    "备份已解密：{existing} 个账号都已在密码库中，无需重复导入"
                ));
            } else {
                set_backup_action_status("备份已解密，但没有可导入的账号行");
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
            Size { width: 108, height: 32 }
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
            Size { width: 96, height: 32 }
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
            Size { width: 136, height: 32 }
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
            Size { width: 136, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            backup_export_local();
        }
    }
}

wrap_button_delegate! {
    struct RmbBackupRestoreButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 150, height: 32 }
        }
    }
    impl ButtonDelegate {
        fn on_button_pressed(&self, _button: Option<&mut Button>) {
            backup_restore_from_encrypted();
        }
    }
}

wrap_button_delegate! {
    struct RmbBackupPlanYearButton {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 96, height: 32 }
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
            Size { width: 168, height: 32 }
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
    let b = label_button_create(Some(&mut d), Some(&CefString::from("备份")))?;
    b.set_tooltip_text(Some(&CefString::from(
        "把收藏夹网址的账号密码备份到邮箱，或一键导出 CSV 到本地",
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
            Size { width: 380, height: 32 }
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
            Size { width: 150, height: 32 }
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

wrap_textfield_delegate! {
    struct RmbBackupPasswordFieldDelegate {}
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 300, height: 32 }
        }
    }
    impl TextfieldDelegate {}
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
            "[rmb-bhit] email={} code={} pw={} sendcode={} verify={} emailbtn={} localbtn={} restore={} year={} life={} list={}",
            fmt(ui.email.bounds()),
            fmt(ui.code.bounds()),
            fmt(ui.password.bounds()),
            fmt(ui.send_code_button.bounds()),
            fmt(ui.verify_button.bounds()),
            fmt(ui.email_button.bounds()),
            fmt(ui.local_button.bounds()),
            fmt(ui.restore_button.bounds()),
            fmt(ui.plan_year_button.bounds()),
            fmt(ui.plan_life_button.bounds()),
            fmt(ui.list.bounds())
        );
        dbg_ui!("[rmb-bhit] rows={}", ui.list.child_view_count());
        if debug_ui() {
            let mut sample = String::new();
            for i in 0..ui.list.child_view_count().min(3) {
                if let Some(ch) = ui.list.child_view_at(i as i32) {
                    let b = ch.bounds();
                    sample.push_str(&format!(" [{i}]=({},{},{}x{})", b.x, b.y, b.width, b.height));
                }
            }
            dbg_ui!("[rmb-bhit] list={} children{sample}", fmt(ui.list.bounds()));
        }
    });
}

// ------------------------------------------------------------------ window

fn backup_card(card: u32) -> (Panel, BoxLayout) {
    let (p, l) = vpanel(card, 8, 14, 10).expect("backup card");
    (p, l)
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
    ui_kit::clear_dialog_hover();
    ui_kit::clear_backgrounds();

    let c = *ui_theme::colors();
    let bg = c.bg;
    let card = c.card_bg;

    let title = kit_label("账号备份", 600, 26, UI_FONT_TITLE, c.text_active, bg, true)
        .expect("backup title");
    let subtitle = kit_label(
        "收藏夹里网址对应的账号密码，加密发送到邮箱，也可一键导出本地 CSV",
        740,
        20,
        UI_FONT_SMALL,
        c.text_muted,
        bg,
        true,
    )
    .expect("backup subtitle");
    let promise = kit_label(
        "🔒 隐私承诺：备份先用你的备份密码在本机加密；服务器只做加密转发，不保存、不备份你的账号密码。",
        740,
        20,
        UI_FONT_SMALL,
        c.accent,
        bg,
        true,
    )
    .expect("backup promise");
    let summary = kit_label("", 740, 20, UI_FONT_SMALL, c.text_muted, bg, true)
        .expect("backup summary");

    let list = surface_panel(bg).expect("backup list");
    list.set_to_box_layout(Some(&BoxLayoutSettings {
        horizontal: 0,
        between_child_spacing: 2,
        inside_border_insets: Insets { top: 2, left: 2, bottom: 4, right: 4 },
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
    let (card1, card1_layout) = backup_card(card);
    {
        let (cap_row, cap_layout) = hrow(card, 8).expect("cap1 row");
        let cap1 = kit_label("① 邮箱验证", 90, 22, UI_FONT_SECTION, c.text_active, card, true)
            .expect("cap1");
        let cap1_hint = kit_label(
            "验证后 30 天内有效",
            200,
            22,
            UI_FONT_SMALL,
            c.text_muted,
            card,
            true,
        )
        .expect("cap1 hint");
        add_view(&cap_row, Some(&cap_layout), View::from(&cap1), 0);
        add_view(&cap_row, Some(&cap_layout), View::from(&cap1_hint), 1);
        add_view(&card1, Some(&card1_layout), View::from(&cap_row), 0);
    }

    let email = textfield_create(Some(&mut RmbBackupEmailFieldDelegate::new())).expect("backup email");
    ui_kit::text_field(&email, "你的邮箱，例如 name@qq.com");
    let send_code_button = label_button_create(
        Some(&mut RmbBackupSendCodeButton::new()),
        Some(&CefString::from("发送验证码")),
    )
    .expect("backup send code");
    send_code_button.set_tooltip_text(Some(&CefString::from(
        "向这个邮箱发送 6 位验证码（60 秒内只能发一次）",
    )));
    let send_view = plate_view(&send_code_button, ui_kit::primary_button(&send_code_button));
    {
        let (row1, row1_layout) = hrow(card, 8).expect("row1");
        let l1 = kit_label("邮箱", 56, 32, UI_FONT, c.text_active, card, true).expect("l1");
        add_view(&row1, Some(&row1_layout), View::from(&l1), 0);
        add_view(&row1, Some(&row1_layout), View::from(&email), 1);
        add_view(&row1, Some(&row1_layout), send_view, 0);
        add_view(&card1, Some(&card1_layout), View::from(&row1), 0);
    }

    let code = textfield_create(Some(&mut RmbBackupCodeFieldDelegate::new())).expect("backup code");
    ui_kit::text_field(&code, "6 位数字验证码");
    let verify_button = label_button_create(
        Some(&mut RmbBackupVerifyButton::new()),
        Some(&CefString::from("验证邮箱")),
    )
    .expect("backup verify");
    verify_button.set_tooltip_text(Some(&CefString::from("验证这个邮箱")));
    let verify_view = plate_view(&verify_button, ui_kit::secondary_button(&verify_button));
    {
        let (row2, row2_layout) = hrow(card, 8).expect("row2");
        let l2 = kit_label("验证码", 56, 32, UI_FONT, c.text_active, card, true).expect("l2");
        let hint = kit_label(
            "10 分钟内有效；收不到请检查垃圾邮件",
            260,
            32,
            UI_FONT_SMALL,
            c.text_muted,
            card,
            true,
        )
        .expect("hint");
        add_view(&row2, Some(&row2_layout), View::from(&l2), 0);
        add_view(&row2, Some(&row2_layout), View::from(&code), 0);
        add_view(&row2, Some(&row2_layout), verify_view, 0);
        add_view(&row2, Some(&row2_layout), View::from(&hint), 1);
        add_view(&card1, Some(&card1_layout), View::from(&row2), 0);
    }

    let email_status = kit_label("", 760, 22, UI_FONT_SMALL, c.text_muted, card, true)
        .expect("email status");
    add_view(&card1, Some(&card1_layout), View::from(&email_status), 0);

    // ---- card ② export
    let (card2, card2_layout) = backup_card(card);
    {
        let (cap_row, cap_layout) = hrow(card, 8).expect("cap2 row");
        let cap2 = kit_label("② 导出备份", 90, 22, UI_FONT_SECTION, c.text_active, card, true)
            .expect("cap2");
        let cap2_hint = kit_label(
            "邮箱发送为加密附件；本地导出为明文 CSV",
            300,
            22,
            UI_FONT_SMALL,
            c.text_muted,
            card,
            true,
        )
        .expect("cap2 hint");
        add_view(&cap_row, Some(&cap_layout), View::from(&cap2), 0);
        add_view(&cap_row, Some(&cap_layout), View::from(&cap2_hint), 1);
        add_view(&card2, Some(&card2_layout), View::from(&cap_row), 0);
    }
    let password = textfield_create(Some(&mut RmbBackupPasswordFieldDelegate::new()))
        .expect("backup password field");
    ui_kit::text_field(&password, "至少 8 位；只在本机加解密用，不会上传");
    password.set_password_input(1);
    {
        let (row_pw, row_pw_layout) = hrow(card, 8).expect("row password");
        let lp = kit_label("备份密码", 64, 32, UI_FONT, c.text_active, card, true)
            .expect("password label");
        let pw_hint = kit_label(
            "至少 8 位；邮件里不含密码，忘了无法解密",
            330,
            32,
            UI_FONT_SMALL,
            c.text_muted,
            card,
            true,
        )
        .expect("password hint");
        add_view(&row_pw, Some(&row_pw_layout), View::from(&lp), 0);
        add_view(&row_pw, Some(&row_pw_layout), View::from(&password), 0);
        add_view(&row_pw, Some(&row_pw_layout), View::from(&pw_hint), 1);
        add_view(&card2, Some(&card2_layout), View::from(&row_pw), 0);
    }
    let email_button = label_button_create(
        Some(&mut RmbBackupEmailButton::new()),
        Some(&CefString::from("发送到我的邮箱")),
    )
    .expect("backup email button");
    let email_tip = format!(
        "用备份密码在本机加密（{}）后发到已验证的邮箱（需先完成 ① 并填备份密码）",
        backup::ENC_LABEL
    );
    email_button.set_tooltip_text(Some(&CefString::from(email_tip.as_str())));
    let email_button_view = plate_view(&email_button, ui_kit::primary_button(&email_button));
    let local_button = label_button_create(
        Some(&mut RmbBackupLocalButton::new()),
        Some(&CefString::from("一键导出到本地")),
    )
    .expect("backup local button");
    local_button.set_tooltip_text(Some(&CefString::from("存到下载文件夹，不覆盖旧文件")));
    let local_button_view = plate_view(&local_button, ui_kit::secondary_button(&local_button));
    {
        let (row3, row3_layout) = hrow(card, 10).expect("row3");
        let hint = kit_label(
            "邮箱为密文附件；本地导出为明文 CSV，请妥善保管",
            330,
            32,
            UI_FONT_SMALL,
            c.text_muted,
            card,
            true,
        )
        .expect("row3 hint");
        add_view(&row3, Some(&row3_layout), email_button_view, 0);
        add_view(&row3, Some(&row3_layout), local_button_view, 0);
        add_view(&row3, Some(&row3_layout), View::from(&hint), 1);
        add_view(&card2, Some(&card2_layout), View::from(&row3), 0);
    }
    let restore_button = label_button_create(
        Some(&mut RmbBackupRestoreButton::new()),
        Some(&CefString::from("从加密备份恢复")),
    )
    .expect("backup restore button");
    restore_button.set_tooltip_text(Some(&CefString::from(
        "选择邮件里的 .rmbenc 加密附件，用上面的备份密码解密并导入密码库",
    )));
    let restore_button_view = plate_view(&restore_button, ui_kit::secondary_button(&restore_button));
    {
        let (row_restore, row_restore_layout) = hrow(card, 10).expect("row restore");
        let rhint = kit_label(
            "选择邮件附件（.rmbenc），用上面的备份密码解密并导入密码库",
            430,
            32,
            UI_FONT_SMALL,
            c.text_muted,
            card,
            true,
        )
        .expect("restore hint");
        add_view(&row_restore, Some(&row_restore_layout), restore_button_view, 0);
        add_view(&row_restore, Some(&row_restore_layout), View::from(&rhint), 1);
        add_view(&card2, Some(&card2_layout), View::from(&row_restore), 0);
    }
    let action_status = kit_label("", 760, 24, UI_FONT_SMALL, c.text_muted, card, true)
        .expect("action status");
    add_view(&card2, Some(&card2_layout), View::from(&action_status), 0);

    // ---- card ③ membership
    let (card3, card3_layout) = backup_card(card);
    {
        let (cap_row, cap_layout) = hrow(card, 8).expect("cap3 row");
        let cap3 = kit_label("③ 会员方案", 90, 22, UI_FONT_SECTION, c.text_active, card, true)
            .expect("cap3");
        let cap3_hint = kit_label(
            "一次性付费，不自动续费；内测期间免费，全部功能可用",
            420,
            22,
            UI_FONT_SMALL,
            c.text_muted,
            card,
            true,
        )
        .expect("cap3 hint");
        add_view(&cap_row, Some(&cap_layout), View::from(&cap3), 0);
        add_view(&cap_row, Some(&cap_layout), View::from(&cap3_hint), 1);
        add_view(&card3, Some(&card3_layout), View::from(&cap_row), 0);
    }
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
    let plan_year_view = plate_view(&plan_year_button, ui_kit::secondary_button(&plan_year_button));
    let plan_life_button = label_button_create(
        Some(&mut RmbBackupPlanLifeButton::new()),
        Some(&CefString::from(life_label.as_str())),
    )
    .expect("plan life");
    plan_life_button.set_tooltip_text(Some(&CefString::from(
        "终身 ¥9.9（一次性买断，不自动续费；内测占位：只记选择，不扣款）",
    )));
    let plan_life_view = plate_view(&plan_life_button, ui_kit::primary_button(&plan_life_button));
    {
        let (row4, row4_layout) = hrow(card, 10).expect("row4");
        add_view(&row4, Some(&row4_layout), plan_year_view, 0);
        add_view(&row4, Some(&row4_layout), plan_life_view, 0);
        add_view(&card3, Some(&card3_layout), View::from(&row4), 0);
    }
    let plan_status = kit_label("", 760, 22, UI_FONT_SMALL, c.text_muted, card, true)
        .expect("plan status");
    add_view(&card3, Some(&card3_layout), View::from(&plan_status), 0);

    // ---- root
    let (root, root_layout) = vpanel(bg, 8, 16, 12).expect("backup root");
    add_view(&root, Some(&root_layout), View::from(&title), 0);
    add_view(&root, Some(&root_layout), View::from(&subtitle), 0);
    add_view(&root, Some(&root_layout), View::from(&promise), 0);
    add_view(&root, Some(&root_layout), View::from(&summary), 0);
    add_view(&root, Some(&root_layout), View::from(&scroll), 1);
    add_view(&root, Some(&root_layout), View::from(&card1), 0);
    add_view(&root, Some(&root_layout), View::from(&card2), 0);
    add_view(&root, Some(&root_layout), View::from(&card3), 0);

    BACKUP_UI.with(|cell| {
        *cell.borrow_mut() = Some(BackupUi {
            window: None,
            email: email.clone(),
            code: code.clone(),
            password: password.clone(),
            send_code_button: send_code_button.clone(),
            verify_button: verify_button.clone(),
            email_button: email_button.clone(),
            local_button: local_button.clone(),
            restore_button: restore_button.clone(),
            plan_year_button: plan_year_button.clone(),
            plan_life_button: plan_life_button.clone(),
            summary: summary.clone(),
            list: list.clone(),
            email_status: email_status.clone(),
            action_status: action_status.clone(),
            plan_status: plan_status.clone(),
        });
    });

    let mut delegate = RmbBackupWindowDelegate::new(RefCell::new(Some(root)), RefCell::new(0));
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
        hwnd: RefCell<isize>,
    }
    impl ViewDelegate {
        fn preferred_size(&self, _view: Option<&mut View>) -> Size {
            Size { width: 840, height: 800 }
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
            ui_kit::apply_dark_title_bar(window.window_handle().0 as isize);
            window.show();
            ui_kit::settle_surfaces();
            let hwnd = window.window_handle().0 as isize;
            *self.hwnd.borrow_mut() = hwnd;
            ui_kit::track_dialog_window(hwnd);
            window.center_window(Some(&Size { width: 840, height: 800 }));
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
            let hwnd = *self.hwnd.borrow();
            ui_kit::untrack_dialog_window(hwnd);
            ui_kit::clear_dialog_hover();
            ui_kit::clear_backgrounds();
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
