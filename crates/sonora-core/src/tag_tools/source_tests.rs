use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "sonora_source_test_{}_{}_{}",
            std::process::id(),
            nonce,
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, bytes: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn document(text: &str) -> DecodedLrc {
    DecodedLrc {
        text: text.to_string(),
        encoding: "UTF-8".into(),
        guessed: false,
        warnings: Vec::new(),
    }
}

fn lanes(roles: &[&str]) -> Vec<String> {
    roles.iter().map(|role| role.to_string()).collect()
}

#[test]
fn utf8_and_bom_preserve_all_line_endings_and_inner_bom() {
    let dir = TestDir::new();
    let text = "[ti:歌名]\r\n[00:01.00]漢字かな\r[00:02.00]你好\n\u{feff}inside";
    let plain = dir.write("plain.lrc", text);
    let decoded = read_document(&plain, None).unwrap();
    assert_eq!(decoded.text, text);
    assert_eq!(decoded.encoding, "UTF-8");
    assert!(!decoded.guessed);
    assert!(decoded.warnings.is_empty());
    let bom = dir.write(
        "bom.lrc",
        [b"\xef\xbb\xbf".as_slice(), text.as_bytes()].concat(),
    );
    assert_eq!(read_document(&bom, None).unwrap().text, text);
    assert_eq!(read_document(&bom, Some("utf8")).unwrap().text, text);
    let doubled = dir.write("two-boms.lrc", b"\xef\xbb\xbf\xef\xbb\xbf");
    assert_eq!(read_document(&doubled, None).unwrap().text, "\u{feff}");
    let replacement_literal = dir.write("literal.lrc", "[00:01.00]\u{fffd}");
    assert_eq!(
        read_document(&replacement_literal, None).unwrap().text,
        "[00:01.00]\u{fffd}"
    );
}

#[test]
fn utf16_le_and_be_are_strict_and_bom_driven() {
    let dir = TestDir::new();
    let text = "[offset:-20]\r\n[00:01.00]你好🎵\r";
    for (label, bom, little_endian) in [
        ("utf-16le", [0xff, 0xfe], true),
        ("utf-16be", [0xfe, 0xff], false),
    ] {
        let body: Vec<u8> = text
            .encode_utf16()
            .flat_map(|unit| {
                if little_endian {
                    unit.to_le_bytes()
                } else {
                    unit.to_be_bytes()
                }
            })
            .collect();
        let path = dir.write(label, [bom.as_slice(), &body].concat());
        let decoded = read_document(&path, None).unwrap();
        assert_eq!(decoded.text, text);
        assert!(!decoded.guessed);
        assert!(read_document(&path, Some("utf-8"))
            .unwrap_err()
            .contains("BOM"));
        let bare = dir.write(&format!("{label}-bare"), body);
        assert_eq!(read_document(&bare, Some(label)).unwrap().text, text);
    }
    let invalid_surrogate = dir.write("surrogate.lrc", [0xff, 0xfe, 0x00, 0xd8]);
    assert!(read_document(&invalid_surrogate, None).is_err());
    let incomplete_unit = dir.write("odd.lrc", [0xfe, 0xff, 0x00]);
    assert!(read_document(&incomplete_unit, None).is_err());
}

#[test]
fn manual_gbk_gb18030_big5_and_sjis_decode_without_loss() {
    let dir = TestDir::new();
    for (label, codec, text) in [
        ("GBK", GBK, "[00:01.00]你好世界\r\n"),
        ("gb18030", GB18030, "[00:01.00]你好🎵\r\n"),
        ("big5", BIG5, "[00:01.00]你好世界\r\n"),
        ("shift_jis", SHIFT_JIS, "[00:01.00]日本語の歌詞\r\n"),
    ] {
        let (bytes, _, had_errors) = codec.encode(text);
        assert!(!had_errors);
        let path = dir.write(&format!("{label}.lrc"), bytes.as_ref());
        let decoded = read_document(&path, Some(label)).unwrap();
        assert_eq!(decoded.text, text, "{label}");
        assert!(!decoded.guessed);
        assert!(decoded.warnings.is_empty());
    }
}

