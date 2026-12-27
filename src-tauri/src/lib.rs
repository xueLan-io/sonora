//! Sonora 音乐播放器 — 应用入口与命令注册。

pub mod audio;
mod commands;
mod dialog_dirs;
pub mod data_package;
pub mod db;
pub mod decrypt;
mod dlnacast;
mod eq_autoeq;
mod eq_profiles;
mod error;
mod foreground_watch;
mod game_mode;
mod launch_window;
pub mod library;
pub mod local_update;
mod lyrics;
pub mod media_compat;
mod mem_probe;
mod metadata_jobs;
mod models;
pub mod plugins;
pub mod release_profile;
mod shutdown;
mod smart;
mod state;
mod system_controls;
mod tag_tools;
mod update_progress;
mod update_window;
mod util;
mod webview_suspend;
pub mod video;
mod video_settings;
mod video_window;

/// CLI / installer-hook entry (`--purge-associations`): remove every Sonora file-association
/// trace, including the current registration. Count of removed registry items.
pub fn purge_associations() -> usize {
    commands::integration::purge_all()
}

/// CLI / installer-hook entry (`--register-associations`): fresh audio + video registration
/// for the running exe. False on failure.
pub fn register_associations() -> bool {
    commands::integration::register_all().is_ok()
}

#[cfg(test)]
mod release_data_tests;

#[cfg(test)]
mod webview_args_tests;

use std::sync::Arc;

use tauri::Manager;

use crate::audio::{AudioEngine, EngineCommand};
use crate::db::Db;
use crate::state::{AppState, Settings};

/// 启动期读取硬件加速开关。WebView2 环境在 `.build()` 时创建，`setup()` 里再改已经太晚；
/// 这里临时只读打开 redb 后立即释放，避免与 setup 里的 `Db::open` 争抢独占锁。
/// 首次启动或读取失败按“开启”处理（保持既有 GPU 光栅化/零拷贝行为）。
fn startup_hardware_acceleration(config: &tauri::Config) -> bool {
    const SETTINGS_TABLE: redb::TableDefinition<&str, &[u8]> =
        redb::TableDefinition::new("settings");
    let mut dirs = Vec::new();
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(std::path::Path::to_path_buf))
    {
        if exe_dir.join("portable.flag").is_file() {
            dirs.push(exe_dir.join("data"));
        }
    }
    if let Some(dir) = std::env::var_os("SONORA_DATA_DIR")
        .map(std::path::PathBuf::from)
        .filter(|path| path.is_absolute())
    {
        dirs.push(dir);
    }
    if let Some(appdata) = std::env::var_os("APPDATA") {
        dirs.push(std::path::PathBuf::from(appdata).join(&config.identifier));
    }
    for dir in dirs {
        let path = dir.join("library.redb");
        if !path.is_file() {
            continue;
        }
        let enabled = (|| -> Option<bool> {
            let db = redb::Database::open(&path).ok()?;
            let tx = db.begin_read().ok()?;
            let table = tx.open_table(SETTINGS_TABLE).ok()?;
            let guard = table.get("app_settings").ok()??;
            let value: serde_json::Value = serde_json::from_slice(guard.value()).ok()?;
            value.get("hardware_acceleration").and_then(|v| v.as_bool())
        })();
        if let Some(enabled) = enabled {
            return enabled;
        }
    }
    true
}

