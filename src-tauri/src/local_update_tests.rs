use super::*;

fn fixture() -> (PathBuf, PathBuf, Manifest) {
    let root = std::env::temp_dir().join(format!("sonora-update-test-{}", crate::util::new_id()));
    fs::create_dir(&root).unwrap();
    let stage = root.join("stage");
    fs::create_dir(&stage).unwrap();
    fs::create_dir(stage.join("payload")).unwrap();
    let mut files = Vec::new();
    for (name, bytes) in [
        ("Sonora.exe", b"new-player".as_slice()),
        ("portable.flag", b"portable".as_slice()),
        ("media/component.txt", b"new-component".as_slice()),
    ] {
        let p = stage.join("payload").join(name);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, bytes).unwrap();
        files.push(UpdateFile {
            path: name.into(),
            size: bytes.len() as u64,
            sha256: hash(&p).unwrap(),
        });
    }
    let manifest = Manifest {
        schema: 1,
        product: "Sonora".into(),
        platform: "windows-x86_64".into(),
        version: "99.0.0".into(),
        min_version: "0.4.2".into(),
        notes: "测试".into(),
        files,
        dev: false,
    };
    save(&stage, &manifest);
    (root, stage, manifest)
}
fn save(stage: &Path, m: &Manifest) {
    fs::write(
        stage.join("sonora-update.json"),
        serde_json::to_vec(m).unwrap(),
    )
    .unwrap();
}
fn dispose(root: PathBuf) {
    assert!(root.starts_with(std::env::temp_dir()));
    assert!(root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("sonora-update-test-"));
    no_links(&root).unwrap();
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn update_rejects_wrong_product_platform_versions_and_corruption() {
    let (root, stage, base) = fixture();
    assert!(verify(&stage, "0.5.0").is_ok());
    for (product, platform, version, min) in [
        ("Other", "windows-x86_64", "99.0.0", "0.4.2"),
        ("Sonora", "linux-x86_64", "99.0.0", "0.4.2"),
        ("Sonora", "windows-x86_64", "0.5.0", "0.4.2"),
        ("Sonora", "windows-x86_64", "99.0.0", "98.0.0"),
        ("Sonora", "windows-x86_64", "99.0.0-beta", "0.4.2"),
    ] {
        let mut m = base.clone();
        m.product = product.into();
        m.platform = platform.into();
        m.version = version.into();
        m.min_version = min.into();
        save(&stage, &m);
        assert!(verify(&stage, "0.5.0").is_err());
    }
    save(&stage, &base);
    fs::write(stage.join("payload/Sonora.exe"), b"corrupted!").unwrap();
    assert!(verify(&stage, "0.5.0").is_err());
    dispose(root);
}
#[test]
fn dev_update_allows_same_version_reinstall_but_keeps_other_checks() {
    let (root, stage, base) = fixture();
    let mut m = base.clone();
    m.version = "0.5.0".into(); // 与当前同版本
    save(&stage, &m);
    assert!(verify(&stage, "0.5.0").is_err()); // 正式包：同版本被拒
    m.dev = true;
    save(&stage, &m);
    assert!(verify(&stage, "0.5.0").is_ok()); // 调试包：同版本放行
    m.min_version = "0.6.0".into();
    save(&stage, &m);
    assert!(verify(&stage, "0.5.0").is_err()); // 基线检查对调试包仍生效
    dispose(root);
}
#[test]
fn update_rejects_personal_data_traversal_duplicates_and_extra_payload() {
    let (root, stage, base) = fixture();
    for path in [
        "../Sonora.exe",
        "data/library.redb",
        "C:/Sonora.exe",
        "/Sonora.exe",
        "media/../Sonora.exe",
        "media/a:b",
        "media/NUL.txt",
        "media/file.",
        "media\\file",
    ] {
        let mut m = base.clone();
        m.files[0].path = path.into();
        save(&stage, &m);
        assert!(verify(&stage, "0.5.0").is_err(), "accepted {path}");
    }
    let mut m = base.clone();
    m.files.push(m.files[0].clone());
    save(&stage, &m);
    assert!(verify(&stage, "0.5.0").is_err());
    save(&stage, &base);
    fs::write(stage.join("payload/media/extra.txt"), b"not listed").unwrap();
    assert!(verify(&stage, "0.5.0").is_err());
    dispose(root);
}
fn installation(root: &Path) -> PathBuf {
    let target = root.join("便携 旧版");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("Sonora.exe"), b"old-player").unwrap();
    fs::write(target.join("portable.flag"), b"portable").unwrap();
    fs::create_dir(target.join("data")).unwrap();
    for name in ["library.redb", "lyrics.json", "settings.json", "music.flac"] {
        fs::write(target.join("data").join(name), format!("personal {name}")).unwrap();
    }
    fs::write(target.join("my-notes.txt"), b"not runtime").unwrap();
    target
}
#[test]
fn update_replaces_runtime_and_backs_up_every_personal_file_without_moving_it() {
    let (root, stage, _) = fixture();
    let target = installation(&root);
    let before = hash(&target.join("data/library.redb")).unwrap();
    let backup = apply(
        &Job {
            target: target.clone(),
            stage,
            parent_pid: 0,
            version: "99.0.0".into(),
        },
        false,
    )
    .unwrap();
    assert_eq!(fs::read(target.join("Sonora.exe")).unwrap(), b"new-player");
    assert_eq!(
        fs::read(backup.join("runtime/Sonora.exe")).unwrap(),
        b"old-player"
    );
    for name in ["library.redb", "lyrics.json", "settings.json", "music.flac"] {
        assert_eq!(
            hash(&target.join("data").join(name)).unwrap(),
            hash(&backup.join("data").join(name)).unwrap()
        );
    }
    assert_eq!(hash(&target.join("data/library.redb")).unwrap(), before);
    assert_eq!(
        fs::read(target.join("my-notes.txt")).unwrap(),
        b"not runtime"
    );
    dispose(root);
}
#[test]
fn update_rolls_back_runtime_after_mid_transaction_failure() {
    let (root, stage, _) = fixture();
    let target = installation(&root);
    let error = apply(
        &Job {
            target: target.clone(),
            stage,
            parent_pid: 0,
            version: "99.0.0".into(),
        },
        true,
    )
    .unwrap_err();
    assert!(error.contains("已回退"));
    assert_eq!(fs::read(target.join("Sonora.exe")).unwrap(), b"old-player");
    assert_eq!(
        fs::read(target.join("data/lyrics.json")).unwrap(),
        b"personal lyrics.json"
    );
    assert!(!target.join("media").exists());
    dispose(root);
}

