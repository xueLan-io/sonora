use super::*;

fn state(title: &str) -> TrayState {
    TrayState {
        title: title.into(),
        playing: false,
        enabled: true,
    }
}

#[test]
fn tray_actions_only_map_known_transport_commands() {
    assert!(matches!(tray_transport("prev"), Some(EngineCommand::Prev)));
    assert!(matches!(tray_transport("toggle"), Some(EngineCommand::Toggle)));
    assert!(matches!(tray_transport("next"), Some(EngineCommand::Next)));
    assert!(tray_transport("show").is_none());
    assert!(tray_transport("").is_none());
}

#[test]
fn pending_updates_coalesce_and_track_structured_identity() {
    let mut updates = TrayUpdates::default();
    assert!(updates.submit(state("first")));
    assert!(!updates.submit(state("second")));
    assert!(!updates.submit(state("latest")));
    assert_eq!(updates.take().unwrap().title, "latest");
    assert!(!updates.submit(state("latest")));
    assert!(updates.submit(state("next")));
    assert!(!updates.submit(state("latest")));
    assert_eq!(updates.take().unwrap().title, "latest");
    assert!(!updates.scheduled);
}

#[cfg(windows)]
#[test]
#[ignore = "opens an isolated native Tauri window; run alone with an external timeout"]
fn native_tray_updates_do_not_wait_for_busy_ui_and_hidden_window_restores() {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    };
    use std::time::Duration;
    use tauri::{Emitter, Listener};

    let profile =
        std::env::temp_dir().join(format!("sonora-tray-regression-{}", std::process::id()));
    std::fs::create_dir_all(&profile).unwrap();
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows.clear();
    context.config_mut().identifier = "com.sonora.tray-regression".into();
    let app = tauri::Builder::default()
        .any_thread()
        .manage(crate::shutdown::Shutdown::default())
        .setup(move |app| {
            tauri::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::External("about:blank".parse().unwrap()),
            )
            .title("Sonora tray regression")
            .data_directory(profile)
            .visible(false)
            .additional_browser_args(crate::commands::desktop_lyrics::BROWSER_ARGS)
            .build()?;
            setup_tray(app.handle()).map_err(std::io::Error::other)?;
            Ok(())
        })
        .build(context)
        .unwrap();
    let (done, done_wait) = mpsc::channel();
    let started = Arc::new(AtomicBool::new(false));
    let completed = Arc::new(AtomicBool::new(false));
    let run_started = started.clone();
    let result = completed.clone();
    let code = app.run_return(move |app, event| {
        if let tauri::RunEvent::Ready = event {
            if run_started.swap(true, Ordering::SeqCst) {
                return;
            }
            let app = app.clone();
            let done = done.clone();
            let result = result.clone();
            std::thread::spawn(move || {
                // Hold the UI task until publication finishes. Synchronous setters
                // would wait on this task and time out instead of making progress.
                let (entered, entered_wait) = mpsc::channel();
                let (release, release_wait) = mpsc::channel();
                app.run_on_main_thread(move || {
                    entered.send(()).unwrap();
                    let _ = release_wait.recv_timeout(Duration::from_secs(5));
                })
                .unwrap();
                entered_wait.recv_timeout(Duration::from_secs(5)).unwrap();
                let (published, published_wait) = mpsc::channel();
                let publisher = app.clone();
                std::thread::spawn(move || {
                    for n in 0..500 {
                        let state = crate::models::PlayerState {
                            playing: n % 2 == 0,
                            queue: vec![format!("qa-{n}")],
                            ..Default::default()
                        };
                        publisher.emit("player-state", state).unwrap();
                    }
                    published.send(()).unwrap();
                });
                let publish_result = published_wait.recv_timeout(Duration::from_secs(2));
                release.send(()).unwrap();
                if publish_result.is_err() {
                    done.send(Err("state publication waited for the UI thread"))
                        .unwrap();
                    app.exit(1);
                    return;
                }
                let (heartbeat, heartbeat_wait) = mpsc::channel();
                let window_app = app.clone();
                app.run_on_main_thread(move || {
                    let window = window_app.get_webview_window("main").unwrap();
                    for _ in 0..20 {
                        window.hide().unwrap();
                        show(&window_app);
                    }
                    heartbeat.send(window.is_visible().unwrap()).unwrap();
                })
                .unwrap();
                let restored = heartbeat_wait.recv_timeout(Duration::from_secs(10));
                if restored != Ok(true) {
                    done.send(Err("hidden window could not restore during tray updates"))
                        .unwrap();
                    app.exit(1);
                    return;
                }
                app.once("tauri://destroyed", |_| {});
                result.store(true, Ordering::SeqCst);
                done.send(Ok(())).unwrap();
                // Repeated requests must share one background cleanup and exit.
                exit(&app);
                exit(&app);
            });
        }
        if let tauri::RunEvent::ExitRequested { api, .. } = event {
            if !crate::shutdown::ready(app) {
                api.prevent_exit();
                crate::shutdown::request(app);
            }
        }
    });
    assert_eq!(code, 0);
    done_wait
        .recv_timeout(Duration::from_secs(2))
        .unwrap()
        .unwrap();
    assert!(completed.load(Ordering::SeqCst));
}
