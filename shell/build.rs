// Build script: compiles rmb.rc (icon + version info) with GNU windres and
// links the resulting .res into the rmb-shell binary.
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=rmb.rc");
    println!("cargo:rerun-if-changed=icon/rmb.ico");
    println!("cargo:rerun-if-env-changed=RMB_WINDRES");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let res = out.join("rmb_res.o");
    let rc = manifest.join("rmb.rc");

    // Prefer explicit env, then the toolchain installed on this machine, then PATH.
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(p) = std::env::var("RMB_WINDRES") {
        candidates.push(p);
    }
    candidates.push(r"D:/AI/workbuddy/tools/msys64/mingw64/bin/windres.exe".to_string());
    candidates.push("windres".to_string());
    let windres = candidates
        .into_iter()
        .find(|c| c == "windres" || PathBuf::from(c).exists());
    let Some(windres) = windres else {
        println!("cargo:warning=windres not found; rmb-shell.exe will be built without icon");
        return;
    };

    let ok = Command::new(&windres)
        .arg("--codepage=65001")
        .arg("--target=pe-x86-64")
        .arg("-O")
        .arg("coff")
        .arg("-i")
        .arg(&rc)
        .arg("-o")
        .arg(&res)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if ok && res.exists() {
        println!("cargo:rustc-link-arg-bins={}", res.display());
    } else {
        println!("cargo:warning=windres failed; rmb-shell.exe will be built without icon");
    }
}
