#[path = "support/flac_fixture.rs"]
mod fixture;
use sonora_lib::audio::pipeline::TrackPipeline;
use std::path::PathBuf;

fn directory(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!("sonora-flac-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&path).unwrap();
    path
}
fn pull(path: &std::path::Path, rate: u32, chunk: usize) -> Vec<f32> {
    let mut pipe = TrackPipeline::open(path, rate, 1.0).unwrap();
    let mut out = Vec::new();
    for _ in 0..10000 {
        pipe.pull(&mut out, chunk).unwrap();
        if pipe.is_drained() {
            return out;
        }
    }
    panic!("pipeline did not drain");
}
#[test]
fn flac_stereo_pcm_matches_known_samples_for_all_stereo_assignments() {
    let dir = directory("exact");
    let pcm = fixture::signal(44100, 0.2, "stereo");
    for assignment in [1, 8, 9, 10] {
        let path = dir.join(format!("stereo-{assignment}.flac"));
        fixture::write(&path, 44100, &pcm, Some(assignment));
        let out = pull(&path, 44100, 113);
        assert_eq!(out.len(), pcm.len() * 2);
        let max_error = out
            .iter()
            .zip(pcm.iter().flatten())
            .map(|(a, b)| (*a - *b as f32 / 32768.0).abs())
            .fold(0.0f32, f32::max);
        assert!(max_error < 1e-7, "assignment {assignment}: {max_error}");
    }
}
#[test]
fn flac_resampling_preserves_channel_separation_and_opposite_phase() {
    let dir = directory("separation");
    for rate in [44100, 48000, 96000] {
        for kind in ["left", "right", "opposite", "stereo"] {
            let pcm = fixture::signal(rate, 0.2, kind);
            let path = dir.join(format!("{rate}-{kind}.flac"));
            fixture::write(&path, rate, &pcm, None);
            let out = pull(&path, 48000, 127);
            assert!(
                (out.len() as isize - 9600 * 2).abs() <= 4,
                "length {}",
                out.len()
            );
            for frame in out.chunks_exact(2) {
                if kind == "left" {
                    assert!(frame[1].abs() < 1e-8);
                }
                if kind == "right" {
                    assert!(frame[0].abs() < 1e-8);
                }
                if kind == "opposite" {
                    assert!((frame[0] + frame[1]).abs() < 1e-7);
                }
            }
            let steady = &out[200..out.len() - 200];
            let rms = (steady.iter().map(|x| (*x as f64).powi(2)).sum::<f64>()
                / steady.len() as f64)
                .sqrt();
            assert!(rms > 0.1 && rms < 0.4, "{rate}/{kind}: rms {rms}");
        }
    }
}
#[test]
fn flac_mono_produces_two_identical_output_channels_at_correct_duration() {
    let dir = directory("mono");
    let pcm = fixture::signal(44100, 0.2, "mono");
    let path = dir.join("mono.flac");
    fixture::write(&path, 44100, &pcm, None);
    let out = pull(&path, 48000, 113);
    assert!(
        (out.len() as isize - 9600 * 2).abs() <= 4,
        "mono must duplicate frames before stereo output: {} samples",
        out.len()
    );
    assert!(out.chunks_exact(2).all(|f| (f[0] - f[1]).abs() < 1e-8));
}

#[test]
fn flac_chunk_sizes_match_and_seek_does_not_reuse_old_pcm() {
    let dir = directory("chunks");
    let pcm = fixture::signal(44100, 0.2, "left");
    let path = dir.join("left.flac");
    fixture::write(&path, 44100, &pcm, None);
    let tiny = pull(&path, 48000, 1);
    let batch = pull(&path, 48000, 8192);
    assert_eq!(tiny, batch);
    let mut pipe = TrackPipeline::open(&path, 48000, 1.0).unwrap();
    let mut prefix = Vec::new();
    pipe.pull(&mut prefix, 2000).unwrap();
    pipe.seek_ms(0).unwrap();
    let mut again = Vec::new();
    pipe.pull(&mut again, 2000).unwrap();
    assert_eq!(prefix, again);
    let pcm: Vec<_> = pcm.into_iter().map(|p| vec![p[0], 0, 100]).collect();
    let surround = dir.join("surround.flac");
    fixture::write(&surround, 44100, &pcm, None);
    assert!(
        TrackPipeline::open(&surround, 48000, 1.0).is_err(),
        "unknown speaker layout must not enter stereo ring"
    );
}

#[test]
fn diagnostic_export_retains_input_hash_and_writes_playable_measurements() {
    use sonora_lib::audio::{decoder::SourceDecoder, diagnostics};
    let dir = directory("export");
    let pcm = fixture::signal(44100, 0.2, "opposite");
    let path = dir.join("phase.flac");
    fixture::write(&path, 44100, &pcm, None);
    let before = diagnostics::file_hash(&path).unwrap();
    let output = dir.join("report");
    let report = diagnostics::export(&path, &output, Some("test-only device label")).unwrap();
    assert_eq!(before, diagnostics::file_hash(&path).unwrap());
    assert_eq!(report["input_unchanged"], true);
    assert_eq!(report["configured_output"]["device_capture"], false);
    assert!((report["source"]["lr_correlation"].as_f64().unwrap() + 1.0).abs() < 1e-8);
    assert!(report["pre_device"]["mid_rms"].as_f64().unwrap() < 1e-8);
    for name in ["source-decoded.wav", "pre-device-48000.wav"] {
        let mut decoder = SourceDecoder::open(&output.join(name)).unwrap();
        let mut samples = Vec::new();
        while !decoder.is_finished() {
            decoder.decode(&mut samples, 1).unwrap();
        }
        assert_eq!(decoder.channels(), 2);
        assert!(samples.len() >= pcm.len() * 2);
    }
    assert!(
        diagnostics::export(&path, &output, None).is_err(),
        "existing export must not be overwritten"
    );
}
