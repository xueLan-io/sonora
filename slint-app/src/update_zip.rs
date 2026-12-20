//! 更新包 / 资料包专用 ZIP 读写（从 src-tauri/src/data_package/zip.rs 搬来）。
//!
//! 读取端以中央目录为准（本地头只用来定位数据起点），逐文件校验 CRC 与长度；
//! 写入端先写占位头 → 流式写数据（同时算 CRC32 与 sha256）→ 回到头部回填。
//! 刻意不引第三方 zip 包：这条路径上的每一个字节都要能被审计。

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const EOCD64_SIG: u32 = 0x0606_4b50;
const LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP64_EXTRA: u16 = 0x0001;
const COPY_BUFFER: usize = 1 << 20;
const ZIP64_THRESHOLD: u64 = 0xFFFF_0000;
const FLAG_UTF8: u16 = 0x0800;

pub const STORE: u16 = 0;
pub const DEFLATE: u16 = 8;

#[derive(Debug)]
pub enum ZipError {
    Io(io::Error),
    Format(String),
}

impl std::fmt::Display for ZipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ZipError::Io(e) => write!(f, "{e}"),
            ZipError::Format(m) => write!(f, "压缩包格式错误：{m}"),
        }
    }
}

impl std::error::Error for ZipError {}

impl From<io::Error> for ZipError {
    fn from(e: io::Error) -> Self {
        ZipError::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, ZipError>;

fn format_error(message: impl Into<String>) -> ZipError {
    ZipError::Format(message.into())
}

/// 中央目录里的一条记录。
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub method: u16,
    pub crc: u32,
    pub size: u64,
    pub compressed: u64,
    pub offset: u64,
    pub is_dir: bool,
}

struct EntryReader<'a> {
    inner: Decoder<'a>,
    remaining: u64,
    crc: Crc,
    read: u64,
}

enum Decoder<'a> {
    Store(io::Take<&'a mut File>),
    Deflate(DeflateDecoder<io::Take<&'a mut File>>),
}

impl Read for Decoder<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self {
            Decoder::Store(inner) => inner.read(buf),
            Decoder::Deflate(inner) => inner.read(buf),
        }
    }
}

impl EntryReader<'_> {
    fn verify(&self, entry: &Entry) -> Result<()> {
        if self.read != entry.size {
            return Err(format_error(format!("{} 长度不符", entry.name)));
        }
        if self.crc.sum() != entry.crc {
            return Err(format_error(format!("{} 校验失败", entry.name)));
        }
        Ok(())
    }
}

impl Read for EntryReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        let limit = buf.len().min(self.remaining as usize);
        let read = self.inner.read(&mut buf[..limit])?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "压缩条目提前结束（文件可能已损坏）",
            ));
        }
        self.crc.update(&buf[..read]);
        self.read += read as u64;
        self.remaining -= read as u64;
        Ok(read)
    }
}

pub struct ZipReader {
    file: File,
    entries: Vec<Entry>,
}

