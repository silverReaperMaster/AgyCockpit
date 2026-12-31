//! ARCHITECTURAL DIRECTIVES & GUARDRAILS
//! - @file:      hud/build.rs
//!
//! 1. RESPONSIBILITY:
//!    - Summary:   Cargo build script compiling `assets/favicon.ico` into the Windows PE resource table when targeting Windows (`CARGO_CFG_TARGET_OS=windows`), while remaining a clean no-op on macOS and Linux.
//! 2. SCOPE & BOUNDARIES:
//!    - Allows:    std::env, std::fs, std::path, std::process
//!    - Prohibits: Network access, external crates, host state mutation outside `OUT_DIR`
//! 3. INVARIANTS & CONSTRAINTS:
//!    - Do:        Gate `rc.exe` invocation strictly on `CARGO_CFG_TARGET_OS == "windows"` and write temporary `.rc`/`.res` artifacts exclusively inside `OUT_DIR`.
//!    - Never:     Never use `.unwrap()`, `.expect()`, or `panic!()` in build scripts; fail cleanly with non-zero exit status if `rc.exe` fails.
//! 4. DATA & MUTABILITY:
//!    - Owns:      `$OUT_DIR/app_icon.rc` and `$OUT_DIR/app_icon.res` build artifacts.
//! 5. VERIFICATION & SIGN-OFF:
//!    - Tests:     `cargo clippy -p agy-hud --all-targets -- -D warnings` & `cargo test -p agy-hud`

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::{self, Command};

fn find_windows_rc_exe() -> Option<PathBuf> {
    if Command::new("rc.exe").arg("/?").output().is_ok() {
        return Some(PathBuf::from("rc.exe"));
    }
    let pf86 = env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
    let kits_bin = pf86.join("Windows Kits").join("10").join("bin");
    let mut candidates: Vec<PathBuf> = fs::read_dir(kits_bin)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("x64").join("rc.exe"))
        .filter(|p| p.is_file())
        .collect();
    candidates.sort();
    candidates.pop()
}

fn main() {
    let Ok(manifest_raw) = env::var("CARGO_MANIFEST_DIR") else {
        return;
    };
    let Ok(out_raw) = env::var("OUT_DIR") else {
        return;
    };
    let manifest_dir = PathBuf::from(manifest_raw);
    let out_dir = PathBuf::from(out_raw);
    let ico_path = manifest_dir.join("..").join("assets").join("favicon.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && ico_path.is_file()
        && let Some(rc_exe) = find_windows_rc_exe()
    {
        let rc_file = out_dir.join("app_icon.rc");
        let res_file = out_dir.join("app_icon.res");
        let escaped_ico = ico_path.to_string_lossy().replace('\\', "\\\\");
        if fs::write(&rc_file, format!("1 ICON \"{escaped_ico}\"\r\n")).is_err() {
            eprintln!("error: failed to write {}", rc_file.display());
            process::exit(1);
        }

        let ok = Command::new(rc_exe)
            .args(["/nologo", "/fo"])
            .arg(&res_file)
            .arg(&rc_file)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("error: rc.exe failed to compile AgyCockpit icon resource");
            process::exit(1);
        }
        println!("cargo:rustc-link-arg-bins={}", res_file.display());
    } else if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let objc_src = manifest_dir
            .join("src")
            .join("platform")
            .join("macos")
            .join("macos_hud_bridge.m");
        println!("cargo:rerun-if-changed={}", objc_src.display());

        let obj_file = out_dir.join("macos_hud_bridge.o");
        let lib_file = out_dir.join("libagy_macos_hud.a");
        let clang_ok = Command::new("clang")
            .args([
                "-c",
                "-fobjc-arc",
                "-O2",
                "-Wall",
                "-Wextra",
                "-mmacosx-version-min=13.0",
            ])
            .arg(&objc_src)
            .arg("-o")
            .arg(&obj_file)
            .status()
            .is_ok_and(|s| s.success());
        if !clang_ok {
            eprintln!("error: clang failed to compile macos_hud_bridge.m");
            process::exit(1);
        }
        let ar_ok = Command::new("ar")
            .args(["rcs"])
            .arg(&lib_file)
            .arg(&obj_file)
            .status()
            .is_ok_and(|s| s.success());
        if !ar_ok {
            eprintln!("error: ar failed to archive libagy_macos_hud.a");
            process::exit(1);
        }
        println!("cargo:rustc-link-search=native={}", out_dir.display());
        println!("cargo:rustc-link-lib=static=agy_macos_hud");
        println!("cargo:rustc-link-lib=framework=AppKit");
        println!("cargo:rustc-link-lib=framework=CoreGraphics");
        println!("cargo:rustc-link-lib=framework=Foundation");
    }
}
