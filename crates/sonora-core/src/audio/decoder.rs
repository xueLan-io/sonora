//! Source-rate PCM decoder shared by playback and offline diagnosis.
use std::path::Path;

use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::codecs::CodecParameters;
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{
    FormatOptions, FormatReader, SeekMode, SeekTo, TrackType as STrackType,
};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::Time;

use crate::audio::dsd::DsdReader;

pub struct SourceDecoder {
    path: std::path::PathBuf,
    is_dsd: bool,
    format: Option<Box<dyn FormatReader>>,
    decoder: Option<Box<dyn AudioDecoder>>,
    track_id: Option<u32>,
    dsd: Option<DsdReader>,
    source_rate: u32,
    source_channels: usize,
    finished: bool,
    skipped_packets: u64,
    compat: Option<crate::media_compat::AudioReader>,
}
impl SourceDecoder {
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut source = Self {
            path: path.to_path_buf(),
            is_dsd: false,
            format: None,
            decoder: None,
            track_id: None,
            dsd: None,
            source_rate: 44100,
            source_channels: 2,
            finished: false,
            skipped_packets: 0,
            compat: None,
        };
        if let Err(native_error) = source.load() {
            if crate::media_compat::executable().is_none() {
                return Err(native_error);
            }
            let reader = crate::media_compat::AudioReader::open(path, 0)
                .map_err(|error| format!("{native_error}；{error}"))?;
            source.source_rate = reader.rate;
            source.source_channels = reader.channels;
            source.compat = Some(reader);
        }
        Ok(source)
    }
    pub fn sample_rate(&self) -> u32 {
        self.source_rate
    }
    pub fn channels(&self) -> usize {
        self.source_channels
    }
    pub fn is_finished(&self) -> bool {
        self.finished
    }
    pub fn skipped_packets(&self) -> u64 {
        self.skipped_packets
    }
    pub fn seek_ms(&mut self, ms: u64) -> Result<(), String> {
        if self.compat.is_some() {
            self.compat = None;
            self.compat = Some(crate::media_compat::AudioReader::open(&self.path, ms)?);
            self.finished = false;
            return Ok(());
        }
        if let Some(dsd) = &mut self.dsd {
            dsd.seek_frame((ms as f64 / 1000.0 * self.source_rate as f64) as u64)
                .map_err(|e| format!("DSD seek 失败: {e}"))?;
        } else if let (Some(format), Some(decoder), Some(tid)) =
            (self.format.as_mut(), self.decoder.as_mut(), self.track_id)
        {
            format
                .seek(
                    SeekMode::Accurate,
                    SeekTo::Time {
                        time: Time::from_millis_u64(ms),
                        track_id: Some(tid),
                    },
                )
                .map_err(|e| format!("seek 失败: {e}"))?;
            decoder.reset();
        }
        self.finished = false;
        Ok(())
    }
    fn load(&mut self) -> Result<(), String> {
        // DSD 优先（DSF/DFF）
        let ext = self
            .path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_lowercase())
            .unwrap_or_default();
        if ext == "dsf" || ext == "dff" {
            {
                let reader = DsdReader::open(&self.path)?;
                self.source_rate = reader.sample_rate();
                self.source_channels = reader.channels() as usize;
                self.is_dsd = true;
                self.dsd = Some(reader);
                return Ok(());
            }
        }

        let file = std::fs::File::open(&self.path)
            .map_err(|e| format!("打开文件失败 {}: {e}", self.path.display()))?;
        let mss = MediaSourceStream::new(
            Box::new(file),
            symphonia::core::io::MediaSourceStreamOptions::default(),
        );
        let mut hint = Hint::new();
        if !ext.is_empty() {
            hint.with_extension(&ext);
        }
        let format = symphonia::default::get_probe()
            .probe(
                &hint,
                mss,
                FormatOptions::default(),
                MetadataOptions::default(),
            )
            .map_err(|e| format!("不支持的音频格式 {}: {e}", self.path.display()))?;
        let track = format
            .default_track(STrackType::Audio)
            .ok_or_else(|| format!("文件中没有音频轨: {}", self.path.display()))?;
        let params = track
            .codec_params
            .as_ref()
            .ok_or_else(|| format!("无法获取解码参数: {}", self.path.display()))?;
        let CodecParameters::Audio(ap) = params else {
            return Err("不是音频编解码器".into());
        };
        self.source_rate = ap.sample_rate.unwrap_or(44100).max(1);
        self.source_channels = ap.channels.as_ref().map(|c| c.count()).unwrap_or(2).max(1);
        self.track_id = Some(track.id);
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(ap, &AudioDecoderOptions::default())
            .map_err(|e| format!("无法创建解码器: {e}"))?;
        self.decoder = Some(decoder);
        self.format = Some(format);
        Ok(())
    }

    pub fn decode(&mut self, out: &mut Vec<f32>, max_packets: usize) -> Result<(), String> {
        if let Some(reader) = &mut self.compat {
            self.finished = reader.decode(out, max_packets)?;
            return Ok(());
        }
        if let Some(dsd) = self.dsd.as_mut() {
            for _ in 0..max_packets {
                let mut buf = Vec::new();
                match dsd.decode_into(&mut buf, 4096) {
                    Ok(0) => {
                        self.finished = true;
                        break;
                    }
                    Ok(_) => out.extend_from_slice(&buf),
                    Err(e) => return Err(e),
                }
            }
            return Ok(());
        }

        let ch = self.source_channels;
        let rate = self.source_rate;
        let Some(format) = self.format.as_mut() else {
            self.finished = true;
            return Ok(());
        };
        let Some(decoder) = self.decoder.as_mut() else {
            self.finished = true;
            return Ok(());
        };
        for _ in 0..max_packets {
            match format.next_packet() {
                Ok(Some(packet)) => {
                    if self.track_id.is_some_and(|id| packet.track_id != id) {
                        continue;
                    }
                    match decoder.decode(&packet) {
                        Ok(buf) => {
                            let frames = buf.frames();
                            if frames == 0 {
                                continue;
                            }
                            let src_ch = buf.spec().channels().count().max(1);
                            if src_ch != ch || buf.spec().rate() != rate {
                                return Err(
                                    "音频在播放中改变声道或采样率，当前管线不支持动态切换".into()
                                );
                            }
                            let mut samples: Vec<f32> = Vec::with_capacity(frames * src_ch);
                            buf.copy_to_vec_interleaved::<f32>(&mut samples);
                            out.extend_from_slice(&samples);
                        }
                        Err(SymError::DecodeError(_)) => {
                            self.skipped_packets += 1;
                            continue;
                        }
                        Err(SymError::ResetRequired) => {
                            decoder.reset();
                            continue;
                        }
                        Err(e) => return Err(format!("解码失败: {e}")),
                    }
                }
                Ok(None) => {
                    self.finished = true;
                    break;
                }
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    self.finished = true;
                    break;
                }
                Err(e) => return Err(format!("读取失败: {e}")),
            }
        }
        Ok(())
    }
}
