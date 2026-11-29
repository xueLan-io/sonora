//! Regression: every webview sharing a user data folder must carry the exact
//! browser arguments of the running browser process; a mismatched window is
//! rejected with 0x8007139F, which silently killed the desktop lyrics overlay
//! in 0.5.11 (76c63a9 added GPU arguments to the main window only).
#[cfg(windows)]
#[test]
#[ignore = "creates real WebView2 windows; run alone with an external timeout"]
fn dynamic_windows_carry_main_window_browser_args_on_shared_user_data_folder() {
    use std::sync::mpsc;
    use std::time::Duration;

    let profile =
        std::env::temp_dir().join(format!("sonora-webview-args-{}", std::process::id()));
    std::fs::create_dir_all(&profile).unwrap();
    // Mirrors run(): the portable build points every webview at one folder via
    // the process-wide WebView2 environment variable, not per-window overrides.
    std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", &profile);
    let mut context = tauri::generate_context!();
    context.config_mut().app.windows.clear();
    context.config_mut().identifier = "com.sonora.webview-args-regression".into();
    let app = tauri::Builder::default()
        .any_thread()
        .setup(move |app| {
            // Stands in for the config-defined main window.
            tauri::WebviewWindowBuilder::new(
                app,
                "anchor",
                tauri::WebviewUrl::External("about:blank".parse().unwrap()),
            )
            .visible(false)
            .additional_browser_args(crate::commands::desktop_lyrics::BROWSER_ARGS)
            .build()?;
            Ok(())
        })
        .build(context)
        .unwrap();
    let (done, done_wait) = mpsc::channel();
    let code = app.run_return(move |app, event| {
        if let tauri::RunEvent::Ready = event {
            let app = app.clone();
            let done = done.clone();
            std::thread::spawn(move || {
                // Mirrors the 0.5.11 startup sequence: "mismatched" is the
                // desktop lyrics overlay before the fix, "matched" after it.
                let mismatched = tauri::WebviewWindowBuilder::new(
                    &app,
                    "mismatched",
                    tauri::WebviewUrl::External("about:blank".parse().unwrap()),
                )
                .visible(false)
                .build();
                let matched = tauri::WebviewWindowBuilder::new(
                    &app,
                    "matched",
                    tauri::WebviewUrl::External("about:blank".parse().unwrap()),
                )
                .visible(false)
                .additional_browser_args(crate::commands::desktop_lyrics::BROWSER_ARGS)
                .build();
                let mismatched = mismatched.map(|_| ()).map_err(|e| e.to_string());
                let matched = matched.map(|_| ()).map_err(|e| e.to_string());
                done.send((mismatched, matched)).unwrap();
                app.exit(0);
            });
        }
    });
    assert_eq!(code, 0);
    let (mismatched, matched) =
        done_wait.recv_timeout(Duration::from_secs(60)).unwrap();
    assert!(
        mismatched.as_ref().is_err()
            && mismatched
                .as_ref()
                .unwrap_err()
                .to_lowercase()
                .contains("8007139f"),
        "default-args window must fail with 0x8007139F, got: {mismatched:?}"
    );
    assert!(
        matched.is_ok(),
        "matching-args window must succeed, got: {matched:?}"
    );
}
