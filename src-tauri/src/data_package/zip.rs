//! 资料包专用 ZIP 读写。
//!
//! 只实现本功能需要的子集：store / deflate、UTF-8 文件名、可选的 ZIP64、
//! 顺序写入 + 头部回填。刻意不引第三方 zip 包：解压路径上的每一个字节都
//! 要能被审计，且写入时要按扩展名挑选压缩方式并同步算 sha256。
//!
//! 写入端：先写占位头 → 流式写数据（同时算 CRC32 与 sha256）→ 回到头部回填。
//! 读取端：以中央目录为准（本地头只用来定位数据起点），逐文件校验 CRC 与长度。

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

use flate2::read::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use sha2::{Digest, Sha256};

const LOCAL_SIG: u32 = 0x0403_4b50;
const CENTRAL_SIG: u32 = 0x0201_4b50;
const EOCD_SIG: u32 = 0x0605_4b50;
const EOCD64_SIG: u32 = 0x0606_4b50;
const LOCATOR_SIG: u32 = 0x0706_4b50;
const ZIP64_EXTRA: u16 = 0x0001;
const FLAG_UTF8: u16 = 0x0800;
/// 单个文件达到这个尺寸就改用 ZIP64 头（留出 deflate 膨胀余量）。
const ZIP64_THRESHOLD: u64 = 0xFFFF_0000;
const COPY_BUFFER: usize = 1 << 20;

pub const STORE: u16 = 0;
pub const DEFLATE: u16 = 8;

#[derive(Debug)]
pub enum ZipError {
    Io(io::Error),
    Cancelled,
    Format(String),
}

impl std::fmt::Display for ZipError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ZipError::Io(e) => write!(f, "{e}"),
            ZipError::Cancelled => write!(f, "已取消"),
            ZipError::Format(m) => write!(f, "压缩包格式错误：{m}"),
        }
    }
}

impl From<io::Error> for ZipError {
    fn from(e: io::Error) -> Self {
        ZipError::Io(e)
    }
}

pub type Result<T> = std::result::Result<T, ZipError>;

fn format_error(message: impl Into<String>) -> ZipError {
    ZipError::Format(message.into())
}

/// 写入完成后的单文件摘要（未压缩内容的 sha256）。
pub struct FileDigest {
    pub size: u64,
    pub crc: u32,
    pub sha256: [u8; 32],
}

#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub method: u16,
    pub crc: u32,
    pub size: u64,
    pub compressed: u64,
    pub offset: u64,
    pub is_dir: bool,
    zip64: bool,
}

pub fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(text, "{byte:02x}");
    }
    text
}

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

pub struct ZipWriter {
    out: File,
    offset: u64,
    entries: Vec<Entry>,
    force_zip64: bool,
    time: u16,
    date: u16,
}

impl ZipWriter {
    pub fn create(path: &Path, time: u16, date: u16) -> Result<Self> {
        Self::create_with(path, time, date, false)
    }

    fn create_with(path: &Path, time: u16, date: u16, force_zip64: bool) -> Result<Self> {
        let out = File::create(path)?;
        Ok(Self {
            out,
            offset: 0,
            entries: Vec::new(),
            force_zip64,
            time,
            date,
        })
    }

    /// 仅供测试：强制走 ZIP64 头与 ZIP64 中央目录，小数据也能验证该分支。
    #[cfg(test)]
    pub fn create_forced_zip64(path: &Path, time: u16, date: u16) -> Result<Self> {
        Self::create_with(path, time, date, true)
    }

    fn write_all(&mut self, bytes: &[u8]) -> Result<()> {
        self.out.write_all(bytes)?;
        self.offset += bytes.len() as u64;
        Ok(())
    }