#[test]
fn automatic_sjis_guess_has_a_review_warning_and_no_confidence_claim() {
    let dir = TestDir::new();
    let text = "[00:01.00]日本語の歌詞です。夜空に星が輝いて、君の声が聞こえる。\r\n".repeat(16);
    let (bytes, _, errors) = SHIFT_JIS.encode(&text);
    assert!(!errors);
    let path = dir.write("guessed.lrc", bytes.as_ref());
    let decoded = read_document(&path, None).unwrap();
    assert_eq!(decoded.text, text);
    assert!(decoded.guessed);
    assert_eq!(decoded.warnings.len(), 1);
    assert!(decoded.warnings[0].contains("猜测"));
    assert!(!decoded.warnings[0].contains('%'));
}

#[test]
fn decoder_rejects_incomplete_sequences_bad_overrides_and_utf32() {
    let dir = TestDir::new();
    for (label, bytes) in [
        ("utf-8", vec![0xff]),
        ("utf-16le", vec![0]),
        ("gbk", vec![0x81]),
        ("big5", vec![0xa4]),
        ("shift_jis", vec![0x82]),
    ] {
        let path = dir.write(&format!("bad-{label}.lrc"), bytes);
        let error = read_document(&path, Some(label)).unwrap_err();
        assert!(error.contains("严格解码失败"), "{error}");
    }
    let path = dir.write("plain.lrc", "text");
    assert!(read_document(&path, Some("unsupported")).is_err());
    let utf32 = dir.write("utf32.lrc", [0xff, 0xfe, 0, 0, 0x41, 0, 0, 0]);
    assert!(read_document(&utf32, None).unwrap_err().contains("UTF-32"));
}

#[test]
fn read_document_enforces_regular_file_and_four_mib_limit() {
    let dir = TestDir::new();
    assert!(read_document(&dir.0, None).is_err());
    assert!(read_document(&dir.0.join("missing.lrc"), None).is_err());
    let path = dir.write("limit.lrc", vec![b'a'; MAX_LRC_BYTES]);
    assert_eq!(
        read_document(&path, None).unwrap().text.len(),
        MAX_LRC_BYTES
    );
    File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len((MAX_LRC_BYTES + 1) as u64)
        .unwrap();
    assert!(read_document(&path, None).unwrap_err().contains("4 MiB"));
}

#[test]
fn discovery_matches_exact_dotted_stems_and_whitelisted_suffixes_only() {
    let dir = TestDir::new();
    for name in [
        "Track.part.one.lrc",
        "Track.part.one.ja.lrc",
        "Track.part.one.ja-JP.lrc",
        "Track.part.one.zh-CN.lrc",
        "Track.part.one.translated.lrc",
        "Track.part.one.romaji.lrc",
        "Track.part.one.bak.lrc",
        "Track.part.oneish.lrc",
        "Track.part.lrc",
    ] {
        dir.write(name, "fixture");
    }
    fs::create_dir(dir.0.join("Track.part.one.en.lrc")).unwrap();
    fs::create_dir(dir.0.join("lyrics")).unwrap();
    fs::write(dir.0.join("lyrics/Track.part.one.lrc"), "nested fixture").unwrap();
    // Deliberately do not create an audio file: discovery must not open it.
    let found = discover(&dir.0.join("Track.part.one.flac")).unwrap();
    assert_eq!(found.lyrics.len(), 6);
    assert_eq!(found.lyrics[0].role, "all");
    assert_eq!(found.lyrics[0].priority, 0);
    for (role, count) in [("original", 2), ("translation", 2), ("romaji", 1)] {
        assert_eq!(
            found
                .lyrics
                .iter()
                .filter(|candidate| candidate.role == role)
                .count(),
            count
        );
    }
    assert!(found.lyrics[1..]
        .iter()
        .all(|candidate| candidate.priority == 1));
    assert_eq!(found.warnings.len(), 2);
    assert!(found
        .warnings
        .iter()
        .all(|warning| warning.contains("待核对")));
}

#[test]
fn discovery_keeps_all_cover_conflicts_and_orders_stably() {
    let dir = TestDir::new();
    for name in [
        "Song.png",
        "Song.jpg",
        "Song.jpeg",
        "cover.png",
        "cover.jpeg",
        "folder.jpg",
        "front.png",
        "unrelated.png",
    ] {
        dir.write(name, []);
    }
    let audio = dir.0.join("Song.mp3");
    let first = discover(&audio).unwrap();
    let second = discover(&audio).unwrap();
    assert_eq!(first.covers.len(), 7);
    assert_eq!(
        first
            .covers
            .iter()
            .map(|candidate| candidate.priority)
            .collect::<Vec<_>>(),
        [0, 0, 0, 1, 1, 2, 3]
    );
    assert_eq!(
        first
            .covers
            .iter()
            .map(|candidate| &candidate.path)
            .collect::<Vec<_>>(),
        second
            .covers
            .iter()
            .map(|candidate| &candidate.path)
            .collect::<Vec<_>>()
    );
    assert_eq!(first.warnings.len(), 2);
    assert!(first
        .covers
        .iter()
        .all(|candidate| candidate.role == "cover"));
}

