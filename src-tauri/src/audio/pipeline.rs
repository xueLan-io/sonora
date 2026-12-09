//! Source PCM -> 目标布局（声道映射）-> 重采样 -> 可选 FIR 校正 -> 可选变速。
//!
//! 环形缓冲里始终是「目标声道数」交错的帧。源与目标布局相同时原样直达
//! （不经过任何矩阵，Bit-Perfect 的基础），不同时按 BS.775 下混或单声道复制，
//! 见 [`crate::audio::format::downmix`]。
use crate::audio::decoder::SourceDecoder;
use crate::audio::fir::{FirCoeffs, FirFilter};
use crate::audio::format::{downmix, SpeakerLayout};
use crate::audio::resampler::Resampler;
use crate::audio::stretch::TimeStretch;
use std::path::Path;
use std::sync::Arc;

pub struct TrackPipeline {
    source: SourceDecoder,
    /// CUE 分轨偏移：虚拟曲目在音频文件内的起始毫秒（0 = 整轨）
    base_ms: u64,
    out_rate: u32,
    /// 输出声道数（= 目标布局声道数）
    channels: usize,
    target: SpeakerLayout,
    /// 源布局；未知（3/4/5/7 声道）时为 None，此时不做重映射
    source_layout: Option<SpeakerLayout>,
    resampler: Resampler,
    /// 可选的卷积校正；在重采样之后、变速之前作用于目标布局的帧
    fir: Option<FirFilter>,
    fir_buf: Vec<f32>,
    stretch: TimeStretch,
    speed: f64,
    /// 解码出的源交错样本（复用，避免每包分配）
    raw_buf: Vec<f32>,
    /// 重映射到目标布局后的样本（复用）
    mix_buf: Vec<f32>,
    /// 重采样输出（复用）
    res_buf: Vec<f32>,
    dst_buf: Vec<f32>,
    flushed: bool,
}
impl TrackPipeline {
    pub fn open(path: &Path, out_rate: u32, channels: usize, speed: f64) -> Result<Self, String> {
        Self::open_at(path, out_rate, channels, speed, 0)
    }
    /// CUE 分轨：`offset_ms` 是虚拟曲目在音频文件内的起始位置，
    /// 打开即定位到偏移处，之后所有 seek 都以虚拟曲目时间为准。
    pub fn open_at(
        path: &Path,
        out_rate: u32,
        channels: usize,
        speed: f64,
        offset_ms: u64,
    ) -> Result<Self, String> {
        let mut source = SourceDecoder::open(path)?;
        let source_channels = source.channels();
        let source_layout = SpeakerLayout::from_channels(source_channels as u16);
        if source_channels > 2 && source_layout.is_none() {
            return Err(format!(
                "{source_channels} 声道音频暂不支持（可支持 1/2/6/8 声道）"
            ));
        }
        if offset_ms > 0 {
            source.seek_ms(offset_ms)?;
        }
        let out_rate = out_rate.max(8000);
        let channels = channels.max(1);
        let target = SpeakerLayout::from_channels(channels as u16)
            .ok_or_else(|| format!("输出声道数 {channels} 不支持"))?;
        let speed = speed.clamp(0.25, 4.0);
        let mut stretch = TimeStretch::new(channels);
        stretch.set_rate(speed);
        Ok(Self {
            resampler: Resampler::new(source.sample_rate(), out_rate, channels),
            fir: None,
            fir_buf: Vec::new(),
            source,
            base_ms: offset_ms,
            out_rate,
            channels,
            target,
            source_layout,
            stretch,
            speed,
            raw_buf: Vec::new(),
            mix_buf: Vec::new(),
            res_buf: Vec::new(),
            dst_buf: Vec::new(),
            flushed: false,
        })
    }
    pub fn source_rate(&self) -> u32 {
        self.source.sample_rate()
    }
    pub fn source_channels(&self) -> usize {
        self.source.channels()
    }
    pub fn channels(&self) -> usize {
        self.channels
    }
    /// 本次会话需要的源布局（供引擎判断是否需要为多声道重建会话）
    pub fn source_layout(&self) -> Option<SpeakerLayout> {
        self.source_layout
    }
    pub fn out_rate(&self) -> u32 {
        self.out_rate
    }
    pub fn is_finished(&self) -> bool {
        self.source.is_finished()
    }
    pub fn is_drained(&self) -> bool {
        self.source.is_finished() && self.flushed && self.dst_buf.is_empty()
    }
    /// 挂上（或清除）卷积校正。系数已按本管线的输出采样率与声道准备好。
    pub fn set_fir(&mut self, coefficients: Option<Arc<FirCoeffs>>) -> Result<(), String> {
        self.fir = match coefficients {
            Some(coefficients) => Some(FirFilter::new(coefficients, self.channels)?),
            None => None,
        };
        self.fir_buf.clear();
        Ok(())
    }

