//! One-click MCP connector registration for WorkBuddy (`--write-mcp-config`).
//!
//! `rmb-shell.exe --write-mcp-config` merges the `"RMBrowser"` entry into
//! `%USERPROFILE%\.workbuddy\mcp.json` (other platforms: `$HOME/.workbuddy/mcp.json`)
//! so a clean machine that only installed the setup exe has something to trust in
//! WorkBuddy's connector list (0.7.21).
//!
//! Rules:
//! * `.workbuddy` folder missing -> print `WorkBuddy not found; skip`, exit 0 (never
//!   blocks the installer); `--force` is the only way the folder gets created.
//! * `mcp.json` missing -> create it with `mcpServers.RMBrowser.command` pointing at
//!   the `rust-mcp-browser(.exe)` next to this shell (UTF-8, no BOM, pretty JSON).
//! * `mcp.json` exists -> keep every other server and unknown top-level field; only set
//!   `mcpServers.RMBrowser.command`, keeping other fields of that entry (env/args…).
//! * Creating/updating: write backup `mcp.json.bak-rmb-<YYYYMMDD-HHMMSS>` next to it,
//!   then replace atomically (temp file + rename).
//! * Re-running with the same command is a no-op: no backup, no write.
//! * Existing invalid JSON (or a non-object shape) is never overwritten: print the
//!   reason and exit non-zero.

use serde_json::{json, Map, Value};
use std::fs;
use std::io::Write as IoWrite;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Key under `mcpServers` that WorkBuddy / Claude-style clients list as a connector.
pub const SERVER_KEY: &str = "RMBrowser";
/// Pre-0.7.28 connector key; migrated to `RMBrowser` on the next `--write-mcp-config`.
pub const LEGACY_SERVER_KEY: &str = "rmb-browser";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOutcome {
    /// `.workbuddy` missing and `--force` was not given.
    SkippedNoWorkBuddy,
    /// `mcp.json` did not exist and was created.
    Created,
    /// `RMBrowser.command` was already correct; nothing written.
    Unchanged,
    /// Existing `mcp.json` updated after a backup copy was written.
    Updated { backup: PathBuf },
    /// Refused without touching the file (invalid JSON, wrong shape, I/O error).
    Refused(String),
}

const HELP: &str = "\
RMBrowser shell (rmb-shell)

Usage:
  rmb-shell.exe [--url=https://example.com/] [browser options]

Connector setup:
  rmb-shell.exe --write-mcp-config   write/repair the RMBrowser entry in WorkBuddy's
                                     mcp.json (auto-run by the installer)
  rmb-shell.exe --write-mcp-config --force
                                     also create the .workbuddy folder if missing

Other:
  --version                          print version
  --help                             show this help
  --headless ...                     off-screen screenshot mode (see --headless --help)

Environment:
  RMB_SHELL_PATH / RMB_BROWSER_PATH  explicit shell / browser path for the MCP server
  RMB_USER_DATA_DIR                  browser profile/cache directory
  RMB_REMOTE_DEBUG_PORT              CDP port (default 9222)
  RMB_CONTROL_PORT                   local control port (default 9223)
";

fn mcp_binary_name() -> &'static str {
    if cfg!(windows) {
        "rust-mcp-browser.exe"
    } else {
        "rust-mcp-browser"
    }
}

/// User home directory: `%USERPROFILE%` on Windows, `$HOME` elsewhere.
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .filter(|v| !v.is_empty())
            .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()))
            .map(PathBuf::from)
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }
}