pub fn run() {
    let opened_files = commands::video_shell::OpenFiles::default();
    opened_files.push(
        std::env::args().skip(1),
        &std::env::current_dir()
            .unwrap_or_default()
            .to_string_lossy(),
    );
    // A portable marker keeps both application data and every WebView beside the executable.
    // Resolve this before Tauri starts WebView2 or creates any application threads.
    let portable_data_dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
        .filter(|dir| dir.join("portable.flag").is_file())
        .map(|dir| dir.join("data"));
    // 资料包恢复必须先于 WebView2：便携版的 profile 就在 data/webview 里，
    // 一旦被 WebView 独占，整个 data 目录就改不了名（Windows 拒绝）。
    // 换目录是两次 rename，毫秒级；真正的解包早已在上一进程完成。
    //
    // 单实例插件要到 builder 里才拦得住，这段空窗里用文件锁挡住第二个进程：
    // 否则它会去改另一个进程正占着的 data，rename 失败还白耗一次重试。
    let restore_slot = portable_data_dir
        .as_deref()
        .and_then(data_package::claim_restore_slot);
    let mut restored = if restore_slot.is_some() {
        portable_data_dir
            .as_deref()
            .and_then(data_package::apply_pending)
    } else {
        None
    };
    if let Some(data_dir) = &portable_data_dir {
        let webview_dir = data_dir.join("webview");
        std::fs::create_dir_all(&webview_dir)
            .expect("无法创建便携数据目录，请将程序解压到可写目录后运行");
        std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", webview_dir);
    }

    // 硬件加速：关闭时追加 Chromium 参数。WebView2 会把环境变量里的参数追加到所有
    // 共享同一 user data folder 的 WebView（主窗与桌面歌词窗），保证参数一致；
    // 保留已有的调试参数，不覆盖。仅在全新进程启动时生效。
    let context = tauri::generate_context!();
    if !startup_hardware_acceleration(context.config()) {
        let extra = "--disable-gpu";
        let existing = std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").unwrap_or_default();
        let merged = if existing.split_whitespace().any(|arg| arg == extra) {
            existing
        } else {
            format!("{existing} {extra}").trim().to_string()
        };
        std::env::set_var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS", merged);
    }

    let mut builder = tauri::Builder::default()
        .manage(shutdown::Shutdown::default())
        .manage(opened_files)
        .manage(commands::clipping::ClipSessions::default())
        .manage(decrypt::DecryptJobs::default());
    builder = builder.manage(local_update::Updates::default());
    builder = builder.manage(commands::video_compat::VideoJobs::default());
    builder = builder.manage(data_package::DataPackageJobs::default());
    builder = builder.manage(video::VideoService::default());
    builder = builder.manage(metadata_jobs::MetadataJobs::default());
    // Explicit disposable profiles must never forward test files to a real library.
    if std::env::var_os("SONORA_DATA_DIR").is_none() {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, args, cwd| {
            app.state::<commands::video_shell::OpenFiles>()
                .push(args.into_iter().skip(1), &cwd);
            // 精简窗正显示时，新关联的媒体文件继续交给它，不把主窗顶到前台。
            if launch_window::is_visible(app) {
                let files = std::mem::take(
                    &mut *app
                        .state::<commands::video_shell::OpenFiles>()
                        .0
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()),
                );
                if !files.is_empty() {
                    let _ = tauri::Emitter::emit_to(
                        app,
                        launch_window::LABEL,
                        launch_window::EVENT_FILES,
                        files,
                    );
                    return;
                }
            }
            // 后台常驻（托盘 / 隐藏）时再次双击媒体文件：同样走默认应用精简窗，
            // 否则这里会把主窗直接顶到前台，用户看不到精简模式。仅当开关开启且
            // 本次参数确实是媒体文件（不是纯字幕 / 无参数唤起）时接管。
            let media_files = {
                let state = app.state::<crate::state::AppState>();
                let compact = crate::state::Settings::load(&state.db).default_app_compact;
                let open_files = app.state::<commands::video_shell::OpenFiles>();
                let mut guard = open_files.0.lock().unwrap_or_else(|e| e.into_inner());
                let has_media = compact
                    && guard.iter().any(|path| {
                        let lower = path.to_ascii_lowercase();
                        !lower.ends_with(".srt") && !lower.ends_with(".ass")
                    });
                if has_media {
                    std::mem::take(&mut *guard)
                } else {
                    Vec::new()
                }
            };
            if !media_files.is_empty() {
                let kind = if media_files.iter().any(|path| {
                    commands::media::is_video(std::path::Path::new(path))
                }) {
                    Some("video")
                } else {
                    Some("audio")
                };
                launch_window::push_pending(media_files);
                if launch_window::show(app, kind).is_ok() {
                    if let Some(main) = app.get_webview_window("main") {
                        let _ = main.hide();
                    }
                    launch_window::settle_compact_launch(app);
                    return;
                }
                // 精简窗拉起失败：把文件还给主窗的既有队列，不丢用户的打开请求。
                let files = launch_window::take_pending();
                app.state::<commands::video_shell::OpenFiles>()
                    .push(files.into_iter(), "");
            }
            if let Some(window) = app.get_webview_window("main") {
                // 从托盘/二次启动唤起：先恢复 WebView2（关闭到托盘时已挂起）再显示，
                // 并补发一次全屏状态，避免挂起期间错过的游戏模式翻转。
                webview_suspend::show_resumed(&window);
                let _ = tauri::Emitter::emit_to(
                    app,
                    "main",
                    "fullscreen-game",
                    game_mode::fullscreen_foreground(),
                );
                let _ = window.unminimize();
            }
        }));
    }
    builder
        .register_uri_scheme_protocol("video-frame", |context, request| {
            let handle = context.app_handle();
            let service = handle.state::<video::VideoService>();
            // 先在锁内取到 Arc，出了锁再整帧拷贝：渲染线程只被 Arc 计数闪一下，
            // 不会被 HTTP 侧的几 MB memcpy 堵住（旧实现锁内 clone 会掉帧）。
            let latest = {
                let mut frame = None;
                if let Ok(slot) = service.0.lock() {
                    if let Some(engine) = slot.as_ref() {
                        let session = request.uri().path().trim_start_matches('/');
                        let valid = engine
                            .snapshot
                            .lock()
                            .map(|s| !s.session.is_empty() && s.session == session)
                            .unwrap_or(false);
                        let after = request
                            .uri()
                            .query()
                            .and_then(|s| s.strip_prefix("after="))
                            .and_then(|s| s.parse::<u64>().ok())
                            .unwrap_or(0);
                        if valid
                            && engine
                                .surface
                                .serial
                                .load(std::sync::atomic::Ordering::Acquire)
                                > after
                        {
                            frame = Some(engine.surface.frame());
                        }
                    }
                }
                frame
            };
            let body = latest.map(|frame| frame.as_ref().clone()).unwrap_or_default();
            tauri::http::Response::builder()
                .status(if body.is_empty() { 204 } else { 200 })
                .header("Content-Type", "application/octet-stream")
                .header("Access-Control-Allow-Origin", "*")
                .header("Cache-Control", "no-store")
                .body(body)
                .unwrap()
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            #[cfg(target_os = "windows")]
            if let Some(window) = handle.get_webview_window("main") {
                // Ask Windows 11 for native rounded corners around our own chrome.
                // Earlier systems simply ignore unsupported DWM attributes.
                if let Ok(hwnd) = window.hwnd() {
                    #[link(name = "dwmapi")]
                    extern "system" {
                        fn DwmSetWindowAttribute(
                            hwnd: *mut std::ffi::c_void,
                            attr: u32,
                            value: *const std::ffi::c_void,
                            size: u32,
                        ) -> i32;
                    }
                    let round = 2u32;
                    unsafe {
                        DwmSetWindowAttribute(hwnd.0 as _, 33, &round as *const _ as _, 4);
                    }
                }
            }

            // 数据目录
            let data_dir = if let Some(dir) = &portable_data_dir {
                dir.clone()
            } else if let Some(dir) = std::env::var_os("SONORA_DATA_DIR")
                .map(std::path::PathBuf::from)
                .filter(|p| p.is_absolute())
            {
                dir
            } else {
                handle
                    .path()
                    .app_data_dir()
                    .map_err(|e| format!("无法获取数据目录: {e}"))?
            };
            // 便携版已在 WebView2 启动前换好目录；非便携目录的 profile 不在 data 里，
            // 这里仍然要赶在开库之前完成，运行中的进程对 library.redb 持有独占锁。
            let restored = match restored.take() {
                Some(info) => Some(info),
                None if portable_data_dir.is_none() => data_package::apply_pending(&data_dir),
                None => None,
            };
            std::fs::create_dir_all(&data_dir).map_err(|e| format!("无法创建数据目录: {e}"))?;
            let covers_dir = data_dir.join("covers");
            let mounts_dir = data_dir.join("mounts");
            std::fs::create_dir_all(&covers_dir).ok();
            std::fs::create_dir_all(&mounts_dir).ok();
            handle
                .asset_protocol_scope()
                .allow_directory(&covers_dir, true)?;

            // 数据库与设置
            let db = Arc::new(
                Db::open(&data_dir.join("library.redb"))
                    .map_err(|e| format!("无法打开数据库: {e}"))?,
            );
            db.relocate_cached_covers(&covers_dir)?;
            // 便携目录改名/升级/搬迁后的音乐文件重定位：只认指纹一致的候选，
            // 曲目 ID 与关联数据不变，避免"库只剩 8 首、导入后重启才恢复"。
            match crate::library::repair::relocate_portable_music(&db, &data_dir, &covers_dir) {
                Ok(0) => {}
                Ok(count) => eprintln!("便携音乐重定位：{count} 首已指向当前目录"),
                Err(error) => eprintln!("便携音乐重定位失败：{error}"),
            }
            // S234：指纹字段缺失时按文件内容补回，保留曲目 id 与所有关联数据。
            match crate::library::backfill_fingerprints(&db) {
                Ok(0) => {}
                Ok(count) => eprintln!("指纹回填：{count} 首"),
                Err(error) => eprintln!("指纹回填失败：{error}"),
            }
            if let Some(restored) = &restored {
                // 换目录恢复：把包里记录的旧绝对路径映射到当前 data 根。
                data_package::relocate_after_restore(&db, &data_dir, restored);
            }
            let settings = Settings::load(&db);
            let backgrounds = data_dir.join("backgrounds");
            std::fs::create_dir_all(&backgrounds)?;
            handle
                .asset_protocol_scope()
                .allow_directory(&backgrounds, true)?;
            // scene 壁纸解包产物（manifest + 纹理）同样整目录授权，重启后仍可加载。
            let scenes_dir = data_dir.join("scenes");
            std::fs::create_dir_all(&scenes_dir)?;
            handle
                .asset_protocol_scope()
                .allow_directory(&scenes_dir, true)?;
            if let Some(window) = handle.get_webview_window("main") {
                if let Err(error) =
                    commands::appearance::set_opacity(&window, settings.window_opacity)
                {
                    eprintln!("透明度恢复失败，使用不透明窗口：{error}");
                    let _ = commands::appearance::set_opacity(&window, 1.0);
                }
            }

            // 音频引擎
            let engine = AudioEngine::start(
                handle.clone(),
                db.clone(),
                settings.output_device.clone(),
                settings.eq,
                settings.volume,
            );
            engine.send(EngineCommand::SetMode(settings.mode.clone()));
            engine.send(EngineCommand::SetSpeed(settings.speed));
            engine.send(EngineCommand::SetCrossfade(settings.crossfade_ms));
            engine.send(EngineCommand::SetGapless(settings.gapless));
            engine.send(EngineCommand::SetMuted(settings.muted));
            engine.send(EngineCommand::SetEq(settings.eq, settings.eq_enabled));
            engine
                .shared
                .viz_enabled
                .store(settings.viz_enabled, std::sync::atomic::Ordering::Relaxed);

            engine.send(EngineCommand::RestoreSession);

            app.manage(AppState {
                db: db.clone(),
                settings_lock: engine.settings_lock.clone(),
                close_to_tray: std::sync::Arc::new(
                    std::sync::atomic::AtomicBool::new(settings.close_to_tray),
                ),
                engine,
                cast: std::sync::Mutex::new(dlnacast::CastServer::new()),
                active_cast: std::sync::Mutex::new(None),
                scan_progress: std::sync::Arc::new(std::sync::Mutex::new(
                    crate::state::ScanProgress::default(),
                )),
                scan_cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                native_drop: std::sync::Mutex::new(crate::state::NativeDrop::default()),
                data_dir,
                covers_dir,
                mounts_dir,
            });
            // 视频小窗预创建：Windows 上从 invoke 里惰性 build 第二个 WebView2 会冻结
            // 整个应用（同类事故见 video_window 模块注释）。这里只建一个隐藏窗，
            // 首次打开退化成 show()，不再有运行时创建。失败不阻断启动。
            video_window::precreate(&handle);
            launch_window::precreate(&handle);
            // 冷启动带文件路径（默认应用双击）：把 OpenFiles 转存给精简窗并暂隐主窗，
            // 避免主窗的 take_open_files 轮询抢走文件。关掉开关则完全走原主窗流程。
            if settings.default_app_compact {
                let files = std::mem::take(
                    &mut *handle
                        .state::<commands::video_shell::OpenFiles>()
                        .0
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()),
                );
                let has_media = files.iter().any(|path| {
                    let lower = path.to_ascii_lowercase();
                    !lower.ends_with(".srt") && !lower.ends_with(".ass")
                });
                if has_media {
                    let kind = if files.iter().any(|path| {
                        commands::media::is_video(std::path::Path::new(path))
                    }) {
                        Some("video")
                    } else {
                        Some("audio")
                    };
                    launch_window::push_pending(files);
                    if let Some(main) = handle.get_webview_window("main") {
                        let _ = main.hide();
                    }
                    if let Err(error) = launch_window::show(&handle, kind) {
                        eprintln!("精简窗显示失败，回退主窗：{error}");
                        if let Some(main) = handle.get_webview_window("main") {
                            let _ = main.show();
                        }
                    } else {
                        launch_window::settle_compact_launch(&handle);
                    }
                } else {
                    // 只关联了字幕文件：仍交给主窗既有链路。
                    handle
                        .state::<commands::video_shell::OpenFiles>()
                        .push(files.iter().cloned(), "");
                }
            }
            if let Err(error) = commands::desktop_lyrics::apply(&handle, &settings.desktop_lyrics) {
                eprintln!("桌面歌词恢复失败：{error}");
            }
            // 插件启用表快照：调用侧按能力过滤时实时读取，改开关无需重启。
            crate::plugins::set_enable_map(settings.plugin_enable.clone());
            if let Err(error) = system_controls::setup(&handle, &settings) {
                handle
                    .state::<AppState>()
                    .engine
                    .send(EngineCommand::StatisticsNotice(format!(
                        "后台控制初始化失败：{error}"
                    )));
            }
            // 游戏全屏检测：进/出全屏时广播 fullscreen-game，前端据此节流重绘。
            game_mode::start(handle.clone());
            // 前台覆盖检测：别的程序铺满屏幕时广播 foreground-cover，
            // 动态壁纸据此降档（暂停 / 延时卸载）。
            foreground_watch::start(handle.clone());

            // 老库封面缩略图回填：只补缺失的档位，后台低优先跑，不阻塞启动。
            // 新封面在 save_cover 里同步出图，这里只服务升级前已有的缓存。
            {
                let covers = app.state::<AppState>().covers_dir.clone();
                std::thread::spawn(move || {
                    let done = crate::library::covers::backfill(&covers);
                    if done > 0 {
                        eprintln!("封面缩略图回填完成：{done} 张");
                    }
                });
            }
            // 封面缓存回收：内容寻址之前，同一张图按曲目各存一份；这里把没被任何
            // 曲目引用、且超过 7 天没动过的旧文件移入回收站（不真删）。
            {
                let data_dir = app.state::<AppState>().data_dir.clone();
                let covers = app.state::<AppState>().covers_dir.clone();
                let db3 = db.clone();
                std::thread::spawn(move || {
                    let removed = commands::cache::sweep_covers(&data_dir, &covers, &db3);
                    if removed > 0 {
                        eprintln!("封面缓存回收：{removed} 个无引用文件已移入回收站");
                    }
                });
            }

            // 启动时按设置扫描已监控文件夹
            if settings.auto_scan_on_start && !settings.music_folders.is_empty() {
                let db2 = db.clone();
                let covers = app.state::<AppState>().covers_dir.clone();
                let data_dir2 = app.state::<AppState>().data_dir.clone();
                let progress = app.state::<AppState>().scan_progress.clone();
                let folders = settings.music_folders.clone();
                std::thread::spawn(move || {
                    // 启动期索引校验不可被用户取消：使用独立标志，不接入 cancel_scan
                    let startup_cancel = std::sync::atomic::AtomicBool::new(false);
                    for folder in folders {
                        let dir = std::path::PathBuf::from(&folder);
                        if dir.is_dir() {
                            let on_progress = |done: usize, total: usize, current: &str| {
                                if let Ok(mut p) = progress.lock() {
                                    p.active = true;
                                    p.done = done;
                                    p.total = total;
                                    p.current = current.to_string();
                                }
                            };
                            let options = library::ScanOptions {
                                quality_merge: crate::state::Settings::load(&db2)
                                    .auto_quality_merge,
                                owned_dir: Some(&data_dir2),
                            };
                            let _ = library::scan_folder(&db2, &dir, &covers, options, &on_progress, &startup_cancel);
                        }
                    }
                    if let Ok(mut p) = progress.lock() {
                        p.active = false;
                    }
                });
            }

            local_update::startup_ready();
            // 任务栏图标兜底：窗口类图标是系统通用白纸图（tao 默认），平时任务栏按钮
            // 借用快捷方式图标看不出来，一旦不经快捷方式直接双击 exe 就会露白底。
            // 对已存在的窗口统一 set_icon（WM_SETICON 会即时刷新任务栏按钮）。
            let window_icon = tauri::include_image!("icons/128x128@2x.png");
            for (_, window) in app.webview_windows() {
                let _ = window.set_icon(window_icon.clone());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            let Some(state) = window.try_state::<AppState>() else {
                return;
            };
            if window.label() == "main" {
                if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                    api.prevent_close();
                    // 事件循环上只读内存镜像；同步读 redb 会被长写事务堵死整个 UI。
                    if state
                        .close_to_tray
                        .load(std::sync::atomic::Ordering::Acquire)
                        && window.app_handle().tray_by_id("playback").is_some()
                    {
                        // 关闭到托盘：先挂起 WebView2 再隐藏宿主窗口（顺序契约见
                        // webview_suspend 模块注释），后台驻留时 CPU/GPU 归零，
                        // 音频在 Rust 引擎不受影响。
                        if let Some(webview) = window.app_handle().get_webview_window("main") {
                            webview_suspend::hide_suspended(&webview);
                        }
                    } else {
                        shutdown::request(window.app_handle());
                    }
                }
                if matches!(event, tauri::WindowEvent::Destroyed) {
                    // Destruction can bypass CloseRequested; share the same background cleanup.
                    shutdown::request(window.app_handle());
                }
            }
            if window.label() == video_window::LABEL {
                match event {
                    // 拖拽/缩放期间只记内存，销毁时统一落盘（事件循环上不碰 redb）。
                    tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_) => {
                        if let Some(video) =
                            window.app_handle().get_webview_window(video_window::LABEL)
                        {
                            video_window::remember(&video);
                        }
                    }
                    tauri::WindowEvent::Destroyed => {
                        video_window::on_destroyed(window.app_handle())
                    }
                    _ => {}
                }
            }
            if window.label() == launch_window::LABEL {
                match event {
                    // 全屏切换的 Resized 期间不能在事件回调里同步调窗口 getter
                    // （会重入事件循环/窗口状态锁，表现为全屏后鼠标与界面卡住），
                    // 这里只用事件负载 + 缓存缩放更新内存几何。
                    tauri::WindowEvent::Moved(position) => {
                        launch_window::note_moved(*position)
                    }
                    tauri::WindowEvent::Resized(size) => {
                        launch_window::note_resized(*size)
                    }
                    tauri::WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                        launch_window::note_scale(*scale_factor)
                    }
                    // Alt+F4 / 系统关闭同样按「关窗即退出后台」处理，避免留下只有声音的进程。
                    tauri::WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        launch_window::request_close(window.app_handle());
                    }
                    tauri::WindowEvent::Destroyed => {
                        launch_window::on_destroyed(window.app_handle())
                    }
                    _ => {}
                }
            }
            if window.label() == "desktop-lyrics" {
                match event {
                    tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_) => {
                        commands::desktop_lyrics::save_position_deferred(window, &state)
                    }
                    tauri::WindowEvent::ScaleFactorChanged { .. } => {
                        if let Some(webview) =
                            window.app_handle().get_webview_window("desktop-lyrics")
                        {
                            // DPI 变化很少见，但同样不能在事件循环上同步读 redb。
                            let db = state.db.clone();
                            let settings_lock = state.settings_lock.clone();
                            std::thread::spawn(move || {
                                let Ok(_guard) = settings_lock.try_lock() else {
                                    return;
                                };
                                let settings = Settings::load(&db);
                                let desktop = settings.desktop_lyrics.clone();
                                let bilingual = settings.lyric_mode == "bilingual";
                                let target = webview.clone();
                                let _ = webview.app_handle().run_on_main_thread(move || {
                                    if let Err(error) = commands::desktop_lyrics::recover_position(
                                        &target, &desktop, bilingual,
                                    ) {
                                        eprintln!("桌面歌词位置恢复失败：{error}");
                                    }
                                });
                            });
                        }
                    }
                    tauri::WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        commands::desktop_lyrics::close(window.app_handle(), &state);
                    }
                    _ => {}
                }
            }
            if let tauri::WindowEvent::DragDrop(event) = event {
                if let Ok(mut drop) = state.native_drop.lock() {
                    match event {
                        tauri::DragDropEvent::Enter { .. } | tauri::DragDropEvent::Over { .. } => {
                            drop.active = true
                        }
                        tauri::DragDropEvent::Leave => drop.active = false,
                        tauri::DragDropEvent::Drop { paths, .. } => {
                            drop.active = false;
                            drop.paths
                                .extend(paths.iter().map(|p| p.to_string_lossy().to_string()));
                        }
                        _ => {}
                    }
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::video::open_video,
            commands::video::control_video,
            commands::video::video_snapshot,
            commands::video::video_history,
            commands::video::bind_video_subtitle,
            commands::video::pick_subtitle,
            commands::video::pick_video_files,
            commands::video::index_video_files,
            video_window::open_video_window,
            video_window::close_video_window,
            video_window::return_video_window,
            video_window::video_window_ready,
            video_window::video_window_open,
            launch_window::show_launch_window,
            launch_window::hide_launch_window,
            launch_window::close_launch_window,
            launch_window::launch_window_open_main,
            launch_window::launch_window_take_files,
            launch_window::launch_window_active,
            launch_window::launch_window_video_ready,
            launch_window::launch_window_set_fullscreen,
            system_controls::show_main,
            system_controls::show_main_window,
            system_controls::exit_app,
            system_controls::tray_action,
            system_controls::tray_recover_lyrics,
            system_controls::hide_tray_panel,
            system_controls::set_shortcut_capture,
            game_mode::get_fullscreen_game,
            foreground_watch::get_foreground_cover,
            mem_probe::mem_report,
            commands::playback::playback_action,
            commands::metadata_batch::start_metadata_batch,
            commands::metadata_batch::metadata_batch_progress,
            commands::metadata_batch::cancel_metadata_batch,
            commands::decrypt::decrypt_info,
            commands::decrypt::get_decrypt_progress,
            commands::decrypt::cancel_decrypt,
            commands::decrypt::start_decrypt,
            commands::decrypt::pick_encrypted_files,
            commands::video_shell::take_open_files,
            commands::video_shell::video_thumbnail,
            commands::video_shell::set_video_thumbnail,
            commands::video_shell::reset_video_thumbnail,
            commands::video_shell::video_resolution,
            commands::integration::integration_status,
            commands::integration::register_player,
            commands::integration::unregister_player,
            commands::integration::cleanup_legacy,
            commands::integration::open_default_apps,
            commands::integration::open_external_url,
            commands::integration::format_capabilities,
            commands::video_compat::start_video_compat,
            commands::video_compat::video_compat_progress,
            commands::video_compat::cancel_video_compat,
            commands::video_compat::clear_video_cache,
            local_update::inspect_local_update,
            local_update::install_local_update,
            local_update::local_update_status,
            commands::media::scan_videos,
            commands::media::get_videos,
            commands::media::bind_mv,
            commands::media::forget_video,
            commands::media::pick_video,
            commands::media::prepare_video,
            commands::media::get_ranking,
            commands::library::get_missing_tracks,
            commands::library::repair_library,
            commands::library::tidy_library,
            commands::library::path_status,
            commands::library::copy_path,
            commands::appearance::set_window_opacity,
            commands::appearance::import_background,
            commands::appearance::appearance_status,
            commands::appearance::open_sound_settings,
            commands::appearance::get_sound_diagnostics,
            commands::desktop_lyrics::set_desktop_lyrics,
            commands::desktop_lyrics::move_desktop_lyrics,
            commands::desktop_lyrics::open_desktop_lyrics_settings,
            commands::desktop_lyrics::desktop_lyrics_toolbar_rect,
            commands::clipping::clip_audio,
            commands::clipping::open_clip_session,
            commands::clipping::close_clip_session,
            commands::clipping::load_clip_waveform,
            commands::clipping::clip_bounds,
            commands::clipping::preview_clip,
            commands::lyrics::import_lyrics,
            commands::playlists::edit_playlist,
            // 资料库
            commands::library::scan_folder,
            commands::library::scan_files,
            commands::library::cancel_scan,
            commands::library::get_tracks,
            commands::library::get_track,
            commands::library::remove_track,
            commands::library::remove_tracks,
            commands::library::remove_folder,
            commands::library::get_albums,
            commands::library::get_artists,
            commands::library::search_tracks,
            commands::library::track_count,
            commands::library::pick_folder,
            commands::library::pick_files,
            commands::library::reveal_in_file_manager,
            commands::library::get_scan_progress,
            commands::library::get_native_drop,
            commands::library::classify_paths,
            commands::library::relocate_track,
            commands::library::backfill_audio_fingerprints,
            commands::loudness::get_loudness_status,
            commands::loudness::scan_loudness,
            // 播放
            commands::playback::play_tracks,
            commands::playback::play_path,
            commands::playback::enqueue,
            commands::playback::play_next,
            commands::playback::queue_jump,
            commands::playback::queue_remove,
            commands::playback::queue_clear_upcoming,
            commands::playback::pause,
            commands::playback::resume,
            commands::playback::toggle,
            commands::playback::stop,
            commands::playback::next,
            commands::playback::prev,
            commands::playback::seek,
            commands::playback::set_volume,
            commands::playback::set_muted,
            commands::playback::set_mode,
            commands::playback::set_speed,
            commands::playback::set_eq,
            commands::playback::set_crossfade,
            commands::playback::set_gapless,
            commands::playback::set_ab_loop,
            commands::playback::mark_ab_a,
            commands::playback::mark_ab_b,
            commands::playback::set_sleep_timer,
            commands::playback::get_player_state,
            commands::playback::get_spectrum,
            commands::playback::output_sample_rate,
            commands::playback::export_audio_diagnostics,
            commands::playback::analyze_audio_lossless,
            // 播放列表
            commands::playlists::get_playlists,
            commands::playlists::get_playlist,
            commands::playlists::create_playlist,
            commands::playlists::create_smart_playlist,
            commands::playlists::refresh_smart_playlist,
            commands::playlists::preview_smart_rule,
            commands::playlists::describe_smart_rule,
            commands::playlists::rename_playlist,
            commands::playlists::delete_playlist,
            commands::playlists::add_to_playlist,
            commands::playlists::remove_from_playlist,
            commands::playlists::reorder_playlist,
            commands::playlists::clear_playlist,
            // 歌词
            commands::lyrics::get_lyrics,
            commands::lyrics::save_lyrics_file,
            commands::lyrics::parse_lrc_text,
            commands::lyrics::to_lrc_text,
            commands::lyrics::search_lyrics,
            commands::lyrics::download_lyrics,
            commands::lyrics::store_lyrics,
            commands::lyrics::set_lyrics_delay,
            commands::lyrics::adjust_lyrics_delay,
            commands::lyrics::export_lyrics,
            commands::exports::save_export_file,
            commands::exports::cover_data_url,
            commands::eq::export_eq_presets,
            commands::eq::import_eq_presets,
            commands::eq::eq_autoeq_search,
            commands::eq::eq_autoeq_profile,
            commands::wallpaper::scan_wallpapers,
            commands::wallpaper::import_wallpaper,
            commands::wallpaper::remove_wallpaper_file,
            commands::scene::prepare_scene_wallpaper,
            commands::scene::remove_scene_wallpaper,
            commands::cache::cache_report,
            commands::cache::clean_cache,
            commands::lyrics::list_lyrics_versions,
            commands::lyrics::set_lyrics_choice,
            commands::lyrics::delete_lyrics_version,
            // 插件管理
            commands::settings::plugins_toggle,
            commands::settings::plugins_import,
            commands::settings::plugins_open_dir,
            // 元数据与统计
            commands::metadata::get_tags,
            commands::metadata::get_artist_meta,
            commands::metadata::set_artist_meta,
            commands::metadata::fetch_artist_info,
            commands::covers::search_covers,
            commands::covers::set_track_cover,
            commands::covers::import_track_cover,
            commands::covers::pick_cover_image,
            commands::covers::set_playlist_cover,
            commands::covers::set_playlist_cover_from_track,
            commands::covers::clear_playlist_cover,
            commands::covers::set_playlist_track_cover,
            commands::metadata::write_tags,
            commands::metadata::set_rating,
            commands::metadata::set_favorite,
            commands::metadata::set_favorites_batch,
            commands::metadata::get_stats,
            commands::metadata::get_all_stats,
            // 网络与扩展
            commands::network::dlna_discover,
            commands::network::dlna_cast,
            commands::network::dlna_stop,
            commands::network::dlna_pause,
            commands::network::dlna_resume,
            commands::network::dlna_set_volume,
            commands::network::lan_ip,
            commands::network::cast_server_port,
            commands::network::mount_smb,
            commands::network::unmount_share,
            commands::network::scan_mount,
            // 设置
            commands::fir::pick_fir_correction,
            commands::fir::apply_fir_correction,
            commands::fir::clear_fir_correction,
            commands::fir::fir_correction_status,
            commands::settings::get_settings,
            commands::settings::save_settings,
            commands::settings::patch_settings,
            commands::settings::add_music_folder,
            commands::settings::remove_music_folder,
            commands::settings::list_audio_devices,
            commands::settings::list_audio_devices_detailed,
            commands::settings::current_output_device,
            commands::settings::plugins_available,
            commands::settings::plugins_has_capability,
            commands::settings::plugins_info,
            commands::settings::switch_output_mode,
            commands::settings::reconnect_audio_output,
            commands::settings::audio_output_status,
            commands::settings::app_data_dir,
            // 资料包
            data_package::data_package_info,
            data_package::export_data_package,
            data_package::import_data_package,
            data_package::data_package_progress,
            data_package::cancel_data_package,
            data_package::open_data_dir,
            commands::settings::covers_dir,
            commands::settings::is_silent_mode,
            commands::settings::set_viz_enabled,
            commands::settings::viz_enabled,
            commands::settings::engine_info,
            commands::settings::eq_catalog,
            commands::settings::eq_frequencies,
            commands::settings::new_uuid,
        ])
        .build(context)
        .expect("error while building sonora")
        .run(|app, event| {
            if let tauri::RunEvent::ExitRequested { api, .. } = event {
                if !shutdown::ready(app) {
                    api.prevent_exit();
                    shutdown::request(app);
                }
            }
        });
}