    /// 卷积校正在本管线引入的延迟（帧），供 MV 同步与诊断展示。
    pub fn fir_latency_frames(&self) -> usize {
        self.fir.as_ref().map(|fir| fir.latency_frames()).unwrap_or(0)
    }

    pub fn set_speed(&mut self, speed: f64) {
        let speed = speed.clamp(0.25, 4.0);
        if (self.speed - speed).abs() < 1e-6 {
            return;
        }
        self.speed = speed;
        self.stretch.set_rate(speed);
    }
    pub fn seek_ms(&mut self, ms: u64) -> Result<(), String> {
        // CUE 分轨：虚拟曲目时间换算为文件内时间
        self.source.seek_ms(self.base_ms.saturating_add(ms))?;
        self.dst_buf.clear();
        self.resampler.reset();
        self.stretch.reset();
        if let Some(fir) = self.fir.as_mut() {
            fir.reset();
        }
        self.flushed = false;
        Ok(())
    }
    pub fn pull(&mut self, out: &mut Vec<f32>, max_frames: usize) -> Result<usize, String> {
        let requested = max_frames.max(1);
        let channels = self.channels;
        // Backpressure: only decode until this pull has enough output.
        while !self.source.is_finished() && self.dst_buf.len() / channels < requested {
            self.raw_buf.clear();
            self.source.decode(&mut self.raw_buf, 1)?;
            if self.raw_buf.is_empty() {
                continue;
            }
            self.remap();
            self.res_buf.clear();
            let source_samples = std::mem::take(&mut self.mix_buf);
            self.resampler.process(&source_samples, &mut self.res_buf);
            self.mix_buf = source_samples;
            let resampled = std::mem::take(&mut self.res_buf);
            self.append_output(&resampled);
            self.res_buf = resampled;
        }
        if self.source.is_finished() && !self.flushed {
            let mut tail = Vec::new();
            self.resampler.flush(&mut tail);
            self.append_output(&tail);
            if (self.speed - 1.0).abs() >= 1e-3 {
                self.stretch.flush(&mut self.dst_buf);
            }
            self.flushed = true;
        }
        let take = (self.dst_buf.len() / channels).min(requested);
        out.extend(self.dst_buf.drain(..take * channels));
        Ok(take)
    }
    /// 把 `raw_buf`（源布局交错）写进 `mix_buf`（目标布局交错）。
    /// 布局相同或源布局未知时直接搬运，不引入任何增益。
    fn remap(&mut self) {
        let source = self.source_layout;
        let target = self.target;
        let channels = self.channels;
        let passthrough = match source {
            Some(source) => source == target,
            None => true,
        };
        if passthrough {
            self.mix_buf.clear();
            self.mix_buf.extend_from_slice(&self.raw_buf);
            return;
        }
        let source = source.unwrap_or(target);
        let src_channels = source.channels() as usize;
        // 两个字段同时借用：先把 raw 取出来，处理完再放回。
        let raw = std::mem::take(&mut self.raw_buf);
        let mut mix = std::mem::take(&mut self.mix_buf);
        mix.clear();
        mix.resize(raw.len() / src_channels * channels, 0.0);
        let mut frame_out = [0.0f32; 8];
        for (src, dst) in raw
            .chunks_exact(src_channels)
            .zip(mix.chunks_exact_mut(channels))
        {
            downmix(src, source, target, false, &mut frame_out[..channels]);
            dst.copy_from_slice(&frame_out[..channels]);
        }
        self.raw_buf = raw;
        self.mix_buf = mix;
    }
    fn append_output(&mut self, samples: &[f32]) {
        // 卷积校正放在重采样之后：系数按输出采样率准备，且避免在源速率上多算一遍。
        let filtered = if let Some(mut fir) = self.fir.take() {
            self.fir_buf.clear();
            self.fir_buf.extend_from_slice(samples);
            fir.process(&mut self.fir_buf);
            self.fir = Some(fir);
            true
        } else {
            false
        };
        let source: &[f32] = if filtered {
            &self.fir_buf
        } else {
            samples
        };
        if (self.speed - 1.0).abs() < 1e-3 {
            self.dst_buf.extend_from_slice(source);
        } else {
            self.stretch.process(source, &mut self.dst_buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    /// 写一个 `channels` 声道的 WAV：每个声道放一个不同的直流值，便于核对映射。
    fn write_wav(path: &Path, duration_ms: u64, channels: u16, values: &[f32]) {
        let frames = (duration_ms * 48) as usize;
        let bytes_per_sample = 2u16;
        let block_align = bytes_per_sample * channels;
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&48000u32.to_le_bytes());
        bytes.extend_from_slice(&(48000u32 * u32::from(block_align)).to_le_bytes());
        bytes.extend_from_slice(&block_align.to_le_bytes());
        bytes.extend_from_slice(&(8 * bytes_per_sample).to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(frames as u32 * u32::from(block_align)).to_le_bytes());
        for _ in 0..frames {
            for value in values.iter().take(channels as usize) {
                let sample = (value * 32767.0) as i16;
                bytes.extend_from_slice(&sample.to_le_bytes());
            }
        }
        let length = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        std::fs::write(path, bytes).unwrap();
    }

    fn drain_all(pipeline: &mut TrackPipeline) -> (usize, Vec<f32>) {
        let mut total = 0usize;
        let mut out = Vec::new();
        loop {
            let n = pipeline.pull(&mut out, 4800).unwrap();
            if n == 0 {
                break;
            }
            total += n;
        }
        (total, out)
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sonora-pipe-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn open_at_plays_from_offset_and_seek_maps_to_virtual_time() {
        let dir = temp_dir("cue");
        let path = dir.join("full.wav");
        write_wav(&path, 2000, 2, &[0.3, -0.3]);
        // 整轨：约 2 秒 = 96000 帧
        let (full_frames, _) = drain_all(&mut TrackPipeline::open(&path, 48000, 2, 1.0).unwrap());
        assert!((full_frames as i64 - 96_000).abs() < 2_000, "整轨 {full_frames}");
        // CUE 分轨：500ms 起播，素材 1.5 秒
        let mut cue = TrackPipeline::open_at(&path, 48000, 2, 1.0, 500).unwrap();
        let (cue_frames, _) = drain_all(&mut cue);
        assert!(
            (cue_frames as i64 - 72_000).abs() < 2_000,
            "分轨 {cue_frames}"
        );
        // seek 到虚拟 1 秒 = 文件内 1.5 秒：剩余 ≈ 0.5 秒
        let mut cue = TrackPipeline::open_at(&path, 48000, 2, 1.0, 500).unwrap();
        cue.seek_ms(1000).unwrap();
        let (rest, _) = drain_all(&mut cue);
        assert!((rest as i64 - 24_000).abs() < 2_000, "seek 后剩余 {rest}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn six_channel_source_passes_through_untouched() {
        let dir = temp_dir("51-direct");
        let path = dir.join("51.wav");
        let values = [0.1, -0.1, 0.2, 0.0, 0.3, -0.3];
        write_wav(&path, 500, 6, &values);
        let mut pipeline = TrackPipeline::open(&path, 48000, 6, 1.0).unwrap();
        assert_eq!(pipeline.channels(), 6);
        assert_eq!(pipeline.source_channels(), 6);
        let (frames, out) = drain_all(&mut pipeline);
        assert!(frames > 20_000, "六声道输出帧数 {frames}");
        // 直达：每个声道应保持源里各自的直流值
        for frame in out.chunks_exact(6).take(1000) {
            for (channel, value) in frame.iter().enumerate() {
                assert!(
                    (value - values[channel]).abs() < 2e-3,
                    "声道 {channel} 直达失真：{value} vs {}",
                    values[channel]
                );
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn surround_source_downmixes_to_stereo_programme() {
        let dir = temp_dir("51-down");
        let path = dir.join("51.wav");
        // 只有中置有声：折到立体声后左右应相等且不为零
        write_wav(&path, 300, 6, &[0.0, 0.0, 0.4, 0.0, 0.0, 0.0]);
        let mut pipeline = TrackPipeline::open(&path, 48000, 2, 1.0).unwrap();
        let (_, out) = drain_all(&mut pipeline);
        assert!(!out.is_empty());
        // 重采样器有启动斜坡，跳过前 100 帧
        for frame in out.chunks_exact(2).skip(100).take(200) {
            assert!((frame[0] - frame[1]).abs() < 1e-3, "左右不等：{frame:?}");
            assert!(frame[0].abs() > 0.05, "中置应被下混进来：{frame:?}");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn mono_source_reaches_every_output_channel() {
        let dir = temp_dir("mono");
        let path = dir.join("mono.wav");
        write_wav(&path, 200, 1, &[0.5]);
        let mut pipeline = TrackPipeline::open(&path, 48000, 6, 1.0).unwrap();
        let (_, out) = drain_all(&mut pipeline);
        for frame in out.chunks_exact(6).skip(100).take(100) {
            assert!(
                frame.iter().all(|s| (*s - 0.5).abs() < 2e-3),
                "单声道应复制到全部声道：{frame:?}"
            );
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// 常量 IR：按直流增益缩放，用来确认校正真的接进了管线。
    fn flat_ir(gain: f32) -> Arc<crate::audio::fir::FirCoeffs> {
        Arc::new(crate::audio::fir::FirCoeffs {
            name: "flat".into(),
            rate: 48_000,
            channels: 1,
            taps: 1,
            data: vec![gain],
            latency_frames: 1024,
        })
    }

    fn steady_level(frames: &[f32], channels: usize) -> f32 {
        let skip = 2000 * channels;
        let tail = &frames[skip.min(frames.len())..];
        if tail.is_empty() {
            return 0.0;
        }
        tail.iter().map(|s| s.abs()).sum::<f32>() / tail.len() as f32
    }

    #[test]
    fn fir_correction_scales_the_programme_when_attached() {
        let dir = temp_dir("fir");
        let path = dir.join("dc.wav");
        write_wav(&path, 400, 2, &[0.4, 0.4]);
        let mut plain = TrackPipeline::open(&path, 48_000, 2, 1.0).unwrap();
        let (_, reference) = drain_all(&mut plain);
        assert_eq!(plain.fir_latency_frames(), 0, "未挂载时不应有额外延迟");

        let mut corrected = TrackPipeline::open(&path, 48_000, 2, 1.0).unwrap();
        corrected.set_fir(Some(flat_ir(0.25))).unwrap();
        assert_eq!(corrected.fir_latency_frames(), 1024);
        let (_, filtered) = drain_all(&mut corrected);
        let before = steady_level(&reference, 2);
        let after = steady_level(&filtered, 2);
        assert!(before > 0.2, "参考电平 {before}");
        assert!(
            (after / before - 0.25).abs() < 0.02,
            "校正后应为 1/4 电平：{after} vs {before}"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn clearing_fir_restores_passthrough() {
        let dir = temp_dir("fir-clear");
        let path = dir.join("dc.wav");
        write_wav(&path, 300, 2, &[0.4, 0.4]);
        let mut pipeline = TrackPipeline::open(&path, 48_000, 2, 1.0).unwrap();
        pipeline.set_fir(Some(flat_ir(0.5))).unwrap();
        pipeline.set_fir(None).unwrap();
        assert_eq!(pipeline.fir_latency_frames(), 0);
        let (_, out) = drain_all(&mut pipeline);
        let level = steady_level(&out, 2);
        assert!((level - 0.4).abs() < 0.02, "关闭后应直通：{level}");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unsupported_channel_counts_are_rejected_with_a_readable_message() {
        let dir = temp_dir("4ch");
        let path = dir.join("quad.wav");
        write_wav(&path, 100, 4, &[0.1, 0.1, 0.1, 0.1]);
        let error = TrackPipeline::open(&path, 48000, 2, 1.0).err().expect("4 声道应被拒绝");
        assert!(error.contains("声道"), "{error}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
