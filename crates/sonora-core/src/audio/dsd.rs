//! DSD (Direct Stream Digital) 音频解码模块。
//!
//! 支持两种容器：
//! - DSF：块交错（每个 block 内先 ch0 的 block_size 字节，再 ch1 ...）
//! - DFF / DSDIFF：字节交错（byte0=ch0, byte1=ch1, ...）
//!
//! 输出为 PCM 域的 f32 交错采样，抽取倍率 M=64
//! （DSD64 -> 44.1k，DSD128 -> 88.2k，DSD256 -> 176.4k，DSD512 -> 352.8k）。
//!
//! DSD -> PCM 使用 4 级 CIC 抽取滤波器。其传递函数为
//! `H(z) = (1 - z^-M)^4 / (1 - z^-1)^4`，等价于 4 个长度 M 的移动平均级联
//! （253 tap FIR）。实现上保留「积分器运行在 DSD 速率 + 梳状微分器运行在
//! PCM 速率」的经典两级结构，但积分器累加使用 i64 回绕运算：只要最终
//! 输出落在 i64 范围内（有界于 M^4），回绕不影响差分结果的正确性，
//! 从而避免长时间播放时积分器溢出/丢精度。

// info/total_frames 等查询接口预留给资料库详情展示
#![allow(dead_code)]

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// 抽取倍率：PCM 采样率 = dsd_rate / M
const M: u64 = 64;
/// CIC 级数
const STAGES: usize = 4;
/// 兜底倍率下限
const MIN_M: u64 = 16;
/// 兜底参考速率：dsd_rate / 44100
const FALLBACK_RATE: u64 = 44100;
/// PCM 输出采样率下限（低于它才启用兜底倍率）
const MIN_PCM_RATE: u64 = 22050;

/// DSD 解码器公开信息
#[derive(Debug, Clone)]
pub struct DsdInfo {
    /// PCM 输出采样率
    pub sample_rate: u32,
    /// 声道数
    pub channels: u16,
    /// PCM 输出域的总帧数
    pub total_frames: u64,
    /// 原始 DSD 位速率（如 2822400）
    pub dsd_rate: u64,
    /// 容器类型："DSF" 或 "DFF"
    pub container: String,
}

/// DSD 解码器：DSF / DFF 容器 -> 交错 f32 PCM
pub struct DsdReader {
    info: DsdInfo,
    file: File,
    /// 数据区起始偏移（DSF: data chunk 负载；DFF: DSD chunk 负载）
    data_start: u64,
    /// 数据区字节数
    data_len: u64,
    /// true = DSF，false = DFF
    is_dsf: bool,
    /// 抽取倍率
    m: u64,
    /// CIC 直流增益（= m^STAGES），用于归一化
    gain: f64,
    /// DSF: 每声道块字节数
    block_size: u64,
    /// DSF: 每个 block 包含的 PCM 帧数 = block_size * 8 / m
    block_frames: u64,
    /// 已解码的 PCM 帧数
    frame_pos: u64,
    /// 每声道 CIC 积分器状态（i64 回绕运算）
    integ: Vec<[i64; STAGES]>,
    /// 每声道 CIC 梳状状态
    comb: Vec<[i64; STAGES]>,
    /// 读取缓冲区（复用，避免每帧分配）
    buf: Vec<u8>,
}

impl DsdReader {
    /// 打开文件；不是 DSF/DFF 返回 Err("not a dsd file")
    pub fn open(path: &Path) -> Result<Self, String> {
        let mut file = File::open(path).map_err(|e| format!("打开文件失败: {e}"))?;
        let mut magic = [0u8; 4];
        read_exact_at(&mut file, &mut magic, 0)?;
        if &magic == b"DSD " {
            Self::open_dsf(file)
        } else if &magic == b"FRM8" {
            Self::open_dff(file)
        } else {
            Err("not a dsd file".to_string())
        }
    }

