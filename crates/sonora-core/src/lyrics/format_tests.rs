use super::*;

#[test]
fn decrypted_qrc_xml_preserves_entities_words_and_translation() {
    let text = r#"<?xml version="1.0"?><QrcInfos><LyricInfo><Lyric_1 LyricContent="[1000,900]你(1000,400)好&amp;(1400,500)"/><Lyric_2 LyricContent="[1000,900]Hello(1000,900)"/></LyricInfo></QrcInfos>"#;
    let lyric = parse_format(text, "qrc").unwrap();
    assert_eq!(lyric.lines[0].text, "你好&");
    assert_eq!(lyric.word_lines[0].words[1].time_ms, 1400);
    assert_eq!(lyric.translations[0].text, "Hello");
    let broken = parse_format("[1000,900]你(1000,700)好(1100,300)", "qrc").unwrap();
    assert_eq!(broken.lines[0].text, "你好");
    assert!(broken.word_lines.is_empty());
}

#[test]
fn ttml_namespaces_absolute_clocks_relative_offsets_and_bilingual_words() {
    let text = r#"<tt:tt xmlns:tt="http://www.w3.org/ns/ttml" xmlns:ttm="http://www.w3.org/ns/ttml#metadata"><tt:body><tt:div begin="1s"><tt:p xml:id="one" begin="00:00:02.000" end="00:00:03.000">
      <tt:span begin="00:00:02.000" end="00:00:02.400">你&amp;</tt:span><tt:span begin="400ms" dur="600ms">好</tt:span><tt:span ttm:role="x-translation">Hello</tt:span>
    </tt:p><tt:p begin="3s" dur="1s" ttm:role="translation">译文段落</tt:p></tt:div></tt:body></tt:tt>"#;
    let lyric = parse_format(text, "ttml").unwrap();
    assert_eq!(lyric.lines[0].time_ms, 2000);
    assert_eq!(lyric.lines[0].text, "你&好");
    assert_eq!(lyric.word_lines[0].words[1].time_ms, 2400);
    assert_eq!(
        lyric
            .translations
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>(),
        ["Hello", "译文段落"]
    );
    assert_eq!(lyric.translations[1].time_ms, 4000);
}

#[test]
fn ttml_frames_ticks_sequence_and_apple_translation() {
    let text = r#"<tt xmlns:ttp="urn:params" ttp:frameRate="25" ttp:subFrameRate="2" ttp:tickRate="100"><head><metadata><translations><translation><text for="a">Translation</text></translation></translations></metadata></head><body><div timeContainer="seq"><p xml:id="a" begin="25f" dur="50t">A</p><p dur="00:00:01">B</p></div></body></tt>"#;
    let lyric = parse_format(text, "ttml").unwrap();
    assert_eq!(
        lyric.lines.iter().map(|l| l.time_ms).collect::<Vec<_>>(),
        [1000, 1500]
    );
    assert_eq!(lyric.translations[0].text, "Translation");
    let frame=parse_format(r#"<tt frameRate="25" subFrameRate="2"><body><p begin="00:00:01:12.1" dur="1s">Frame</p></body></tt>"#,"ttml").unwrap();
    assert_eq!(frame.lines[0].time_ms, 1500);
}

#[test]
fn bad_xml_times_and_encrypted_qrc_fail_without_replacing_local_lrc() {
    for text in [
        "<tt><body>",
        "<!DOCTYPE tt [<!ENTITY a SYSTEM 'file:///secret'>]><tt/>",
        "<tt><body><p begin='garbage'>bad</p></body></tt>",
        "<tt><body><p begin='3s' end='1s'>bad</p></body></tt>",
    ] {
        assert!(parse_format(text, "ttml").is_err());
    }
    assert!(parse_format("\0\u{1}\u{2}", "qrc").is_err());
    let dir = std::env::temp_dir().join(format!("sonora-lyric-fallback-{}", crate::util::new_id()));
    std::fs::create_dir_all(&dir).unwrap();
    let audio = dir.join("song.wav");
    std::fs::write(audio.with_extension("ttml"), "<tt><bad").unwrap();
    std::fs::write(audio.with_extension("qrc"), "encrypted").unwrap();
    std::fs::write(audio.with_extension("lrc"), "[00:01.00]Fallback").unwrap();
    assert_eq!(
        load_for_track(&audio, None).unwrap().lines[0].text,
        "Fallback"
    );
}

#[test]
fn qrc_and_ttml_word_cache_survives_reload_delay_and_replacement() {
    let dir = std::env::temp_dir().join(format!("sonora-lyric-restart-{}", crate::util::new_id()));
    for (format, text) in [
        ("qrc", "[1000,900]你(1000,400)好(1400,500)"),
        (
            "ttml",
            r#"<tt><body><p begin="1s" dur="1s"><span begin="0ms" dur="500ms">你</span><span begin="500ms" dur="500ms">好</span></p></body></tt>"#,
        ),
    ] {
        let mut lyric = parse_format(text, format).unwrap();
        lyric.user_delay_ms = -750;
        save_cached(&dir, "song", &lyric).unwrap();
        assert_eq!(load_cached(&dir, "song").unwrap(), lyric);
    }
}