#[test]
fn startup_failure_restores_previous_runtime_and_data_and_keeps_failed_data() {
    let (root, stage, _) = fixture();
    let target = installation(&root);
    let job = Job {
        target: target.clone(),
        stage,
        parent_pid: 0,
        version: "99.0.0".into(),
    };
    let backup = apply(&job, false).unwrap();
    fs::write(
        target.join("data/library.redb"),
        b"changed-by-failed-version",
    )
    .unwrap();
    rollback_installed(&job, &backup).unwrap();
    assert_eq!(fs::read(target.join("Sonora.exe")).unwrap(), b"old-player");
    assert_eq!(
        fs::read(target.join("data/library.redb")).unwrap(),
        b"personal library.redb"
    );
    assert_eq!(
        fs::read(backup.join("failed-data/library.redb")).unwrap(),
        b"changed-by-failed-version"
    );
    assert!(!target.join("media").exists());
    dispose(root);
}

#[cfg(windows)]
#[test]
fn real_windows_sharing_violation_rolls_back_already_replaced_executable() {
    use std::os::windows::ffi::OsStrExt;
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            name: *const u16,
            access: u32,
            share: u32,
            sa: *const std::ffi::c_void,
            creation: u32,
            flags: u32,
            template: *mut std::ffi::c_void,
        ) -> *mut std::ffi::c_void;
        fn CloseHandle(handle: *mut std::ffi::c_void) -> i32;
    }
    let (root, stage, _) = fixture();
    let target = installation(&root);
    let wide: Vec<u16> = target
        .join("portable.flag")
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            0x80000000,
            1,
            std::ptr::null(),
            3,
            0x80,
            std::ptr::null_mut(),
        )
    };
    assert_ne!(handle as isize, -1);
    let result = apply(
        &Job {
            target: target.clone(),
            stage,
            parent_pid: 0,
            version: "99.0.0".into(),
        },
        false,
    );
    unsafe {
        CloseHandle(handle);
    }
    assert!(result.is_err());
    assert_eq!(fs::read(target.join("Sonora.exe")).unwrap(), b"old-player");
    assert_eq!(
        fs::read(target.join("data/library.redb")).unwrap(),
        b"personal library.redb"
    );
    dispose(root);
}
