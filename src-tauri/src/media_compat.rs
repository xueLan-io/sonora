//! Optional, bundled, local-only FFmpeg bridge. Existing native PCM/DSP stays intact.
use std::{
    io::{BufReader, Read},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
};

pub fn executable() -> Option<PathBuf> {
    let bundled = std::env::current_exe()
        .ok()?
        .parent()?
        .join("media/ffmpeg.exe");
    if bundled.is_file() {
        return Some(bundled);
    }
    let dev = Path::new(env!("CARGO_MANIFEST_DIR")).join("../tools/media/ffmpeg.exe");
    dev.is_file().then_some(dev)
}
pub fn command() -> Result<Command, String> {
    let mut cmd =
        Command::new(executable().ok_or("缺少媒体兼容组件，请导入包含 media 的完整更新包")?);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.args(["-nostdin", "-hide_banner"]);
    Ok(cmd)
}

pub struct AudioReader {
    child: Child,
    output: BufReader<ChildStdout>,
    pub rate: u32,
    pub channels: usize,
}
impl AudioReader {
    pub fn open(path: &Path, ms: u64) -> Result<Self, String> {
        let mut cmd = command()?;
        cmd.args(["-v", "error", "-protocol_whitelist", "file,pipe", "-i"])
            .arg(path.canonicalize().map_err(|e| e.to_string())?);
        if ms > 0 {
            cmd.args(["-ss", &format!("{:.3}", ms as f64 / 1000.0)]);
        }
        let mut child = cmd
            .args([
                "-map",
                "0:a:0",
                "-vn",
                "-sn",
                "-dn",
                "-c:a",
                "pcm_f32le",
                "-f",
                "wav",
                "pipe:1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        let output = BufReader::new(child.stdout.take().ok_or("无法打开兼容音频流")?);
        let mut reader = Self {
            child,
            output,
            rate: 0,
            channels: 0,
        };
        reader.header()?;
        Ok(reader)
    }
    fn header(&mut self) -> Result<(), String> {
        let mut header = [0u8; 12];
        self.output
            .read_exact(&mut header)
            .map_err(|_| "兼容组件无法解码此音频（可能损坏、加密或无音轨）")?;
        if (&header[..4] != b"RIFF" && &header[..4] != b"RF64") || &header[8..] != b"WAVE" {
            return Err("兼容音频流头无效".into());
        }
        for _ in 0..64 {
            let mut chunk = [0u8; 8];
            self.output
                .read_exact(&mut chunk)
                .map_err(|e| e.to_string())?;
            let size = u32::from_le_bytes(chunk[4..8].try_into().unwrap()) as usize;
            if &chunk[..4] == b"data" {
                if self.rate == 0 || self.channels == 0 {
                    return Err("兼容音频缺少采样信息".into());
                }
                return Ok(());
            }
            if size > 1024 * 1024 {
                return Err("兼容音频头过大".into());
            }
            let mut bytes = vec![0; size + size % 2];
            self.output
                .read_exact(&mut bytes)
                .map_err(|e| e.to_string())?;
            if &chunk[..4] == b"fmt " && size >= 16 {
                let code = u16::from_le_bytes(bytes[..2].try_into().unwrap());
                if code != 3 && !(code == 0xfffe && size >= 40 && bytes[24..26] == [3, 0]) {
                    return Err("兼容组件未输出浮点 PCM".into());
                }
                self.channels = u16::from_le_bytes(bytes[2..4].try_into().unwrap()) as usize;
                self.rate = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
                if !(1..=32).contains(&self.channels)
                    || !(1000..=768000).contains(&self.rate)
                    || bytes[14..16] != [32, 0]
                {
                    return Err("兼容音频参数超出范围".into());
                }
            }
        }
        Err("兼容音频头无 data 区块".into())
    }
    pub fn decode(&mut self, out: &mut Vec<f32>, packets: usize) -> Result<bool, String> {
        let mut bytes = vec![0u8; packets.clamp(1, 64) * 1024 * self.channels * 4];
        let mut n = 0;
        while n < bytes.len() {
            match self
                .output
                .read(&mut bytes[n..])
                .map_err(|e| e.to_string())?
            {
                0 => break,
                count => n += count,
            }
        }
        if n % (self.channels * 4) != 0 {
            return Err("兼容音频流不完整".into());
        }
        out.extend(
            bytes[..n]
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes(b.try_into().unwrap())),
        );
        if n < bytes.len() {
            let status = self.child.wait().map_err(|e| e.to_string())?;
            if !status.success() {
                return Err("兼容组件解码失败，原文件保留".into());
            }
            return Ok(true);
        }
        Ok(false)
    }
}
impl Drop for AudioReader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub fn probe(path: &Path) -> Result<crate::library::tags::ParsedTrack, String> {
    let output = command()?
        .args(["-protocol_whitelist", "file,pipe", "-i"])
        .arg(path.canonicalize().map_err(|e| e.to_string())?)
        .args(["-map_metadata", "0", "-f", "ffmetadata", "pipe:1"])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err("无法读取兼容音频信息".into());
    }
    let mut tags = std::collections::HashMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some((k, v)) = line.split_once('=') {
            tags.insert(k.to_ascii_lowercase(), v.to_owned());
        }
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let duration_ms = stderr
        .split("Duration: ")
        .nth(1)
        .and_then(|s| s.split(',').next())
        .and_then(|s| {
            let n = s
                .split(':')
                .map(str::parse::<f64>)
                .collect::<Result<Vec<_>, _>>()
                .ok()?;
            (n.len() == 3).then(|| ((n[0] * 3600.0 + n[1] * 60.0 + n[2]) * 1000.0) as u64)
        })
        .unwrap_or(0);
    let reader = AudioReader::open(path, 0)?;
    Ok(crate::library::tags::ParsedTrack {
        title: tags.remove("title").unwrap_or_else(|| {
            path.file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        }),
        artist: tags.remove("artist").unwrap_or_else(|| "未知艺术家".into()),
        album: tags.remove("album").unwrap_or_else(|| "未知专辑".into()),
        album_artist: tags.remove("album_artist").unwrap_or_default(),
        genre: tags.remove("genre").unwrap_or_default(),
        composer: tags.remove("composer").unwrap_or_default(),
        duration_ms,
        sample_rate: reader.rate,
        channels: reader.channels as u16,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compat_decodes_real_compressed_samples_and_seeks() {
        assert!(
            executable().is_some(),
            "format tests require bundled media component"
        );
        let dir = std::env::temp_dir().join(format!("sonora-media-test-{}", crate::util::new_id()));
        std::fs::create_dir(&dir).unwrap();
        for (extension, codec) in [
            ("wma", "wmav2"),
            ("wv", "wavpack"),
            ("tta", "tta"),
            ("opus", "fixture"),
            ("ac3", "ac3"),
            ("flac", "flac"),
            ("m4b", "aac"),
        ] {
            let path = dir.join(format!("立体声 测试.{extension}"));
            if codec == "fixture" {
                std::fs::copy(
                    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/media/opus.ogg"),
                    &path,
                )
                .unwrap();
            } else {
                let status = command()
                    .unwrap()
                    .args([
                        "-v",
                        "error",
                        "-f",
                        "lavfi",
                        "-i",
                        "aevalsrc=0.1*sin(2*PI*440*t)|0.06*sin(2*PI*660*t):s=44100:d=1.2",
                        "-c:a",
                        codec,
                    ])
                    .arg(&path)
                    .status()
                    .unwrap();
                assert!(status.success(), "encode {extension}");
            }
            let meta = crate::library::tags::parse_file(&path).unwrap();
            assert!(meta.duration_ms > 800, "{extension} metadata {meta:?}");
            let mut source = crate::audio::decoder::SourceDecoder::open(&path).unwrap();
            assert_eq!(source.channels(), 2, "{extension}");
            let mut pcm = Vec::new();
            source.decode(&mut pcm, 4).unwrap();
            assert!(!pcm.is_empty(), "{extension}");
            assert!(pcm.iter().all(|s| s.is_finite()));
            assert!(pcm.iter().any(|s| s.abs() > 0.01));
            source.seek_ms(600).unwrap();
            pcm.clear();
            source.decode(&mut pcm, 4).unwrap();
            assert!(!pcm.is_empty(), "seek {extension}");
        }
        assert!(AudioReader::open(&dir.join("missing.ape"), 0).is_err());
        crate::local_update::no_links(&dir).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
