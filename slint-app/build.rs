use std::path::{Path, PathBuf};

fn main() {
    slint_build::compile("ui/app-window.slint").expect("slint build failed");
    // Windows 应用图标 + 版本信息：文件关联写入的 "\"<exe>\",0" 依赖索引 0 的
    // ICON 资源；缺了它资源管理器/任务栏/打开方式里都是默认白板图标。
    // 直接调 Windows SDK 的 rc.exe，不引入 embed-resource（避免离线 lock 重解析）。
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=icons/app.rc");
        println!("cargo:rerun-if-changed=icons/icon.ico");
        let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"))
            .join("sonora-app.res");
        let icons_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("MANIFEST_DIR"))
            .join("icons");
        let rc = find_rc().expect("找不到 Windows SDK 的 rc.exe（应用图标无法内嵌）");
        let status = std::process::Command::new(&rc)
            .current_dir(&icons_dir)
            .arg("/nologo")
            .arg("/fo")
            .arg(&out)
            .arg("app.rc")
            .status()
            .expect("rc.exe 执行失败");
        assert!(status.success(), "rc.exe 编译 app.rc 失败");
        // link.exe 接受 .res 作为链接输入；-bins 只作用于二进制目标。
        println!("cargo:rustc-link-arg-bins={}", out.display());
    }
}

/// 优先 PATH，其次按版本倒序在 Windows 10 SDK 安装目录里找。
fn find_rc() -> Option<PathBuf> {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    if let Some(sdk) = std::env::var_os("WindowsSdkDir") {
        let candidate = PathBuf::from(sdk).join("bin").join("x64").join("rc.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    for kit in [
        Path::new(r"C:\Program Files (x86)\Windows Kits\10\bin"),
        Path::new(r"C:\Program Files\Windows Kits\10\bin"),
    ] {
        let mut versions: Vec<PathBuf> = match std::fs::read_dir(kit) {
            Ok(entries) => entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect(),
            Err(_) => continue,
        };
        versions.sort();
        for version in versions.into_iter().rev() {
            for arch in ["x64", "arm64", "x86"] {
                let candidate = version.join(arch).join("rc.exe");
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}
