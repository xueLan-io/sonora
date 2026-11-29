fn main() {
    // CLI and direct Cargo builds share the runtime-only frontend staging step.
    let project = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    // 解密后台是外置组件（源码不在本仓库）。tauri.conf.json 仍把它作为资源目录映射，
    // 直接 cargo build 时先建空目录，避免“资源路径不存在”中断构建；发布包自然不含解密后台。
    std::fs::create_dir_all(project.parent().unwrap().join("tools/qkkdecrypt/dist/qkkdecrypt"))
        .expect("Failed to prepare the optional decrypt resource directory");
    let status = std::process::Command::new("node")
        .arg(project.parent().unwrap().join("scripts/stage-frontend.mjs"))
        .stdout(std::process::Stdio::null())
        .status()
        .expect("Node.js is required to stage frontend assets");
    assert!(status.success(), "Frontend staging failed");
    println!("cargo:rerun-if-changed=../app");
    println!("cargo:rerun-if-changed=../scripts/stage-frontend.mjs");
    // Let the linker embed the manifest for both app and unit-test executables.
    // Tauri's resource manifest otherwise only reaches the application binary.
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest()),
    )
    .expect("Tauri build failed");
    // Engine tests retain Tauri dialog code. Like the application, Windows test
    // executables need Common Controls v6 for TaskDialogIndirect at load time.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'");
    }
}