fn absolute(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

fn unique_backup_path(dir: &Path, stamp: &str) -> PathBuf {
    let base = format!("mcp.json.bak-rmb-{stamp}");
    let first = dir.join(&base);
    if !first.exists() {
        return first;
    }
    for n in 2..1000 {
        let p = dir.join(format!("{base}-{n}"));
        if !p.exists() {
            return p;
        }
    }
    dir.join(format!("{base}-{}", std::process::id()))
}

fn atomic_write(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(".mcp.json.tmp-rmb-{}", std::process::id()));
    fs::write(&tmp, bytes)?;
    match fs::rename(&tmp, target) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Merge the `RMBrowser` connector into `<home>/.workbuddy/mcp.json` (and migrate a legacy
/// `rmb-browser` entry in place).
///
/// Pure filesystem function (no env reads) so tests can drive it with temporary
/// directories; `stamp` is the `YYYYMMDD-HHMMSS` suffix used for the backup name.
pub fn write_mcp_config_in(
    home: &Path,
    shell_dir: &Path,
    force: bool,
    stamp: &str,
) -> WriteOutcome {
    let dir = home.join(".workbuddy");
    let target = dir.join("mcp.json");
    if !dir.is_dir() {
        if !force {
            return WriteOutcome::SkippedNoWorkBuddy;
        }
        if let Err(e) = fs::create_dir_all(&dir) {
            return WriteOutcome::Refused(format!("cannot create {}: {e}", dir.display()));
        }
    }
    let shell_dir = absolute(shell_dir);
    let command = shell_dir
        .join(mcp_binary_name())
        .to_string_lossy()
        .into_owned();

    let existing = match fs::read(&target) {
        Ok(raw) => Some(raw),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            return WriteOutcome::Refused(format!("cannot read {}: {e}", target.display()));
        }
    };

    let Some(raw) = existing else {
        let mut entry = Map::new();
        entry.insert("command".to_string(), Value::String(command.clone()));
        let mut servers = Map::new();
        servers.insert(SERVER_KEY.to_string(), Value::Object(entry));
        let doc = json!({ "mcpServers": Value::Object(servers) });
        let mut text = serde_json::to_string_pretty(&doc).unwrap_or_default();
        text.push('\n');
        if let Err(e) = atomic_write(&target, text.as_bytes()) {
            return WriteOutcome::Refused(format!("cannot write {}: {e}", target.display()));
        }
        return WriteOutcome::Created;
    };

    // Tolerate a UTF-8 BOM when reading; the rewritten file is always BOM-less UTF-8.
    let parse_slice = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&raw);
    let mut doc: Value = match serde_json::from_slice(parse_slice) {
        Ok(v) => v,
        Err(e) => {
            return WriteOutcome::Refused(format!(
                "invalid JSON in {} ({e}); file left untouched",
                target.display()
            ));
        }
    };
    let Some(root) = doc.as_object_mut() else {
        return WriteOutcome::Refused(format!(
            "{} is not a JSON object; file left untouched",
            target.display()
        ));
    };
    let servers_val = root
        .entry("mcpServers".to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(servers) = servers_val.as_object_mut() else {
        return WriteOutcome::Refused(format!(
            "mcpServers in {} is not an object; file left untouched",
            target.display()
        ));
    };
    // Migrate the pre-0.7.28 `rmb-browser` connector key to `RMBrowser`, keeping its
    // extra fields (env / args / disabled) unless an `RMBrowser` entry already exists.
    let mut migrated_legacy = false;
    if !servers.contains_key(SERVER_KEY) {
        if let Some(old) = servers.remove(LEGACY_SERVER_KEY) {
            servers.insert(SERVER_KEY.to_string(), old);
            migrated_legacy = true;
        }
    } else if servers.contains_key(LEGACY_SERVER_KEY) {
        servers.remove(LEGACY_SERVER_KEY);
        migrated_legacy = true;
    }
    let entry_val = servers
        .entry(SERVER_KEY.to_string())
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(entry) = entry_val.as_object_mut() else {
        return WriteOutcome::Refused(format!(
            "{SERVER_KEY} in {} is not an object; file left untouched",
            target.display()
        ));
    };
    if entry.get("command").and_then(Value::as_str) == Some(command.as_str()) && !migrated_legacy {
        return WriteOutcome::Unchanged;
    }
    entry.insert("command".to_string(), Value::String(command));

    let mut text = serde_json::to_string_pretty(&doc).unwrap_or_default();
    text.push('\n');
    let backup = unique_backup_path(&dir, stamp);
    if let Err(e) = fs::write(&backup, &raw) {
        return WriteOutcome::Refused(format!(
            "cannot write backup {}: {e}",
            backup.display()
        ));
    }
    if let Err(e) = atomic_write(&target, text.as_bytes()) {
        let _ = fs::remove_file(&backup);
        return WriteOutcome::Refused(format!("cannot write {}: {e}", target.display()));
    }
    WriteOutcome::Updated { backup }
}

/// `YYYYMMDD-HHMMSS` in UTC for the given Unix timestamp in seconds.
pub fn timestamp_from_secs(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        y,
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    // Howard Hinnant's days-from-civil inverse (proleptic Gregorian, epoch 1970-01-01).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

fn timestamp_now() -> String {
    timestamp_from_secs(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    )
}

fn emit(line: &str) {
    let mut bytes = Vec::with_capacity(line.len() + 1);
    bytes.extend_from_slice(line.as_bytes());
    bytes.push(b'\n');
    // GUI-subsystem process: stdout may be an inherited pipe (nsExec::ExecToLog) or
    // absent (double-click). Never panic on a closed handle.
    let mut stdout = std::io::stdout();
    if stdout.write_all(&bytes).is_err() || stdout.flush().is_err() {
        let _ = std::io::stderr().write_all(&bytes);
    }
}

/// Run `--write-mcp-config` against the current user's home and this exe's folder.
pub fn run_write_mcp_config(force: bool) -> i32 {
    let Some(home) = home_dir() else {
        emit("ERROR mcp.json: cannot determine home directory (USERPROFILE/HOME unset)");
        return 1;
    };
    let Some(shell_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    else {
        emit("ERROR mcp.json: cannot determine rmb-shell directory");
        return 1;
    };
    let stamp = timestamp_now();
    let target = home.join(".workbuddy").join("mcp.json");
    match write_mcp_config_in(&home, &shell_dir, force, &stamp) {
        WriteOutcome::SkippedNoWorkBuddy => {
            emit("WorkBuddy not found; skip");
            0
        }
        WriteOutcome::Created => {
            emit(&format!(
                "OK mcp.json: {} (created RMBrowser connector)",
                target.display()
            ));
            0
        }
        WriteOutcome::Unchanged => {
            emit(&format!(
                "OK mcp.json: {} (already up to date)",
                target.display()
            ));
            0
        }
        WriteOutcome::Updated { backup } => {
            emit(&format!(
                "OK mcp.json: {} (updated; backup {})",
                target.display(),
                backup.display()
            ));
            0
        }
        WriteOutcome::Refused(reason) => {
            emit(&format!("ERROR mcp.json: {reason}"));
            1
        }
    }
}

/// Early CLI dispatch that must run before CEF starts (no browser window, no profile).
/// Returns `Some(exit_code)` when the command line was one of these utility actions.
pub fn handle_cli(args: &[String], shell_version: &str) -> Option<i32> {
    let has = |name: &str| args.iter().any(|a| a == name);
    if has("--write-mcp-config") {
        return Some(run_write_mcp_config(has("--force")));
    }
    if has("--version") || has("-V") {
        emit(&format!("rmb-shell {shell_version}"));
        return Some(0);
    }
    if (has("--help") || has("-h")) && !has("--headless") {
        emit(HELP);
        return Some(0);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempHome {
        path: PathBuf,
    }

    impl TempHome {
        fn new(tag: &str) -> Self {
            let n = SEQ.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "rmb-mcpcfg-{tag}-{}-{}-{n}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0)
            ));
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn mcp_json(&self) -> PathBuf {
            self.path.join(".workbuddy").join("mcp.json")
        }
    }

    impl Drop for TempHome {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn shell_dir(home: &TempHome) -> PathBuf {
        let dir = home.path.join("Programs").join("RMBrowser");
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn expected_command(shell: &Path) -> String {
        shell.join(mcp_binary_name()).to_string_lossy().into_owned()
    }

    #[test]
    fn skips_when_workbuddy_missing_and_does_not_create_dir() {
        let home = TempHome::new("skip");
        let shell = shell_dir(&home);
        let out = write_mcp_config_in(&home.path, &shell, false, "20261227-001000");
        assert_eq!(out, WriteOutcome::SkippedNoWorkBuddy);
        assert!(!home.path.join(".workbuddy").exists());
    }

    #[test]
    fn creates_mcp_json_when_workbuddy_exists() {
        let home = TempHome::new("create");
        fs::create_dir_all(home.path.join(".workbuddy")).unwrap();
        let shell = shell_dir(&home);
        let out = write_mcp_config_in(&home.path, &shell, false, "20261227-001000");
        assert_eq!(out, WriteOutcome::Created);
        let raw = fs::read(home.mcp_json()).unwrap();
        assert!(!raw.starts_with(&[0xEF, 0xBB, 0xBF]), "UTF-8 BOM not allowed");
        let text = String::from_utf8(raw).unwrap();
        assert!(text.contains("\n  \"mcpServers\""), "pretty JSON expected: {text}");
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            v["mcpServers"]["RMBrowser"]["command"],
            Value::String(expected_command(&shell))
        );
        // A freshly created file must not leave a backup behind.
        assert!(fs::read_dir(home.path.join(".workbuddy"))
            .unwrap()
            .all(|e| !e.unwrap().file_name().to_string_lossy().contains(".bak-rmb-")));
    }

    #[test]
    fn force_creates_workbuddy_folder() {
        let home = TempHome::new("force");
        let shell = shell_dir(&home);
        let out = write_mcp_config_in(&home.path, &shell, true, "20261227-001000");
        assert_eq!(out, WriteOutcome::Created);
        assert!(home.mcp_json().is_file());
    }

    #[test]
    fn merges_and_preserves_other_servers_fields_and_entry_extras() {
        let home = TempHome::new("merge");
        let wb = home.path.join(".workbuddy");
        fs::create_dir_all(&wb).unwrap();
        let shell = shell_dir(&home);
        let original = r#"{
  "mcpServers": {
    "other-server": { "command": "C:\\tools\\other.exe", "args": ["--x"] },
    "rmb-browser": {
      "command": "C:\\old\\rust-mcp-browser.exe",
      "env": { "RMB_HEADLESS": "1" },
      "args": ["--keep"]
    }
  },
  "theme": "dark",
  "unknownTop": { "nested": [1, 2, 3] }
}
"#;
        fs::write(home.mcp_json(), original).unwrap();
        let out = write_mcp_config_in(&home.path, &shell, false, "20261227-001000");
        let WriteOutcome::Updated { backup } = out else {
            panic!("expected Updated, got {out:?}");
        };
        assert_eq!(
            backup.file_name().unwrap().to_string_lossy(),
            "mcp.json.bak-rmb-20261227-001000"
        );
        assert_eq!(fs::read_to_string(&backup).unwrap(), original);

        let v: Value = serde_json::from_str(&fs::read_to_string(home.mcp_json()).unwrap()).unwrap();
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["unknownTop"]["nested"], json!([1, 2, 3]));
        assert_eq!(
            v["mcpServers"]["other-server"]["command"],
            "C:\\tools\\other.exe"
        );
        assert_eq!(v["mcpServers"]["other-server"]["args"], json!(["--x"]));
        assert_eq!(
            v["mcpServers"]["RMBrowser"]["command"],
            Value::String(expected_command(&shell))
        );
        assert_eq!(v["mcpServers"]["RMBrowser"]["env"]["RMB_HEADLESS"], "1");
        assert_eq!(v["mcpServers"]["RMBrowser"]["args"], json!(["--keep"]));
    }

    #[test]
    fn second_run_is_idempotent_without_extra_backup() {
        let home = TempHome::new("idem");
        let wb = home.path.join(".workbuddy");
        fs::create_dir_all(&wb).unwrap();
        let shell = shell_dir(&home);
        fs::write(
            home.mcp_json(),
            r#"{"mcpServers":{"other":{"command":"x"}},"keep":true}"#,
        )
        .unwrap();
        let first = write_mcp_config_in(&home.path, &shell, false, "20261227-001000");
        assert!(matches!(first, WriteOutcome::Updated { .. }));
        let after_first = fs::read(home.mcp_json()).unwrap();
        let backups_after_first: Vec<String> = fs::read_dir(&wb)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("mcp.json.bak-rmb-"))
            .collect();
        assert_eq!(backups_after_first.len(), 1);

        let second = write_mcp_config_in(&home.path, &shell, false, "20261227-001001");
        assert_eq!(second, WriteOutcome::Unchanged);
        assert_eq!(fs::read(home.mcp_json()).unwrap(), after_first);
        let backups_after_second: Vec<String> = fs::read_dir(&wb)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("mcp.json.bak-rmb-"))
            .collect();
        assert_eq!(backups_after_second.len(), 1);
    }

    #[test]
    fn invalid_json_is_never_overwritten() {
        let home = TempHome::new("badjson");
        let wb = home.path.join(".workbuddy");
        fs::create_dir_all(&wb).unwrap();
        let shell = shell_dir(&home);
        let broken = "{ not json";
        fs::write(home.mcp_json(), broken).unwrap();
        let out = write_mcp_config_in(&home.path, &shell, false, "20261227-001000");
        match out {
            WriteOutcome::Refused(reason) => assert!(reason.contains("invalid JSON"), "{reason}"),
            other => panic!("expected Refused, got {other:?}"),
        }
        assert_eq!(fs::read_to_string(home.mcp_json()).unwrap(), broken);
        assert!(fs::read_dir(&wb)
            .unwrap()
            .all(|e| !e.unwrap().file_name().to_string_lossy().contains(".bak-rmb-")));
    }

    #[test]
    fn non_object_mcp_servers_is_refused_without_overwrite() {
        let home = TempHome::new("barshape");
        let wb = home.path.join(".workbuddy");
        fs::create_dir_all(&wb).unwrap();
        let shell = shell_dir(&home);
        let original = r#"{"mcpServers": ["not", "an", "object"]}"#;
        fs::write(home.mcp_json(), original).unwrap();
        let out = write_mcp_config_in(&home.path, &shell, false, "20261227-001000");
        assert!(matches!(out, WriteOutcome::Refused(_)));
        assert_eq!(fs::read_to_string(home.mcp_json()).unwrap(), original);
    }

    #[test]
    fn timestamp_format_matches_utc() {
        assert_eq!(timestamp_from_secs(0), "19700101-000000");
        assert_eq!(timestamp_from_secs(86_399), "19700101-235959");
        assert_eq!(timestamp_from_secs(1_000_000_000), "20010909-014640");
    }
}
