use super::{hash, range, Prepared};
use std::path::Path;
use symphonia::core::{
    formats::{probe::Hint, FormatOptions, TrackType},
    io::{MediaSourceStream, MediaSourceStreamOptions},
    meta::MetadataOptions,
};

fn crc8(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |mut crc, &b| {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 7
            } else {
                crc << 1
            };
        }
        crc
    })
}
fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0, |mut crc, &b| {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
        crc
    })
}
fn utf8_number(value: u64) -> Result<Vec<u8>, String> {
    if value < 128 {
        return Ok(vec![value as u8]);
    }
    for width in 2..=7 {
        let capacity = if width == 7 { 36 } else { 5 * width + 1 };
        if value < (1u64 << capacity) {
            let mut out = vec![0; width];
            let mut v = value;
            for index in (1..width).rev() {
                out[index] = 0x80 | (v & 63) as u8;
                v >>= 6;
            }
            out[0] = if width == 7 {
                0xfe
            } else {
                (0xffu16 << (8 - width)) as u8
            } | v as u8;
            return Ok(out);
        }
    }
    Err("FLAC 采样号超出 36 位".into())
}
fn header_end(bytes: &[u8]) -> Result<(usize, usize), String> {
    if bytes.len() < 8 || bytes[0] != 0xff || bytes[1] & 0xfc != 0xf8 {
        return Err("FLAC 帧同步无效".into());
    }
    let width = match bytes[4] {
        0..=127 => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        0xf0..=0xf7 => 4,
        0xf8..=0xfb => 5,
        0xfc..=0xfd => 6,
        0xfe => 7,
        _ => return Err("FLAC 帧号无效".into()),
    };
    let extra_block = match bytes[2] >> 4 {
        6 => 1,
        7 => 2,
        _ => 0,
    };
    let extra_rate = match bytes[2] & 15 {
        12 => 1,
        13 | 14 => 2,
        _ => 0,
    };
    let end = 4 + width + extra_block + extra_rate + 1;
    if end + 2 > bytes.len()
        || crc8(&bytes[..end - 1]) != bytes[end - 1]
        || crc16(&bytes[..bytes.len() - 2])
            != u16::from_be_bytes(bytes[bytes.len() - 2..].try_into().unwrap())
    {
        return Err("FLAC 帧校验失败".into());
    }
    Ok((width, end))
}