#[test]
fn discovery_is_case_insensitive_and_reports_missing_directories() {
    let dir = TestDir::new();
    dir.write("SoNg.LrC", []);
    dir.write("sOnG.ZH-cn.LRC", []);
    dir.write("sOnG.PNG", []);
    dir.write("Cover.JPG", []);
    let found = discover(&dir.0.join("song.MP3")).unwrap();
    assert_eq!(found.lyrics.len(), 2);
    assert_eq!(found.lyrics[1].role, "translation");
    assert_eq!(
        found
            .covers
            .iter()
            .map(|candidate| candidate.priority)
            .collect::<Vec<_>>(),
        [0, 1]
    );
    assert!(discover(&dir.0.join("missing/song.mp3")).is_err());
}

#[test]
fn all_is_verbatim_even_with_unknown_lanes_and_malformed_timestamps() {
    let text = "[offset:+3]\r\n[00:bad]<00:bad>原\r\n[00:01.00]译\r";
    assert_eq!(
        select_lyrics(&document(text), "all", "all", &lanes(&["unknown"])).unwrap(),
        text
    );
    assert_eq!(
        select_lyrics(&document(text), "all", "original", &[]).unwrap(),
        text
    );
}

#[test]
fn explicit_single_source_requires_the_requested_role() {
    let text = "[ti:T]\r\n[00:01.00]<00:01.00>line\r\n";
    for role in ["original", "translation", "romaji"] {
        assert_eq!(
            select_lyrics(&document(text), role, role, &[]).unwrap(),
            text
        );
        assert_eq!(
            select_lyrics(&document(text), "all", role, &[]).unwrap(),
            text
        );
        assert!(select_lyrics(&document(text), "bilingual", role, &[]).is_err());
    }
    assert!(select_lyrics(&document(text), "translation", "original", &[]).is_err());
}

#[test]
fn unmarked_single_lane_allows_original_without_guessing_characters() {
    let text = "[ti:T]\n[00:01.00]中文と日本語漢字\n[00:02.00]English\n";
    assert_eq!(
        select_lyrics(&document(text), "original", "all", &[]).unwrap(),
        text
    );
    for version in ["translation", "romaji", "bilingual"] {
        assert!(select_lyrics(&document(text), version, "all", &[])
            .unwrap_err()
            .contains("待核对"));
    }
    assert_eq!(
        select_lyrics(&document("plain\r\ntext"), "original", "all", &[]).unwrap(),
        "plain\r\ntext"
    );
}

#[test]
fn unmarked_pairs_require_lanes_and_preserve_exact_rows() {
    let text = "[ti:T]\r\n[00:01.00]原一\r\n[00:01.00]译一\r\n[00:02.00]原二\r[00:02.00]译二\r";
    for version in ["original", "translation", "bilingual"] {
        assert!(select_lyrics(&document(text), version, "all", &[]).is_err());
    }
    let roles = lanes(&["original", "translation"]);
    assert_eq!(
        select_lyrics(&document(text), "original", "all", &roles).unwrap(),
        "[ti:T]\r\n[00:01.00]原一\r\n[00:02.00]原二\r"
    );
    assert_eq!(
        select_lyrics(&document(text), "translation", "all", &roles).unwrap(),
        "[ti:T]\r\n[00:01.00]译一\r\n[00:02.00]译二\r"
    );
    assert_eq!(
        select_lyrics(&document(text), "bilingual", "all", &roles).unwrap(),
        text
    );
}

#[test]
fn three_lane_roles_select_romaji_and_bilingual_without_rebuilding() {
    let text = "[00:01.00]原\n[00:01.00]译\n[00:01.00]roma\n";
    let roles = lanes(&["original", "translation", "romaji"]);
    assert_eq!(
        select_lyrics(&document(text), "romaji", "all", &roles).unwrap(),
        "[00:01.00]roma\n"
    );
    assert_eq!(
        select_lyrics(&document(text), "bilingual", "all", &roles).unwrap(),
        "[00:01.00]原\n[00:01.00]译\n"
    );
}