impl ZipReader {
    pub fn open(path: &Path) -> Result<Self> {
        let mut file = File::open(path)?;
        let len = file.metadata()?.len();
        if len < 22 {
            return Err(format_error("文件过小"));
        }
        let tail_len = len.min(22 + 65535);
        let mut tail = vec![0u8; tail_len as usize];
        file.seek(SeekFrom::Start(len - tail_len))?;
        file.read_exact(&mut tail)?;
        let mut eocd = None;
        for index in (0..=tail.len().saturating_sub(22)).rev() {
            if u32::from_le_bytes(tail[index..index + 4].try_into().unwrap()) == EOCD_SIG {
                eocd = Some(index);
                break;
            }
        }
        let index = eocd.ok_or_else(|| format_error("找不到中央目录结尾"))?;
        let eocd_abs = len - tail_len + index as u64;
        let field = |offset: usize, width: usize| -> u64 {
            let mut bytes = [0u8; 8];
            bytes[..width].copy_from_slice(&tail[index + offset..index + offset + width]);
            u64::from_le_bytes(bytes)
        };
        let mut count = field(10, 2);
        let mut cd_size = field(12, 4);
        let mut cd_offset = field(16, 4);
        if count == 0xFFFF || cd_size == 0xFFFF_FFFF || cd_offset == 0xFFFF_FFFF {
            let locator = eocd_abs
                .checked_sub(20)
                .ok_or_else(|| format_error("缺少 ZIP64 定位记录"))?;
            file.seek(SeekFrom::Start(locator))?;
            let mut record = [0u8; 20];
            file.read_exact(&mut record)?;
            if u32::from_le_bytes(record[0..4].try_into().unwrap()) != LOCATOR_SIG {
                return Err(format_error("缺少 ZIP64 定位记录"));
            }
            let eocd64 = u64::from_le_bytes(record[8..16].try_into().unwrap());
            file.seek(SeekFrom::Start(eocd64))?;
            let mut header = [0u8; 56];
            file.read_exact(&mut header)?;
            if u32::from_le_bytes(header[0..4].try_into().unwrap()) != EOCD64_SIG {
                return Err(format_error("ZIP64 结尾记录无效"));
            }
            count = u64::from_le_bytes(header[32..40].try_into().unwrap());
            cd_size = u64::from_le_bytes(header[40..48].try_into().unwrap());
            cd_offset = u64::from_le_bytes(header[48..56].try_into().unwrap());
        }
        if cd_offset.checked_add(cd_size).is_none_or(|end| end > len) {
            return Err(format_error("中央目录越界"));
        }
        if count > 200_000 {
            return Err(format_error("文件数量过多"));
        }
        file.seek(SeekFrom::Start(cd_offset))?;
        let mut entries = Vec::with_capacity(count as usize);
        let mut consumed = 0u64;
        let mut buffer = Vec::new();
        for _ in 0..count {
            let mut fixed = [0u8; 46];
            file.read_exact(&mut fixed)?;
            consumed += 46;
            if u32::from_le_bytes(fixed[0..4].try_into().unwrap()) != CENTRAL_SIG {
                return Err(format_error("中央目录条目无效"));
            }
            let flags = u16::from_le_bytes(fixed[8..10].try_into().unwrap());
            let method = u16::from_le_bytes(fixed[10..12].try_into().unwrap());
            let crc = u32::from_le_bytes(fixed[16..20].try_into().unwrap());
            let mut compressed = u32::from_le_bytes(fixed[20..24].try_into().unwrap()) as u64;
            let mut size = u32::from_le_bytes(fixed[24..28].try_into().unwrap()) as u64;
            let name_len = u16::from_le_bytes(fixed[28..30].try_into().unwrap()) as usize;
            let extra_len = u16::from_le_bytes(fixed[30..32].try_into().unwrap()) as usize;
            let comment_len = u16::from_le_bytes(fixed[32..34].try_into().unwrap()) as usize;
            let mut offset = u32::from_le_bytes(fixed[42..46].try_into().unwrap()) as u64;
            if name_len == 0 || name_len > 4096 || extra_len > 4096 {
                return Err(format_error("文件名或扩展字段过长"));
            }
            buffer.resize(name_len + extra_len + comment_len, 0);
            file.read_exact(&mut buffer)?;
            consumed += buffer.len() as u64;
            let name = String::from_utf8(buffer[..name_len].to_vec())
                .map_err(|_| format_error("文件名不是 UTF-8"))?;
            if size == 0xFFFF_FFFF || compressed == 0xFFFF_FFFF || offset == 0xFFFF_FFFF {
                let extra = &buffer[name_len..name_len + extra_len];
                let mut cursor = 0usize;
                let mut found = false;
                while cursor + 4 <= extra.len() {
                    let id = u16::from_le_bytes(extra[cursor..cursor + 2].try_into().unwrap());
                    let field_size =
                        u16::from_le_bytes(extra[cursor + 2..cursor + 4].try_into().unwrap())
                            as usize;
                    cursor += 4;
                    if cursor + field_size > extra.len() {
                        return Err(format_error("扩展字段越界"));
                    }
                    if id == ZIP64_EXTRA {
                        let body = &extra[cursor..cursor + field_size];
                        let mut at = 0usize;
                        let mut take8 = |target: &mut u64, at: &mut usize| -> Result<()> {
                            if *at + 8 > body.len() {
                                return Err(format_error("ZIP64 扩展字段长度不足"));
                            }
                            *target = u64::from_le_bytes(body[*at..*at + 8].try_into().unwrap());
                            *at += 8;
                            Ok(())
                        };
                        if size == 0xFFFF_FFFF {
                            take8(&mut size, &mut at)?;
                        }
                        if compressed == 0xFFFF_FFFF {
                            take8(&mut compressed, &mut at)?;
                        }
                        if offset == 0xFFFF_FFFF {
                            take8(&mut offset, &mut at)?;
                        }
                        found = true;
                        break;
                    }
                    cursor += field_size;
                }
                if !found {
                    return Err(format_error("缺少 ZIP64 扩展字段"));
                }
            }
            if flags & 0x0001 != 0 {
                return Err(format_error("不支持加密条目"));
            }
            if method != STORE && method != DEFLATE {
                return Err(format_error(format!("不支持的压缩方式 {method}")));
            }
            let is_dir = name.ends_with('/');
            if !is_dir && offset >= len {
                return Err(format_error("条目偏移越界"));
            }
            entries.push(Entry {
                name,
                method,
                crc,
                size,
                compressed,
                offset,
                is_dir,
            });
        }
        if consumed > cd_size + 4096 {
            return Err(format_error("中央目录长度不一致"));
        }
        Ok(Self { file, entries })
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    fn reader(&mut self, entry: &Entry) -> Result<EntryReader<'_>> {
        self.file.seek(SeekFrom::Start(entry.offset))?;
        let mut fixed = [0u8; 30];
        self.file.read_exact(&mut fixed)?;
        if u32::from_le_bytes(fixed[0..4].try_into().unwrap()) != LOCAL_SIG {
            return Err(format_error("本地文件头无效"));
        }
        let name_len = u16::from_le_bytes(fixed[26..28].try_into().unwrap()) as u64;
        let extra_len = u16::from_le_bytes(fixed[28..30].try_into().unwrap()) as u64;
        let start = entry.offset + 30 + name_len + extra_len;
        let len = self.file.metadata()?.len();
        if start > len || entry.compressed > len - start {
            return Err(format_error("条目数据越界"));
        }
        self.file.seek(SeekFrom::Start(start))?;
        let take = Read::take(&mut self.file, entry.compressed);
        let inner = match entry.method {
            STORE => Decoder::Store(take),
            _ => Decoder::Deflate(DeflateDecoder::new(take)),
        };
        Ok(EntryReader {
            inner,
            remaining: entry.size,
            crc: Crc::new(),
            read: 0,
        })
    }

    pub fn read_all(&mut self, name: &str, limit: u64) -> Result<Vec<u8>> {
        let entry = self
            .entries
            .iter()
            .find(|e| e.name == name)
            .ok_or_else(|| format_error(format!("缺少 {name}")))?
            .clone();
        if entry.size > limit {
            return Err(format_error(format!("{name} 过大")));
        }
        let mut reader = self.reader(&entry)?;
        let mut bytes = Vec::with_capacity(entry.size as usize);
        reader.read_to_end(&mut bytes)?;
        reader.verify(&entry)?;
        Ok(bytes)
    }

    /// 解出单个条目到目标路径（调用方负责路径安全）。
    pub fn extract_to(&mut self, entry: &Entry, target: &Path) -> Result<u64> {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut reader = self.reader(entry)?;
        let mut out = File::create(target)?;
        let mut buffer = vec![0u8; COPY_BUFFER];
        let mut total = 0u64;
        loop {
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            out.write_all(&buffer[..read])?;
            total += read as u64;
        }
        out.flush()?;
        drop(out);
        if let Err(error) = reader.verify(entry) {
            let _ = std::fs::remove_file(target);
            return Err(error);
        }
        Ok(total)
    }
}

// ── 写入端（资料包导出用）──────────────────────────────────────────

/// 只统计逻辑写入量（压缩后字节数），不改变底层缓冲行为。
struct CountingWriter<'a> {
    out: &'a mut dyn Write,
    written: u64,
}

impl Write for CountingWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.out.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// 流式 ZIP 写入：先写占位头，写完回填长度与 CRC。
pub struct ZipWriter {
    out: File,
    offset: u64,
    entries: Vec<Entry>,
    time: u16,
    date: u16,
}