pub(super) fn prepare(path: &Path, bytes: &[u8], start: u64, end: u64) -> Result<Prepared, String> {
    if !bytes.starts_with(b"fLaC") {
        return Err("只支持原生 FLAC 容器".into());
    }
    let mut position = 4;
    let mut blocks = Vec::new();
    let mut info = None;
    let mut warnings = Vec::new();
    loop {
        let h = bytes
            .get(position..position + 4)
            .ok_or("FLAC 元数据被截断")?;
        let size = ((h[1] as usize) << 16) | ((h[2] as usize) << 8) | h[3] as usize;
        let data = bytes
            .get(position + 4..position + 4 + size)
            .ok_or("FLAC 元数据长度无效")?;
        let kind = h[0] & 127;
        if kind == 0 {
            if size != 34 {
                return Err("FLAC STREAMINFO 长度无效".into());
            }
            info = Some(data.to_vec());
        } else if [1, 4, 6].contains(&kind) {
            blocks.push((
                kind,
                if kind == 4 {
                    sanitize_comments(data, &mut warnings)?
                } else {
                    data.to_vec()
                },
            ));
        } else {
            warnings.push(format!("移除原 FLAC 的元数据块 {kind}（可能含原帧偏移）"));
        }
        position += 4 + size;
        if h[0] & 128 != 0 {
            break;
        }
    }
    let mut info = info.ok_or("FLAC 缺少 STREAMINFO")?;
    let packed = u64::from_be_bytes(info[10..18].try_into().unwrap());
    let rate = (packed >> 44) as u32;
    let total = packed & 0xfffffffff;
    if rate == 0 {
        return Err("FLAC 采样率无效".into());
    }
    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let stream = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    hint.with_extension("flac");
    let mut reader = symphonia::default::get_probe()
        .probe(
            &hint,
            stream,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| e.to_string())?;
    let id = reader
        .default_track(TrackType::Audio)
        .ok_or("FLAC 没有音轨")?
        .id;
    let mut packets = Vec::new();
    let mut frame_total = 0u64;
    while let Some(packet) = reader.next_packet().map_err(|e| e.to_string())? {
        if packet.track_id == id {
            let samples = packet.block_dur().get();
            if samples == 0 {
                return Err("FLAC 帧采样数无效".into());
            }
            frame_total += samples;
            packets.push((packet.data.into_vec(), samples));
        }
    }
    if total != 0 && total != frame_total {
        return Err("FLAC STREAMINFO 时长与完整帧不一致".into());
    }
    let (wanted_start, wanted_end) = range(start, end, rate, frame_total)?;
    let mut position = 0;
    let selected_sizes: Vec<u64> = packets
        .iter()
        .filter_map(|(_, n)| {
            let begin = position;
            position += n;
            (position > wanted_start && begin < wanted_end).then_some(*n)
        })
        .collect();
    let fixed_block = selected_sizes.first().copied().filter(|block| {
        selected_sizes[..selected_sizes.len() - 1]
            .iter()
            .all(|n| n == block)
            && selected_sizes.last().is_some_and(|n| n <= block)
    });
    let mut cursor = 0;
    let mut actual_start = None;
    let mut actual_end = 0;
    let mut frames = Vec::new();
    let mut payload = Vec::new();
    let mut rebuilt_payload = Vec::new();
    let mut written = 0u64;
    let mut min_block = u16::MAX;
    let mut max_block = 0u16;
    for (frame, samples) in packets {
        let frame_end = cursor + samples;
        if frame_end > wanted_start && cursor < wanted_end {
            let (number_width, end) = header_end(&frame)?;
            actual_start.get_or_insert(cursor);
            actual_end = frame_end;
            let mut output = frame[..4].to_vec();
            output[1] = (output[1] & !1) | u8::from(fixed_block.is_none());
            output.extend_from_slice(&utf8_number(if fixed_block.is_some() {
                frames.len() as u64
            } else {
                written
            })?);
            output.extend_from_slice(&frame[4 + number_width..end - 1]);
            output.push(crc8(&output));
            let header_len = output.len();
            let selected = &frame[end..frame.len() - 2];
            output.extend_from_slice(selected);
            let crc = crc16(&output);
            output.extend_from_slice(&crc.to_be_bytes());
            payload.extend_from_slice(selected);
            rebuilt_payload.extend_from_slice(&output[header_len..output.len() - 2]);
            min_block = min_block.min(samples as u16);
            max_block = max_block.max(samples as u16);
            written += samples;
            frames.push(output);
        }
        cursor = frame_end;
    }
    if frames.is_empty() || written > 0xfffffffff {
        return Err("FLAC 剪辑范围无效".into());
    }
    if payload != rebuilt_payload {
        return Err("FLAC 压缩子帧发生变化".into());
    }
    let (min_block, max_block) =
        fixed_block.map_or((min_block, max_block), |n| (n as u16, n as u16));
    info[..2].copy_from_slice(&min_block.max(16).to_be_bytes());
    info[2..4].copy_from_slice(&max_block.max(16).to_be_bytes());
    let min_frame = frames.iter().map(Vec::len).min().unwrap_or(0) as u32;
    let max_frame = frames.iter().map(Vec::len).max().unwrap_or(0) as u32;
    info[4..7].copy_from_slice(&min_frame.to_be_bytes()[1..]);
    info[7..10].copy_from_slice(&max_frame.to_be_bytes()[1..]);
    info[10..18].copy_from_slice(&((packed & !0xfffffffff) | written).to_be_bytes());
    info[18..34].fill(0);
    // Existing global seek/cue tables and MD5 describe another stream and cannot be retained.
    let mut out = b"fLaC".to_vec();
    let mut metadata = vec![(0u8, info)];
    metadata.extend(blocks);
    let count = metadata.len();
    for (index, (kind, data)) in metadata.into_iter().enumerate() {
        out.push(kind | if index + 1 == count { 128 } else { 0 });
        let n = data.len() as u32;
        out.extend_from_slice(&n.to_be_bytes()[1..]);
        out.extend_from_slice(&data);
    }
    for frame in frames {
        out.extend_from_slice(&frame);
    }
    warnings.push("按完整 FLAC 帧向外对齐；STREAMINFO、采样号和 CRC 已重建；MD5 标记为未知，压缩子帧保持原样。".into());
    Ok(Prepared {
        bytes: out,
        rate,
        start: actual_start.unwrap(),
        end: actual_end,
        data_hash: hash(&payload),
        warnings,
    })
}

fn sanitize_comments(data: &[u8], warnings: &mut Vec<String>) -> Result<Vec<u8>, String> {
    fn number(data: &[u8], at: &mut usize) -> Result<usize, String> {
        let n = u32::from_le_bytes(
            data.get(*at..*at + 4)
                .ok_or("FLAC 注释被截断")?
                .try_into()
                .unwrap(),
        ) as usize;
        *at += 4;
        Ok(n)
    }
    fn string<'a>(data: &'a [u8], at: &mut usize) -> Result<&'a [u8], String> {
        let n = number(data, at)?;
        let value = data.get(*at..*at + n).ok_or("FLAC 注释长度无效")?;
        *at += n;
        Ok(value)
    }
    let mut at = 0;
    let vendor = string(data, &mut at)?;
    let count = number(data, &mut at)?;
    let mut kept = Vec::new();
    for _ in 0..count {
        let value = string(data, &mut at)?;
        let key = String::from_utf8_lossy(value)
            .split('=')
            .next()
            .unwrap_or("")
            .to_ascii_uppercase();
        if ["DURATION", "LENGTH", "TLEN", "CUESHEET"].contains(&key.as_str())
            || key.starts_with("CHAPTER")
        {
            warnings.push(format!("移除原 FLAC 的 {key} 时间元数据"));
        } else {
            kept.push(value);
        }
    }
    let mut out = Vec::new();
    out.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    out.extend_from_slice(vendor);
    out.extend_from_slice(&(kept.len() as u32).to_le_bytes());
    for value in kept {
        out.extend_from_slice(&(value.len() as u32).to_le_bytes());
        out.extend_from_slice(value);
    }
    Ok(out)
}