#[test]
fn lane_selection_retains_offset_multiple_timestamps_and_word_markers() {
    let original = "[00:01.00][00:03.00]<00:01.00>A<00:01.50>B\r\n";
    let text = format!("[ti:T]\r\n[offset:-250]\r\n{original}[00:01.00][00:03.00]译\r\n");
    let selected = select_lyrics(
        &document(&text),
        "original",
        "all",
        &lanes(&["original", "translation"]),
    )
    .unwrap();
    assert_eq!(selected, format!("[ti:T]\r\n[offset:-250]\r\n{original}"));
}

#[test]
fn incomplete_timestamp_groups_fail_instead_of_discarding_originals() {
    let text = "[00:01.00]原一\n[00:01.00]译一\n[00:02.00]未标注的单行\n";
    let roles = lanes(&["original", "translation"]);
    for version in ["original", "translation", "bilingual"] {
        let error = select_lyrics(&document(text), version, "all", &roles).unwrap_err();
        assert!(error.contains("待核对"));
        assert!(error.contains("不一致"));
    }
}

#[test]
fn multi_timestamp_row_cannot_map_to_different_lane_roles() {
    let text = "[00:01.00]A\n[00:01.00][00:02.00]B\n[00:02.00]C\n";
    assert!(select_lyrics(
        &document(text),
        "original",
        "all",
        &lanes(&["original", "translation"])
    )
    .unwrap_err()
    .contains("冲突"));
}

#[test]
fn explicit_row_language_and_role_markers_are_preserved() {
    let header = "[ti:T]\r\n[offset:10]\r\n";
    let original = "[00:01.00][ja]<00:01.00>原\r\n";
    let translated = "[00:01.00][lang:zh-CN]译\r\n";
    let romaji = "[00:01.00][role:romaji]roma\r\n";
    let text = format!("{header}{original}{translated}{romaji}");
    assert_eq!(
        select_lyrics(&document(&text), "original", "all", &[]).unwrap(),
        format!("{header}{original}")
    );
    assert_eq!(
        select_lyrics(&document(&text), "translation", "all", &[]).unwrap(),
        format!("{header}{translated}")
    );
    assert_eq!(
        select_lyrics(&document(&text), "romaji", "all", &[]).unwrap(),
        format!("{header}{romaji}")
    );
    assert_eq!(
        select_lyrics(&document(&text), "bilingual", "all", &[]).unwrap(),
        format!("{header}{original}{translated}")
    );
}

#[test]
fn partial_markers_and_unknown_lanes_require_review() {
    let text = "[00:01.00][original]原\n[00:01.00]未标记\n";
    assert!(select_lyrics(&document(text), "original", "all", &[])
        .unwrap_err()
        .contains("不能静默丢弃"));
    assert!(select_lyrics(
        &document(text),
        "original",
        "all",
        &lanes(&["original", "unknown"])
    )
    .is_err());
    assert!(select_lyrics(
        &document(text),
        "original",
        "all",
        &lanes(&["translation", "original"])
    )
    .is_err());
    assert_eq!(
        select_lyrics(
            &document(text),
            "translation",
            "all",
            &lanes(&["original", "translation"])
        )
        .unwrap(),
        "[00:01.00]未标记\n"
    );
}

#[test]
fn ignore_is_explicit_and_bilingual_requires_both_roles() {
    let text = "[00:01.00]原\n[00:01.00]用户忽略\n[00:01.00]译\n";
    assert_eq!(
        select_lyrics(
            &document(text),
            "bilingual",
            "all",
            &lanes(&["original", "ignore", "translation"])
        )
        .unwrap(),
        "[00:01.00]原\n[00:01.00]译\n"
    );
    assert!(select_lyrics(
        &document("[00:01.00][original]原\n"),
        "bilingual",
        "all",
        &[]
    )
    .is_err());
    assert!(select_lyrics(
        &document(text),
        "bilingual",
        "all",
        &lanes(&["original", "ignore", "romaji"])
    )
    .is_err());
}

