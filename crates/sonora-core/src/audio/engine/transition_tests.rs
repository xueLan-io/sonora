//! Drive actual decoding and the output callback without a wall-clock wait/device.
use super::*;
use crate::audio::io_bridge::RingIo;
use super::render::build_renderer;

fn play_chain(crossfade_ms: u32, rounds: usize) -> (Vec<String>, Vec<u64>, Vec<u64>) {
    let mut engine = super::tests::engine();
    let (producer, consumer, spectrum, _spectrum_consumer) = make_rings(OUT_RATE, 2);
    engine.producer = producer;
    let mut render = build_renderer(Box::new(RingIo::new(
        consumer,
        spectrum,
        engine.shared.clone(),
    )));
    let tracks: Vec<_> = (0..4)
        .map(|i| super::tests::playable_wav_duration(&format!("chain-{i}"), 9000 + i * 1000))
        .collect();
    for track in &tracks {
        engine.db.upsert_track(track).unwrap();
    }
    engine.handle_command(EngineCommand::SetCrossfade(crossfade_ms));
    engine.mode = "repeat-list".into();
    engine.handle_command(EngineCommand::Play {
        track: Box::new(tracks[0].clone()),
        queue: tracks.iter().map(|t| t.id.clone()).collect(),
        index: 0,
        start_ms: 0,
    });
    let mut rendered = vec![0.0; 480 * 2];
    let mut transitions = vec![tracks[0].id.clone()];
    let mut handoff_positions = Vec::new();
    let mut stale_after_eof = 0;
    // Multiple complete playlists, with the same 4-second ring as production.
    for _ in 0..rounds * 4500 {
        engine.fill_ring();
        engine.check_track_end();
        engine.emit_state();
        let state = engine.state_ref.lock().unwrap().clone();
        let id = state.track.as_ref().unwrap().id.clone();
        if transitions.last() != Some(&id) {
            transitions.push(id);
            handoff_positions.push(state.position_ms);
            stale_after_eof = 0;
        } else if engine.position_ms() > state.duration_ms + 500 {
            stale_after_eof += 10;
        }
        assert!(
            stale_after_eof < 100,
            "Audio is still being produced with stale track identity beyond EOF: {} at {} / {}ms",
            state.track.as_ref().unwrap().id,
            engine.position_ms(),
            state.duration_ms
        );
        render(&mut rendered);
        if transitions.len() > rounds * tracks.len() {
            break;
        }
    }
    let counts = tracks
        .iter()
        .map(|t| engine.db.stats(&t.id).unwrap().play_count)
        .collect();
    for track in tracks {
        std::fs::remove_file(track.path).unwrap();
    }
    (transitions, handoff_positions, counts)
}

#[test]
fn natural_crossfade_keeps_published_track_live_across_repeated_playlists() {
    let (transitions, positions, counts) = play_chain(1000, 3);
    let expected: Vec<_> = (0..=12).map(|i| format!("chain-{}", i % 4)).collect();
    assert_eq!(transitions, expected);
    assert!(
        positions
            .iter()
            .all(|&position| (950..=1050).contains(&position)),
        "The overlap must be retained at every handoff: {positions:?}"
    );
    assert!(counts.iter().all(|&count| count == 3 || count == 4));
}

#[test]
fn natural_non_crossfade_keeps_published_track_live_across_repeated_playlists() {
    let (transitions, positions, counts) = play_chain(0, 3);
    let expected: Vec<_> = (0..=12).map(|i| format!("chain-{}", i % 4)).collect();
    assert_eq!(transitions, expected);
    assert!(positions.iter().all(|&position| position < 100));
    assert!(counts.iter().all(|&count| count == 3 || count == 4));
}
