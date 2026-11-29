use super::{hash, range, Prepared};
#[derive(Clone)]
struct Frame {
    offset: usize,
    len: usize,
    start: u64,
    samples: u64,
    rate: u32,
    reservoir: u16,
    version: u8,
    mono: bool,
}

pub(super) fn id3_end(bytes: &[u8]) -> Result<usize, String> {
    if !bytes.starts_with(b"ID3") {
        return Ok(0);
    }
    let h = bytes.get(..10).ok_or("ID3 头被截断")?;
    if h[6..10].iter().any(|v| v & 0x80 != 0) {
        return Err("ID3 长度无效".into());
    }
    let size = h[6..10].iter().fold(0usize, |n, b| (n << 7) | *b as usize)
        + 10
        + if h[3] == 4 && h[5] & 0x10 != 0 { 10 } else { 0 };
    if size > bytes.len() {
        return Err("ID3 数据被截断".into());
    }
    Ok(size)
}

/// Keep ordinary text, cover, comments and unsynchronized lyrics; discard old position/duration indexes.
pub(super) fn metadata(bytes: &[u8], warnings: &mut Vec<String>) -> Result<Vec<u8>, String> {
    let end = id3_end(bytes)?;
    if end == 0 {
        return Ok(Vec::new());
    }
    let version = bytes[3];
    if ![3, 4].contains(&version) || bytes[5] != 0 {
        warnings.push("原 ID3 含旧版或扩展标记，未复制；音频帧保持原样".into());
        return Ok(Vec::new());
    }
    let mut payload = Vec::new();
    let mut pos = 10usize;
    while pos + 10 <= end {
        let id = &bytes[pos..pos + 4];
        if id == [0; 4] {
            break;
        }
        let size = if version == 4 {
            bytes[pos + 4..pos + 8]
                .iter()
                .fold(0usize, |n, b| (n << 7) | *b as usize)
        } else {
            u32::from_be_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize
        };
        let stop = pos.checked_add(10 + size).ok_or("ID3 帧溢出")?;
        if stop > end {
            return Err("ID3 标签帧被截断".into());
        }
        if ![
            b"TLEN".as_slice(),
            b"CHAP",
            b"CTOC",
            b"MLLT",
            b"ASPI",
            b"SEEK",
            b"ETCO",
            b"SYLT",
            b"POSS",
        ]
        .contains(&id)
        {
            payload.extend_from_slice(&bytes[pos..stop]);
        } else {
            warnings.push(format!(
                "移除原文件的 {} 时间元数据",
                String::from_utf8_lossy(id)
            ));
        }
        pos = stop;
    }
    let mut out = b"ID3".to_vec();
    out.extend_from_slice(&[version, 0, 0]);
    let n = payload.len();
    out.extend_from_slice(&[
        ((n >> 21) & 127) as u8,
        ((n >> 14) & 127) as u8,
        ((n >> 7) & 127) as u8,
        (n & 127) as u8,
    ]);
    out.extend_from_slice(&payload);
    Ok(out)
}