#[test]
fn inline_global_metadata_survives_removing_a_translated_row() {
    let text = "[00:01.00][ti:T][offset:25][translation]译\r\n[00:01.00][original]<00:01.00>原\r\n";
    assert_eq!(
        select_lyrics(&document(text), "original", "all", &[]).unwrap(),
        "[ti:T][offset:25]\r\n[00:01.00][original]<00:01.00>原\r\n"
    );
}

#[test]
fn combine_uses_original_meta_and_shifts_line_and_word_timestamps() {
    let original = "[ti:Original]\r\n[ar:Artist]\r\n[offset:+100]\r\n[00:01.000][00:03.000]<00:01.000>He<00:01.500>llo\r\n";
    let translated =
        "[ti:Wrong]\n[offset:-200]\n[00:00.700][00:02.700]<00:00.700>你<00:01.200>好\n";
    assert_eq!(
        combine_lyrics(original, translated).unwrap(),
        format!("{original}[00:01.000][00:03.000]<00:01.000>你<00:01.500>好\n")
    );
}

#[test]
fn combine_equal_offsets_retains_colon_stamps_and_original_spelling() {
    let original = "[offset:-10]\n[00:01:50][00:03]<00:01:50>original\n";
    let translated = "[offset:-10]\r\n[00:01:50][00:03]<00:01:50>译";
    assert_eq!(
        combine_lyrics(original, translated).unwrap(),
        format!("{original}[00:01:50][00:03]<00:01:50>译")
    );
}

#[test]
fn combine_negative_offset_difference_moves_timestamps_without_clamping() {
    let original = "[offset:-100]\n[00:00.500]original\n";
    let translated = "[offset:100]\n[00:00.700]中[00:00.800]文\n";
    assert_eq!(
        combine_lyrics(original, translated).unwrap(),
        format!("{original}[00:00.500]中[00:00.600]文\n")
    );
}

#[test]
fn combine_multi_timestamp_rows_keep_original_first_at_shared_times() {
    let original = "[00:03.000]O3\n[00:02.000]O2\n";
    let translated = "[00:01.000][00:03.000]T13\n[00:02.000]T2\n";
    let result = combine_lyrics(original, translated).unwrap();
    assert!(result.contains("[00:01.000][00:03.000]T13\n"));
    assert_eq!(result.matches("O3").count(), 1);
    let lines = raw_lines(&result).unwrap();
    let groups = timestamp_groups(&lines);
    for timestamp in [2_000, 3_000] {
        let indices = &groups[&timestamp];
        assert_eq!(indices.len(), 2);
        assert!(lines[indices[0]].body.contains('O'));
        assert!(lines[indices[1]].body.contains('T'));
    }
}

#[test]
fn combine_sorts_single_stamp_cues_and_accepts_independent_translated_times() {
    assert_eq!(
        combine_lyrics(
            "[ti:T]\n[00:02.00]O2\n[00:01.00]O1\n",
            "[00:01.00]T1\n[00:03.00]T3\n"
        )
        .unwrap(),
        "[ti:T]\n[00:01.00]O1\n[00:01.00]T1\n[00:02.00]O2\n[00:03.00]T3\n"
    );
}

#[test]
fn combine_keeps_submillisecond_digits_and_word_content() {
    let original = "[offset:+1]\n[00:01.0009]O\n";
    let translated = "[00:01.0009]<00:01.05009>word text";
    assert_eq!(
        combine_lyrics(original, translated).unwrap(),
        format!("{original}[00:01.0019]<00:01.05109>word text")
    );
}

#[test]
fn combine_rejects_missing_axes_bad_offsets_and_negative_adjusted_times() {
    for (original, translated) in [
        ("plain", "[00:01.00]T"),
        ("[00:01.00]O", "plain"),
        ("[00:01.00]O\nuntimed", "[00:01.00]T"),
        ("[ti:Empty]", "[00:01.00]T"),
        ("[00:01.00]O", "[00:01.00]"),
        ("[offset:bad]\n[00:01.00]O", "[00:01.00]T"),
        ("[offset:1]\n[offset:2]\n[00:01.00]O", "[00:01.00]T"),
        ("[00:01.00]O", "[offset:2000]\n[00:01.00]T"),
        ("[00:01.00]O", "[offset:100]\n[00:01.00]<00:00.001>T"),
        ("[999999999999999999999:00]O", "[00:01.00]T"),
    ] {
        assert!(
            combine_lyrics(original, translated).is_err(),
            "accepted {original:?} / {translated:?}"
        );
    }
}