    /// 解析 DSF 容器
    fn open_dsf(mut file: File) -> Result<Self, String> {
        // 文件头 28 字节："DSD " + chunk_size u64 + total_file_size u64 + metadata_pointer u64
        let mut head = [0u8; 28];
        read_exact_at(&mut file, &mut head, 0)?;
        let _chunk_size = le_u64(&head[4..12]);
        let _total_size = le_u64(&head[12..20]);
        let _meta_ptr = le_u64(&head[20..28]);

        // fmt chunk 位于偏移 28，共 52 字节（12 字节头 + 40 字节负载）
        let mut fmt = [0u8; 52];
        read_exact_at(&mut file, &mut fmt, 28)?;
        if &fmt[0..4] != b"fmt " {
            return Err("DSF: 缺少 fmt chunk".to_string());
        }
        let version = le_u32(&fmt[12..16]);
        let format_id = le_u32(&fmt[16..20]);
        if version != 1 || format_id != 0 {
            return Err("DSF: 仅支持 version 1 / format 0 (原始 DSD)".to_string());
        }
        let channel_num = le_u32(&fmt[24..28]) as u64;
        let dsd_rate = le_u32(&fmt[28..32]) as u64;
        let _bits = le_u32(&fmt[32..36]);
        let sample_count = le_u64(&fmt[36..44]);
        let block_size = le_u32(&fmt[44..48]) as u64;
        if channel_num == 0 || dsd_rate == 0 {
            return Err("DSF: 非法声道数或采样率".to_string());
        }
        if block_size == 0 {
            return Err("DSF: block_size 不能为 0".to_string());
        }

        // data chunk 头位于偏移 80，负载从 92 开始
        let mut dh = [0u8; 12];
        read_exact_at(&mut file, &mut dh, 80)?;
        if &dh[0..4] != b"data" {
            return Err("DSF: 缺少 data chunk".to_string());
        }
        let data_len = le_u64(&dh[4..12]);
        let data_start = 92;

        let m = choose_m(dsd_rate);
        let pcm_rate = (dsd_rate / m) as u32;
        // 每块可容纳的 PCM 帧数
        let block_frames = block_size * 8 / m;
        if block_frames == 0 {
            return Err("DSF: block_size 过小，无法容纳一个 PCM 帧".to_string());
        }
        // 以数据长度裁剪总帧数（按每声道可用字节估算）
        let per_ch_bytes = data_len / channel_num;
        let avail_frames = per_ch_bytes * 8 / m;
        // sample_count 是每声道 DSD 采样（位）数，需除以倍率换算到 PCM 帧
        let total_frames = (sample_count / m).min(avail_frames);

        let info = DsdInfo {
            sample_rate: pcm_rate,
            channels: channel_num as u16,
            total_frames,
            dsd_rate,
            container: "DSF".to_string(),
        };
        let gain = (m as f64).powi(STAGES as i32);

        let mut r = DsdReader {
            info,
            file,
            data_start,
            data_len,
            is_dsf: true,
            m,
            gain,
            block_size,
            block_frames,
            frame_pos: 0,
            integ: vec![[0i64; STAGES]; channel_num as usize],
            comb: vec![[0i64; STAGES]; channel_num as usize],
            buf: Vec::new(),
        };
        r.reset_filters();
        Ok(r)
    }

