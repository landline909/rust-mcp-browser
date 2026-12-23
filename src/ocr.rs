//! Offline OCR ("取字") powered by the bundled RapidOCR-json engine.
//!
//! The engine is a small standalone executable (`ocr/RapidOCR-json.exe`) plus three
//! ONNX models (detection / angle / recognition, Chinese PP-OCRv4). It runs entirely
//! on this PC — no network, no cloud API. We start it once per request in pipe mode:
//!
//!   RapidOCR-json.exe --models=models --ensureAscii=1 ...   (stdin/stdout JSON lines)
//!   <- "RapidOCR-json v1.1.0" / "OCR init completed."
//!   -> {"image_base64": "..."}
//!   <- {"code":100,"data":[{"box":[[x,y]...],"score":0.99,"text":"..."}]}
//!
//! Startup is ~0.3 s and recognition ~0.1 s for a typical screenshot, so one process
//! per call keeps lifecycle simple and avoids a long-lived child holding the models.

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

/// Human-readable engine label reported back to the model / UI.
pub const ENGINE_NAME: &str = "RapidOCR-json 1.1.0 (PP-OCRv4, offline)";

/// Largest image we hand to the engine (decoded bytes). Screenshots are far smaller.
const MAX_IMAGE_BYTES: usize = 40 * 1024 * 1024;

fn exe_in_ocr_dir(dir: &Path) -> Option<PathBuf> {
    let exe = dir.join("RapidOCR-json.exe");
    let models = dir.join("models").join("rec_ch_PP-OCRv4_infer.onnx");
    (exe.is_file() && models.is_file()).then_some(exe)
}

/// Where is the offline OCR engine? Checked in order:
/// 1. `RMB_OCR_ENGINE` (full path to RapidOCR-json.exe, or the folder holding it)
/// 2. `ocr/` next to the MCP executable, or in one of its parent folders (dev tree)
/// 3. `%LOCALAPPDATA%\Programs\RMB Browser\ocr` (the installed RMB Browser)
/// 4. `ocr/` in the current working directory or the build-time repo folder
pub fn engine_path() -> Option<PathBuf> {
    if let Ok(v) = std::env::var("RMB_OCR_ENGINE") {
        let v = v.trim();
        if !v.is_empty() {
            let p = PathBuf::from(v);
            if p.is_file() {
                return Some(p);
            }
            if p.is_dir() {
                if let Some(found) = exe_in_ocr_dir(&p).or_else(|| exe_in_ocr_dir(&p.join("ocr"))) {
                    return Some(found);
                }
            }
        }
    }
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            roots.push(dir.to_path_buf());
            let mut anc = dir.ancestors().skip(1);
            for _ in 0..4 {
                if let Some(a) = anc.next() {
                    roots.push(a.to_path_buf());
                }
            }
        }
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("Programs").join("RMB Browser"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        roots.push(cwd);
    }
    roots.push(PathBuf::from(env!("CARGO_MANIFEST_DIR")));
    for root in roots {
        if let Some(found) = exe_in_ocr_dir(&root.join("ocr")) {
            return Some(found);
        }
    }
    None
}

fn round_score(score: f64) -> f64 {
    (score * 1000.0).round() / 1000.0
}

/// Run the engine on one image and return `{ engine, count, text, lines }`.
///
/// `timeout` bounds the whole round-trip (process start + model load + recognition);
/// normal values are 20-30 s, enough for a large full-page screenshot on a busy PC.
pub fn recognize(image: &[u8], timeout: Duration) -> Result<Value> {
    if image.is_empty() {
        bail!("image is empty");
    }
    if image.len() > MAX_IMAGE_BYTES {
        bail!(
            "image too large for OCR ({} bytes, max {} bytes)",
            image.len(),
            MAX_IMAGE_BYTES
        );
    }
    let exe = engine_path().ok_or_else(|| {
        anyhow!(
            "offline OCR engine not found (looked for ocr/RapidOCR-json.exe next to the app, in \
             %LOCALAPPDATA%\\Programs\\RMB Browser and via RMB_OCR_ENGINE). Install or repair \
             RMB Browser to restore the OCR files."
        )
    })?;
    let exe_dir = exe.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
    let b64 = base64::engine::general_purpose::STANDARD.encode(image);
    let (tx, rx) = mpsc::channel::<Result<Value>>();
    let exe_for_thread = exe.clone();
    std::thread::spawn(move || {
        let out = run_engine_pipe(&exe_for_thread, &exe_dir, &b64);
        let _ = tx.send(out);
    });
    let resp = match rx.recv_timeout(timeout) {
        Ok(r) => r?,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            bail!(
                "offline OCR timed out after {} s (image {} bytes)",
                timeout.as_secs(),
                image.len()
            );
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => bail!("offline OCR worker crashed"),
    };
    Ok(resp)
}