fn frames(bytes: &[u8]) -> Result<Vec<Frame>, String> {
    let mut pos = id3_end(bytes)?;
    let mut start = 0;
    let mut out = Vec::new();
    while pos < bytes.len() {
        if bytes.len() - pos == 128 && bytes[pos..].starts_with(b"TAG") {
            break;
        }
        if bytes[pos..].starts_with(b"APETAGEX") {
            break;
        }
        let h = bytes.get(pos..pos + 4).ok_or("MP3 帧头被截断")?;
        if h[0] != 255 || h[1] & 0xe0 != 0xe0 {
            return Err(format!("MP3 帧同步无效，偏移 {pos}"));
        }
        let version = (h[1] >> 3) & 3;
        let layer = (h[1] >> 1) & 3;
        let rate_index = (h[2] >> 2) & 3;
        let bitrate_index = (h[2] >> 4) as usize;
        if version == 1
            || layer != 1
            || rate_index == 3
            || bitrate_index == 0
            || bitrate_index == 15
        {
            return Err("MP3 剪辑仅支持 MPEG Layer III，暂不支持 free-format".into());
        }
        let base = [44100, 48000, 32000][rate_index as usize];
        let rate = base
            / if version == 3 {
                1
            } else if version == 2 {
                2
            } else {
                4
            };
        let bitrates = if version == 3 {
            [
                0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
            ]
        } else {
            [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160]
        };
        let len = (if version == 3 { 144 } else { 72 }) * bitrates[bitrate_index] * 1000
            / rate as usize
            + ((h[2] >> 1) & 1) as usize;
        let mono = h[3] >> 6 == 3;
        let crc = if h[1] & 1 == 0 { 2 } else { 0 };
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
        if len < 4 + crc + side || pos + len > bytes.len() {
            return Err("MP3 帧被截断".into());
        }
        let info = &bytes[pos + 4 + crc..pos + 4 + crc + side];
        let reservoir = if version == 3 {
            ((info[0] as u16) << 1) | (info[1] as u16 >> 7)
        } else {
            info[0] as u16
        };
        let meta = bytes
            .get(pos + 4 + crc + side..pos + 8 + crc + side)
            .is_some_and(|s| s == b"Xing" || s == b"Info")
            || bytes.get(pos + 36..pos + 40) == Some(b"VBRI");
        let samples = if meta {
            0
        } else if version == 3 {
            1152
        } else {
            576
        };
        if out
            .first()
            .is_some_and(|f: &Frame| f.rate != rate || f.version != version || f.mono != mono)
        {
            return Err("不支持中途改变 MP3 采样率或声道配置".into());
        }
        out.push(Frame {
            offset: pos,
            len,
            start,
            samples,
            rate,
            reservoir,
            version,
            mono,
        });
        pos += len;
        start += samples;
    }
    if out.is_empty() {
        return Err("MP3 没有有效音频帧".into());
    }
    Ok(out)
}