    /// 解析 DFF / DSDIFF 容器
    fn open_dff(mut file: File) -> Result<Self, String> {
        // "FRM8" + size u64 BE + "DSD "（form type 位于偏移 12）
        let mut head = [0u8; 16];
        read_exact_at(&mut file, &mut head, 0)?;
        if &head[0..4] != b"FRM8" || &head[12..16] != b"DSD " {
            return Err("not a dsd file".to_string());
        }
        let file_len = file
            .metadata()
            .map_err(|e| format!("读取文件信息失败: {e}"))?
            .len();

        let mut dsd_rate: u64 = 0;
        let mut channel_num: u64 = 0;
        let mut data_start: u64 = 0;
        let mut data_len: u64 = 0;
        let mut saw_data = false;

        // 遍历顶层 chunk（size 为大端 u64，奇数长度需补 1 字节对齐）。
        // 注意 form type "DSD " 占 12..16，chunk 从 16 开始。
        let mut pos: u64 = 16;
        while pos + 12 <= file_len {
            let mut ch = [0u8; 12];
            read_exact_at(&mut file, &mut ch, pos)?;
            let size = be_u64(&ch[4..12]);
            let body = pos + 12;
            match &ch[0..4] {
                b"PROP" => {
                    let mut sub = [0u8; 4];
                    read_exact_at(&mut file, &mut sub, body)?;
                    if &sub != b"SND " {
                        return Err("DFF: PROP 子类型不是 SND ".to_string());
                    }
                    let prop_end = body + size;
                    let mut p = body + 4;
                    while p + 12 <= prop_end {
                        let mut sc = [0u8; 12];
                        read_exact_at(&mut file, &mut sc, p)?;
                        let ssize = be_u64(&sc[4..12]);
                        let sbody = p + 12;
                        match &sc[0..4] {
                            b"FS  " => {
                                let mut b = [0u8; 4];
                                read_exact_at(&mut file, &mut b, sbody)?;
                                dsd_rate = be_u32(&b) as u64;
                            }
                            b"CHNL" => {
                                let mut b = [0u8; 2];
                                read_exact_at(&mut file, &mut b, sbody)?;
                                channel_num = be_u16(&b) as u64;
                            }
                            b"CMPR" => {
                                let mut b = [0u8; 4];
                                read_exact_at(&mut file, &mut b, sbody)?;
                                if &b != b"DSD " {
                                    return Err("DFF: 不支持 DST 压缩的 DSD 数据".to_string());
                                }
                            }
                            _ => {}
                        }
                        p = sbody + ssize + (ssize & 1);
                    }
                }
                b"DSD " => {
                    data_start = body;
                    data_len = size;
                    saw_data = true;
                }
                _ => {}
            }
            pos = body + size + (size & 1);
        }

        if !saw_data {
            return Err("DFF: 缺少 DSD 数据 chunk".to_string());
        }
        if dsd_rate == 0 || channel_num == 0 {
            return Err("DFF: 缺少 FS 或 CHNL chunk".to_string());
        }

        let m = choose_m(dsd_rate);
        let pcm_rate = (dsd_rate / m) as u32;
        // 每声道可用 DSD 位数 / M
        let total_frames = (data_len / channel_num) * 8 / m;

        let info = DsdInfo {
            sample_rate: pcm_rate,
            channels: channel_num as u16,
            total_frames,
            dsd_rate,
            container: "DFF".to_string(),
        };
        let gain = (m as f64).powi(STAGES as i32);

        let mut r = DsdReader {
            info,
            file,
            data_start,
            data_len,
            is_dsf: false,
            m,
            gain,
            block_size: 0,
            block_frames: 0,
            frame_pos: 0,
            integ: vec![[0i64; STAGES]; channel_num as usize],
            comb: vec![[0i64; STAGES]; channel_num as usize],
            buf: Vec::new(),
        };
        r.reset_filters();
        Ok(r)
    }

    /// 公开信息
    pub fn info(&self) -> &DsdInfo {
        &self.info
    }

    /// PCM 输出采样率
    pub fn sample_rate(&self) -> u32 {
        self.info.sample_rate
    }

    /// 声道数
    pub fn channels(&self) -> u16 {
        self.info.channels
    }

    /// PCM 输出域的总帧数
    pub fn total_frames(&self) -> u64 {
        self.info.total_frames
    }

    /// 重置 CIC 滤波器状态
    fn reset_filters(&mut self) {
        for i in self.integ.iter_mut() {
            *i = [0i64; STAGES];
        }
        for c in self.comb.iter_mut() {
            *c = [0i64; STAGES];
        }
    }

