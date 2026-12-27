//! Embed the original native application icon with the installed Windows SDK.
use std::{env, fs, path::{Path, PathBuf}, process::Command};

fn sdk_arch() -> &'static str {
    match env::var("HOST").unwrap_or_default().split('-').next().unwrap_or("") {
        "aarch64" => "arm64",
        "i686" => "x86",
        _ => "x64",
    }
}

fn sdk_version(path: &Path) -> Vec<u32> {
    path.file_name().and_then(|p| p.to_str()).unwrap_or("")
        .split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

fn find_rc() -> PathBuf {
    let arch = sdk_arch();
    if let Some(path) = env::var_os("RC").map(PathBuf::from).filter(|p| p.is_file()) {
        return path;
    }
    if let Some(path) = env::var_os("PATH").and_then(|p| {
        env::split_paths(&p).map(|d| d.join("rc.exe")).find(|f| f.is_file())
    }) { return path; }
    let mut roots = Vec::new();
    if let Some(root) = env::var_os("WindowsSdkDir") { roots.push(PathBuf::from(root).join("bin")); }
    if let Some(root) = env::var_os("ProgramFiles(x86)") {
        roots.push(PathBuf::from(root).join("Windows Kits").join("10").join("bin"));
    }
    if let Some(root) = env::var_os("ProgramFiles") {
        roots.push(PathBuf::from(root).join("Windows Kits").join("10").join("bin"));
    }
    for root in roots {
        if let Some(version) = env::var_os("WindowsSDKVersion") {
            let path = root.join(version).join(arch).join("rc.exe");
            if path.is_file() { return path; }
        }
        let mut dirs = fs::read_dir(&root).into_iter().flatten().flatten()
            .map(|e| e.path()).filter(|p| p.is_dir()).collect::<Vec<_>>();
        dirs.sort_by_key(|p| std::cmp::Reverse(sdk_version(p)));
        for dir in dirs.into_iter().chain(std::iter::once(root)) {
            let path = dir.join(arch).join("rc.exe");
            if path.is_file() { return path; }
        }
    }
    panic!("Windows SDK resource compiler (rc.exe) not found; install the Windows SDK or set RC to its executable.");
}

fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/app.rc");
    println!("cargo:rerun-if-env-changed=RC");
    println!("cargo:rerun-if-env-changed=WindowsSdkDir");
    println!("cargo:rerun-if-env-changed=WindowsSDKVersion");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") { return; }
    assert_eq!(env::var("CARGO_CFG_TARGET_ENV").as_deref(), Ok("msvc"),
        "The application resource build requires the Windows MSVC target.");
    let assets = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("assets");
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("app.res");
    let status = Command::new(find_rc()).current_dir(assets)
        .arg("/nologo").arg("/fo").arg(&output).arg("app.rc")
        .status().expect("Could not start Windows resource compiler");
    assert!(status.success(), "Windows icon resource compilation failed");
    assert!(output.is_file(), "Windows resource compiler did not produce app.res");
    println!("cargo:rustc-link-arg-bin=floating-goxlr-panel={}", output.display());
}