impl ZipWriter {
    pub fn new(path: &Path) -> Result<Self> {
        // 资料包不需要精确时间戳：固定成 DOS 时间 2026-01-01 00:00，便于复现比较。
        Ok(Self {
            out: File::create(path)?,
            offset: 0,
            entries: Vec::new(),
            time: 0,
            date: (46 << 9) | (1 << 5) | 1,
        })
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<()> {
        self.out.write_all(bytes)?;
        self.offset += bytes.len() as u64;
        Ok(())
    }

    fn local_header(
        &self,
        name: &str,
        method: u16,
        crc: u32,
        comp: u64,
        size: u64,
        zip64: bool,
    ) -> Vec<u8> {
        let mut header = Vec::with_capacity(64);
        header.extend_from_slice(&LOCAL_SIG.to_le_bytes());
        header.extend_from_slice(&(if zip64 { 45u16 } else { 20u16 }).to_le_bytes());
        header.extend_from_slice(&FLAG_UTF8.to_le_bytes());
        header.extend_from_slice(&method.to_le_bytes());
        header.extend_from_slice(&self.time.to_le_bytes());
        header.extend_from_slice(&self.date.to_le_bytes());
        header.extend_from_slice(&crc.to_le_bytes());
        if zip64 {
            header.extend_from_slice(&u32::MAX.to_le_bytes());
            header.extend_from_slice(&u32::MAX.to_le_bytes());
            header.extend_from_slice(&(name.len() as u16).to_le_bytes());
            header.extend_from_slice(&20u16.to_le_bytes());
            header.extend_from_slice(name.as_bytes());
            header.extend_from_slice(&ZIP64_EXTRA.to_le_bytes());
            header.extend_from_slice(&16u16.to_le_bytes());
            header.extend_from_slice(&size.to_le_bytes());
            header.extend_from_slice(&comp.to_le_bytes());
        } else {
            header.extend_from_slice(&(comp as u32).to_le_bytes());
            header.extend_from_slice(&(size as u32).to_le_bytes());
            header.extend_from_slice(&(name.len() as u16).to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes());
            header.extend_from_slice(name.as_bytes());
        }
        header
    }

    /// 写一个文件条目（deflate）。`cancel` 每缓冲区检查一次，取消时整个包作废。
    pub fn add_file(
        &mut self,
        name: &str,
        source: &Path,
        cancel: &dyn Fn() -> bool,
    ) -> Result<()> {
        let meta = std::fs::metadata(source)?;
        if !meta.is_file() {
            return Err(format_error(format!("不是普通文件：{}", source.display())));
        }
        let declared = meta.len();
        let offset = self.offset;
        let zip64 = declared >= ZIP64_THRESHOLD || offset >= ZIP64_THRESHOLD;
        let header = self.local_header(name, DEFLATE, 0, 0, 0, zip64);
        self.write_all(&header)?;
        let data_start = self.offset;

        let mut input = File::open(source)?;
        let mut buffer = vec![0u8; COPY_BUFFER];
        let mut crc = Crc::new();
        let mut size = 0u64;
        {
            let counter = CountingWriter {
                out: &mut self.out,
                written: 0,
            };
            let mut encoder = DeflateEncoder::new(counter, Compression::new(6));
            loop {
                if cancel() {
                    return Err(ZipError::Format("已取消".into()));
                }
                let read = input.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                crc.update(&buffer[..read]);
                size += read as u64;
                encoder.write_all(&buffer[..read]).map_err(ZipError::Io)?;
            }
            let counter = encoder.finish().map_err(ZipError::Io)?;
            self.offset += counter.written;
        }

        let compressed = self.offset - data_start;
        let end = self.offset;
        self.out.flush()?;
        self.out.seek(SeekFrom::Start(offset))?;
        let header = self.local_header(name, DEFLATE, crc.sum(), compressed, size, zip64);
        self.out.write_all(&header)?;
        self.out.flush()?;
        self.out.seek(SeekFrom::Start(end))?;

        self.entries.push(Entry {
            name: name.to_owned(),
            method: DEFLATE,
            crc: crc.sum(),
            size,
            compressed,
            offset,
            is_dir: false,
        });
        Ok(())
    }

    /// 写内存数据条目（清单 / 说明用）。
    pub fn add_bytes(&mut self, name: &str, bytes: &[u8]) -> Result<()> {
        let offset = self.offset;
        let zip64 = bytes.len() as u64 >= ZIP64_THRESHOLD || offset >= ZIP64_THRESHOLD;
        let header = self.local_header(name, STORE, 0, 0, 0, zip64);
        self.write_all(&header)?;
        let mut crc = Crc::new();
        crc.update(bytes);
        self.write_all(bytes)?;
        let end = self.offset;
        self.out.flush()?;
        self.out.seek(SeekFrom::Start(offset))?;
        let header = self.local_header(name, STORE, crc.sum(), bytes.len() as u64, bytes.len() as u64, zip64);
        self.out.write_all(&header)?;
        self.out.flush()?;
        self.out.seek(SeekFrom::Start(end))?;
        self.entries.push(Entry {
            name: name.to_owned(),
            method: STORE,
            crc: crc.sum(),
            size: bytes.len() as u64,
            compressed: bytes.len() as u64,
            offset,
            is_dir: false,
        });
        Ok(())
    }

    /// 写中央目录并收尾，返回压缩包总字节数。
    pub fn finish(mut self) -> Result<u64> {
        let cd_offset = self.offset;
        let mut central = Vec::new();
        for entry in &self.entries {
            let zip64 = entry.size >= ZIP64_THRESHOLD
                || entry.compressed >= ZIP64_THRESHOLD
                || entry.offset >= ZIP64_THRESHOLD;
            central.extend_from_slice(&CENTRAL_SIG.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes());
            central.extend_from_slice(&(if zip64 { 45u16 } else { 20u16 }).to_le_bytes());
            central.extend_from_slice(&FLAG_UTF8.to_le_bytes());
            central.extend_from_slice(&entry.method.to_le_bytes());
            central.extend_from_slice(&self.time.to_le_bytes());
            central.extend_from_slice(&self.date.to_le_bytes());
            central.extend_from_slice(&entry.crc.to_le_bytes());
            let mut extra = Vec::new();
            if zip64 {
                central.extend_from_slice(&u32::MAX.to_le_bytes());
                central.extend_from_slice(&u32::MAX.to_le_bytes());
                extra.extend_from_slice(&ZIP64_EXTRA.to_le_bytes());
                extra.extend_from_slice(&24u16.to_le_bytes());
                extra.extend_from_slice(&entry.size.to_le_bytes());
                extra.extend_from_slice(&entry.compressed.to_le_bytes());
                extra.extend_from_slice(&entry.offset.to_le_bytes());
            } else {
                central.extend_from_slice(&(entry.compressed as u32).to_le_bytes());
                central.extend_from_slice(&(entry.size as u32).to_le_bytes());
            }
            central.extend_from_slice(&(entry.name.len() as u16).to_le_bytes());
            central.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes());
            central.extend_from_slice(&(if entry.is_dir { 0x10u32 } else { 0 }).to_le_bytes());
            if zip64 {
                central.extend_from_slice(&u32::MAX.to_le_bytes());
            } else {
                central.extend_from_slice(&(entry.offset as u32).to_le_bytes());
            }
            central.extend_from_slice(&entry.name.as_bytes());
            central.extend_from_slice(&extra);
        }
        let cd_size = central.len() as u64;
        self.write_all(&central)?;
        let total = self.offset;
        let count = self.entries.len() as u64;
        let needs64 = count > 0xFFFF || cd_offset > u32::MAX as u64 || cd_size > u32::MAX as u64;
        if needs64 {
            let eocd64 = self.offset;
            self.write_all(&EOCD64_SIG.to_le_bytes())?;
            self.write_all(&44u64.to_le_bytes())?;
            self.write_all(&20u16.to_le_bytes())?;
            self.write_all(&45u16.to_le_bytes())?;
            self.write_all(&0u32.to_le_bytes())?;
            self.write_all(&0u32.to_le_bytes())?;
            self.write_all(&count.to_le_bytes())?;
            self.write_all(&count.to_le_bytes())?;
            self.write_all(&cd_size.to_le_bytes())?;
            self.write_all(&cd_offset.to_le_bytes())?;
            self.write_all(&LOCATOR_SIG.to_le_bytes())?;
            self.write_all(&0u32.to_le_bytes())?;
            self.write_all(&eocd64.to_le_bytes())?;
            self.write_all(&1u32.to_le_bytes())?;
        }
        self.write_all(&EOCD_SIG.to_le_bytes())?;
        self.write_all(&0u16.to_le_bytes())?;
        self.write_all(&0u16.to_le_bytes())?;
        self.write_all(&(if needs64 { 0xFFFFu16 } else { count as u16 }).to_le_bytes())?;
        self.write_all(&(if needs64 { 0xFFFFu16 } else { count as u16 }).to_le_bytes())?;
        self.write_all(&(if needs64 { u32::MAX } else { cd_size as u32 }).to_le_bytes())?;
        self.write_all(&(if needs64 { u32::MAX } else { cd_offset as u32 }).to_le_bytes())?;
        self.write_all(&0u16.to_le_bytes())?;
        self.out.flush()?;
        Ok(total)
    }
}