    /// 解码最多 frames 帧（PCM 域）交错 f32 到 out（先 clear 再填充）。
    /// 返回实际帧数；已到文件尾返回 0。
    pub fn decode_into(&mut self, out: &mut Vec<f32>, frames: usize) -> Result<usize, String> {
        out.clear();
        if frames == 0 || self.frame_pos >= self.info.total_frames {
            return Ok(0);
        }
        let want = frames.min((self.info.total_frames - self.frame_pos) as usize);
        out.reserve(want * self.info.channels as usize);
        let mut produced = 0usize;
        while produced < want {
            let n = if self.is_dsf {
                self.decode_block_dsf(out, want - produced)?
            } else {
                self.decode_chunk_dff(out, want - produced)?
            };
            if n == 0 {
                break;
            }
            produced += n;
        }
        Ok(produced)
    }

    /// DSF：按块解码（一个 block 一次读入，块内多帧连续处理）
    fn decode_block_dsf(&mut self, out: &mut Vec<f32>, want: usize) -> Result<usize, String> {
        let channels = self.info.channels as usize;
        let block = self.frame_pos / self.block_frames;
        let in_block = self.frame_pos % self.block_frames;
        let n = want.min((self.block_frames - in_block) as usize);
        if n == 0 {
            return Ok(0);
        }

        let block_stride = self.block_size as usize * channels;
        let block_start = self.data_start + block * block_stride as u64;
        // 读取整个 block（不足部分补零，容忍被截断的文件）
        let avail =
            (self.data_len.saturating_sub(block * block_stride as u64) as usize).min(block_stride);
        self.buf.clear();
        self.buf.resize(avail, 0);
        read_limited(&mut self.file, &mut self.buf, block_start)?;
        self.buf.resize(block_stride, 0);

        let bs = self.block_size as usize;
        let base_sample = in_block * self.m;
        let mut bits = [0u8; 64];
        for f in 0..n {
            let s0 = base_sample + f as u64 * self.m;
            for ch in 0..channels {
                extract_dsf_bits(&self.buf, bs, ch, s0, self.m as usize, &mut bits);
                let v = self.run_cic(ch, &bits[..self.m as usize]);
                out.push(v);
            }
        }
        self.frame_pos += n as u64;
        Ok(n)
    }

    /// DFF：按字节交接触发解码
    fn decode_chunk_dff(&mut self, out: &mut Vec<f32>, want: usize) -> Result<usize, String> {
        let channels = self.info.channels as usize;
        let m = self.m as usize;
        let n = want;
        let s0 = self.frame_pos * self.m;
        let s1 = s0 + n as u64 * self.m;

        // 交叠流的字节范围：[首 sample 所在字节组, 末 sample 所在字节组]
        let first_byte = (s0 / 8) * channels as u64;
        let last_byte = ((s1 - 1) / 8) * channels as u64 + (channels as u64 - 1);
        let span = (last_byte + 1 - first_byte) as usize;

        let avail = (self.data_len.saturating_sub(first_byte) as usize).min(span);
        self.buf.clear();
        self.buf.resize(span, 0);
        read_limited(
            &mut self.file,
            &mut self.buf[..avail],
            self.data_start + first_byte,
        )?;

        let mut bits = [0u8; 64];
        for f in 0..n {
            let base = s0 + f as u64 * self.m;
            for ch in 0..channels {
                for (i, bit) in bits.iter_mut().enumerate().take(m) {
                    let s = base + i as u64;
                    let byte = (s / 8) * channels as u64 + ch as u64;
                    let idx = (byte - first_byte) as usize;
                    *bit = if idx < self.buf.len() {
                        (self.buf[idx] >> (7 - (s % 8) as u32)) & 1
                    } else {
                        0
                    };
                }
                let v = self.run_cic(ch, &bits[..m]);
                out.push(v);
            }
        }
        self.frame_pos += n as u64;
        Ok(n)
    }

