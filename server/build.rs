use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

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
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR"));
    let ico_path = manifest_dir.join("..").join("assets").join("favicon.ico");
    println!("cargo:rerun-if-changed={}", ico_path.display());

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && ico_path.is_file()
        && let Some(rc_exe) = find_windows_rc_exe()
    {
        let rc_file = out_dir.join("app_icon.rc");
        let res_file = out_dir.join("app_icon.res");
        let escaped_ico = ico_path.to_string_lossy().replace('\\', "\\\\");
        fs::write(&rc_file, format!("1 ICON \"{escaped_ico}\"\r\n")).expect("write app_icon.rc");

        let status = Command::new(rc_exe)
            .args(["/nologo", "/fo"])
            .arg(&res_file)
            .arg(&rc_file)
            .status()
            .expect("invoke rc.exe");
        assert!(status.success(), "rc.exe failed to compile AgyCockpit icon resource");
        println!("cargo:rustc-link-arg-bins={}", res_file.display());
    }
    let _ = Path::new(".");
}