fn run_engine_pipe(exe: &Path, exe_dir: &Path, image_b64: &str) -> Result<Value> {
    let mut cmd = Command::new(exe);
    cmd.current_dir(exe_dir)
        .args([
            "--models=models",
            "--ensureAscii=1",
            "--det=ch_PP-OCRv3_det_infer.onnx",
            "--cls=ch_ppocr_mobile_v2.0_cls_infer.onnx",
            "--rec=rec_ch_PP-OCRv4_infer.onnx",
            "--keys=dict_chinese.txt",
            "--doAngle=0",
            "--mostAngle=0",
            "--maxSideLen=2048",
            "--numThread=4",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("start OCR engine {}", exe.display()))?;
    let stdout = child.stdout.take().ok_or_else(|| anyhow!("OCR engine stdout unavailable"))?;
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let mut ready = false;
    for _ in 0..40 {
        line.clear();
        let n = reader.read_line(&mut line).context("read OCR engine startup")?;
        if n == 0 {
            break;
        }
        let t = line.trim();
        if t.contains("OCR init completed") {
            ready = true;
            break;
        }
        if t.contains("[Error]") || t.contains("OCR init fail") {
            let _ = child.kill();
            bail!("OCR engine failed to start: {t}");
        }
    }
    if !ready {
        let _ = child.kill();
        bail!("OCR engine did not finish starting (missing models?)");
    }
    let stdin = child.stdin.as_mut().ok_or_else(|| anyhow!("OCR engine stdin unavailable"))?;
    let req = json!({ "image_base64": image_b64 });
    writeln!(stdin, "{req}").context("send image to OCR engine")?;
    stdin.flush().ok();
    line.clear();
    let n = reader.read_line(&mut line).context("read OCR result")?;
    let _ = child.kill();
    let _ = child.wait();
    if n == 0 {
        bail!("OCR engine exited without answering");
    }
    let resp: Value = serde_json::from_str(line.trim())
        .with_context(|| format!("unexpected OCR engine output: {}", line.trim().chars().take(160).collect::<String>()))?;
    let code = resp.get("code").and_then(|c| c.as_i64()).unwrap_or(-1);
    let data = resp.get("data").cloned().unwrap_or(Value::Null);
    let raw_lines: Vec<Value> = match code {
        100 => data.as_array().cloned().unwrap_or_default(),
        101 => Vec::new(),
        _ => bail!(
            "OCR engine error {code}: {}",
            data.as_str().unwrap_or("unknown error")
        ),
    };
    let mut lines: Vec<Value> = Vec::with_capacity(raw_lines.len());
    let mut texts: Vec<String> = Vec::with_capacity(raw_lines.len());
    for item in raw_lines {
        let text = item.get("text").and_then(|t| t.as_str()).unwrap_or("").trim().to_string();
        if text.is_empty() {
            continue;
        }
        let score = item.get("score").and_then(|s| s.as_f64()).unwrap_or(0.0);
        texts.push(text.clone());
        let box_pts = item.get("box").cloned().unwrap_or(Value::Null);
        lines.push(json!({ "text": text, "score": round_score(score), "box": box_pts }));
    }
    Ok(json!({
        "engine": ENGINE_NAME,
        "count": lines.len(),
        "text": texts.join("\n"),
        "lines": lines
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_is_packaged_with_repo() {
        let exe = engine_path().expect("ocr/RapidOCR-json.exe should be found from the repo");
        assert!(exe.is_file());
        assert!(exe.parent().unwrap().join("models").join("dict_chinese.txt").is_file());
    }

    #[test]
    fn reads_chinese_and_digits_offline() {
        if engine_path().is_none() {
            eprintln!("skip: OCR engine not available in this build");
            return;
        }
        let sample = include_bytes!("../tests/assets/ocr_sample.png");
        let v = recognize(sample, Duration::from_secs(30)).expect("OCR the sample image");
        let text = v["text"].as_str().unwrap_or("");
        assert!(text.contains("离线取字"), "text was: {text}");
        assert!(text.contains("2026"), "text was: {text}");
        assert!(v["count"].as_u64().unwrap_or(0) >= 1);
        let first = &v["lines"][0];
        assert!(first["score"].as_f64().unwrap_or(0.0) > 0.5);
    }

    #[test]
    fn empty_image_is_rejected() {
        assert!(recognize(&[], Duration::from_secs(1)).is_err());
    }
}