    /// 对单声道运行一次 4 级 CIC 抽取：输入 m 个 DSD 位，输出一个 PCM 采样。
    /// 积分器在 DSD 速率累加，梳状微分器在 PCM 速率差分。
    #[inline]
    fn run_cic(&mut self, ch: usize, bits: &[u8]) -> f32 {
        let mut integ = self.integ[ch];
        let mut comb = self.comb[ch];
        let mut last: i64 = 0;
        for &b in bits {
            // MSB 先行语义已由调用方保证：1 -> +1，0 -> -1
            let x: i64 = if b == 1 { 1 } else { -1 };
            let mut v = x;
            for stage in &mut integ {
                // 回绕加法：积分器可无限增长，但模 2^64 的差分结果不变
                *stage = stage.wrapping_add(v);
                v = *stage;
            }
            last = v;
        }
        // 梳状：4 级一阶差分（延迟 1 个 PCM 采样）
        let mut d = last;
        for stage in &mut comb {
            let t = d.wrapping_sub(*stage);
            *stage = d;
            d = t;
        }
        self.integ[ch] = integ;
        self.comb[ch] = comb;
        // 归一化 + 限幅
        (d as f64 / self.gain).clamp(-1.0, 1.0) as f32
    }

    /// 跳转到指定 PCM 帧
    pub fn seek_frame(&mut self, frame: u64) -> Result<(), String> {
        if frame > self.info.total_frames {
            return Err(format!(
                "seek 超出范围: {} > {}",
                frame, self.info.total_frames
            ));
        }
        self.frame_pos = frame;
        self.reset_filters();
        Ok(())
    }
}

/// 选择抽取倍率：固定 64；若 dsd_rate/64 < 22050 则退化为
/// dsd_rate/44100 的下取整（且不小于 16）
fn choose_m(dsd_rate: u64) -> u64 {
    if dsd_rate / M >= MIN_PCM_RATE {
        return M;
    }
    (dsd_rate / FALLBACK_RATE).max(MIN_M).max(1)
}

/// 从 DSF block 缓冲区取出某声道自 sample 起的第 i 个 DSD 位
#[inline]
fn extract_dsf_bits(
    buf: &[u8],
    block_size: usize,
    ch: usize,
    start: u64,
    m: usize,
    out: &mut [u8; 64],
) {
    let ch_base = ch as u64 * block_size as u64 * 8;
    for (i, bit) in out.iter_mut().enumerate().take(m) {
        let bit_pos = ch_base + start + i as u64;
        let idx = (bit_pos / 8) as usize;
        *bit = if idx < buf.len() {
            // Sony DSF v1.01 规范：bits per sample = 1 时按 LSB first 存储
            // （DFF/DSDIFF 才是 MSB first，decode_chunk_dff 的取位方向与其一致）。
            (buf[idx] >> (bit_pos % 8) as u32) & 1
        } else {
            0
        };
    }
}

// ---------- 小端 / 大端读取辅助 ----------

fn le_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

fn le_u64(b: &[u8]) -> u64 {
    u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

fn be_u32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn be_u16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn be_u64(b: &[u8]) -> u64 {
    u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
}

/// 在指定偏移读取精确长度数据（不足报错）
fn read_exact_at(file: &mut File, buf: &mut [u8], offset: u64) -> Result<(), String> {
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("seek 失败: {e}"))?;
    file.read_exact(buf).map_err(|e| format!("读取失败: {e}"))
}

