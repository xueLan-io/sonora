#[path = "support/flac_fixture.rs"]
mod fixture;
use sonora_lib::audio::{clip, clip_preview, decoder::SourceDecoder};
use std::{
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
};

struct Workspace(PathBuf);
static WORKSPACE_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
impl Workspace {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "sonora-workbench-{}-{}-{}",
            std::process::id(),
            WORKSPACE_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
fn wav(path: &Path, rate: u32, seconds: u32) {
    let samples = rate * seconds;
    let mut bytes = b"RIFF".to_vec();
    bytes.extend((36 + samples * 4).to_le_bytes());
    bytes.extend(b"WAVEfmt ");
    bytes.extend(16u32.to_le_bytes());
    bytes.extend(1u16.to_le_bytes());
    bytes.extend(2u16.to_le_bytes());
    bytes.extend(rate.to_le_bytes());
    bytes.extend((rate * 4).to_le_bytes());
    bytes.extend(4u16.to_le_bytes());
    bytes.extend(16u16.to_le_bytes());
    bytes.extend(b"data");
    bytes.extend((samples * 4).to_le_bytes());
    for i in 0..samples {
        let value = if i < rate / 4 { 0i16 } else { 20000 };
        bytes.extend(value.to_le_bytes());
        bytes.extend((-value).to_le_bytes());
    }
    std::fs::write(path, bytes).unwrap();
}
fn decode(path: &Path) -> Vec<f32> {
    let mut decoder = SourceDecoder::open(path).unwrap();
    let mut pcm = Vec::new();
    while !decoder.is_finished() {
        decoder.decode(&mut pcm, 4).unwrap();
    }
    assert_eq!(decoder.skipped_packets(), 0);
    pcm
}
#[test]
fn waveform_measures_real_silence_and_stereo_peaks_and_proxy_is_sample_aligned() {
    let dir = Workspace::new();
    let source = dir.0.join("source.wav");
    wav(&source, 8000, 1);
    let before = std::fs::read(&source).unwrap();
    let proxy = dir.0.join("proxy.wav");
    let cancel = AtomicBool::new(false);
    let wave = clip_preview::prepare(&source, &proxy, 1000, &cancel).unwrap();
    assert_eq!(wave.sample_rate, 8000);
    assert_eq!(wave.channels, 2);
    assert_eq!(wave.frames, 8000);
    assert_eq!(wave.duration_ms, 1000.0);
    assert!(wave.peaks[..1999].iter().all(|&peak| peak == 0.0));
    assert!(wave.peaks[2001..].iter().all(|&peak| peak > 0.6));
    let segment = dir.0.join("segment.wav");
    clip_preview::segment(&proxy, &segment, &wave, 301, 509, &cancel).unwrap();
    let selected = decode(&segment);
    assert_eq!(selected.len(), (509 - 301) * 8 * 2);
    assert_eq!(selected, decode(&proxy)[301 * 8 * 2..509 * 8 * 2]);
    assert_eq!(std::fs::read(&source).unwrap(), before);
    assert!(clip_preview::prepare(&source, &source, 1000, &cancel).is_err());
    assert_eq!(std::fs::read(&source).unwrap(), before);
}
#[test]
fn unreliable_duration_tags_do_not_lose_duration_or_grow_peak_memory_without_bound() {
    let dir = Workspace::new();
    let source = dir.0.join("long.wav");
    wav(&source, 48000, 3);
    let proxy = dir.0.join("proxy.wav");
    let wave = clip_preview::prepare(&source, &proxy, 1, &AtomicBool::new(false)).unwrap();
    assert_eq!(wave.frames, 144000);
    assert_eq!(wave.duration_ms, 3000.0);
    assert!(wave.peaks.len() <= 65536);
    assert!(wave.frames_per_peak > 1);
    assert_eq!(
        wave.peaks.iter().copied().fold(0.0f32, f32::max),
        20000.0 / 32768.0
    );
}
#[test]
fn cancellation_and_bad_ranges_leave_no_partial_preview_or_modified_source() {
    let dir = Workspace::new();
    let source = dir.0.join("source.wav");
    wav(&source, 8000, 1);
    let output = dir.0.join("cancelled.wav");
    assert!(clip_preview::prepare(&source, &output, 1000, &AtomicBool::new(true)).is_err());
    assert!(!output.exists());
    let proxy = dir.0.join("proxy.wav");
    let wave = clip_preview::prepare(&source, &proxy, 1000, &AtomicBool::new(false)).unwrap();
    assert!(
        clip_preview::segment(&proxy, &output, &wave, 400, 600, &AtomicBool::new(true)).is_err()
    );
    assert!(!output.exists());
    assert!(
        clip_preview::segment(&proxy, &output, &wave, 900, 800, &AtomicBool::new(false)).is_err()
    );
    assert!(!output.exists());
}
#[test]
fn preflight_matches_export_boundaries_for_wav_flac_mp3_and_aac_without_modifying_input() {
    let dir = Workspace::new();
    let wav_path = dir.0.join("source.wav");
    wav(&wav_path, 44100, 3);
    let flac_path = dir.0.join("source.flac");
    fixture::write(
        &flac_path,
        44100,
        &fixture::signal(44100, 3.0, "stereo"),
        Some(1),
    );
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    for source in [
        wav_path,
        flac_path,
        fixtures.join("clip-cbr.mp3"),
        fixtures.join("clip-vbr.mp3"),
        fixtures.join("clip-lc.aac"),
    ] {
        let before = std::fs::read(&source).unwrap();
        let bounds = clip::inspect(&source, 901, 1903).unwrap();
        let output = dir.0.join(format!(
            "out-{}",
            source.file_name().unwrap().to_string_lossy()
        ));
        let report = clip::clip(&source, &output, 901, 1903).unwrap();
        assert_eq!(bounds.actual_start_ms, report.actual_start_ms);
        assert_eq!(bounds.actual_end_ms, report.actual_end_ms);
        assert_eq!(std::fs::read(&source).unwrap(), before);
        let proxy = dir.0.join(format!(
            "preview-{}.wav",
            source.file_name().unwrap().to_string_lossy()
        ));
        let wave = clip_preview::prepare(
            &output,
            &proxy,
            report.duration_ms.ceil() as u64,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert!(wave.frames > 0);
        assert!(!decode(&proxy).is_empty());
    }
}