/// Promote a completed export without destroying an older backup.
///
/// If the destination exists, keep it under a unique sibling name before installing
/// the new file. If installation fails, attempt to restore the old name.
pub fn commit_file_preserving_previous(temp: &Path, target: &Path) -> Result<Option<PathBuf>> {
    if !target.try_exists()? {
        std::fs::rename(temp, target)?;
        return Ok(None);
    }

    let file_name = target
        .file_name()
        .ok_or_else(|| format_error("导出目标没有文件名"))?
        .to_string_lossy();
    let backup = target.with_file_name(format!(
        "{file_name}.previous-{}",
        sonora_core::util::new_id()
    ));
    std::fs::rename(target, &backup)?;
    match std::fs::rename(temp, target) {
        Ok(()) => Ok(Some(backup)),
        Err(install_error) => match std::fs::rename(&backup, target) {
            Ok(()) => Err(install_error.into()),
            Err(restore_error) => Err(format_error(format!(
                "新资料包安装失败：{install_error}；旧资料包保留在 {}（恢复原路径失败：{restore_error}）",
                backup.display()
            ))),
        },
    }
}

// ── 资料包：data 目录整份导出 / 恢复 ─────────────────────────────────

/// 打包时跳过的子路径（临时文件与可重建缓存由调用方决定）。
pub fn bundle_skips(rel: &str) -> bool {
    rel.starts_with("webview/")
        || rel.contains(".sqlite-wal")
        || rel.contains(".sqlite-shm")
        || rel.ends_with(".lock")
}

/// 递归收集 data 下要入包的文件（相对 data 的 posix 路径）；场景壁纸与解密副本可关。
pub fn collect_bundle_files(
    data_dir: &Path,
    scenes: bool,
    decrypted: bool,
    cancel: &std::sync::atomic::AtomicBool,
    on_progress: &impl Fn(usize, usize, &str),
) -> std::result::Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut stack = vec![data_dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("已取消".into());
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(data_dir)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            if rel.is_empty() || bundle_skips(&rel) {
                continue;
            }
            if !scenes && (rel.starts_with("scenes/") || rel.starts_with("scene-cache/")) {
                continue;
            }
            if !decrypted && rel.starts_with("decrypted/") {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if entry.file_type().map(|t| t.is_file()).unwrap_or(false) {
                out.push(rel);
                if out.len() % 64 == 0 {
                    on_progress(out.len(), 0, "正在收集资料");
                }
            }
        }
    }
    out.sort();
    Ok(out)
}

/// 从资料包解压覆盖 data；包内只接受 `data/**` 与 `manifest.json`。
///
/// P0 修复（R2-01/02）：
/// - 导出端已对齐 Tauri 布局（`data/` 前缀 + `manifest.json`），本端只认这个布局；
/// - 恢复不再直接写活动的 data 目录（redb 正被占用、中途取消会留下
///   「旧库 + 新缓存」的混合状态），而是解压到 `data/.restore-pending`
///   暂存并留下标记，**下次启动在开库前应用**（main.rs apply_pending_restore）。
pub fn extract_data_bundle(
    archive: &Path,
    data_dir: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    on_progress: &impl Fn(usize, usize, &str),
) -> std::result::Result<BundleRestoreStage, String> {
    let stage = data_dir.join(".restore-pending");
    if stage.exists() {
        std::fs::remove_dir_all(&stage).map_err(|e| e.to_string())?;
    }
    std::fs::create_dir_all(&stage).map_err(|e| e.to_string())?;
    let mut reader = ZipReader::open(archive).map_err(|e| e.to_string())?;
    let entries = reader.entries().to_vec();
    let manifest_entry = entries.iter().find(|e| e.name == "manifest.json").ok_or(
        "资料包缺少 manifest.json（旧版 Slint 导出的包没有清单，无法安全恢复）",
    )?;
    let manifest_path = stage.join("manifest.json");
    reader
        .extract_to(manifest_entry, &manifest_path)
        .map_err(|e| e.to_string())?;
    let manifest: BundleManifest = serde_json::from_slice(&std::fs::read(&manifest_path).map_err(|e| e.to_string())?)
        .map_err(|e| format!("清单解析失败：{e}"))?;
    if manifest.schema != BUNDLE_SCHEMA || manifest.product != BUNDLE_PRODUCT {
        return Err("产品或格式不匹配，需要 Sonora 资料包".into());
    }
    if !manifest.sha256.is_empty() && bundle_manifest_digest(&manifest) != manifest.sha256 {
        return Err("清单校验失败（sha256 不匹配，包可能被改写）".into());
    }
    let mut pending: std::collections::HashSet<String> = manifest
        .files
        .iter()
        .map(|f| f.path.to_ascii_lowercase())
        .collect();
    if pending.len() != manifest.files.len() {
        return Err("清单含重复路径".into());
    }
    let total = entries.iter().filter(|e| !e.is_dir).count();
    let mut done = 0usize;
    for entry in &entries {
        if cancel.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = std::fs::remove_dir_all(&stage);
            return Err("已取消".into());
        }
        let name = entry.name.trim_end_matches('/');
        if name == "manifest.json" {
            continue;
        }
        let Some(rel) = name.strip_prefix("data/") else {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(format!("资料包含非法路径：{name}"));
        };
        if rel.split('/').any(|p| p.is_empty() || p == "." || p == "..")
            || rel.contains(['\\', ':'])
        {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(format!("资料包含非法路径：{name}"));
        }
        if !pending.remove(&name.to_ascii_lowercase()) {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(format!("资料包含清单以外的文件：{name}"));
        }
        if entry.is_dir {
            let _ = std::fs::create_dir_all(stage.join(rel));
            continue;
        }
        let target = stage.join(rel);
        reader
            .extract_to(entry, &target)
            .map_err(|e| format!("{rel}：{e}"))?;
        // 逐文件对照清单（size + sha256），对齐 Tauri 端的恢复前校验。
        let listed = manifest
            .files
            .iter()
            .find(|f| f.path.eq_ignore_ascii_case(name))
            .ok_or_else(|| format!("清单缺失条目：{name}"))?;
        let meta = std::fs::metadata(&target).map_err(|e| e.to_string())?;
        if meta.len() != listed.bytes || crate::local_update::hash(&target)? != listed.sha256 {
            let _ = std::fs::remove_dir_all(&stage);
            return Err(format!("文件校验失败：{rel}"));
        }
        done += 1;
        on_progress(done, total, rel);
    }
    if !pending.is_empty() {
        let _ = std::fs::remove_dir_all(&stage);
        return Err(format!("包内缺少 {} 个清单文件", pending.len()));
    }
    let _ = std::fs::remove_file(&manifest_path);
    let marker = serde_json::json!({ "stage": ".restore-pending", "files": done });
    std::fs::write(data_dir.join(".sonora-restore-pending.json"), marker.to_string())
        .map_err(|e| e.to_string())?;
    Ok(BundleRestoreStage { files: done, stage })
}