pub(super) fn prepare(bytes: &[u8], start: u64, end: u64) -> Result<Prepared, String> {
    let frames = frames(bytes)?;
    let rate = frames[0].rate;
    let tail = frames.last().unwrap();
    let (start, end) = range(start, end, rate, tail.start + tail.samples)?;
    let requested = frames
        .iter()
        .position(|f| f.start + f.samples > start)
        .ok_or("剪辑范围无效")?;
    let mut first = requested.saturating_sub(2);
    // Reservoir and synthesis overlap need preceding frames. Expand visibly rather than corrupting the first frame.
    while first > 0 && frames[first].reservoir != 0 {
        first -= 1;
    }
    let last = frames
        .iter()
        .rposition(|f| f.start < end)
        .ok_or("剪辑范围无效")?;
    let selected = &frames[first..=last];
    let mut warnings=vec!["MP3 为完整帧复制，起点向前扩展到无位储备依赖的位置并保留合成前滚。实际起点可能明显早于请求起点。".into(),"压缩音频数据不重编码；编码延迟与边界解码状态不同于采样级 PCM 裁切。".into()];
    let mut output = metadata(bytes, &mut warnings)?;
    let audio_start = output.len();
    for frame in selected {
        output.extend_from_slice(&bytes[frame.offset..frame.offset + frame.len]);
    }
    let audio_len = output.len() - audio_start;
    // Xing/Info stores stream-wide frame and byte counts. Rebuild TOC using selected frame sizes.
    let header = output[audio_start + 1];
    let crc = if header & 1 == 0 { 2 } else { 0 };
    let side = if frames[first].version == 3 {
        if frames[first].mono {
            17
        } else {
            32
        }
    } else if frames[first].mono {
        9
    } else {
        17
    };
    let x = audio_start + 4 + crc + side;
    if output
        .get(x..x + 4)
        .is_some_and(|s| s == b"Xing" || s == b"Info")
    {
        let flags = u32::from_be_bytes(
            output
                .get(x + 4..x + 8)
                .ok_or("Xing 头被截断")?
                .try_into()
                .unwrap(),
        );
        let mut at = x + 8;
        if flags & 1 != 0 {
            write_be(
                &mut output,
                at,
                selected.iter().filter(|f| f.samples > 0).count() as u32,
            )?;
            at += 4;
        }
        if flags & 2 != 0 {
            write_be(&mut output, at, audio_len as u32)?;
            at += 4;
        }
        if flags & 4 != 0 {
            let mut offsets = vec![0usize];
            for f in selected {
                offsets.push(offsets.last().unwrap() + f.len);
            }
            for p in 0..100 {
                let value = (offsets[p * selected.len() / 100] * 256 / audio_len).min(255) as u8;
                *output.get_mut(at + p).ok_or("Xing TOC 被截断")? = value;
            }
            at += 100;
        }
        if flags & 8 != 0 {
            at += 4;
        }
        if output.get(at..at + 4) == Some(b"LAME") || output.get(at..at + 4) == Some(b"Lavf") {
            if let Some(delay) = output.get_mut(at + 21..at + 24) {
                delay.fill(0);
            }
            warnings.push("已重置原文件 LAME 延迟/尾部填充，不保留失效的裁切参数".into());
        }
    }
    let vb = audio_start + 36;
    if output.get(vb..vb + 4) == Some(b"VBRI") {
        write_be(&mut output, vb + 10, audio_len as u32)?;
        write_be(
            &mut output,
            vb + 14,
            selected.iter().filter(|f| f.samples > 0).count() as u32,
        )?;
        let capacity = frames[first].len.saturating_sub(36 + 26) / 4;
        if capacity == 0 {
            return Err("VBRI 头不足以重建寻址表".into());
        }
        let per = selected.len().div_ceil(capacity).max(1);
        let entries = selected.len().div_ceil(per);
        if per > u16::MAX as usize {
            return Err("VBRI 帧索引超出支持范围".into());
        }
        for (offset, value) in [(18, entries as u16), (20, 1), (22, 4), (24, per as u16)] {
            output[vb + offset..vb + offset + 2].copy_from_slice(&value.to_be_bytes());
        }
        for (index, group) in selected.chunks(per).enumerate() {
            write_be(
                &mut output,
                vb + 26 + index * 4,
                group.iter().map(|f| f.len as u32).sum(),
            )?;
        }
        warnings.push("VBRI 帧数、字节数和寻址表已重建".into());
    }
    // Verify every byte except the explicitly rebuilt ancillary duration/seek metadata.
    let mut original = Vec::new();
    for frame in selected {
        original.extend_from_slice(&bytes[frame.offset..frame.offset + frame.len]);
    }
    let mut comparable = output[audio_start..].to_vec();
    if x >= audio_start
        && x + 4 <= audio_start + frames[first].len
        && [b"Xing".as_slice(), b"Info"]
            .contains(&original[x - audio_start..x - audio_start + 4].as_ref())
    {
        let begin = x - audio_start;
        comparable[begin..frames[first].len].copy_from_slice(&original[begin..frames[first].len]);
    }
    if original.get(36..40) == Some(b"VBRI") {
        comparable[36..frames[first].len].copy_from_slice(&original[36..frames[first].len]);
    }
    if comparable != original {
        return Err("MP3 压缩数据校验失败".into());
    }
    let data_hash = hash(&original);
    if frames[first].samples > 0 {
        // Add a non-audio Xing frame so VBR duration and seek metadata remain correct
        // even when the original stream header falls outside the selected range.
        let mut header = bytes[frames[first].offset..frames[first].offset + 4].to_vec();
        header[1] |= 1;
        header[2] = (header[2] & 0x0d) | 0xe0;
        let bitrate = if frames[first].version == 3 {
            320_000usize
        } else {
            160_000usize
        };
        let len = (if frames[first].version == 3 { 144 } else { 72 }) * bitrate / rate as usize;
        let mut xing = vec![0u8; len];
        xing[..4].copy_from_slice(&header);
        let at = 4 + side;
        xing[at..at + 4].copy_from_slice(b"Xing");
        write_be(&mut xing, at + 4, 3)?;
        write_be(&mut xing, at + 8, selected.len() as u32)?;
        write_be(&mut xing, at + 12, (audio_len + len) as u32)?;
        output.splice(audio_start..audio_start, xing);
        warnings.push(
            "已新增非音频 Xing 信息帧，重建帧数和字节数以保证 VBR 时长。原选中音频帧未改变。"
                .into(),
        );
    }
    if bytes.len() >= 128 && bytes[bytes.len() - 128..].starts_with(b"TAG") {
        output.extend_from_slice(&bytes[bytes.len() - 128..]);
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
fn write_be(bytes: &mut [u8], at: usize, value: u32) -> Result<(), String> {
    bytes
        .get_mut(at..at + 4)
        .ok_or("MP3 元数据被截断")?
        .copy_from_slice(&value.to_be_bytes());
    Ok(())
}
