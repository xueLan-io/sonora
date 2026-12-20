use super::{hash, range, Prepared};
pub(super) fn prepare(bytes: &[u8], start: u64, end: u64) -> Result<Prepared, String> {
    if bytes.get(..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
        return Err("只支持 RIFF WAVE，暂不支持 RF64/RIFX".into());
    }
    let declared =
        u32::from_le_bytes(bytes.get(4..8).ok_or("WAV 头不完整")?.try_into().unwrap()) as usize + 8;
    if declared > bytes.len() || declared < 12 {
        return Err("WAV RIFF 长度无效".into());
    }
    let bytes = &bytes[..declared];
    let mut chunks = Vec::new();
    let mut pos = 12usize;
    let mut format = None;
    let mut data = None;
    while pos + 8 <= bytes.len() {
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let stop = pos.checked_add(8 + size).ok_or("WAV 长度溢出")?;
        if stop > bytes.len() {
            return Err("WAV 区块被截断".into());
        }
        let id = &bytes[pos..pos + 4];
        let value = &bytes[pos + 8..stop];
        if id == b"fmt " {
            format = Some(value);
        }
        if id == b"data" {
            if data.is_some() {
                return Err("暂不支持多 data 区块 WAV".into());
            }
            data = Some(value);
        }
        chunks.push((id, value));
        pos = stop + (size % 2);
    }
    if pos != bytes.len() {
        return Err("WAV 区块或填充被截断".into());
    }
    let format = format.ok_or("WAV 缺少 fmt")?;
    if format.len() < 16 {
        return Err("WAV fmt 不完整".into());
    }
    let mut codec = u16::from_le_bytes(format[..2].try_into().unwrap());
    let channels = u16::from_le_bytes(format[2..4].try_into().unwrap());
    let rate = u32::from_le_bytes(format[4..8].try_into().unwrap());
    let align = u16::from_le_bytes(format[12..14].try_into().unwrap()) as usize;
    let bits = u16::from_le_bytes(format[14..16].try_into().unwrap());
    if codec == 0xfffe {
        if format.len() < 40
            || format[26..40] != [0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]
        {
            return Err("WAVE extensible PCM/浮点子格式无效".into());
        }
        codec = u16::from_le_bytes(format[24..26].try_into().unwrap());
    }
    if ![1, 3].contains(&codec)
        || (codec == 1 && ![8, 16, 24, 32].contains(&bits))
        || (codec == 3 && ![32, 64].contains(&bits))
        || rate == 0
        || channels == 0
        || align == 0
        || align != channels as usize * (bits as usize).div_ceil(8)
    {
        return Err("原生 WAV 剪辑仅支持合法的 PCM 或 IEEE 浮点格式".into());
    }
    let data = data.ok_or("WAV 缺少 data")?;
    if data.len() % align != 0 {
        return Err("WAV 音频未按采样帧对齐".into());
    }
    let (start, end) = range(start, end, rate, (data.len() / align) as u64)?;
    let selected = &data[start as usize * align..end as usize * align];
    let mut output = b"RIFF\0\0\0\0WAVE".to_vec();
    let mut warnings = Vec::new();
    for (id, value) in chunks {
        let fact;
        let value = if id == b"data" {
            selected
        } else if id == b"fact" {
            fact = (end - start).to_le_bytes();
            &fact[..4]
        } else if (id == b"LIST" && value.starts_with(b"INFO")) || id == b"fmt " {
            value
        } else {
            warnings.push(format!(
                "移除原文件的 {} 元数据，避免保留失效时间或偏移",
                String::from_utf8_lossy(id)
            ));
            continue;
        };
        output.extend_from_slice(id);
        output.extend_from_slice(&(value.len() as u32).to_le_bytes());
        output.extend_from_slice(value);
        if value.len() % 2 != 0 {
            output.push(0);
        }
    }
    let size = u32::try_from(output.len() - 8).map_err(|_| "输出超过 RIFF 长度限制")?;
    output[4..8].copy_from_slice(&size.to_le_bytes());
    let check = prepare_data(&output)?;
    if check != selected {
        return Err("WAV 选中采样字节校验失败".into());
    }
    Ok(Prepared {
        bytes: output,
        rate,
        start,
        end,
        data_hash: hash(selected),
        warnings,
    })
}
fn prepare_data(bytes: &[u8]) -> Result<&[u8], String> {
    let mut pos = 12;
    while pos + 8 <= bytes.len() {
        let n = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        if bytes.get(pos..pos + 4) == Some(b"data") {
            return bytes
                .get(pos + 8..pos + 8 + n)
                .ok_or("WAV data 截断".into());
        }
        pos += 8 + n + n % 2;
    }
    Err("WAV data 不存在".into())
}