/// 暂存完成的恢复结果（实际应用推迟到下次启动）。
pub struct BundleRestoreStage {
    pub files: usize,
    pub stage: PathBuf,
}
// ── 资料包清单（与 src-tauri/src/data_package 的格式逐字段对齐）────────
// Slint 导出的包在 Tauri 与 Slint 两端都能恢复；digest 复算规则完全一致。

pub const BUNDLE_SCHEMA: u32 = 1;
pub const BUNDLE_PRODUCT: &str = "Sonora";

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleManifestFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
    /// store | deflate（审计用，恢复以 ZIP 头为准）
    pub method: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleIncluded {
    pub scenes: bool,
    pub decrypted: bool,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleSource {
    pub data_dir: String,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleManifest {
    pub schema: u32,
    pub product: String,
    pub version: String,
    pub created: String,
    pub created_unix: u64,
    pub total_bytes: u64,
    pub included: BundleIncluded,
    pub excluded: Vec<String>,
    #[serde(default)]
    pub transient: Vec<String>,
    pub source: BundleSource,
    pub files: Vec<BundleManifestFile>,
    #[serde(default)]
    pub sha256: String,
}

/// 清单摘要：与 Tauri 端 `data_package::manifest_digest` 同一规范文本
/// （字段顺序固定、文件按路径排序），两端互验。
pub fn bundle_manifest_digest(manifest: &BundleManifest) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(
        format!(
            "sonora-data-package\nschema={}\nproduct={}\nversion={}\ncreated={}\ncreatedUnix={}\ntotalBytes={}\nscenes={}\ndecrypted={}\nsource={}\n",
            manifest.schema,
            manifest.product,
            manifest.version,
            manifest.created,
            manifest.created_unix,
            manifest.total_bytes,
            manifest.included.scenes,
            manifest.included.decrypted,
            manifest.source.data_dir,
        )
        .as_bytes(),
    );
    let mut files: Vec<&BundleManifestFile> = manifest.files.iter().collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    for file in files {
        hasher.update(
            format!("{}\t{}\t{}\t{}\n", file.path, file.bytes, file.sha256, file.method).as_bytes(),
        );
    }
    format!("{:x}", hasher.finalize())
}

/// 应用失败的分类结果：`rolled_back` 直接来自回滚流程的**实际执行结果**，
/// 不做任何推断——回滚成功（或尚未动过任何文件）时资料保证处于恢复前状态，
/// 启动可以继续；回滚失败时资料处于未知状态，启动方必须中止。
#[derive(Debug)]
pub struct RestoreApplyError {
    pub rolled_back: bool,
    pub message: String,
}

impl std::fmt::Display for RestoreApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.rolled_back {
            write!(f, "{}（已完整回滚，资料保持恢复前状态）", self.message)
        } else {
            write!(f, "{}（回滚失败，资料处于未知状态）", self.message)
        }
    }
}

/// run() 的内部失败：回滚是否成功随错误一起返回，外层不再推断。
enum ApplyFailure {
    /// 已回滚（或尚未动任何文件），资料处于恢复前状态。
    RolledBack(String),
    /// 回滚本身失败，资料状态未知。
    RollbackFailed(String),
}

