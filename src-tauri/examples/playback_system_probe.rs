//! Read/operate only the explicitly named QA application's Windows media session.
#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use windows::Media::Control::GlobalSystemMediaTransportControlsSessionManager as Manager;
    let _apartment = sonora_lib::audio::output::OutputApartment::enter();
    let args: Vec<_> = std::env::args().collect();
    let action = args.get(1).map(String::as_str).unwrap_or("list");
    let sessions = Manager::RequestAsync()?.join()?.GetSessions()?;
    let mut found = false;
    for n in 0..sessions.Size()? {
        let session = sessions.GetAt(n)?;
        let source = session.SourceAppUserModelId()?.to_string();
        if !source.to_ascii_lowercase().contains("playbackqa") {
            continue;
        }
        found = true;
        let media = session.TryGetMediaPropertiesAsync()?.join()?;
        println!(
            "QA source={source}; title={}; state={:?}; thumbnail={}",
            media.Title()?,
            session.GetPlaybackInfo()?.PlaybackStatus()?,
            media.Thumbnail().is_ok()
        );
        let result = match action {
            "play" => session.TryPlayAsync()?.join()?,
            "pause" => session.TryPauseAsync()?.join()?,
            "next" => session.TrySkipNextAsync()?.join()?,
            "prev" => session.TrySkipPreviousAsync()?.join()?,
            "list" => true,
            _ => panic!("Unknown QA action"),
        };
        assert!(result, "Windows rejected QA media action");
    }
    assert!(
        found,
        "No explicitly named PlaybackQA media session; real sessions were left alone"
    );
    Ok(())
}
#[cfg(not(windows))]
fn main() {}
