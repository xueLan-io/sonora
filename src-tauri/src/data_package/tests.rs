//! 资料包端到端测试：导出 → 校验 → 暂存 → 启动时换目录 → 路径重写。

use super::*;
use crate::models::{Playlist, Track};

fn temp_root(tag: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!("sonora-package-{}-{tag}", crate::util::new_id()));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn write(path: &Path, bytes: &[u8]) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, bytes).unwrap();
}

fn base_manifest(files: Vec<ManifestFile>) -> Manifest {
    let total: u64 = files.iter().map(|f| f.bytes).sum();
    let mut manifest = Manifest {
        schema: SCHEMA,
        product: PRODUCT.into(),
        version: "test".into(),
        created: display_time(),
        created_unix: unix_now(),
        total_bytes: total,
        included: Included {
            scenes: true,
            decrypted: true,
        },
        excluded: vec!["data/webview".into()],
        transient: vec!["data/library.stats.sqlite-wal".into()],
        source: Source {
            data_dir: "/old/data".into(),
        },
        files,
        sha256: String::new(),
    };
    manifest.sha256 = manifest_digest(&manifest);
    manifest
}

fn names(reader: &ZipReader) -> Vec<String> {
    reader.entries().iter().map(|e| e.name.clone()).collect()
}

#[test]
fn export_then_restore_keeps_library_stats_lyrics_and_rewrites_paths() {
    let root = temp_root("roundtrip");
    let data = root.join("data");
    let covers = data.join("covers");
    let decrypted = data.join("decrypted");
    let lyrics = data.join("lyrics");
    let scenes = data.join("scenes");
    write(&covers.join("a.png"), b"png");
    write(&decrypted.join("a.flac"), b"flac");
    write(&lyrics.join("t1.lrc"), b"[00:01.00]hi");
    write(&scenes.join("s1/texture.bin"), &vec![7u8; 8192]);
    write(&data.join("webview/Cache/x.bin"), b"webview profile");
    std::fs::create_dir_all(data.join("mounts")).unwrap();

    let db = Db::open(&data.join("library.redb")).unwrap();
    db.upsert_track(&Track {
        id: "t1".into(),
        path: decrypted.join("a.flac").to_string_lossy().into(),
        title: "曲".into(),
        artist: "人".into(),
        cover_path: Some(covers.join("a.png").to_string_lossy().into()),
        ..Default::default()
    })
    .unwrap();
    db.update_stats("t1", |s| {
        s.favorite = true;
        s.play_count = 7;
    })
    .unwrap();
    db.upsert_playlist(&Playlist {
        id: "p1".into(),
        name: "歌单".into(),
        track_ids: vec!["t1".into()],
        ..Default::default()
    })
    .unwrap();
    db.set_setting("app_settings", r#"{"volume":0.6}"#)
        .unwrap();

    let archive = root.join("Sonora-data-test.sonora-data.zip");
    let jobs = DataPackageJobs::default();
    jobs.begin("export").unwrap();
    let report = export_blocking(
        Some(&db),
        &data,
        ExportOptions {
            include_scenes: true,
            include_decrypted: false,
        },
        &archive,
        &jobs,
    )
    .unwrap();
    drop(db);

    // 曲库 + 统计 + 封面 + 歌词 + 场景 = 5 个文件；解密副本与 webview 不在内。
    assert_eq!(report.files, 5, "unexpected file count");
    assert!(report.bytes > 0);
    let sidecar = std::fs::read_to_string(archive.with_extension("zip.sha256")).unwrap();
    assert!(sidecar.starts_with(&report.sha256), "sidecar digest mismatch");

    let mut reader = ZipReader::open(&archive).unwrap();
    let entries = names(&reader);
    assert!(entries.iter().all(|name| !name.to_ascii_lowercase().contains("webview")));
    assert!(entries.iter().all(|name| !name.contains("decrypted")));
    assert!(entries.contains(&"manifest.json".to_owned()));
    assert!(entries.contains(&"data/scenes/s1/texture.bin".to_owned()));
    let manifest: Manifest =
        serde_json::from_slice(&reader.read_all(MANIFEST, MANIFEST_LIMIT).unwrap()).unwrap();
    assert!(!manifest.included.decrypted);
    assert!(manifest.included.scenes);
    assert!(manifest.files.iter().all(|f| f.path.starts_with("data/")));
    // 运行中导出：曲库必须来自一致快照，而不是边写边拷。
    assert!(manifest.files.iter().any(|f| f.path == "data/library.redb"));
    assert!(manifest.files.iter().any(|f| f.path == "data/library.stats.sqlite"));

    // 换一个全新便携目录恢复
    let target_root = temp_root("target");
    let target = target_root.join("data");
    std::fs::create_dir_all(&target).unwrap();
    write(&target.join("旧资料.txt"), b"old");

    let jobs = DataPackageJobs::default();
    jobs.begin("import").unwrap();
    let plan = stage_import(&archive, &target, &jobs).unwrap();
    let pending = schedule_restore(&target, &archive, &plan).unwrap();
    let restored = apply_pending(&target).expect("pending restore should apply");

    assert!(target.join("library.redb").is_file());
    assert!(target.join("covers").join("a.png").is_file());
    assert!(target.join("lyrics/t1.lrc").is_file());
    assert!(target.join("scenes/s1/texture.bin").is_file());
    assert!(!target.join("webview").exists());
    assert!(!target.join("decrypted").exists());
    let before = target_root.join(&pending.before);
    assert!(before.join("旧资料.txt").is_file(), "旧数据必须原样保留");
    assert!(!marker_path(&target).unwrap().exists());

    let restored_db = Db::open(&target.join("library.redb")).unwrap();
    relocate_after_restore(&restored_db, &target, &restored);
    let snapshot = restored_db.release_snapshot().unwrap();
    let expect_track = target.join("decrypted").join("a.flac").to_string_lossy().into_owned();
    assert_eq!(snapshot["tracks"]["t1"]["path"], serde_json::json!(expect_track));
    let expect_cover = target.join("covers").join("a.png").to_string_lossy().into_owned();
    assert_eq!(
        snapshot["tracks"]["t1"]["cover_path"],
        serde_json::json!(expect_cover)
    );
    assert_eq!(snapshot["playlists"]["p1"]["name"], "歌单");
    assert_eq!(snapshot["statistics"]["t1"]["play_count"], 7);
    assert_eq!(snapshot["statistics"]["t1"]["favorite"], true);
    assert_eq!(snapshot["settings"]["app_settings"]["volume"], 0.6);
    drop(restored_db);

    std::fs::remove_dir_all(root).unwrap();
    std::fs::remove_dir_all(target_root).unwrap();
}

#[test]
fn empty_data_exports_manifest_and_structure_only() {
    let root = temp_root("empty");
    let data = root.join("data");
    std::fs::create_dir_all(data.join("clip-previews")).unwrap();
    let archive = root.join("empty.sonora-data.zip");
    let jobs = DataPackageJobs::default();
    jobs.begin("export").unwrap();
    let report = export_blocking(None, &data, ExportOptions::default(), &archive, &jobs).unwrap();
    assert_eq!(report.files, 0);
    let mut reader = ZipReader::open(&archive).unwrap();
    let entries = names(&reader);
    assert_eq!(entries.len(), 2);
    assert!(entries.contains(&"manifest.json".to_owned()));
    assert!(entries.contains(&"data/clip-previews/".to_owned()));
    let manifest: Manifest =
        serde_json::from_slice(&reader.read_all(MANIFEST, MANIFEST_LIMIT).unwrap()).unwrap();
    assert!(manifest.files.is_empty());
    assert_eq!(manifest.total_bytes, 0);
    assert_eq!(manifest.sha256, manifest_digest(&manifest));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn manifest_digest_changes_when_a_file_entry_is_edited() {
    let manifest = base_manifest(vec![ManifestFile {
        path: "data/a.txt".into(),
        bytes: 3,
        sha256: "00".repeat(32),
        method: "deflate".into(),
    }]);
    let mut tampered = manifest.clone();
    tampered.files[0].sha256 = "11".repeat(32);
    assert_ne!(manifest_digest(&manifest), manifest_digest(&tampered));
}

#[test]
fn archive_paths_outside_data_are_rejected() {
    let root = temp_root("slip");
    let archive = root.join("bad.zip");
    let manifest = base_manifest(Vec::new());
    let mut writer = ZipWriter::create(&archive, 0, 0x21).unwrap();
    writer
        .add_bytes("data/../evil.txt", b"x", DEFLATE)
        .unwrap();
    writer
        .add_bytes(
            MANIFEST,
            &serde_json::to_vec(&manifest).unwrap(),
            DEFLATE,
        )
        .unwrap();
    writer.finish().unwrap();
    let jobs = DataPackageJobs::default();
    jobs.begin("import").unwrap();
    let error = stage_import(&archive, &root.join("data"), &jobs).unwrap_err();
    assert!(error.contains("非法路径"), "unexpected error: {error}");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn archive_with_files_not_in_manifest_is_rejected() {
    let root = temp_root("extra");
    let archive = root.join("extra.zip");
    let manifest = base_manifest(Vec::new());
    let mut writer = ZipWriter::create(&archive, 0, 0x21).unwrap();
    writer.add_bytes("data/sneaky.txt", b"x", DEFLATE).unwrap();
    writer
        .add_bytes(
            MANIFEST,
            &serde_json::to_vec(&manifest).unwrap(),
            DEFLATE,
        )
        .unwrap();
    writer.finish().unwrap();
    let jobs = DataPackageJobs::default();
    jobs.begin("import").unwrap();
    let error = stage_import(&archive, &root.join("data"), &jobs).unwrap_err();
    assert!(error.contains("清单以外"), "unexpected error: {error}");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn pending_restore_resumes_after_data_directory_is_missing() {
    let root = temp_root("resume");
    let target = root.join("data");
    let staging = root.join(".sonora-restore-test");
    write(&staging.join("data/library.redb"), b"redb-restored");
    write(
        &staging.join("data/library.stats.sqlite"),
        b"sqlite-restored",
    );
    let pending = PendingRestore {
        schema: SCHEMA,
        target: target.to_string_lossy().into(),
        staging: staging.to_string_lossy().into(),
        before: "data.before-restore-test".into(),
        created: display_time(),
        package: "x.zip".into(),
        files: 2,
        bytes: 30,
        source: "/old/data".into(),
        attempts: 0,
    };
    std::fs::write(
        marker_path(&target).unwrap(),
        serde_json::to_vec(&pending).unwrap(),
    )
    .unwrap();
    let restored = apply_pending(&target).expect("half-applied restore must resume");
    assert_eq!(restored.source, "/old/data");
    assert_eq!(
        std::fs::read(target.join("library.redb")).unwrap(),
        b"redb-restored"
    );
    assert!(target.join("library.stats.sqlite").is_file());
    assert!(!staging.exists());
    assert!(!marker_path(&target).unwrap().exists());
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn corrupt_archive_is_rejected_without_touching_data() {
    let root = temp_root("corrupt");
    let data = root.join("data");
    write(&data.join("keep.txt"), b"keep");
    let archive = root.join("corrupt.zip");
    let mut writer = ZipWriter::create(&archive, 0, 0x21).unwrap();
    let payload = b"hello";
    let digest = writer
        .add_bytes("data/a.txt", payload, STORE)
        .unwrap();
    let mut manifest = base_manifest(vec![ManifestFile {
        path: "data/a.txt".into(),
        bytes: digest.size,
        sha256: hex(&digest.sha256),
        method: "store".into(),
    }]);
    manifest.sha256 = manifest_digest(&manifest);
    writer
        .add_bytes(MANIFEST, &serde_json::to_vec(&manifest).unwrap(), DEFLATE)
        .unwrap();
    writer.finish().unwrap();

    // 改坏数据但保留清单：sha256 必须挡住。
    let mut bytes = std::fs::read(&archive).unwrap();
    let at = bytes.windows(5).position(|w| w == payload).unwrap();
    bytes[at] ^= 0xff;
    std::fs::write(&archive, bytes).unwrap();

    let jobs = DataPackageJobs::default();
    jobs.begin("import").unwrap();
    let error = stage_import(&archive, &data, &jobs).unwrap_err();
    assert!(error.contains("校验失败"), "unexpected error: {error}");
    assert_eq!(std::fs::read(data.join("keep.txt")).unwrap(), b"keep");
    std::fs::remove_dir_all(root).unwrap();
}



#[test]
fn each_switch_combination_matches_manifest_and_archive() {
    let root = temp_root("combos");
    let data = root.join("data");
    write(&data.join("library.redb"), b"redb-x");
    write(&data.join("library.stats.sqlite"), b"sqlite-x");
    write(&data.join("scenes/s.bin"), b"scene");
    write(&data.join("decrypted/d.bin"), b"decrypted");
    write(&data.join("webview/W.bin"), b"profile");
    for (scenes, decrypted) in [(true, true), (true, false), (false, true), (false, false)] {
        let archive = root.join(format!("combo-{scenes}-{decrypted}.zip"));
        let jobs = DataPackageJobs::default();
        jobs.begin("export").unwrap();
        export_blocking(
            None,
            &data,
            ExportOptions {
                include_scenes: scenes,
                include_decrypted: decrypted,
            },
            &archive,
            &jobs,
        )
        .unwrap();
        let mut reader = ZipReader::open(&archive).unwrap();
        let names = names(&reader);
        assert_eq!(names.iter().any(|n| n.contains("scenes/")), scenes);
        assert_eq!(names.iter().any(|n| n.contains("decrypted/")), decrypted);
        assert!(!names.iter().any(|n| n.to_ascii_lowercase().contains("webview")));
        let manifest: Manifest =
            serde_json::from_slice(&reader.read_all(MANIFEST, MANIFEST_LIMIT).unwrap()).unwrap();
        assert_eq!(manifest.included.scenes, scenes);
        assert_eq!(manifest.included.decrypted, decrypted);
        let listed = manifest.files.iter().map(|f| f.bytes).sum::<u64>();
        assert_eq!(listed, manifest.total_bytes);
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn marker_left_after_a_finished_swap_reports_success() {
    let root = temp_root("swapped");
    let target = root.join("data");
    let before = root.join("data.before-restore-20261207-120000");
    write(&target.join("library.redb"), b"redb-new");
    write(&before.join("library.redb"), b"redb-old");
    std::fs::create_dir_all(root.join(".sonora-restore-gone")).unwrap();
    let pending = PendingRestore {
        schema: SCHEMA,
        target: target.to_string_lossy().into(),
        staging: root.join(".sonora-restore-gone").to_string_lossy().into(),
        before: "data.before-restore-20261207-120000".into(),
        created: display_time(),
        package: "x.zip".into(),
        files: 1,
        bytes: 9,
        source: "/old/data".into(),
        attempts: 0,
    };
    std::fs::write(
        marker_path(&target).unwrap(),
        serde_json::to_vec(&pending).unwrap(),
    )
    .unwrap();
    let restored = apply_pending(&target).expect("finished swap must not be reported as failed");
    assert_eq!(restored.files, 1);
    assert!(!marker_path(&target).unwrap().exists());
    let result: serde_json::Value =
        serde_json::from_slice(&std::fs::read(result_path(&target).unwrap()).unwrap()).unwrap();
    assert_eq!(result["ok"], true);
    assert_eq!(std::fs::read(target.join("library.redb")).unwrap(), b"redb-new");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore]
fn e2e_empty_export_restore_flow() {
    let root = PathBuf::from(r"C:/Users/Administrator/AppData/Local/Temp/sonora-e2e-empty");
    let _ = std::fs::remove_dir_all(&root);
    let data = root.join("source-data");
    std::fs::create_dir_all(data.join("mounts")).unwrap();

    let archive = root.join("Sonora-data-20261207-233600.sonora-data.zip");
    let jobs = DataPackageJobs::default();
    jobs.begin("export").unwrap();
    let report = export_blocking(None, &data, ExportOptions::default(), &archive, &jobs).unwrap();
    println!("EXPORT path={} files={} bytes={} sha={}", archive.display(), report.files, report.bytes, report.sha256);
    println!("SIDECAR {}", std::fs::read_to_string(archive.with_extension("zip.sha256")).unwrap().trim());

    let target_root = root.join("target");
    let target = target_root.join("data");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("旧文件.txt"), b"old").unwrap();

    let jobs = DataPackageJobs::default();
    jobs.begin("import").unwrap();
    let plan = stage_import(&archive, &target, &jobs).unwrap();
    let pending = schedule_restore(&target, &archive, &plan).unwrap();
    println!("STAGED files={} bytes={} staging={}", plan.manifest.files.len(), plan.manifest.total_bytes, pending.staging);
    println!("PENDING before={}", pending.before);
    println!("MARKER {}", std::fs::read_to_string(marker_path(&target).unwrap()).unwrap());

    let restored = apply_pending(&target).unwrap();
    println!("APPLIED files={} source={}", restored.files, restored.source);
    println!("RESULT {}", std::fs::read_to_string(result_path(&target).unwrap()).unwrap().replace('\n', " "));
    println!("TARGET entries={:?}", std::fs::read_dir(&target).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect::<Vec<_>>());
    println!("BEFORE entries={:?}", std::fs::read_dir(target_root.join(&pending.before)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect::<Vec<_>>());

    // 空包恢复后应用启动会新建曲库：验证这一点，才算"启动后可用"。
    let db = Db::open(&target.join("library.redb")).unwrap();
    println!("NEWDB tracks={}", db.track_count().unwrap_or(999));
    drop(db);
}

#[test]
fn restore_slot_blocks_the_second_instance_until_the_first_exits() {
    let root = temp_root("slot");
    let a = root.join("data");
    let b = root.join("other");
    std::fs::create_dir_all(&a).unwrap();
    let first = claim_restore_slot(&a).expect("首次应拿到执行权");
    assert!(claim_restore_slot(&a).is_none(), "同一目录第二个进程必须让路");
    let other = claim_restore_slot(&b).expect("不同目录互不影响");
    drop(first);
    let again = claim_restore_slot(&a).expect("前一个退出后应能重新拿到");
    drop(again);
    drop(other);
    std::fs::remove_dir_all(root).unwrap();
}
