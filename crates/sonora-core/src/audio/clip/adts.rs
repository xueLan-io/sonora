use super::{hash, range, Prepared};
const RATES: [u32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];
#[derive(Clone)]
struct Frame {
    offset: usize,
    len: usize,
    start: u64,
    samples: u64,
    rate: u32,
    config: u16,
}
fn frames(bytes: &[u8]) -> Result<Vec<Frame>, String> {
    let mut result = Vec::new();
    let mut pos = 0;
    let mut start = 0;
    // ID3v2 may precede ADTS. Preserve it as metadata, outside frame indexing.
    if bytes.starts_with(b"ID3") {
        pos = super::mp3::id3_end(bytes)?;
    }
    while pos < bytes.len() {
        let h = bytes.get(pos..pos + 7).ok_or("ADTS 帧头被截断")?;
        if h[0] != 0xff || h[1] & 0xf6 != 0xf0 {
            return Err("不是连续的 AAC ADTS 帧；不支持 MP4/M4A 或 ADIF".into());
        }
        if h[2] >> 6 != 1 || h[6] & 3 != 0 {
            return Err(
                "AAC 剪辑目前支持 AAC-LC、每帧一个原始数据块的 ADTS；不支持 HE-AAC/多块帧".into(),
            );
        }
        let rate = *RATES
            .get(((h[2] >> 2) & 15) as usize)
            .ok_or("ADTS 采样率无效")?;
        let len = (((h[3] & 3) as usize) << 11) | ((h[4] as usize) << 3) | (h[5] as usize >> 5);
        let header = if h[1] & 1 == 1 { 7 } else { 9 };
        if len < header || pos + len > bytes.len() {
            return Err("ADTS 帧长度无效".into());
        }
        let samples = 1024 * (1 + (h[6] & 3) as u64);
        let config = ((h[2] as u16 & 0xfc) << 4) | ((h[2] as u16 & 1) << 2) | (h[3] as u16 >> 6);
        if result
            .first()
            .is_some_and(|f: &Frame| f.rate != rate || f.config != config)
        {
            return Err("不支持中途改变 AAC 配置".into());
        }
        result.push(Frame {
            offset: pos,
            len,
            start,
            samples,
            rate,
            config,
        });
        pos += len;
        start += samples;
    }
    if result.is_empty() {
        return Err("没有 ADTS 帧".into());
    }
    Ok(result)
}
pub(super) fn prepare(bytes: &[u8], start: u64, end: u64) -> Result<Prepared, String> {
    let frames = frames(bytes)?;
    let rate = frames[0].rate;
    let last = frames.last().unwrap();
    let (start, end) = range(start, end, rate, last.start + last.samples)?;
    let first = frames
        .iter()
        .position(|f| f.start + f.samples > start)
        .ok_or("剪辑范围无效")?
        .saturating_sub(1);
    let last = frames
        .iter()
        .rposition(|f| f.start < end)
        .ok_or("剪辑范围无效")?;
    let selected = &frames[first..=last];
    let mut warnings = vec![
        "按完整 ADTS 帧切割，保留最多一帧前滚以建立解码重叠状态；压缩数据未重编码。".into(),
        "支持 ADTS .aac；不支持 MP4/M4A 容器、ADIF 或中途切换配置。".into(),
    ];
    let mut output = super::mp3::metadata(bytes, &mut warnings)?;
    let payload_start = output.len();
    for frame in selected {
        output.extend_from_slice(&bytes[frame.offset..frame.offset + frame.len]);
    }
    let data_hash = hash(&output[payload_start..]);
    let output_frames = frames_fn(&output)?;
    let mut compare = Vec::new();
    for frame in output_frames {
        compare.extend_from_slice(&output[frame.offset..frame.offset + frame.len]);
    }
    if hash(&compare) != data_hash {
        return Err("ADTS 压缩帧校验失败".into());
    }
    Ok(Prepared {
        bytes: output,
        rate,
        start: frames[first].start,
        end: frames[last].start + frames[last].samples,
        data_hash,
        warnings,
    })
}
fn frames_fn(bytes: &[u8]) -> Result<Vec<Frame>, String> {
    frames(bytes)
}