/// 启动时应用上一次的资料包恢复暂存。必须在 `Db::open` 之前调用：
/// 运行中的 redb / WebView 句柄在那一刻都不存在，整份覆盖才安全。
///
/// 验收第三/四轮 P0 修复——失败自动回滚：
/// - 待恢复标记**成功后才删**（先删标记会让中途失败后的状态不可判定）；
/// - 每个将被覆盖的文件先改名留 `{name}.pre-restore` 备份；
/// - **所有写入失败（含清理旧备份、备份改名、目录创建、搬入）统一走同一个
///   回滚流程**——不允许任何提前返回绕过已应用部分的回滚（第四轮注入
///   实测：备份路径被目录占用时旧代码绕过回滚且谎报成功）；
/// - 回滚时新内容**送回暂存**（失败也计入回滚结果），保证重试完整；
/// - 回滚结果直接决定启动行为：成功 → 继续；失败 → 启动方中止。
pub fn apply_pending_restore(
    data_dir: &Path,
) -> std::result::Result<usize, RestoreApplyError> {
    let marker = data_dir.join(".sonora-restore-pending.json");
    if !marker.is_file() {
        return Ok(0);
    }
    let run = || -> std::result::Result<usize, ApplyFailure> {
        // ── 准备阶段：尚未动任何文件，失败即「资料未受影响」──
        let text = std::fs::read_to_string(&marker).map_err(|e| {
            ApplyFailure::RolledBack(format!("读取恢复标记失败：{e}"))
        })?;
        let parsed: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| ApplyFailure::RolledBack(format!("恢复标记解析失败：{e}")))?;
        let stage_name = parsed["stage"].as_str().unwrap_or(".restore-pending");
        let stage = data_dir.join(stage_name);
        if !stage.is_dir() {
            // 暂存目录已不在（被人为清理）：只清标记，避免每次启动报错。
            let _ = std::fs::remove_file(&marker);
            return Ok(0);
        }
        let mut plan: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut stack = vec![stage.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir)
                .map_err(|e| ApplyFailure::RolledBack(format!("读取暂存失败：{e}")))?
                .flatten()
            {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                let rel = path
                    .strip_prefix(&stage)
                    .map(|p| p.to_path_buf())
                    .map_err(|e| ApplyFailure::RolledBack(format!("暂存路径异常：{e}")))?;
                plan.push((path, data_dir.join(&rel)));
            }
        }
        for (source, _) in &plan {
            if !source.is_file() {
                return Err(ApplyFailure::RolledBack(format!(
                    "暂存文件丢失：{}",
                    source.display()
                )));
            }
        }
        // ── 应用阶段：每一步失败统一走 rollback，回滚结果进错误分类 ──
        // applied = (暂存源路径, 目标路径, 被覆盖文件的备份)。
        // 回滚时新内容**送回暂存**而不是删除——否则重试时暂存缺文件，
        // 恢复会不完整（回滚测试锁住这一点）。
        let mut applied: Vec<(PathBuf, PathBuf, Option<PathBuf>)> = Vec::new();
        let rollback =
            |applied: &[(PathBuf, PathBuf, Option<PathBuf>)]| -> std::result::Result<(), String> {
                let mut first_error: Option<String> = None;
                for (source, target, backup) in applied.iter().rev() {
                    // 新内容回到暂存（同卷 rename；失败退回复制+删除）。
                    // 送回失败计入回滚失败——暂存不完整，重试恢复会缺文件。
                    if std::fs::rename(target, source).is_err() {
                        if std::fs::copy(target, source).is_ok() {
                            let _ = std::fs::remove_file(target);
                        } else {
                            first_error.get_or_insert(format!(
                                "新文件 {} 送回暂存失败",
                                target.display()
                            ));
                        }
                    }
                    if let Some(backup) = backup {
                        if let Err(e) = std::fs::rename(backup, target) {
                            first_error.get_or_insert(format!(
                                "备份 {} 复位失败：{e}",
                                backup.display()
                            ));
                        }
                    }
                }
                match first_error {
                    Some(error) => Err(error),
                    None => Ok(()),
                }
            };
        // 统一的失败出口：先回滚，再按回滚结果分类。
        let fail = |applied: &[(PathBuf, PathBuf, Option<PathBuf>)],
                    message: String|
         -> ApplyFailure {
            match rollback(applied) {
                Ok(()) => ApplyFailure::RolledBack(message),
                Err(rollback_error) => {
                    ApplyFailure::RollbackFailed(format!("{message}；回滚失败：{rollback_error}"))
                }
            }
        };
        for (source, target) in &plan {
            if let Some(parent) = target.parent() {
                if let Err(error) = std::fs::create_dir_all(parent) {
                    return Err(fail(
                        &applied,
                        format!("创建目录 {} 失败：{error}", parent.display()),
                    ));
                }
            }
            let backup = if target.exists() {
                let backup = PathBuf::from(format!("{}.pre-restore", target.display()));
                if backup.exists() {
                    // 旧备份清不掉（如路径被同名目录占用）也走回滚——
                    // 这里是第四轮注入复现的绕过点。
                    if let Err(error) = std::fs::remove_file(&backup) {
                        return Err(fail(
                            &applied,
                            format!("清理旧备份 {} 失败：{error}", backup.display()),
                        ));
                    }
                }
                match std::fs::rename(target, &backup) {
                    Ok(_) => Some(backup),
                    Err(error) => {
                        return Err(fail(
                            &applied,
                            format!("备份 {} 失败：{error}", target.display()),
                        ));
                    }
                }
            } else {
                None
            };
            let moved = std::fs::rename(source, target).is_ok();
            let result = if moved {
                Ok(())
            } else {
                std::fs::copy(source, target)
                    .map(|_| {
                        let _ = std::fs::remove_file(source);
                    })
                    .map_err(|e| e.to_string())
            };
            match result {
                Ok(_) => applied.push((source.clone(), target.clone(), backup)),
                Err(error) => {
                    return Err(fail(
                        &applied,
                        format!("应用 {} 失败：{error}", target.display()),
                    ));
                }
            }
        }
        let applied_count = applied.len();
        // 全部成功：资料已是完整的新状态，收尾清理失败不影响数据完整性。
        let _ = std::fs::remove_dir_all(&stage);
        let _ = std::fs::remove_file(&marker);
        // 逐文件备份清理；library.redb 的备份保留，人工回退有据可查。
        for (_, _, backup) in &applied {
            if let Some(backup) = backup {
                if !backup
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().ends_with("library.redb.pre-restore"))
                {
                    let _ = std::fs::remove_file(backup);
                }
            }
        }
        Ok(applied_count)
    };
    match run() {
        Ok(count) => Ok(count),
        Err(ApplyFailure::RolledBack(message)) => Err(RestoreApplyError {
            rolled_back: true,
            message,
        }),
        Err(ApplyFailure::RollbackFailed(message)) => Err(RestoreApplyError {
            rolled_back: false,
            message,
        }),
    }
}

mod bundle_tests {
    use super::*;