    fn local_header(&self, name: &str, method: u16, crc: u32, comp: u64, size: u64, zip64: bool) -> Vec<u8> {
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

    pub fn add_dir(&mut self, name: &str) -> Result<()> {
        let name = if name.ends_with('/') { name.to_owned() } else { format!("{name}/") };
        let offset = self.offset;
        let zip64 = self.force_zip64 || offset >= ZIP64_THRESHOLD;
        let header = self.local_header(&name, STORE, 0, 0, 0, zip64);
        self.write_all(&header)?;
        self.entries.push(Entry {
            name,
            method: STORE,
            crc: 0,
            size: 0,
            compressed: 0,
            offset,
            is_dir: true,
            zip64,
        });
        Ok(())
    }

    /// 流式写入一个文件。`cancel` 每个缓冲区检查一次，取消时不留半截条目。
    pub fn add_file(&mut self, name: &str, source: &Path, method: u16, cancel: &dyn Fn() -> bool) -> Result<FileDigest> {
        let meta = std::fs::metadata(source)?;
        if !meta.is_file() {
            return Err(format_error(format!("不是普通文件：{}", source.display())));
        }
        let declared = meta.len();
        let offset = self.offset;
        // 偏移也要能落进 32 位；超过 4 GB 的包，后面的条目必须走 ZIP64 中央目录。
        let zip64 = self.force_zip64 || declared >= ZIP64_THRESHOLD || offset >= ZIP64_THRESHOLD;
        let header = self.local_header(name, method, 0, 0, 0, zip64);
        self.write_all(&header)?;
        let data_start = self.offset;

        let mut input = File::open(source)?;
        let mut buffer = vec![0u8; COPY_BUFFER];
        let mut crc = Crc::new();
        let mut sha = Sha256::new();
        let mut size = 0u64;

        match method {
            STORE => {
                loop {
                    if cancel() {
                        return Err(ZipError::Cancelled);
                    }
                    let read = input.read(&mut buffer)?;
                    if read == 0 {
                        break;
                    }
                    crc.update(&buffer[..read]);
                    sha.update(&buffer[..read]);
                    self.out.write_all(&buffer[..read])?;
                    self.offset += read as u64;
                    size += read as u64;
                }
            }
            DEFLATE => {
                let counter = CountingWriter { out: &mut self.out, written: 0 };
                let mut encoder = DeflateEncoder::new(counter, Compression::new(6));
                loop {
                    if cancel() {
                        return Err(ZipError::Cancelled);
                    }
                    let read = input.read(&mut buffer)?;
                    if read == 0 {
                        break;
                    }
                    crc.update(&buffer[..read]);
                    sha.update(&buffer[..read]);
                    size += read as u64;
                    encoder.write_all(&buffer[..read]).map_err(ZipError::Io)?;
                }
                let counter = encoder.finish().map_err(ZipError::Io)?;
                self.offset += counter.written;
            }
            _ => return Err(format_error("不支持的压缩方式")),
        }

        let compressed = self.offset - data_start;
        // 回填头部：长度固定（zip64 分支带 20 字节扩展字段），不需要移动数据。
        let end = self.offset;
        self.out.flush()?;
        self.out.seek(SeekFrom::Start(offset))?;
        let header = self.local_header(name, method, crc.sum(), compressed, size, zip64);
        self.out.write_all(&header)?;
        self.out.flush()?;
        self.out.seek(SeekFrom::Start(end))?;

        let digest = FileDigest { size, crc: crc.sum(), sha256: sha.finalize().into() };
        self.entries.push(Entry {
            name: name.to_owned(),
            method,
            crc: digest.crc,
            size,
            compressed,
            offset,
            is_dir: false,
            zip64,
        });
        Ok(digest)
    }

    /// 写入内存数据（manifest 用）。
    pub fn add_bytes(&mut self, name: &str, bytes: &[u8], method: u16) -> Result<FileDigest> {
        let offset = self.offset;
        let zip64 = self.force_zip64 || bytes.len() as u64 >= ZIP64_THRESHOLD || offset >= ZIP64_THRESHOLD;
        let header = self.local_header(name, method, 0, 0, 0, zip64);
        self.write_all(&header)?;
        let mut crc = Crc::new();
        crc.update(bytes);
        let sha: [u8; 32] = Sha256::digest(bytes).into();
        let compressed = match method {
            STORE => {
                self.write_all(bytes)?;
                bytes.len() as u64
            }
            DEFLATE => {
                let counter = CountingWriter { out: &mut self.out, written: 0 };
                let mut encoder = DeflateEncoder::new(counter, Compression::new(6));
                encoder.write_all(bytes).map_err(ZipError::Io)?;
                let counter = encoder.finish().map_err(ZipError::Io)?;
                self.offset += counter.written;
                counter.written
            }
            _ => return Err(format_error("不支持的压缩方式")),
        };
        let end = self.offset;
        self.out.flush()?;
        self.out.seek(SeekFrom::Start(offset))?;
        let header = self.local_header(name, method, crc.sum(), compressed, bytes.len() as u64, zip64);
        self.out.write_all(&header)?;
        self.out.flush()?;
        self.out.seek(SeekFrom::Start(end))?;
        let digest = FileDigest { size: bytes.len() as u64, crc: crc.sum(), sha256: sha };
        self.entries.push(Entry {
            name: name.to_owned(),
            method,
            crc: digest.crc,
            size: digest.size,
            compressed,
            offset,
            is_dir: false,
            zip64,
        });
        Ok(digest)
    }

    /// 写中央目录并收尾，返回压缩包总字节数。
    pub fn finish(mut self) -> Result<u64> {
        let cd_offset = self.offset;
        let mut central = Vec::new();
        for entry in &self.entries {
            let zip64 = entry.zip64;
            central.extend_from_slice(&CENTRAL_SIG.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes()); // version made by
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
            central.extend_from_slice(&0u16.to_le_bytes()); // comment
            central.extend_from_slice(&0u16.to_le_bytes()); // disk
            central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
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
        let needs64 = self.force_zip64
            || count > 0xFFFF
            || cd_offset > u32::MAX as u64
            || cd_size > u32::MAX as u64
            || total > u32::MAX as u64;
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
        Ok(self.offset)
    }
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

struct RawCentral {
    name: String,
    method: u16,
    flags: u16,
    crc: u32,
    compressed: u64,
    size: u64,
    offset: u64,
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
        if cd_offset.checked_add(cd_size).map_or(true, |end| end > len) {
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
            let compressed = u32::from_le_bytes(fixed[20..24].try_into().unwrap()) as u64;
            let size = u32::from_le_bytes(fixed[24..28].try_into().unwrap()) as u64;
            let name_len = u16::from_le_bytes(fixed[28..30].try_into().unwrap()) as usize;
            let extra_len = u16::from_le_bytes(fixed[30..32].try_into().unwrap()) as usize;
            let comment_len = u16::from_le_bytes(fixed[32..34].try_into().unwrap()) as usize;
            let offset32 = u32::from_le_bytes(fixed[42..46].try_into().unwrap()) as u64;
            if name_len == 0 || name_len > 4096 || extra_len > 4096 {
                return Err(format_error("文件名或扩展字段过长"));
            }
            buffer.resize(name_len + extra_len + comment_len, 0);
            file.read_exact(&mut buffer)?;
            consumed += buffer.len() as u64;
            let name = String::from_utf8(buffer[..name_len].to_vec())
                .map_err(|_| format_error("文件名不是 UTF-8"))?;
            let raw = RawCentral {
                name,
                method,
                flags,
                crc,
                compressed,
                size,
                offset: offset32,
            };
            let mut entry = raw;
            if entry.size == 0xFFFF_FFFF || entry.compressed == 0xFFFF_FFFF || entry.offset == 0xFFFF_FFFF {
                let extra = &buffer[name_len..name_len + extra_len];
                let mut cursor = 0usize;
                let mut found = false;
                while cursor + 4 <= extra.len() {
                    let id = u16::from_le_bytes(extra[cursor..cursor + 2].try_into().unwrap());
                    let size = u16::from_le_bytes(extra[cursor + 2..cursor + 4].try_into().unwrap()) as usize;
                    cursor += 4;
                    if cursor + size > extra.len() {
                        return Err(format_error("扩展字段越界"));
                    }
                    if id == ZIP64_EXTRA {
                        let body = &extra[cursor..cursor + size];
                        let mut at = 0usize;
                        let take8 = |target: &mut u64, at: &mut usize| -> Result<()> {
                            if *at + 8 > body.len() {
                                return Err(format_error("ZIP64 扩展字段长度不足"));
                            }
                            *target = u64::from_le_bytes(body[*at..*at + 8].try_into().unwrap());
                            *at += 8;
                            Ok(())
                        };
                        if entry.size == 0xFFFF_FFFF { take8(&mut entry.size, &mut at)?; }
                        if entry.compressed == 0xFFFF_FFFF { take8(&mut entry.compressed, &mut at)?; }
                        if entry.offset == 0xFFFF_FFFF { take8(&mut entry.offset, &mut at)?; }
                        found = true;
                        break;
                    }
                    cursor += size;
                }
                if !found {
                    return Err(format_error("缺少 ZIP64 扩展字段"));
                }
            }
            if entry.flags & 0x0001 != 0 {
                return Err(format_error("不支持加密条目"));
            }
            if entry.method != STORE && entry.method != DEFLATE {
                return Err(format_error(format!("不支持的压缩方式 {}", entry.method)));
            }
            let is_dir = entry.name.ends_with('/');
            if !is_dir && entry.offset >= len {
                return Err(format_error("条目偏移越界"));
            }
            entries.push(Entry {
                name: entry.name,
                method: entry.method,
                crc: entry.crc,
                size: entry.size,
                compressed: entry.compressed,
                offset: entry.offset,
                is_dir,
                zip64: false,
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
        Ok(EntryReader { inner, remaining: entry.size, crc: Crc::new(), read: 0 })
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

    /// 流式校验并计算 sha256，不落盘。
    pub fn sha256(&mut self, entry: &Entry) -> Result<[u8; 32]> {
        let mut reader = self.reader(entry)?;
        let mut hasher = Sha256::new();
        let mut buffer = vec![0u8; COPY_BUFFER];
        loop {
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            hasher.update(&buffer[..read]);
        }
        let digest: [u8; 32] = hasher.finalize().into();
        reader.verify(entry)?;
        Ok(digest)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("sonora-zip-{}-{}", crate::util::new_id(), name));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn crc32_matches_known_vector() {
        let mut crc = Crc::new();
        crc.update(b"123456789");
        assert_eq!(crc.sum(), 0xcbf4_3926);
    }

    #[test]
    fn round_trip_store_deflate_and_unicode_names() {
        let dir = temp("roundtrip");
        let small = dir.join("歌词.json");
        std::fs::write(&small, b"{\"a\":1}").unwrap();
        let big = dir.join("blob.bin");
        let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&big, &payload).unwrap();
        let archive = dir.join("a.zip");
        let mut writer = ZipWriter::create(&archive, 0, 0x21).unwrap();
        let d1 = writer.add_file("data/歌词.json", &small, DEFLATE, &|| false).unwrap();
        let d2 = writer.add_file("data/blob.bin", &big, STORE, &|| false).unwrap();
        writer.add_dir("data/空目录").unwrap();
        let total = writer.finish().unwrap();
        assert_eq!(std::fs::metadata(&archive).unwrap().len(), total);
        assert_eq!(d1.size, 7);
        assert_eq!(d2.size, payload.len() as u64);

        let mut reader = ZipReader::open(&archive).unwrap();
        assert_eq!(reader.entries().len(), 3);
        let names: Vec<_> = reader.entries().iter().map(|e| e.name.clone()).collect();
        assert_eq!(names, vec!["data/歌词.json", "data/blob.bin", "data/空目录/"]);
        assert!(reader.entries()[2].is_dir);
        assert_eq!(reader.read_all("data/歌词.json", 1024).unwrap(), b"{\"a\":1}");
        let entry = reader.entries()[1].clone();
        assert_eq!(reader.sha256(&entry).unwrap(), <[u8; 32]>::from(Sha256::digest(&payload)));
        let out = dir.join("out.bin");
        reader.extract_to(&entry, &out).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), payload);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn forced_zip64_entries_stay_readable() {
        let dir = temp("zip64");
        let file = dir.join("a.txt");
        std::fs::write(&file, b"zip64 small payload").unwrap();
        let archive = dir.join("a.zip");
        let mut writer = ZipWriter::create_forced_zip64(&archive, 0, 0x21).unwrap();
        writer.add_file("data/a.txt", &file, DEFLATE, &|| false).unwrap();
        writer.add_bytes("manifest.json", b"{}", DEFLATE).unwrap();
        writer.finish().unwrap();
        let mut reader = ZipReader::open(&archive).unwrap();
        assert_eq!(reader.read_all("data/a.txt", 1024).unwrap(), b"zip64 small payload");
        assert_eq!(reader.read_all("manifest.json", 1024).unwrap(), b"{}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancel_stops_before_writing_half_an_entry() {
        let dir = temp("cancel");
        let file = dir.join("a.bin");
        std::fs::write(&file, vec![7u8; 4 << 20]).unwrap();
        let archive = dir.join("a.zip");
        let mut writer = ZipWriter::create(&archive, 0, 0x21).unwrap();
        assert!(matches!(
            writer.add_file("data/a.bin", &file, STORE, &|| true),
            Err(ZipError::Cancelled)
        ));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn corrupted_payload_is_rejected() {
        let dir = temp("corrupt");
        let file = dir.join("a.txt");
        std::fs::write(&file, b"hello sonora").unwrap();
        let archive = dir.join("a.zip");
        let mut writer = ZipWriter::create(&archive, 0, 0x21).unwrap();
        writer.add_file("data/a.txt", &file, STORE, &|| false).unwrap();
        writer.finish().unwrap();
        let mut bytes = std::fs::read(&archive).unwrap();
        let index = bytes.windows(5).position(|w| w == b"hello").unwrap();
        bytes[index] ^= 0xff;
        std::fs::write(&archive, bytes).unwrap();
        let mut reader = ZipReader::open(&archive).unwrap();
        assert!(reader.read_all("data/a.txt", 1024).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn truncated_archive_is_rejected() {
        let dir = temp("truncated");
        let file = dir.join("a.txt");
        std::fs::write(&file, b"hello").unwrap();
        let archive = dir.join("a.zip");
        let mut writer = ZipWriter::create(&archive, 0, 0x21).unwrap();
        writer.add_file("data/a.txt", &file, STORE, &|| false).unwrap();
        writer.finish().unwrap();
        let mut bytes = std::fs::read(&archive).unwrap();
        bytes.truncate(bytes.len() / 2);
        std::fs::write(&archive, bytes).unwrap();
        assert!(ZipReader::open(&archive).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
