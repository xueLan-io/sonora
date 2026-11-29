//! Source PCM -> explicit stereo -> resampling -> optional time stretch.
//! The engine ring always contains two samples per frame, including mono sources.
use crate::audio::{decoder::SourceDecoder, resampler::Resampler, stretch::TimeStretch};
use std::path::Path;

pub struct TrackPipeline {
    source: SourceDecoder,
    /// CUE 分轨偏移：虚拟曲目在音频文件内的起始毫秒（0 = 整轨）
    base_ms: u64,
    out_rate: u32,
    resampler: Resampler,
    stretch: TimeStretch,
    speed: f64,
    dst_buf: Vec<f32>,
    flushed: bool,
}
impl TrackPipeline {
    pub fn open(path: &Path, out_rate: u32, speed: f64) -> Result<Self, String> {
        Self::open_at(path, out_rate, speed, 0)
    }
    /// CUE 分轨：`offset_ms` 是虚拟曲目在音频文件内的起始位置，
    /// 打开即定位到偏移处，之后所有 seek 都以虚拟曲目时间为准。
    pub fn open_at(path: &Path, out_rate: u32, speed: f64, offset_ms: u64) -> Result<Self, String> {
        let mut source = SourceDecoder::open(path)?;
        if source.channels() > 2 {
            return Err("当前输出仅支持单声道或双声道；多声道音频尚未接入声道映射".into());
        }
        if offset_ms > 0 {
            source.seek_ms(offset_ms)?;
        }
        let out_rate = out_rate.max(8000);
        let speed = speed.clamp(0.25, 4.0);
        let mut stretch = TimeStretch::new(2);
        stretch.set_rate(speed);
        Ok(Self {
            resampler: Resampler::new(source.sample_rate(), out_rate, 2),
            source,
            base_ms: offset_ms,
            out_rate,
            stretch,
            speed,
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
        2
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
        self.flushed = false;
        Ok(())
    }
    pub fn pull(&mut self, out: &mut Vec<f32>, max_frames: usize) -> Result<usize, String> {
        let requested = max_frames.max(1);
        // Backpressure: only decode until this pull has enough output.
        while !self.source.is_finished() && self.dst_buf.len() / 2 < requested {
            let mut raw = Vec::new();
            self.source.decode(&mut raw, 1)?;
            let stereo = if self.source.channels() == 1 {
                raw.iter()
                    .flat_map(|&sample| [sample, sample])
                    .collect::<Vec<_>>()
            } else {
                raw
            };
            let mut resampled = Vec::new();
            self.resampler.process(&stereo, &mut resampled);
            self.append_output(&resampled);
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
        let take = (self.dst_buf.len() / 2).min(requested);
        out.extend(self.dst_buf.drain(..take * 2));
        Ok(take)
    }
    fn append_output(&mut self, samples: &[f32]) {
        if (self.speed - 1.0).abs() < 1e-3 {
            self.dst_buf.extend_from_slice(samples);
        } else {
            self.stretch.process(samples, &mut self.dst_buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write_wav(path: &Path, duration_ms: u64) {
        let frames = (duration_ms * 48) as usize;
        let mut bytes = b"RIFF\0\0\0\0WAVEfmt \x10\0\0\0".to_vec();
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&48000u32.to_le_bytes());
        bytes.extend_from_slice(&192000u32.to_le_bytes());
        bytes.extend_from_slice(&4u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(frames as u32 * 4).to_le_bytes());
        for i in 0..frames {
            let sample =
                ((i as f64 / 48000.0 * 440.0 * std::f64::consts::TAU).sin() * 10000.0) as i16;
            bytes.extend_from_slice(&sample.to_le_bytes());
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let length = bytes.len() as u32 - 8;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        std::fs::write(path, bytes).unwrap();
    }

    fn drain_all(pipeline: &mut TrackPipeline) -> usize {
        let mut total = 0usize;
        let mut out = Vec::new();
        loop {
            let n = pipeline.pull(&mut out, 4800).unwrap();
            if n == 0 {
                break;
            }
            total += n;
        }
        total
    }

    #[test]
    fn open_at_plays_from_offset_and_seek_maps_to_virtual_time() {
        let dir = std::env::temp_dir().join(format!("sonora-pipe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("full.wav");
        write_wav(&path, 2000);
        // 整轨：约 2 秒 = 96000 帧
        let full_frames = drain_all(&mut TrackPipeline::open(&path, 48000, 1.0).unwrap());
        assert!((full_frames as i64 - 96_000).abs() < 2_000, "整轨 {full_frames}");
        // CUE 分轨：500ms 起播，素材 1.5 秒
        let mut cue = TrackPipeline::open_at(&path, 48000, 1.0, 500).unwrap();
        let cue_frames = drain_all(&mut cue);
        assert!(
            (cue_frames as i64 - 72_000).abs() < 2_000,
            "分轨 {cue_frames}"
        );
        // seek 到虚拟 1 秒 = 文件内 1.5 秒：剩余 ≈ 0.5 秒
        let mut cue = TrackPipeline::open_at(&path, 48000, 1.0, 500).unwrap();
        cue.seek_ms(1000).unwrap();
        let rest = drain_all(&mut cue);
        assert!((rest as i64 - 24_000).abs() < 2_000, "seek 后剩余 {rest}");
        std::fs::remove_dir_all(&dir).ok();
    }
}