    #[test]
    fn replacing_export_keeps_previous_backup_as_recovery_copy() {
        let root = std::env::temp_dir().join(format!(
            "sonora-export-replace-{}",
            sonora_core::util::new_id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let target = root.join("backup.zip");
        let temp = root.join("partial.zip");
        std::fs::write(&target, b"previous complete backup").unwrap();
        std::fs::write(&temp, b"new complete backup").unwrap();

        let previous = commit_file_preserving_previous(&temp, &target)
            .unwrap()
            .unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"new complete backup");
        assert_eq!(std::fs::read(previous).unwrap(), b"previous complete backup");
        let _ = std::fs::remove_dir_all(root);
    }

    /// 回环测试：导出（data/ 前缀 + 清单）→ 暂存恢复 → 启动应用。
    /// 锁住 R2-P0-01/02 的修复：Slint 导出的包必须能被自己的恢复流程还原。
    #[test]
    fn bundle_export_stages_and_applies_on_next_start() {
        let root = std::env::temp_dir().join(format!("sonora-bundle-roundtrip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let data_dir = root.join("data");
        std::fs::create_dir_all(data_dir.join("lyrics")).unwrap();
        std::fs::create_dir_all(data_dir.join("covers")).unwrap();
        std::fs::write(data_dir.join("library.redb"), b"fake-database-bytes").unwrap();
        std::fs::write(data_dir.join("lyrics/a.json"), b"{\"lines\":[]}]").unwrap();
        std::fs::write(data_dir.join("covers/a.jpg"), vec![0xFFu8; 2048]).unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);

        // ── 导出：data/ 前缀 + manifest.json ──
        let rows =
            collect_bundle_files(&data_dir, true, true, &cancel, &|_, _, _| {}).unwrap();
        assert!(rows.contains(&"library.redb".to_string()));
        let archive = root.join("bundle.zip");
        let mut writer = ZipWriter::new(&archive).unwrap();
        let mut manifest_files = Vec::new();
        let mut total_bytes = 0u64;
        for rel in &rows {
            let source = data_dir.join(rel);
            writer
                .add_file(&format!("data/{rel}"), &source, &|| false)
                .unwrap();
            let bytes = std::fs::metadata(&source).unwrap().len();
            total_bytes += bytes;
            manifest_files.push(BundleManifestFile {
                path: format!("data/{rel}"),
                bytes,
                sha256: crate::local_update::hash(&source).unwrap(),
                method: "deflate".into(),
            });
        }
        let manifest = BundleManifest {
            schema: BUNDLE_SCHEMA,
            product: BUNDLE_PRODUCT.into(),
            version: "0.8.0".into(),
            created: "2026-12-14 18:00:00".into(),
            created_unix: 0,
            total_bytes,
            included: BundleIncluded { scenes: true, decrypted: true },
            excluded: vec![],
            transient: vec![],
            source: BundleSource { data_dir: data_dir.to_string_lossy().to_string() },
            files: manifest_files,
            sha256: String::new(),
        };
        let manifest = BundleManifest { sha256: bundle_manifest_digest(&manifest), ..manifest };
        let manifest_tmp = root.join("manifest.json");
        std::fs::write(
            &manifest_tmp,
            serde_json::to_string_pretty(&manifest).unwrap(),
        )
        .unwrap();
        writer.add_file("manifest.json", &manifest_tmp, &|| false).unwrap();
        writer.finish().unwrap();

        // ── 恢复：解压到暂存 + 留标记（不写活动 data）──
        let stage = extract_data_bundle(&archive, &data_dir, &cancel, &|_, _, _| {}).unwrap();
        assert_eq!(stage.files, rows.len(), "暂存文件数应等于清单");
        assert!(
            data_dir.join(".sonora-restore-pending.json").is_file(),
            "恢复标记应已留下"
        );
        assert!(
            data_dir.join("library.redb").is_file(),
            "恢复不得直接覆盖活动资料"
        );
        assert_eq!(
            std::fs::read(data_dir.join("library.redb")).unwrap(),
            b"fake-database-bytes",
            "暂存阶段活动资料必须原样保留"
        );

        // ── 启动应用：开库前整份覆盖 ──
        // 先把活动数据改一下，模拟运行期间的变化
        std::fs::write(data_dir.join("library.redb"), b"old-running-data").unwrap();
        let applied = apply_pending_restore(&data_dir).unwrap();
        assert_eq!(applied, rows.len());
        assert_eq!(
            std::fs::read(data_dir.join("library.redb")).unwrap(),
            b"fake-database-bytes",
            "应用后应为包内数据"
        );
        assert_eq!(
            std::fs::read(data_dir.join("library.redb.pre-restore")).unwrap(),
            b"old-running-data",
            "原库应留 .pre-restore 备份"
        );
        assert!(!data_dir.join(".sonora-restore-pending.json").is_file());
        assert!(!stage.stage.exists(), "暂存目录应用后应清空");

        // ── 负例：包被改写（清单 sha256 不匹配）必须拒绝 ──
        let mut tampered = manifest.clone();
        tampered.total_bytes += 1;
        std::fs::write(&manifest_tmp, serde_json::to_string_pretty(&tampered).unwrap()).unwrap();
        let mut writer2 = ZipWriter::new(&root.join("tampered.zip")).unwrap();
        writer2.add_file("manifest.json", &manifest_tmp, &|| false).unwrap();
        writer2.finish().unwrap();
        assert!(
            extract_data_bundle(&root.join("tampered.zip"), &data_dir, &cancel, &|_, _, _| {})
                .is_err(),
            "清单被改写的包必须被拒绝"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
}

    /// 回滚测试（验收第三轮 P0）：应用中途失败（目标父目录被文件占位）→
    /// 完整回滚——library.redb、已覆盖文件全部复位，标记与暂存保留可重试。
    #[test]
    fn bundle_apply_rolls_back_completely_on_failure() {
        let root = std::env::temp_dir().join(format!("sonora-bundle-rollback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let data_dir = root.join("data");
        std::fs::create_dir_all(data_dir.join("covers")).unwrap();
        std::fs::write(data_dir.join("library.redb"), b"old-db-content").unwrap();
        std::fs::write(data_dir.join("covers/a.jpg"), b"old-cover").unwrap();
        // 故障注入：lyrics 是一个文件，而包内要写 lyrics/a.json → 创建目录必失败
        std::fs::write(data_dir.join("lyrics"), b"placeholder-blocking-dir").unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);

        // 造一个包含 library.redb / lyrics/a.json / covers/a.jpg 的包（同回环测试）
        let rows = vec![
            "covers/a.jpg".to_string(),
            "library.redb".to_string(),
            "lyrics/a.json".to_string(),
        ];
        let archive = root.join("bundle.zip");
        let mut writer = ZipWriter::new(&archive).unwrap();
        let mut manifest_files = Vec::new();
        let stage_src = root.join("bundle-src");
        for rel in &rows {
            let source = stage_src.join(rel);
            std::fs::create_dir_all(source.parent().unwrap()).unwrap();
            std::fs::write(&source, format!("new-{rel}").into_bytes()).unwrap();
            writer.add_file(&format!("data/{rel}"), &source, &|| false).unwrap();
            let bytes = std::fs::metadata(&source).unwrap().len();
            manifest_files.push(BundleManifestFile {
                path: format!("data/{rel}"),
                bytes,
                sha256: crate::local_update::hash(&source).unwrap(),
                method: "deflate".into(),
            });
        }
        let manifest = BundleManifest {
            schema: BUNDLE_SCHEMA,
            product: BUNDLE_PRODUCT.into(),
            version: "0.8.0".into(),
            created: "2026-12-14 19:00:00".into(),
            created_unix: 0,
            total_bytes: manifest_files.iter().map(|f| f.bytes).sum(),
            included: BundleIncluded { scenes: true, decrypted: true },
            excluded: vec![],
            transient: vec![],
            source: BundleSource { data_dir: data_dir.to_string_lossy().to_string() },
            files: manifest_files,
            sha256: String::new(),
        };
        let manifest = BundleManifest { sha256: bundle_manifest_digest(&manifest), ..manifest };
        let manifest_tmp = root.join("manifest.json");
        std::fs::write(&manifest_tmp, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
        writer.add_file("manifest.json", &manifest_tmp, &|| false).unwrap();
        writer.finish().unwrap();

        // 暂存成功（校验阶段不碰活动 data）
        let stage = extract_data_bundle(&archive, &data_dir, &cancel, &|_, _, _| {}).unwrap();
        assert_eq!(stage.files, rows.len());

        // 应用失败 → 完整回滚
        let error = apply_pending_restore(&data_dir).unwrap_err();
        assert!(error.rolled_back, "注入失败应完整回滚：{error}");
        assert_eq!(
            std::fs::read(data_dir.join("library.redb")).unwrap(),
            b"old-db-content",
            "library.redb 应回滚到恢复前内容"
        );
        assert_eq!(
            std::fs::read(data_dir.join("covers/a.jpg")).unwrap(),
            b"old-cover",
            "已覆盖文件应从备份复位"
        );
        assert!(
            data_dir.join(".sonora-restore-pending.json").is_file(),
            "标记保留，下次启动可重试"
        );
        assert!(stage.stage.is_dir(), "暂存保留，下次启动可重试");
        // 无残留备份文件（回滚把所有 .pre-restore 都复位了）
        let mut leftovers = Vec::new();
        let mut scan = vec![data_dir.clone()];
        while let Some(dir) = scan.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    scan.push(path);
                } else if path
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().ends_with(".pre-restore"))
                {
                    leftovers.push(path);
                }
            }
        }
        assert!(
            leftovers.is_empty(),
            "回滚后不得残留 .pre-restore 备份：{leftovers:?}"
        );

        // 修复故障（lyrics 改回目录）后重试 → 成功
        std::fs::remove_file(data_dir.join("lyrics")).unwrap();
        let applied = apply_pending_restore(&data_dir).unwrap();
        assert_eq!(applied, rows.len());
        assert_eq!(
            std::fs::read(data_dir.join("library.redb")).unwrap(),
            b"new-library.redb",
            "重试后应用新库"
        );
        assert!(data_dir.join("library.redb.pre-restore").is_file(), "成功后保留库备份");
        assert!(!data_dir.join(".sonora-restore-pending.json").is_file());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// 第四轮注入复现（P0）：library.redb 已替换成功后，下一个文件
    /// lyrics/a.json 的 `.pre-restore` 备份路径被同名**目录**占用 →
    /// 清理旧备份失败。要求：完整回滚（库回到 old）、标记与暂存保留、
    /// rolled_back == true（启动可继续），绝不谎报成功。
    #[test]
    fn bundle_apply_rolls_back_when_backup_path_is_blocked() {
        let root = std::env::temp_dir().join(format!(
            "sonora-bundle-backup-blocked-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let data_dir = root.join("data");
        std::fs::create_dir_all(data_dir.join("lyrics")).unwrap();
        std::fs::write(data_dir.join("library.redb"), b"old").unwrap();
        std::fs::write(data_dir.join("lyrics/a.json"), b"old-lyrics").unwrap();
        // 故障注入：备份路径 lyrics/a.json.pre-restore 被同名目录占用
        std::fs::create_dir_all(data_dir.join("lyrics/a.json.pre-restore")).unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(false);

        // 造包含 library.redb + lyrics/a.json 的包（plan 顺序：库先、歌词后）
        let rows = vec!["library.redb".to_string(), "lyrics/a.json".to_string()];
        let archive = root.join("bundle.zip");
        let mut writer = ZipWriter::new(&archive).unwrap();
        let mut manifest_files = Vec::new();
        let stage_src = root.join("bundle-src");
        for rel in &rows {
            let source = stage_src.join(rel);
            std::fs::create_dir_all(source.parent().unwrap()).unwrap();
            let content = if rel.ends_with("library.redb") {
                b"new".to_vec()
            } else {
                format!("new-{rel}").into_bytes()
            };
            std::fs::write(&source, &content).unwrap();
            writer
                .add_file(&format!("data/{rel}"), &source, &|| false)
                .unwrap();
            let bytes = std::fs::metadata(&source).unwrap().len();
            manifest_files.push(BundleManifestFile {
                path: format!("data/{rel}"),
                bytes,
                sha256: crate::local_update::hash(&source).unwrap(),
                method: "deflate".into(),
            });
        }
        let manifest = BundleManifest {
            schema: BUNDLE_SCHEMA,
            product: BUNDLE_PRODUCT.into(),
            version: "0.8.0".into(),
            created: "2026-12-14 22:00:00".into(),
            created_unix: 0,
            total_bytes: manifest_files.iter().map(|f| f.bytes).sum(),
            included: BundleIncluded { scenes: true, decrypted: true },
            excluded: vec![],
            transient: vec![],
            source: BundleSource { data_dir: data_dir.to_string_lossy().to_string() },
            files: manifest_files,
            sha256: String::new(),
        };
        let manifest =
            BundleManifest { sha256: bundle_manifest_digest(&manifest), ..manifest };
        let manifest_tmp = root.join("manifest.json");
        std::fs::write(&manifest_tmp, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
        writer.add_file("manifest.json", &manifest_tmp, &|| false).unwrap();
        writer.finish().unwrap();

        let stage = extract_data_bundle(&archive, &data_dir, &cancel, &|_, _, _| {}).unwrap();
        assert_eq!(stage.files, rows.len());

        // 应用 → 清理旧备份失败 → 必须完整回滚且如实上报
        let error = apply_pending_restore(&data_dir).unwrap_err();
        assert!(
            error.rolled_back,
            "备份路径被占用必须完整回滚，不得谎报成功：{error}"
        );
        assert!(
            error.message.contains("清理旧备份"),
            "错误信息应指出清理旧备份失败：{error}"
        );
        assert_eq!(
            std::fs::read(data_dir.join("library.redb")).unwrap(),
            b"old",
            "已替换的库必须回滚到 old（第四轮注入的关键断言）"
        );
        assert_eq!(
            std::fs::read(data_dir.join("lyrics/a.json")).unwrap(),
            b"old-lyrics"
        );
        assert!(
            data_dir.join(".sonora-restore-pending.json").is_file(),
            "标记保留"
        );
        assert!(stage.stage.is_dir(), "暂存保留（新库内容已送回）");
        assert_eq!(
            std::fs::read(stage.stage.join("library.redb")).unwrap(),
            b"new",
            "新库内容必须回到暂存，重试才完整"
        );
        let _ = std::fs::remove_dir_all(&root);
    }
