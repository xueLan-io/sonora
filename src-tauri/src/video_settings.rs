use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct VideoSettings {
    pub volume: f64,
    pub muted: bool,
    pub speed: f64,
    pub subtitles: bool,
    pub subtitle_size: u32,
    pub subtitle_color: String,
    pub fit: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_settings_and_partial_video_preferences_keep_defaults() {
        let settings: crate::state::Settings = serde_json::from_value(
            serde_json::to_value(crate::state::Settings::default())
                .unwrap()
                .as_object()
                .unwrap()
                .iter()
                .filter(|(key, _)| key.as_str() != "video")
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect::<serde_json::Map<_, _>>()
                .into(),
        )
        .unwrap();
        assert_eq!(settings.video.speed, 1.);
        let partial: VideoSettings = serde_json::from_value(
            serde_json::json!({"volume":0.35,"subtitles":false,"fit":"cover"}),
        )
        .unwrap();
        partial.validate().unwrap();
        assert_eq!(partial.subtitle_size, 36);
        let roundtrip: VideoSettings =
            serde_json::from_str(&serde_json::to_string(&partial).unwrap()).unwrap();
        assert_eq!(roundtrip.fit, "cover");
        assert!(!roundtrip.subtitles);
    }
    #[test]
    fn invalid_video_preferences_are_rejected() {
        for value in [
            serde_json::json!({"volume":2}),
            serde_json::json!({"speed":0}),
            serde_json::json!({"fit":"unknown"}),
            serde_json::json!({"subtitle_color":"#zz0000"}),
            serde_json::json!({"subtitle_size":200}),
        ] {
            assert!(serde_json::from_value::<VideoSettings>(value)
                .unwrap()
                .validate()
                .is_err());
        }
    }
}

impl Default for VideoSettings {
    fn default() -> Self {
        Self {
            volume: 0.8,
            muted: false,
            speed: 1.0,
            subtitles: true,
            subtitle_size: 36,
            subtitle_color: "#ffffff".into(),
            fit: "contain".into(),
        }
    }
}

impl VideoSettings {
    pub fn validate(&self) -> Result<(), String> {
        if !self.volume.is_finite()
            || !(0.0..=1.0).contains(&self.volume)
            || !self.speed.is_finite()
            || !(0.25..=4.0).contains(&self.speed)
            || !(16..=72).contains(&self.subtitle_size)
            || !["contain", "cover", "fill"].contains(&self.fit.as_str())
            || self.subtitle_color.len() != 7
            || !self.subtitle_color.starts_with('#')
            || !self.subtitle_color[1..]
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
        {
            return Err("视频音量、速度、字幕或画面设置无效".into());
        }
        Ok(())
    }
}