/// 在指定偏移读取数据，容忍短读（未读到的字节保持调用方预置的 0）
fn read_limited(file: &mut File, buf: &mut [u8], offset: u64) -> Result<(), String> {
    file.seek(SeekFrom::Start(offset))
        .map_err(|e| format!("seek 失败: {e}"))?;
    let mut done = 0usize;
    while done < buf.len() {
        match file.read(&mut buf[done..]) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(ref e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("读取失败: {e}")),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(std::path::PathBuf);
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    fn stereo_dsf(rate: u32) -> Fixture {
        let block = 128u32;
        let mut bytes = vec![0u8; 92];
        bytes[0..4].copy_from_slice(b"DSD ");
        bytes[4..12].copy_from_slice(&28u64.to_le_bytes());
        bytes[12..20].copy_from_slice(&(92u64 + block as u64 * 2).to_le_bytes());
        bytes[28..32].copy_from_slice(b"fmt ");
        bytes[32..40].copy_from_slice(&52u64.to_le_bytes());
        bytes[40..44].copy_from_slice(&1u32.to_le_bytes());
        bytes[48..52].copy_from_slice(&2u32.to_le_bytes());
        bytes[52..56].copy_from_slice(&2u32.to_le_bytes());
        bytes[56..60].copy_from_slice(&rate.to_le_bytes());
        bytes[60..64].copy_from_slice(&8u32.to_le_bytes());
        bytes[64..72].copy_from_slice(&(block as u64 * 8).to_le_bytes());
        bytes[72..76].copy_from_slice(&block.to_le_bytes());
        bytes[80..84].copy_from_slice(b"data");
        bytes[84..92].copy_from_slice(&(12u64 + block as u64 * 2).to_le_bytes());
        bytes.extend(vec![255; block as usize]);
        bytes.extend(vec![0; block as usize]);
        let path =
            std::env::temp_dir().join(format!("sonora-dsf-{}.dsf", crate::util::new_id()));
        std::fs::write(&path, bytes).unwrap();
        Fixture(path)
    }
    #[test]
    fn dsf_stereo_dc_gain_and_eof() {
        let file = stereo_dsf(2_822_400);
        let mut reader = DsdReader::open(&file.0).unwrap();
        assert_eq!(reader.sample_rate(), 44_100);
        assert_eq!(reader.channels(), 2);
        let mut out = Vec::new();
        assert_eq!(reader.decode_into(&mut out, 100).unwrap(), 16);
        assert_eq!(out.len(), 32);
        assert!((out[30] - 1.0).abs() < 0.00001);
        assert!((out[31] + 1.0).abs() < 0.00001);
        assert_eq!(reader.decode_into(&mut out, 1).unwrap(), 0);
        assert!(out.is_empty());
    }
    #[test]
    fn dsf_bits_are_lsb_first_per_sony_spec() {
        // 位序特征测试：0x01 的 bit0 是第 1 个 sample，0x80 的 bit7 是第 16 个
        // sample。MSB-first 取位会把两个脉冲都读反（全 0xFF/0x00 夹具无法区分
        // 位序，这是旧实现漏测的根因）。
        let buf = [0x01u8, 0x80, 0x00, 0x00];
        let mut out = [0u8; 64];
        extract_dsf_bits(&buf, 1, 0, 0, 16, &mut out);
        assert_eq!(out[0], 1);
        assert_eq!(out[7], 0);
        assert_eq!(out[15], 1);
        assert_eq!(out.iter().filter(|b| **b == 1).count(), 2);
    }
    #[test]
    fn dsf_streaming_and_seek_restart_match_batch() {
        let file = stereo_dsf(2_822_400);
        let mut reader = DsdReader::open(&file.0).unwrap();
        let mut batch = Vec::new();
        reader.decode_into(&mut batch, 16).unwrap();
        reader.seek_frame(0).unwrap();
        let mut streamed = Vec::new();
        let mut part = Vec::new();
        while reader.decode_into(&mut part, 3).unwrap() > 0 {
            streamed.extend_from_slice(&part);
        }
        assert_eq!(batch, streamed);
    }
    #[test]
    fn dsf_high_rates_keep_pcm_rate_metadata() {
        for multiple in [1, 2, 4, 8] {
            let file = stereo_dsf(2_822_400 * multiple);
            assert_eq!(
                DsdReader::open(&file.0).unwrap().sample_rate(),
                44_100 * multiple
            );
        }
    }
}
