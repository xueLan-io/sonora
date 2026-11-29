#[path = "support/flac_fixture.rs"]
mod fixture;
use sonora_lib::audio::{clip, decoder::SourceDecoder};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

fn directory() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "sonora-native-clip-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
}
fn decode(path: &Path) -> Vec<f32> {
    let mut decoder = SourceDecoder::open(path).unwrap();
    let mut out = Vec::new();
    while !decoder.is_finished() {
        decoder.decode(&mut out, 1).unwrap();
    }
    assert_eq!(decoder.skipped_packets(), 0);
    out
}
fn wav(path: &Path) {
    let rate = 44100u32;
    let mut out = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 4).to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    let mut pcm = Vec::new();
    for row in fixture::signal(rate, 1.0, "stereo") {
        for value in row {
            pcm.extend_from_slice(&(value as i16).to_le_bytes());
        }
    }
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(pcm.len() as u32).to_le_bytes());
    out.extend(pcm);
    let length = out.len() as u32 - 8;
    out[4..8].copy_from_slice(&length.to_le_bytes());
    std::fs::write(path, out).unwrap();
}

#[test]
fn wav_is_sample_exact_and_never_overwrites_source_or_an_existing_file() {
    let dir = directory();
    let source = dir.join("source.wav");
    wav(&source);
    let before = std::fs::read(&source).unwrap();
    let output = dir.join("clip.wav");
    let report = clip::clip(&source, &output, 101, 308).unwrap();
    assert_eq!(std::fs::read(&source).unwrap(), before);
    assert!(report.actual_start_ms <= 101.0);
    assert!(report.actual_end_ms >= 308.0);
    let start = (report.actual_start_ms * 44.1).round() as usize;
    let end = (report.actual_end_ms * 44.1).round() as usize;
    assert_eq!(decode(&output), decode(&source)[start * 2..end * 2]);
    assert!(clip::clip(&source, &source, 0, 100).is_err());
    assert!(clip::clip(&source, &output, 0, 100).is_err());
    assert_eq!(std::fs::read(&source).unwrap(), before);
    assert!(clip::clip(&source, &dir.join("bad.wav"), 200, 100).is_err());
    assert!(!dir.join("bad.wav").exists());
}

#[test]
fn flac_frame_rewrite_preserves_selected_decoded_samples_and_source_for_all_stereo_modes() {
    let dir = directory();
    for assignment in [1, 8, 9, 10] {
        let source = dir.join(format!("source-{assignment}.flac"));
        let pcm = fixture::signal(44100, 1.0, "stereo");
        fixture::write(&source, 44100, &pcm, Some(assignment));
        let before = std::fs::read(&source).unwrap();
        let output = dir.join(format!("clip-{assignment}.flac"));
        let report = clip::clip(&source, &output, 201, 688).unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), before);
        assert!(report.actual_start_ms <= 201.0 && report.actual_end_ms >= 688.0);
        let start = (report.actual_start_ms * 44.1).round() as usize;
        let end = (report.actual_end_ms * 44.1).round() as usize;
        assert_eq!(decode(&output), decode(&source)[start * 2..end * 2]);
    }
}

#[test]
fn mp3_cbr_vbr_and_aac_adts_copy_original_compressed_frames_and_play() {
    let dir = directory();
    for name in ["clip-cbr.mp3", "clip-vbr.mp3", "clip-lc.aac"] {
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name);
        let original = std::fs::read(&source)
            .expect("Run scripts/prepare-clip-fixtures.ps1 during final verification");
        let output = dir.join(name);
        let report = clip::clip(&source, &output, 900, 1900).unwrap();
        assert_eq!(std::fs::read(&source).unwrap(), original);
        assert!(report.actual_start_ms <= 900.0 && report.actual_end_ms >= 1900.0);
        assert!(decode(&output).len() > 44100);
        let copied = compressed_frames(&std::fs::read(&output).unwrap(), name.ends_with(".aac"));
        let originals = compressed_frames(&original, name.ends_with(".aac"));
        assert!(!copied.is_empty());
        assert!(
            originals
                .windows(copied.len())
                .any(|slice| slice == copied.as_slice()),
            "selected encoded frames changed in {name}"
        );
        let joined = copied.concat();
        if name.ends_with(".aac") {
            assert_eq!(
                format!("{:x}", Sha256::digest(joined)),
                report.selected_data_sha256
            );
        }
    }
}

#[test]
fn malformed_and_unsupported_containers_leave_no_output() {
    let dir = directory();
    for (name, data) in [
        ("broken.wav", b"RIFF\0\0\0\0WAVE".as_slice()),
        ("broken.mp3", b"\xff\xfb\x90"),
        ("broken.flac", b"fLaC"),
        ("broken.aac", b"\xff\xf1\x50"),
        ("file.m4a", b"\0\0\0\x18ftypM4A "),
    ] {
        let source = dir.join(name);
        std::fs::write(&source, data).unwrap();
        let output = dir.join(format!("out-{name}"));
        assert!(clip::clip(&source, &output, 0, 100).is_err());
        assert!(!output.exists());
        assert_eq!(std::fs::read(source).unwrap(), data);
    }
}

fn compressed_frames(bytes: &[u8], aac: bool) -> Vec<Vec<u8>> {
    let mut at = if bytes.starts_with(b"ID3") {
        10 + bytes[6..10]
            .iter()
            .fold(0usize, |n, b| (n << 7) | *b as usize)
    } else {
        0
    };
    let mut frames = Vec::new();
    while at + 7 <= bytes.len() {
        if bytes[at..].starts_with(b"TAG") {
            break;
        }
        let h = &bytes[at..];
        let (size, is_meta) = if aac {
            (
                (((h[3] & 3) as usize) << 11) | ((h[4] as usize) << 3) | (h[5] as usize >> 5),
                false,
            )
        } else {
            let version = (h[1] >> 3) & 3;
            let mono = h[3] >> 6 == 3;
            let side = if version == 3 {
                if mono {
                    17
                } else {
                    32
                }
            } else if mono {
                9
            } else {
                17
            };
            let offset = 4 + if h[1] & 1 == 0 { 2 } else { 0 } + side;
            let rate = [44100, 48000, 32000][((h[2] >> 2) & 3) as usize]
                / if version == 3 {
                    1
                } else if version == 2 {
                    2
                } else {
                    4
                };
            let bitrate = if version == 3 {
                [
                    0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 0,
                ]
            } else {
                [
                    0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160, 0,
                ]
            };
            (
                (if version == 3 { 144 } else { 72 }) * bitrate[(h[2] >> 4) as usize] * 1000 / rate
                    + ((h[2] >> 1) & 1) as usize,
                h.get(offset..offset + 4)
                    .is_some_and(|v| v == b"Xing" || v == b"Info")
                    || h.get(36..40) == Some(b"VBRI"),
            )
        };
        assert!(size >= 7 && at + size <= bytes.len());
        if !is_meta {
            frames.push(bytes[at..at + size].to_vec());
        }
        at += size;
    }
    frames
}
