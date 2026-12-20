//! DLNA/UPnP 投送模块（供 Tauri 本地音乐播放器使用）。
//!
//! 功能组成：
//! - SSDP M-SEARCH 发现局域网 MediaRenderer；
//! - 本地 HTTP 媒体服务器（支持 Range / HEAD），把曲目文件喂给渲染器；
//! - AVTransport / RenderingControl SOAP 控制（投送、停止、暂停、继续、音量）。
//!
//! 仅依赖 std + socket2 + serde，无异步运行时，可在 Tauri 命令中直接调用。

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};

// ============================================================================
// 公开 API
// ============================================================================

/// 一个可投送的 DLNA 渲染器（MediaRenderer）。
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Renderer {
    /// 稳定 ID：location URL 的 FNV-1a 哈希（十六进制，跨进程稳定）
    pub id: String,
    /// friendlyName（设备描述 XML 中解析，缺失时回退 "Unknown Device"）
    pub name: String,
    /// 设备描述 XML URL（SSDP LOCATION）
    pub location: String,
    /// AVTransport controlURL（已拼成绝对 URL）
    pub av_transport: String,
    /// RenderingControl controlURL（已拼成绝对 URL；设备未提供时为空串）
    pub render_control: String,
}

/// SSDP M-SEARCH 发现 MediaRenderer，阻塞 timeout_ms 毫秒后返回去重结果。
///
/// 单设备失败（网络/解析）不影响其他设备；整体不会 panic。
/// 建议 timeout_ms >= 3000（MX=2，设备会随机延后 0~2s 响应）。
pub fn discover(timeout_ms: u64) -> Vec<Renderer> {
    let mut renderers: Vec<Renderer> = Vec::new();

    let socket = match Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) {
        Ok(s) => s,
        Err(_) => return renderers,
    };
    let _ = socket.set_broadcast(true);
    let _ = socket.set_ttl(2); // 限制在本地网段（TTL=2）

    let bind_addr: socket2::SockAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0).into();
    if socket.bind(&bind_addr).is_err() {
        return renderers;
    }
    // 转成 std UdpSocket，后续收发用更顺手的 std API（同一 fd，无额外开销）
    let udp: UdpSocket = socket.into();
    let dest = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(239, 255, 255, 250)), 1900);

    const MSEARCH: &[u8] = b"M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\n\r\n";
    if udp.send_to(MSEARCH, dest).is_err() {
        return renderers;
    }

    let total = Duration::from_millis(timeout_ms);
    let start = Instant::now();
    let half = Duration::from_millis(timeout_ms / 2);
    let mut resent = false;

    // 去重状态：location 去重 + 根设备 udn 去重
    let mut seen_locations: HashSet<String> = HashSet::new();
    let mut seen_udns: HashSet<String> = HashSet::new();

    while start.elapsed() < total {
        // 过半时补发一次，降低丢包导致的漏发现
        if !resent && timeout_ms > 1000 && start.elapsed() >= half {
            let _ = udp.send_to(MSEARCH, dest);
            resent = true;
        }
        let remaining = total.saturating_sub(start.elapsed());
        let slice = remaining.min(Duration::from_millis(250));
        if slice.is_zero() {
            break;
        }
        let _ = udp.set_read_timeout(Some(slice));

        let mut buf = [0u8; 4096];
        match udp.recv_from(&mut buf) {
            Ok((n, _)) => {
                let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                // 描述拉取超时从发现总预算中裁剪，保证 discover 按时返回
                let budget = total
                    .saturating_sub(start.elapsed())
                    .min(Duration::from_secs(3));
                if let Some(r) =
                    handle_ssdp_response(&text, budget, &mut seen_locations, &mut seen_udns)
                {
                    renderers.push(r);
                }
            }
            // 读超时/暂无数据：继续循环直到总超时
            Err(ref e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {}
            Err(_) => {}
        }
    }
    renderers
}

/// 本机局域网 IPv4（用于构造媒体 URL）；失败返回 None。
pub fn lan_ip() -> Option<String> {
    // UDP connect 不会真正发包，只是让内核选出默认路由对应的源地址
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.connect((Ipv4Addr::new(8, 8, 8, 8), 80)).ok()?;
    match sock.local_addr() {
        Ok(SocketAddr::V4(a)) => Some(a.ip().to_string()),
        _ => None,
    }
}

// ============================================================================
// 本地媒体 HTTP 服务器
// ============================================================================

/// 本地媒体 HTTP 服务器：把曲目文件通过 HTTP Range 服务给 DLNA 渲染器。
pub struct CastServer {
    port: u16,
    registry: Arc<RwLock<HashMap<String, (PathBuf, String)>>>,
    running: Arc<AtomicBool>,
    listener: Option<Arc<TcpListener>>,
    handle: Mutex<Option<JoinHandle<()>>>,
}

impl CastServer {
    /// 绑定 0.0.0.0:0（随机端口），启动 acceptor 线程。
    pub fn new() -> Self {
        let mut listener: Option<TcpListener> = None;
        for _ in 0..5 {
            match TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)) {
                Ok(l) => {
                    listener = Some(l);
                    break;
                }
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }

        let registry: Arc<RwLock<HashMap<String, (PathBuf, String)>>> =
            Arc::new(RwLock::new(HashMap::new()));
        let running = Arc::new(AtomicBool::new(false));

        let (port, shared_listener, handle) = match listener {
            Some(l) => {
                // 非阻塞 accept + 短睡眠，保证 stop() 后 acceptor 能立即退出循环
                let _ = l.set_nonblocking(true);
                let port = match l.local_addr() {
                    Ok(a) => a.port(),
                    Err(_) => 0,
                };
                let shared = Arc::new(l);
                running.store(true, Ordering::SeqCst);

                let acceptor_listener = Arc::clone(&shared);
                let acceptor_reg = Arc::clone(&registry);
                let acceptor_running = Arc::clone(&running);
                let join = thread::Builder::new()
                    .name("dlnacast-http".to_string())
                    .spawn(move || acceptor_loop(acceptor_listener, acceptor_reg, acceptor_running))
                    .ok();
                (port, Some(shared), join)
            }
            // 0.0.0.0:0 绑定失败几乎不可能发生；此时服务器不运行，端口为 0
            None => (0, None, None),
        };

        Self {
            port,
            registry,
            running,
            listener: shared_listener,
            handle: Mutex::new(handle),
        }
    }

    /// 注册曲目，返回渲染器可直接 GET 的 URL
    /// （http://<lan_ip>:<port>/media/<url编码的track_id>）。
    pub fn register(&mut self, track_id: &str, path: PathBuf, mime: &str) -> String {
        if let Ok(mut map) = self.registry.write() {
            map.insert(track_id.to_string(), (path, mime.to_string()));
        }
        let host = lan_ip().unwrap_or_else(|| "127.0.0.1".to_string());
        format!(
            "http://{}:{}/media/{}",
            host,
            self.port,
            percent_encode(track_id)
        )
    }

    /// 注销曲目。
    #[allow(dead_code)]
    pub fn unregister(&mut self, track_id: &str) {
        if let Ok(mut map) = self.registry.write() {
            map.remove(track_id);
        }
    }

    /// 服务器监听端口（0 表示未成功启动）。
    pub fn port(&self) -> u16 {
        self.port
    }

    /// 停止服务器：关闭 listener 并终止 acceptor 线程。
    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        // 释放 Arc<TcpListener>，让监听 fd 尽早关闭
        self.listener = None;
        if let Ok(mut guard) = self.handle.lock() {
            if let Some(join) = guard.take() {
                let _ = join.join();
            }
        }
    }
}

impl Drop for CastServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// acceptor 循环：非阻塞 accept，每连接起一个处理线程。
fn acceptor_loop(
    listener: Arc<TcpListener>,
    registry: Arc<RwLock<HashMap<String, (PathBuf, String)>>>,
    running: Arc<AtomicBool>,
) {
    while running.load(Ordering::SeqCst) {
        match listener.accept() {
            Ok((stream, _)) => {
                let reg = Arc::clone(&registry);
                thread::Builder::new()
                    .name("dlnacast-conn".to_string())
                    .spawn(move || handle_connection(stream, reg))
                    .ok();
            }
            Err(ref e) if e.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(2));
            }
            Err(_) => {
                if !running.load(Ordering::SeqCst) {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

// ============================================================================
// SSDP 响应处理 + 设备描述 XML 解析
// ============================================================================

/// 处理一条 SSDP 响应；返回可投送的 Renderer（None = 跳过或失败）。
///
/// `fetch_timeout` 为拉取设备描述 XML 的超时（由发现总预算裁剪，保证 discover 按时返回）。
fn handle_ssdp_response(
    text: &str,
    fetch_timeout: Duration,
    seen_locations: &mut HashSet<String>,
    seen_udns: &mut HashSet<String>,
) -> Option<Renderer> {
    let mut lines = text.split("\r\n");
    let status_line = lines.next()?;

    // 状态行：HTTP/1.1 200 OK
    let mut parts = status_line.split_whitespace();
    let _proto = parts.next()?;
    let code: u16 = parts.next()?.parse().ok()?;
    if code != 200 {
        return None;
    }

    let mut location: Option<String> = None;
    let mut usn: Option<String> = None;
    let mut nts: Option<String> = None;
    let mut st: Option<String> = None;
    for line in lines {
        let line = line.trim();
        if line.is_empty() {
            break; // 头部结束
        }
        let (name, value) = match line.split_once(':') {
            Some((n, v)) => (n.trim().to_ascii_lowercase(), v.trim()),
            None => continue,
        };
        match name.as_str() {
            "location" => location = Some(value.to_string()),
            "usn" => usn = Some(value.to_string()),
            "nts" => nts = Some(value.to_string()),
            "st" => st = Some(value.to_string()),
            _ => {}
        }
    }

    // 非 alive 通告（如 ssdp:byebye）忽略
    if let Some(nts) = nts.as_deref() {
        if !nts.eq_ignore_ascii_case("ssdp:alive") {
            return None;
        }
    }
    // ST 必须是 MediaRenderer（个别设备乱回 rootdevice）
    if let Some(st) = st.as_deref() {
        if !st.contains("MediaRenderer") {
            return None;
        }
    }

    let location = location?;
    if seen_locations.contains(&location) {
        return None;
    }

    // 根设备去重：USN 含 ":rootdevice" 且其 udn 已见过 → 跳过
    if let Some(usn) = usn.as_deref() {
        if let Some(udn) = usn.split("::").next() {
            if usn.contains(":rootdevice") && seen_udns.contains(udn) {
                return None;
            }
            seen_udns.insert(udn.to_string());
        }
    }

    // 拉取设备描述；失败则撤销去重标记，允许同 location 的后续响应重试
    seen_locations.insert(location.clone());
    let xml = match http_get(&location, fetch_timeout) {
        Ok(x) => x,
        Err(_) => {
            seen_locations.remove(&location);
            return None;
        }
    };
    let desc = parse_description(&xml, &location);
    let av = match desc.av_transport {
        Some(a) => a,
        None => {
            // 没有 AVTransport 的设备无法投送
            seen_locations.remove(&location);
            return None;
        }
    };

    Some(Renderer {
        id: stable_id(&location),
        name: desc.friendly_name,
        location,
        av_transport: av,
        render_control: desc.render_control.unwrap_or_default(),
    })
}

/// FNV-1a 64 位哈希 → 16 位小写十六进制（跨进程稳定，用作设备 ID）。
fn stable_id(s: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// 设备描述解析结果。
struct DescInfo {
    friendly_name: String,
    av_transport: Option<String>,
    render_control: Option<String>,
}

/// 解析设备描述 XML：提取 friendlyName 与 AVTransport / RenderingControl 的 controlURL。
fn parse_description(xml: &str, location: &str) -> DescInfo {
    let friendly_name = extract_tag(xml, "friendlyName")
        .map(|s| xml_unescape(&s))
        .unwrap_or_else(|| "Unknown Device".to_string());

    let mut av_transport: Option<String> = None;
    let mut render_control: Option<String> = None;

    for block in service_blocks(xml) {
        let service_type = extract_tag(&block, "serviceType").unwrap_or_default();
        let Some(control_url) = extract_tag(&block, "controlURL") else {
            continue;
        };
        // 个别设备会对 controlURL 做 urlencode，先解码
        let control_url = percent_decode(control_url.trim());
        let abs = absolutize(&control_url, location);
        if service_type.contains(":AVTransport:") {
            av_transport = Some(abs.clone());
        } else if service_type.contains(":RenderingControl:") {
            render_control = Some(abs);
        }
    }

    DescInfo {
        friendly_name,
        av_transport,
        render_control,
    }
}

/// 提取 `<tag>...</tag>` 的文本内容（去首尾空白）。
fn extract_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)? + start;
    Some(xml[start..end].trim().to_string())
}

/// 切出所有 `<service>...</service>` 块内容。
fn service_blocks(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<service>") {
        let after = &rest[i + "<service>".len()..];
        let end = match after.find("</service>") {
            Some(e) => e,
            None => break,
        };
        out.push(after[..end].to_string());
        rest = &after[end + "</service>".len()..];
    }
    out
}

/// 把 controlURL 基于 location 拼成绝对 URL（已是绝对 URL 则原样返回）。
fn absolutize(url: &str, base: &str) -> String {
    let u = url.trim();
    if u.contains("://") {
        return u.to_string();
    }
    let (scheme, rest) = if let Some(r) = base.strip_prefix("http://") {
        ("http", r)
    } else if let Some(r) = base.strip_prefix("https://") {
        ("https", r)
    } else {
        ("http", base)
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    if u.starts_with('/') {
        format!("{scheme}://{authority}{u}")
    } else {
        // 相对路径：基于 location 所在目录拼接
        let dir = match path.rfind('/') {
            Some(i) => &path[..=i],
            None => "/",
        };
        format!("{scheme}://{authority}{dir}{u}")
    }
}

// ============================================================================
// 极简 HTTP 客户端（GET 设备描述 / POST SOAP）
// ============================================================================

/// 解析后的 http URL。
struct HttpUrl {
    host: String,
    port: u16,
    path: String,
}

/// 解析 http:// URL（DLNA 设备均为 http）。
fn parse_http_url(url: &str) -> Option<HttpUrl> {
    let rest = url.strip_prefix("http://")?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    // 去掉 userinfo@
    let authority = match authority.rfind('@') {
        Some(i) => &authority[i + 1..],
        None => authority,
    };
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        // IPv6 字面量：[::1]:8080
        let end = v6.find(']')?;
        let port = match v6[end + 1..].strip_prefix(':') {
            Some(p) => p.parse().unwrap_or(80),
            None => 80,
        };
        (v6[..end].to_string(), port)
    } else {
        match authority.rfind(':') {
            Some(i) => (
                authority[..i].to_string(),
                authority[i + 1..].parse().unwrap_or(80),
            ),
            None => (authority.to_string(), 80),
        }
    };
    if host.is_empty() {
        return None;
    }
    Some(HttpUrl {
        host,
        port,
        path: path.to_string(),
    })
}

/// 解析主机名到 SocketAddr（取前几个中的第一个）。
fn resolve_addr(u: &HttpUrl) -> Result<SocketAddr, String> {
    let addrs: Vec<SocketAddr> = (u.host.as_str(), u.port)
        .to_socket_addrs()
        .map_err(|e| format!("DNS 解析 {}:{} 失败: {e}", u.host, u.port))?
        .take(4)
        .collect();
    addrs
        .into_iter()
        .next()
        .ok_or_else(|| format!("DNS 解析 {}:{} 无结果", u.host, u.port))
}

/// HTTP GET，返回响应体字符串。
fn http_get(url: &str, timeout: Duration) -> Result<String, String> {
    let u = parse_http_url(url).ok_or_else(|| format!("非法 URL: {url}"))?;
    let addr = resolve_addr(&u)?;
    let mut stream =
        TcpStream::connect_timeout(&addr, timeout).map_err(|e| format!("连接 {url} 失败: {e}"))?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));

    let req = format!(
        "GET {path} HTTP/1.1\r\nHost: {host}:{port}\r\nAccept: */*\r\nConnection: close\r\nUser-Agent: sonora-dlna/1.0\r\n\r\n",
        path = u.path,
        host = u.host,
        port = u.port,
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("发送 GET 失败: {e}"))?;

    let resp = read_response(&mut stream, timeout)?;
    if resp.status != 200 {
        return Err(format!("GET {url} 返回 HTTP {}", resp.status));
    }
    Ok(resp.body)
}

/// HTTP 响应（状态码 + 正文）。
struct HttpResponse {
    status: u16,
    body: String,
}

/// 读取一个完整 HTTP 响应（Content-Length / chunked / EOF 三种结束方式）。
fn read_response(stream: &mut TcpStream, timeout: Duration) -> Result<HttpResponse, String> {
    let mut data: Vec<u8> = Vec::with_capacity(4096);
    let mut tmp = [0u8; 8192];
    let deadline = Instant::now() + timeout;

    loop {
        if let Some(resp) = try_parse_response(&data, false)? {
            return Ok(resp);
        }
        let now = Instant::now();
        if now >= deadline {
            // 超时前最后尝试一次解析（容忍缺 Content-Length 的服务端）
            if let Some(resp) = try_parse_response(&data, true)? {
                return Ok(resp);
            }
            return Err("HTTP 响应读取超时".to_string());
        }
        let slice = (deadline - now).min(Duration::from_millis(500));
        let _ = stream.set_read_timeout(Some(slice));
        match stream.read(&mut tmp) {
            Ok(0) => {
                // EOF：能解析多少算多少
                if let Some(resp) = try_parse_response(&data, true)? {
                    return Ok(resp);
                }
                return Err("HTTP 连接被提前关闭".to_string());
            }
            Ok(n) => data.extend_from_slice(&tmp[..n]),
            Err(ref e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {}
            Err(e) => return Err(format!("HTTP 读取失败: {e}")),
        }
    }
}

/// 尝试解析已缓冲字节；`eof = true` 表示不会再有新数据到来。
fn try_parse_response(data: &[u8], eof: bool) -> Result<Option<HttpResponse>, String> {
    let pos = match find_subslice(data, b"\r\n\r\n") {
        Some(p) => p,
        None => {
            if eof && !data.is_empty() {
                return Err("HTTP 响应头不完整".to_string());
            }
            return Ok(None);
        }
    };
    let head = String::from_utf8_lossy(&data[..pos]).into_owned();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().ok_or("HTTP 响应为空")?;
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or("HTTP 状态行非法")?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        if let Some((n, v)) = line.split_once(':') {
            match n.trim().to_ascii_lowercase().as_str() {
                "content-length" => content_length = v.trim().parse().ok(),
                "transfer-encoding" if v.trim().to_ascii_lowercase().contains("chunked") => {
                    chunked = true;
                }
                _ => {}
            }
        }
    }

    let body_start = pos + 4;
    let body_bytes: Vec<u8> = if chunked {
        match decode_chunked(&data[body_start..]) {
            Some(b) => b,
            None if eof => data[body_start..].to_vec(), // 容忍：直接取剩余字节
            None => return Ok(None),
        }
    } else if let Some(cl) = content_length {
        if data.len() >= body_start + cl {
            data[body_start..body_start + cl].to_vec()
        } else if eof {
            data[body_start..].to_vec()
        } else {
            return Ok(None);
        }
    } else if eof {
        data[body_start..].to_vec()
    } else {
        return Ok(None);
    };

    Ok(Some(HttpResponse {
        status,
        body: String::from_utf8_lossy(&body_bytes).into_owned(),
    }))
}

/// 解码 chunked 传输编码；数据不完整返回 None。
fn decode_chunked(data: &[u8]) -> Option<Vec<u8>> {
    let mut out: Vec<u8> = Vec::new();
    let mut i = 0usize;
    loop {
        let line_end = i + find_subslice(&data[i..], b"\r\n")?;
        let size_line = std::str::from_utf8(data.get(i..line_end)?).ok()?.trim();
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16).ok()?;
        i = line_end + 2;
        if size == 0 {
            return Some(out);
        }
        let end = i.checked_add(size)?;
        let after = end.checked_add(2)?;
        if data.len() < after {
            return None;
        }
        out.extend_from_slice(data.get(i..end)?);
        if data.get(end..after)? != b"\r\n" {
            return None;
        }
        i = after;
    }
}

/// 在字节串中查找子串位置。
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    (0..=haystack.len() - needle.len()).find(|&i| &haystack[i..i + needle.len()] == needle)
}

// ============================================================================
// 媒体服务器：连接处理 / Range 解析 / percent 编解码
// ============================================================================

/// Range 头的三种形态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByteRange {
    /// `bytes=start-`（开区间到文件尾）
    Open(u64),
    /// `bytes=start-end`（闭区间）
    Closed(u64, u64),
    /// `bytes=-n`（末尾 n 字节）
    Suffix(u64),
}

/// 解析 Range 头。无 Range / 非 bytes 单位 / 垃圾值 / start>end → None（按全量处理）。
fn parse_range_header(value: &str) -> Option<ByteRange> {
    let v = value.trim();
    let spec = if v.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("bytes=")) {
        &v[6..]
    } else {
        return None;
    };
    // 多段 Range 仅取第一段
    let first = spec.split(',').next().unwrap_or("").trim();
    if first.is_empty() {
        return None;
    }
    let (s, e) = first.split_once('-')?;
    let s = s.trim();
    let e = e.trim();
    if s.is_empty() {
        // bytes=-n
        let n: u64 = e.parse().ok()?;
        Some(ByteRange::Suffix(n))
    } else {
        let start: u64 = s.parse().ok()?;
        if e.is_empty() {
            Some(ByteRange::Open(start))
        } else {
            let end: u64 = e.parse().ok()?;
            if end < start {
                None // 非法区间 → 忽略
            } else {
                Some(ByteRange::Closed(start, end))
            }
        }
    }
}

const HEX_UPPER: &[u8; 16] = b"0123456789ABCDEF";

/// 简单 percent-encode（保留 RFC 3986 非保留字符）。
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(char::from(HEX_UPPER[(b >> 4) as usize]));
            out.push(char::from(HEX_UPPER[(b & 0x0F) as usize]));
        }
    }
    out
}

/// percent-decode（非法转义序列原样保留）。
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 单个十六进制字符 → 数值。
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// 处理单个 HTTP 连接（GET/HEAD `/media/<id>`，支持 Range）。
///
/// 客户端断开 / 请求畸形一律静默返回，不 panic、不打印堆栈。
fn handle_connection(
    mut stream: TcpStream,
    registry: Arc<RwLock<HashMap<String, (PathBuf, String)>>>,
) {
    // Windows 上 accept 出的 socket 会继承 listener 的非阻塞属性，显式改回阻塞
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_nodelay(true);

    // 读取请求头（上限 64KB）
    let mut head: Vec<u8> = Vec::with_capacity(1024);
    let mut buf = [0u8; 1024];
    loop {
        if find_subslice(&head, b"\r\n\r\n").is_some() {
            break;
        }
        if head.len() > 64 * 1024 {
            return; // 请求头过大，静默断开
        }
        match stream.read(&mut buf) {
            Ok(0) => return, // 客户端提前断开
            Ok(n) => head.extend_from_slice(&buf[..n]),
            Err(ref e) if e.kind() == ErrorKind::WouldBlock || e.kind() == ErrorKind::TimedOut => {
                return
            }
            Err(_) => return,
        }
    }

    let head_text = String::from_utf8_lossy(&head).into_owned();
    let mut lines = head_text.split("\r\n");
    let request_line = match lines.next() {
        Some(l) => l,
        None => return,
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_ascii_uppercase();
    let target = parts.next().unwrap_or("").to_string();

    let mut range: Option<String> = None;
    for line in lines {
        if let Some((n, v)) = line.split_once(':') {
            if n.trim().eq_ignore_ascii_case("range") {
                range = Some(v.trim().to_string());
            }
        }
    }

    let is_head = method == "HEAD";
    let is_get = method == "GET";
    if !is_get && !is_head {
        let _ = write_response(
            &mut stream,
            "HTTP/1.1 405 Method Not Allowed",
            "text/plain; charset=utf-8",
            b"method not allowed".len() as u64,
            &[("Allow", "GET, HEAD")],
            Some(b"method not allowed"),
        );
        return;
    }

    // 路由：/media/<id>
    let path = target.split('?').next().unwrap_or("");
    let id = match path.strip_prefix("/media/") {
        Some(id) => percent_decode(id),
        None => {
            let _ = write_response(
                &mut stream,
                "HTTP/1.1 404 Not Found",
                "text/plain; charset=utf-8",
                b"not found".len() as u64,
                &[],
                Some(b"not found"),
            );
            return;
        }
    };
    if id.is_empty() {
        let _ = write_response(
            &mut stream,
            "HTTP/1.1 404 Not Found",
            "text/plain; charset=utf-8",
            b"not found".len() as u64,
            &[],
            Some(b"not found"),
        );
        return;
    }

    let entry = registry.read().ok().and_then(|m| m.get(&id).cloned());
    let (file_path, mime) = match entry {
        Some(e) => e,
        None => {
            let _ = write_response(
                &mut stream,
                "HTTP/1.1 404 Not Found",
                "text/plain; charset=utf-8",
                b"not found".len() as u64,
                &[],
                Some(b"not found"),
            );
            return;
        }
    };

    let total = fs::metadata(&file_path).map(|m| m.len()).unwrap_or(0);
    let spec = range.as_deref().and_then(parse_range_header);

    // 计算响应方案：状态行 / 起始偏移 / 长度 / Content-Range
    let (status_line, start, length, content_range) = match spec {
        None => ("HTTP/1.1 200 OK", 0u64, total, None),
        Some(ByteRange::Open(s)) => {
            if s >= total {
                (
                    "HTTP/1.1 416 Range Not Satisfiable",
                    0,
                    0,
                    Some(format!("bytes */{total}")),
                )
            } else {
                (
                    "HTTP/1.1 206 Partial Content",
                    s,
                    total - s,
                    Some(format!("bytes {}-{}/{}", s, total - 1, total)),
                )
            }
        }
        Some(ByteRange::Closed(s, e)) => {
            if s >= total {
                (
                    "HTTP/1.1 416 Range Not Satisfiable",
                    0,
                    0,
                    Some(format!("bytes */{total}")),
                )
            } else {
                let last = e.min(total - 1);
                (
                    "HTTP/1.1 206 Partial Content",
                    s,
                    last - s + 1,
                    Some(format!("bytes {}-{}/{}", s, last, total)),
                )
            }
        }
        Some(ByteRange::Suffix(n)) => {
            if n == 0 || total == 0 {
                (
                    "HTTP/1.1 416 Range Not Satisfiable",
                    0,
                    0,
                    Some(format!("bytes */{total}")),
                )
            } else {
                let s = total.saturating_sub(n);
                (
                    "HTTP/1.1 206 Partial Content",
                    s,
                    total - s,
                    Some(format!("bytes {}-{}/{}", s, total - 1, total)),
                )
            }
        }
    };

    let extra: Vec<(&str, &str)> = match content_range.as_deref() {
        Some(cr) => vec![("Content-Range", cr)],
        None => Vec::new(),
    };
    if write_response(&mut stream, status_line, &mime, length, &extra, None).is_err() {
        return; // 客户端已断开
    }
    if is_head || length == 0 {
        return;
    }

    // 流式发送文件内容；客户端断开则静默结束
    let opened = fs::File::open(&file_path);
    let mut file = match opened {
        Ok(f) => f,
        Err(_) => return,
    };
    if start > 0 {
        use std::io::{Seek, SeekFrom};
        if file.seek(SeekFrom::Start(start)).is_err() {
            return;
        }
    }
    let mut limited = file.take(length);
    let mut send_buf = [0u8; 64 * 1024];
    loop {
        match limited.read(&mut send_buf) {
            Ok(0) => break,
            Ok(n) => {
                if stream.write_all(&send_buf[..n]).is_err() {
                    return; // 客户端断开：静默
                }
            }
            Err(_) => break,
        }
    }
    let _ = stream.flush();
}

/// 写一个完整响应（头 + 可选正文），统一带 Accept-Ranges / Connection: close。
fn write_response(
    stream: &mut TcpStream,
    status_line: &str,
    content_type: &str,
    content_length: u64,
    extra: &[(&str, &str)],
    body: Option<&[u8]>,
) -> std::io::Result<()> {
    let mut head = String::with_capacity(256);
    head.push_str(status_line);
    head.push_str("\r\n");
    head.push_str("Accept-Ranges: bytes\r\n");
    if !content_type.is_empty() {
        head.push_str("Content-Type: ");
        head.push_str(content_type);
        head.push_str("\r\n");
    }
    head.push_str("Content-Length: ");
    head.push_str(&content_length.to_string());
    head.push_str("\r\n");
    for (k, v) in extra {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");
    stream.write_all(head.as_bytes())?;
    if let Some(b) = body {
        stream.write_all(b)?;
    }
    stream.flush()
}

// ============================================================================
// AVTransport / RenderingControl SOAP 控制
// ============================================================================

/// SOAP 控制超时（秒）。
const SOAP_TIMEOUT: Duration = Duration::from_secs(5);

/// 发送一个 UPnP SOAP 动作；要求 HTTP 200 且响应体不含 `<errorCode>`。
fn soap_post(control_url: &str, service: &str, action: &str, args_xml: &str) -> Result<(), String> {
    if control_url.trim().is_empty() {
        return Err(format!("{action}: 设备未提供 controlURL"));
    }
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n<s:Envelope s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\" xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body><u:{action} xmlns:u=\"urn:schemas-upnp-org:service:{service}:1\">{args_xml}</u:{action}></s:Body></s:Envelope>"
    );
    let soap_action = format!("urn:schemas-upnp-org:service:{service}:1#{action}");

    let u = parse_http_url(control_url)
        .ok_or_else(|| format!("{action}: 非法 controlURL {control_url}"))?;
    let addr = resolve_addr(&u)?;
    let mut stream = TcpStream::connect_timeout(&addr, SOAP_TIMEOUT)
        .map_err(|e| format!("{action}: 连接 {control_url} 失败: {e}"))?;
    let _ = stream.set_read_timeout(Some(SOAP_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOAP_TIMEOUT));

    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}:{port}\r\nCONTENT-TYPE: text/xml; charset=\"utf-8\"\r\nCONTENT-LENGTH: {len}\r\nSOAPACTION: \"{soap_action}\"\r\nConnection: close\r\n\r\n{body}",
        path = u.path,
        host = u.host,
        port = u.port,
        len = body.len(),
    );
    stream
        .write_all(req.as_bytes())
        .map_err(|e| format!("{action}: 发送请求失败: {e}"))?;

    let resp = read_response(&mut stream, SOAP_TIMEOUT)?;
    if resp.status != 200 {
        return Err(format!("{action}: 设备返回 HTTP {}", resp.status));
    }
    if resp.body.contains("<errorCode>") {
        return Err(format!("{action}: 设备返回 UPnP 错误"));
    }
    Ok(())
}

/// AVTransport：投送播放（SetAVTransportURI + Play）。
pub fn cast(r: &Renderer, url: &str, title: &str) -> Result<(), String> {
    let didl = build_didl(url, title);
    let args = format!(
        "<InstanceID>0</InstanceID><CurrentURI>{}</CurrentURI><CurrentURIMetaData>{}</CurrentURIMetaData>",
        xml_escape(url),
        xml_escape(&didl),
    );
    soap_post(&r.av_transport, "AVTransport", "SetAVTransportURI", &args)?;
    soap_post(
        &r.av_transport,
        "AVTransport",
        "Play",
        "<InstanceID>0</InstanceID><Speed>1</Speed>",
    )
}

/// AVTransport：停止。
pub fn stop(r: &Renderer) -> Result<(), String> {
    soap_post(
        &r.av_transport,
        "AVTransport",
        "Stop",
        "<InstanceID>0</InstanceID>",
    )
}

/// AVTransport：暂停。
pub fn pause(r: &Renderer) -> Result<(), String> {
    soap_post(
        &r.av_transport,
        "AVTransport",
        "Pause",
        "<InstanceID>0</InstanceID>",
    )
}

/// AVTransport：继续播放（Play）。
pub fn resume(r: &Renderer) -> Result<(), String> {
    soap_post(
        &r.av_transport,
        "AVTransport",
        "Play",
        "<InstanceID>0</InstanceID><Speed>1</Speed>",
    )
}

/// RenderingControl：音量 0-100（超出范围截断到 100）。
pub fn set_volume(r: &Renderer, volume: u8) -> Result<(), String> {
    let v = volume.min(100);
    let args = format!(
        "<InstanceID>0</InstanceID><Channel>Master</Channel><DesiredVolume>{v}</DesiredVolume>"
    );
    soap_post(&r.render_control, "RenderingControl", "SetVolume", &args)
}

/// 生成 DIDL-Lite 元数据（title / res / upnp:class）。
fn build_didl(url: &str, title: &str) -> String {
    format!(
        "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\"><item id=\"0\" parentID=\"-1\" restricted=\"1\"><dc:title>{}</dc:title><dc:creator>Unknown</dc:creator><upnp:class>object.item.audioItem.musicTrack</upnp:class><res protocolInfo=\"http-get:*:audio/mpeg:*\">{}</res></item></DIDL-Lite>",
        xml_escape(title),
        xml_escape(url),
    )
}

/// XML 转义：`& < > " '` 全部转义。
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// XML 反转义（命名实体 + 十进制/十六进制字符引用）。
fn xml_unescape(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    while i < s.len() {
        if bytes[i] == b'&' {
            if let Some(rel) = s[i..].find(';') {
                let ent = &s[i + 1..i + rel];
                let replaced: Option<String> = match ent {
                    "amp" => Some("&".to_string()),
                    "lt" => Some("<".to_string()),
                    "gt" => Some(">".to_string()),
                    "quot" => Some("\"".to_string()),
                    "apos" => Some("'".to_string()),
                    _ => {
                        let cp = if let Some(h) = ent.strip_prefix("#x") {
                            u32::from_str_radix(h, 16).ok()
                        } else if let Some(d) = ent.strip_prefix('#') {
                            d.parse::<u32>().ok()
                        } else {
                            None
                        };
                        cp.and_then(char::from_u32).map(|c| c.to_string())
                    }
                };
                if let Some(rep) = replaced {
                    out.push_str(&rep);
                    i += rel + 1;
                    continue;
                }
            }
        }
        // 普通字符：按 UTF-8 长度整体推进
        let ch_len = utf8_len(bytes[i]);
        let end = (i + ch_len).min(s.len());
        out.push_str(&s[i..end]);
        i = end;
    }
    out
}

/// UTF-8 首字节 → 字符长度。
fn utf8_len(b: u8) -> usize {
    if b < 0x80 {
        1
    } else if b >> 5 == 0b110 {
        2
    } else if b >> 4 == 0b1110 {
        3
    } else if b >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

// ============================================================================
// 单元测试
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// 冻结的 MediaRenderer 设备描述（含相对 controlURL `/AVTransport/ctrl` 与绝对 controlURL 各一例）。
    const DESC_XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<root xmlns="urn:schemas-upnp-org:device-1-0">
  <device>
    <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>
    <friendlyName>客厅电视 &amp; 音响</friendlyName>
    <manufacturer>Acme</manufacturer>
    <modelName>TestRenderer</modelName>
    <serviceList>
      <service>
        <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
        <serviceId>urn:upnp-org:serviceId:AVTransport</serviceId>
        <controlURL>/AVTransport/ctrl</controlURL>
        <eventSubURL>/AVTransport/evt</eventSubURL>
        <SCPDURL>/AVTransport/descriptor.xml</SCPDURL>
      </service>
      <service>
        <serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType>
        <serviceId>urn:upnp-org:serviceId:RenderingControl</serviceId>
        <controlURL>http://192.168.1.50:49152/RenderingControl/ctrl</controlURL>
        <eventSubURL>/RenderingControl/evt</eventSubURL>
        <SCPDURL>/RenderingControl/descriptor.xml</SCPDURL>
      </service>
      <service>
        <serviceType>urn:schemas-upnp-org:service:ConnectionManager:1</serviceType>
        <serviceId>urn:upnp-org:serviceId:ConnectionManager</serviceId>
        <controlURL>/ConnectionManager/ctrl</controlURL>
      </service>
    </serviceList>
  </device>
</root>"#;

    /// 唯一的临时目录（不依赖 tempfile crate）。
    fn temp_dir_unique(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("scratch-dlna-{tag}-{}-{nanos}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        dir
    }

    /// 发一个原始 HTTP 请求，返回 (状态行, 头部, 正文)。
    fn http_raw(port: u16, request: &str) -> (String, Vec<(String, String)>, Vec<u8>) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        stream.write_all(request.as_bytes()).expect("write");
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut data = Vec::new();
        let mut buf = [0u8; 8192];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => data.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
        let pos = find_subslice(&data, b"\r\n\r\n").unwrap_or(data.len());
        let head = String::from_utf8_lossy(&data[..pos]).into_owned();
        let mut lines = head.split("\r\n");
        let status = lines.next().unwrap_or("").to_string();
        let headers: Vec<(String, String)> = lines
            .filter_map(|l| {
                l.split_once(':')
                    .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            })
            .collect();
        let body = if pos + 4 <= data.len() {
            data[pos + 4..].to_vec()
        } else {
            Vec::new()
        };
        (status, headers, body)
    }

    fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    // ---------- 1. 设备描述 XML 解析 ----------

    #[test]
    fn parse_device_description_relative_and_absolute() {
        let d = parse_description(DESC_XML, "http://192.168.1.50:49152/desc.xml");
        assert_eq!(d.friendly_name, "客厅电视 & 音响");
        assert_eq!(
            d.av_transport.as_deref(),
            Some("http://192.168.1.50:49152/AVTransport/ctrl")
        );
        assert_eq!(
            d.render_control.as_deref(),
            Some("http://192.168.1.50:49152/RenderingControl/ctrl")
        );
    }

    #[test]
    fn parse_device_description_percent_encoded_and_dir_relative() {
        let xml = r#"<root><device><friendlyName>Renderer</friendlyName><serviceList>
            <service><serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>
            <controlURL>/AVTransport%2Fctrl</controlURL></service>
            <service><serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType>
            <controlURL>rc/ctrl</controlURL></service>
        </serviceList></device></root>"#;
        let d = parse_description(xml, "http://10.0.0.9:1400/dev/desc.xml");
        assert_eq!(
            d.av_transport.as_deref(),
            Some("http://10.0.0.9:1400/AVTransport/ctrl")
        );
        assert_eq!(
            d.render_control.as_deref(),
            Some("http://10.0.0.9:1400/dev/rc/ctrl")
        );
    }

    #[test]
    fn parse_device_description_without_av_transport() {
        let xml = r#"<root><device><friendlyName>X</friendlyName><serviceList>
            <service><serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType>
            <controlURL>/rc</controlURL></service>
        </serviceList></device></root>"#;
        let d = parse_description(xml, "http://10.0.0.9:1400/desc.xml");
        assert!(d.av_transport.is_none());
    }

    #[test]
    fn absolutize_forms_absolute_urls() {
        assert_eq!(absolutize("/a/b", "http://h:80/x/y.xml"), "http://h:80/a/b");
        assert_eq!(absolutize("b", "http://h:80/x/y.xml"), "http://h:80/x/b");
        assert_eq!(
            absolutize("http://other/c", "http://h:80/x/y.xml"),
            "http://other/c"
        );
        assert_eq!(absolutize("/a", "https://h/x/y.xml"), "https://h/a");
        assert_eq!(absolutize("/a", "h:80/x/y.xml"), "http://h:80/a");
    }

    // ---------- 2. Range 头解析 ----------

    #[test]
    fn parse_range_header_cases() {
        assert_eq!(
            parse_range_header("bytes=0-99"),
            Some(ByteRange::Closed(0, 99))
        );
        assert_eq!(parse_range_header("bytes=100-"), Some(ByteRange::Open(100)));
        assert_eq!(
            parse_range_header("bytes=-100"),
            Some(ByteRange::Suffix(100))
        );
        // 单位大小写不敏感；多段只取第一段；首尾空白容忍
        assert_eq!(
            parse_range_header("BYTES=0-5"),
            Some(ByteRange::Closed(0, 5))
        );
        assert_eq!(
            parse_range_header("  bytes=0-99, 200-299  "),
            Some(ByteRange::Closed(0, 99))
        );
        // 垃圾值 / 非 bytes 单位 / start>end → None（按全量处理）
        for bad in [
            "bytes=abc",
            "bytes=",
            "bytes=-",
            "bytes=5-2",
            "items=0-1",
            "0-99",
            "",
            "bytes=1-2-3",
        ] {
            assert_eq!(parse_range_header(bad), None, "bad = {bad:?}");
        }
    }

    // ---------- 3. CastServer 真实 HTTP 测试（localhost） ----------

    #[test]
    fn cast_server_serves_range_over_http() {
        let dir = temp_dir_unique("cast");
        let file = dir.join("song.bin");
        let data: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        fs::write(&file, &data).expect("write file");

        let mut server = CastServer::new();
        let url = server.register("track-1", file.clone(), "audio/mpeg");
        let port = server.port();
        assert_ne!(port, 0, "server should bind a port");
        assert!(url.ends_with("/media/track-1"), "url = {url}");

        // 无 Range → 200 全量
        let (status, headers, body) = http_raw(
            port,
            "GET /media/track-1 HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        );
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert_eq!(header(&headers, "accept-ranges"), Some("bytes"));
        assert_eq!(header(&headers, "content-type"), Some("audio/mpeg"));
        assert_eq!(header(&headers, "content-length"), Some("1000"));
        assert_eq!(header(&headers, "connection"), Some("close"));
        assert_eq!(body, data);

        // Range: bytes=0-9 → 206 + Content-Range + Content-Length + 前 10 字节
        let (status, headers, body) = http_raw(
            port,
            "GET /media/track-1 HTTP/1.1\r\nHost: 127.0.0.1\r\nRange: bytes=0-9\r\n\r\n",
        );
        assert_eq!(status, "HTTP/1.1 206 Partial Content");
        assert_eq!(header(&headers, "content-range"), Some("bytes 0-9/1000"));
        assert_eq!(header(&headers, "content-length"), Some("10"));
        assert_eq!(body, data[..10]);

        // Range: bytes=995- → 206 到文件尾
        let (status, headers, body) = http_raw(
            port,
            "GET /media/track-1 HTTP/1.1\r\nRange: bytes=995-\r\n\r\n",
        );
        assert_eq!(status, "HTTP/1.1 206 Partial Content");
        assert_eq!(
            header(&headers, "content-range"),
            Some("bytes 995-999/1000")
        );
        assert_eq!(header(&headers, "content-length"), Some("5"));
        assert_eq!(body, data[995..1000]);

        // Range: bytes=-10 → 206 末尾 10 字节
        let (status, headers, body) = http_raw(
            port,
            "GET /media/track-1 HTTP/1.1\r\nRange: bytes=-10\r\n\r\n",
        );
        assert_eq!(status, "HTTP/1.1 206 Partial Content");
        assert_eq!(
            header(&headers, "content-range"),
            Some("bytes 990-999/1000")
        );
        assert_eq!(header(&headers, "content-length"), Some("10"));
        assert_eq!(body, data[990..1000]);

        // end 超出文件大小 → 截断到末字节
        let (status, headers, body) = http_raw(
            port,
            "GET /media/track-1 HTTP/1.1\r\nRange: bytes=990-5000\r\n\r\n",
        );
        assert_eq!(status, "HTTP/1.1 206 Partial Content");
        assert_eq!(
            header(&headers, "content-range"),
            Some("bytes 990-999/1000")
        );
        assert_eq!(header(&headers, "content-length"), Some("10"));
        assert_eq!(body, data[990..1000]);

        // 越界 → 416 + Content-Range: bytes */total
        let (status, headers, _) = http_raw(
            port,
            "GET /media/track-1 HTTP/1.1\r\nRange: bytes=5000-\r\n\r\n",
        );
        assert_eq!(status, "HTTP/1.1 416 Range Not Satisfiable");
        assert_eq!(header(&headers, "content-range"), Some("bytes */1000"));

        // 垃圾 Range → 忽略，200 全量
        let (status, headers, body) = http_raw(
            port,
            "GET /media/track-1 HTTP/1.1\r\nRange: bytes=abc\r\n\r\n",
        );
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert_eq!(header(&headers, "content-length"), Some("1000"));
        assert_eq!(body, data);

        // HEAD → 只有头，无正文
        let (status, headers, body) = http_raw(port, "HEAD /media/track-1 HTTP/1.1\r\n\r\n");
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert_eq!(header(&headers, "content-length"), Some("1000"));
        assert!(body.is_empty(), "HEAD must not send a body");

        // 404：未注册 id / 非 media 路径
        let (status, _, _) = http_raw(port, "GET /media/nope HTTP/1.1\r\n\r\n");
        assert_eq!(status, "HTTP/1.1 404 Not Found");
        let (status, _, _) = http_raw(port, "GET /other HTTP/1.1\r\n\r\n");
        assert_eq!(status, "HTTP/1.1 404 Not Found");

        // 405：非 GET/HEAD
        let (status, headers, _) = http_raw(
            port,
            "POST /media/track-1 HTTP/1.1\r\nContent-Length: 0\r\n\r\n",
        );
        assert_eq!(status, "HTTP/1.1 405 Method Not Allowed");
        assert_eq!(header(&headers, "allow"), Some("GET, HEAD"));

        // unregister → 404
        server.unregister("track-1");
        let (status, _, _) = http_raw(port, "GET /media/track-1 HTTP/1.1\r\n\r\n");
        assert_eq!(status, "HTTP/1.1 404 Not Found");

        server.stop();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cast_server_percent_encodes_track_id() {
        let dir = temp_dir_unique("cast-enc");
        let file = dir.join("曲目 1.flac");
        let data = b"hello-dlna".to_vec();
        fs::write(&file, &data).expect("write file");

        let mut server = CastServer::new();
        let url = server.register("曲目 1", file.clone(), "audio/flac");
        let port = server.port();

        // URL 里的 track_id 必须 percent-encode
        let idx = url.find("/media/").expect("media path in url");
        let req_path = &url[idx..];
        assert!(req_path.contains("%"), "req_path = {req_path}");

        let (status, headers, body) =
            http_raw(port, &format!("GET {req_path} HTTP/1.1\r\nHost: x\r\n\r\n"));
        assert_eq!(status, "HTTP/1.1 200 OK");
        assert_eq!(header(&headers, "content-type"), Some("audio/flac"));
        assert_eq!(header(&headers, "content-length"), Some("10"));
        assert_eq!(body, data);

        server.stop();
        let _ = fs::remove_dir_all(&dir);
    }

    // ---------- 4. XML 转义 / DIDL-Lite ----------

    #[test]
    fn xml_escape_and_didl_generation() {
        assert_eq!(
            xml_escape("a&b<c>d\"e'f"),
            "a&amp;b&lt;c&gt;d&quot;e&apos;f"
        );
        assert_eq!(
            xml_unescape("x &amp; y &lt;z&gt; &quot;q&quot; &apos;a&apos;"),
            "x & y <z> \"q\" 'a'"
        );
        assert_eq!(xml_unescape("&#72;&#x69;"), "Hi");
        assert_eq!(xml_unescape("no entities"), "no entities");
        assert_eq!(xml_unescape("bad &amp entity"), "bad &amp entity");

        let didl = build_didl(
            "http://127.0.0.1:8080/media/a&b",
            "Rock & Roll <Live> \"Best\" 'Ever'",
        );
        assert!(
            didl.contains("<dc:title>Rock &amp; Roll &lt;Live&gt; &quot;Best&quot; &apos;Ever&apos;</dc:title>"),
            "didl = {didl}"
        );
        assert!(
            didl.contains("<res protocolInfo=\"http-get:*:audio/mpeg:*\">http://127.0.0.1:8080/media/a&amp;b</res>"),
            "didl = {didl}"
        );
        assert!(didl.contains("<upnp:class>object.item.audioItem.musicTrack</upnp:class>"));

        // DIDL 嵌进 SOAP 的 CurrentURIMetaData 前会再整体转义一层
        let meta = xml_escape(&didl);
        assert!(meta.contains("&lt;dc:title&gt;"));
        assert!(!meta.contains("<dc:title>"));
    }

    // ---------- 5. lan_ip ----------

    #[test]
    fn lan_ip_returns_valid_or_none_without_panic() {
        let ip = lan_ip();
        if let Some(ip) = ip {
            let parts: Vec<&str> = ip.split('.').collect();
            assert_eq!(parts.len(), 4, "ip = {ip}");
            for p in parts {
                assert!(p.parse::<u8>().is_ok(), "ip = {ip}");
            }
        }
        // None（无网卡环境）同样合法，关键是不 panic
    }

    // ---------- 其他 ----------

    #[test]
    fn renderer_serde_roundtrip() {
        let r = Renderer {
            id: "abc123def4567890".to_string(),
            name: "TV".to_string(),
            location: "http://192.168.1.2:1400/desc.xml".to_string(),
            av_transport: "http://192.168.1.2:1400/AVTransport/ctrl".to_string(),
            render_control: "http://192.168.1.2:1400/RenderingControl/ctrl".to_string(),
        };
        let json = serde_json::to_string(&r).expect("to json");
        let back: Renderer = serde_json::from_str(&json).expect("from json");
        assert_eq!(r, back);
    }

    #[test]
    fn percent_encode_decode_roundtrip() {
        assert_eq!(percent_encode("track-1"), "track-1");
        assert_eq!(percent_encode("曲目 1/2"), "%E6%9B%B2%E7%9B%AE%201%2F2");
        assert_eq!(percent_decode("%E6%9B%B2%E7%9B%AE%201%2F2"), "曲目 1/2");
        assert_eq!(percent_decode("%zz"), "%zz"); // 非法转义原样保留
        assert_eq!(percent_decode("a%2"), "a%2");
        assert_eq!(percent_decode(""), "");
    }

    #[test]
    fn stable_id_is_stable_and_distinct() {
        let a = stable_id("http://192.168.1.2:1400/desc.xml");
        let b = stable_id("http://192.168.1.2:1400/desc.xml");
        let c = stable_id("http://192.168.1.3:1400/desc.xml");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 16);
    }

    /// SSDP 响应处理全链路：不碰外网，用本地 CastServer 充当“设备描述服务器”。
    #[test]
    fn handle_ssdp_response_end_to_end() {
        let dir = temp_dir_unique("ssdp");
        let desc_file = dir.join("desc.xml");
        fs::write(&desc_file, DESC_XML).expect("write desc");
        let no_av_file = dir.join("no-av.xml");
        fs::write(
            &no_av_file,
            r#"<root><device><friendlyName>NoAV</friendlyName><serviceList>
               <service><serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType>
               <controlURL>/rc</controlURL></service></serviceList></device></root>"#,
        )
        .expect("write no-av desc");

        let mut server = CastServer::new();
        let port = server.port();
        server.register("desc", desc_file, "text/xml");
        server.register("noav", no_av_file, "text/xml");

        let mut seen_loc = HashSet::new();
        let mut seen_udn = HashSet::new();

        // 正常 MediaRenderer 响应
        let ok = format!(
            "HTTP/1.1 200 OK\r\nCACHE-CONTROL: max-age=1800\r\nLOCATION: http://127.0.0.1:{port}/media/desc\r\nSERVER: test\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\nUSN: uuid:abc-123::urn:schemas-upnp-org:device:MediaRenderer:1\r\nNTS: ssdp:alive\r\nEXT:\r\n\r\n"
        );
        let r = handle_ssdp_response(&ok, Duration::from_secs(3), &mut seen_loc, &mut seen_udn)
            .expect("renderer");
        assert_eq!(r.name, "客厅电视 & 音响");
        assert_eq!(r.location, format!("http://127.0.0.1:{port}/media/desc"));
        assert_eq!(
            r.av_transport,
            format!("http://127.0.0.1:{port}/AVTransport/ctrl")
        );
        assert_eq!(
            r.render_control,
            "http://192.168.1.50:49152/RenderingControl/ctrl"
        );
        assert_eq!(r.id, stable_id(&r.location));

        // 同一 LOCATION 重复响应 → 去重
        assert!(
            handle_ssdp_response(&ok, Duration::from_secs(1), &mut seen_loc, &mut seen_udn)
                .is_none()
        );

        // 非 200 状态行 → 跳过
        let bad_status = format!(
            "HTTP/1.1 500 Internal Server Error\r\nLOCATION: http://127.0.0.1:{port}/media/desc\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\nUSN: uuid:s1::urn:schemas-upnp-org:device:MediaRenderer:1\r\n\r\n"
        );
        assert!(handle_ssdp_response(
            &bad_status,
            Duration::from_secs(1),
            &mut seen_loc,
            &mut seen_udn
        )
        .is_none());

        // ST 不是 MediaRenderer → 跳过
        let wrong_st = format!(
            "HTTP/1.1 200 OK\r\nLOCATION: http://127.0.0.1:{port}/media/desc\r\nST: urn:schemas-upnp-org:device:MediaServer:1\r\nUSN: uuid:s2::urn:schemas-upnp-org:device:MediaServer:1\r\nNTS: ssdp:alive\r\n\r\n"
        );
        assert!(handle_ssdp_response(
            &wrong_st,
            Duration::from_secs(1),
            &mut seen_loc,
            &mut seen_udn
        )
        .is_none());

        // byebye → 跳过
        let bye = format!(
            "HTTP/1.1 200 OK\r\nLOCATION: http://127.0.0.1:{port}/media/noav\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\nUSN: uuid:s3::urn:schemas-upnp-org:device:MediaRenderer:1\r\nNTS: ssdp:byebye\r\n\r\n"
        );
        assert!(
            handle_ssdp_response(&bye, Duration::from_secs(1), &mut seen_loc, &mut seen_udn)
                .is_none()
        );

        // 没有 AVTransport 的设备 → 跳过
        let no_av = format!(
            "HTTP/1.1 200 OK\r\nLOCATION: http://127.0.0.1:{port}/media/noav\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\nUSN: uuid:s4::urn:schemas-upnp-org:device:MediaRenderer:1\r\nNTS: ssdp:alive\r\n\r\n"
        );
        assert!(
            handle_ssdp_response(&no_av, Duration::from_secs(3), &mut seen_loc, &mut seen_udn)
                .is_none()
        );

        // 根设备 USN（:rootdevice）且 udn 已见过 → 跳过（用新 LOCATION 排除 location 去重干扰）
        let root = format!(
            "HTTP/1.1 200 OK\r\nLOCATION: http://127.0.0.1:{port}/media/noav\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\nUSN: uuid:abc-123::upnp:rootdevice\r\nNTS: ssdp:alive\r\n\r\n"
        );
        assert!(
            handle_ssdp_response(&root, Duration::from_secs(3), &mut seen_loc, &mut seen_udn)
                .is_none()
        );

        // 未知 udn 的 rootdevice → 允许尝试（此处会因无 AVTransport 被跳过）
        let root_new = format!(
            "HTTP/1.1 200 OK\r\nLOCATION: http://127.0.0.1:{port}/media/noav\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\nUSN: uuid:new-udn::upnp:rootdevice\r\nNTS: ssdp:alive\r\n\r\n"
        );
        assert!(handle_ssdp_response(
            &root_new,
            Duration::from_secs(3),
            &mut seen_loc,
            &mut seen_udn
        )
        .is_none());

        // 描述拉取失败（端口不通）→ 跳过且不 panic
        let dead = "HTTP/1.1 200 OK\r\nLOCATION: http://127.0.0.1:1/media/desc\r\nST: urn:schemas-upnp-org:device:MediaRenderer:1\r\nUSN: uuid:dead::urn:schemas-upnp-org:device:MediaRenderer:1\r\nNTS: ssdp:alive\r\n\r\n".to_string();
        assert!(handle_ssdp_response(
            &dead,
            Duration::from_millis(300),
            &mut seen_loc,
            &mut seen_udn
        )
        .is_none());

        server.stop();
        let _ = fs::remove_dir_all(&dir);
    }

    /// 读一个完整 HTTP 请求（头 + Content-Length 指定的 body）。
    fn read_http_request(stream: &mut TcpStream) -> String {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let mut data: Vec<u8> = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            if let Some(pos) = find_subslice(&data, b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&data[..pos]).into_owned();
                let cl = head
                    .split("\r\n")
                    .skip(1)
                    .filter_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .next()
                    .unwrap_or(0);
                if data.len() >= pos + 4 + cl {
                    return String::from_utf8_lossy(&data).into_owned();
                }
            }
            match stream.read(&mut buf) {
                Ok(0) => return String::from_utf8_lossy(&data).into_owned(),
                Ok(n) => data.extend_from_slice(&buf[..n]),
                Err(_) => return String::from_utf8_lossy(&data).into_owned(),
            }
        }
    }

    /// 启动一个假 UPnP 设备：对每个连接返回固定响应，并把收到的请求送入 channel。
    fn fake_upnp_device(response: String, max_conns: usize) -> (u16, mpsc::Receiver<String>) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake device");
        let port = listener.local_addr().expect("port").port();
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            for _ in 0..max_conns {
                if let Ok((mut stream, _)) = listener.accept() {
                    let req = read_http_request(&mut stream);
                    let _ = tx.send(req);
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
            }
        });
        (port, rx)
    }

    /// 从请求文本中取 CONTENT-LENGTH 与 body 字节数。
    fn content_length_and_body(req: &str) -> (usize, usize) {
        let cl = req
            .split("\r\n")
            .skip(1)
            .filter_map(|l| {
                let (k, v) = l.split_once(':')?;
                if k.trim().eq_ignore_ascii_case("content-length") {
                    v.trim().parse::<usize>().ok()
                } else {
                    None
                }
            })
            .next()
            .unwrap_or(0);
        let body = match req.find("\r\n\r\n") {
            Some(p) => &req[p + 4..],
            None => "",
        };
        (cl, body.len())
    }

    #[test]
    fn soap_post_success_and_failure_paths() {
        let ok_body = "<?xml version=\"1.0\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body><u:PlayResponse xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\"/></s:Body></s:Envelope>";
        let ok_response = format!(
            "HTTP/1.1 200 OK\r\nCONTENT-TYPE: text/xml; charset=\"utf-8\"\r\nCONTENT-LENGTH: {}\r\nConnection: close\r\n\r\n{ok_body}",
            ok_body.len()
        );

        // 成功路径 + 请求内容校验
        let (port, rx) = fake_upnp_device(ok_response, 1);
        let url = format!("http://127.0.0.1:{port}/AVTransport/ctrl");
        let res = soap_post(
            &url,
            "AVTransport",
            "Play",
            "<InstanceID>0</InstanceID><Speed>1</Speed>",
        );
        assert!(res.is_ok(), "res = {res:?}");
        let req = rx.recv_timeout(Duration::from_secs(5)).expect("request");
        assert!(
            req.starts_with("POST /AVTransport/ctrl HTTP/1.1\r\n"),
            "req = {req}"
        );
        assert!(req.contains("Host: 127.0.0.1:"), "req = {req}");
        assert!(
            req.contains("CONTENT-TYPE: text/xml; charset=\"utf-8\""),
            "req = {req}"
        );
        assert!(
            req.contains("SOAPACTION: \"urn:schemas-upnp-org:service:AVTransport:1#Play\""),
            "req = {req}"
        );
        assert!(req.contains("<s:Envelope"), "req = {req}");
        assert!(
            req.contains(
                "<u:Play xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\"><InstanceID>0</InstanceID><Speed>1</Speed></u:Play>"
            ),
            "req = {req}"
        );
        let (cl, body_len) = content_length_and_body(&req);
        assert_eq!(cl, body_len, "CONTENT-LENGTH must match body bytes");

        // 失败路径 1：HTTP 500
        let (port, _rx) = fake_upnp_device(
            "HTTP/1.1 500 Internal Server Error\r\nCONTENT-LENGTH: 0\r\nConnection: close\r\n\r\n"
                .to_string(),
            1,
        );
        let url = format!("http://127.0.0.1:{port}/ctrl");
        let res = soap_post(&url, "AVTransport", "Play", "<InstanceID>0</InstanceID>");
        let err = res.expect_err("HTTP 500 must be an error");
        assert!(err.contains("HTTP 500"), "err = {err}");

        // 失败路径 2：HTTP 200 但 body 含 <errorCode>
        let fault_body = "<?xml version=\"1.0\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body><s:Fault><errorCode>701</errorCode><errorDescription>Transition not available</errorDescription></s:Fault></s:Body></s:Envelope>";
        let fault = format!(
            "HTTP/1.1 200 OK\r\nCONTENT-TYPE: text/xml; charset=\"utf-8\"\r\nCONTENT-LENGTH: {}\r\nConnection: close\r\n\r\n{fault_body}",
            fault_body.len()
        );
        let (port, _rx) = fake_upnp_device(fault, 1);
        let url = format!("http://127.0.0.1:{port}/ctrl");
        let res = soap_post(
            &url,
            "RenderingControl",
            "SetVolume",
            "<InstanceID>0</InstanceID><Channel>Master</Channel><DesiredVolume>10</DesiredVolume>",
        );
        let err = res.expect_err("errorCode must be an error");
        assert!(err.contains("UPnP 错误"), "err = {err}");
    }

    #[test]
    fn cast_against_fake_device_end_to_end() {
        let ok_body = "<?xml version=\"1.0\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body><u:SetAVTransportURIResponse xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\"/></s:Body></s:Envelope>";
        let ok_response = format!(
            "HTTP/1.1 200 OK\r\nCONTENT-TYPE: text/xml; charset=\"utf-8\"\r\nCONTENT-LENGTH: {}\r\nConnection: close\r\n\r\n{ok_body}",
            ok_body.len()
        );
        let (port, rx) = fake_upnp_device(ok_response, 2);
        let r = Renderer {
            id: "fake".to_string(),
            name: "Fake TV".to_string(),
            location: format!("http://127.0.0.1:{port}/desc.xml"),
            av_transport: format!("http://127.0.0.1:{port}/AVTransport/ctrl"),
            render_control: format!("http://127.0.0.1:{port}/RenderingControl/ctrl"),
        };

        let res = cast(
            &r,
            "http://127.0.0.1:8080/media/%E6%9B%B2%E7%9B%AE",
            "曲目 & <1>",
        );
        assert!(res.is_ok(), "res = {res:?}");

        let first = rx.recv_timeout(Duration::from_secs(5)).expect("first");
        let second = rx.recv_timeout(Duration::from_secs(5)).expect("second");

        // 第一步：SetAVTransportURI
        assert!(
            first.contains(
                "SOAPACTION: \"urn:schemas-upnp-org:service:AVTransport:1#SetAVTransportURI\""
            ),
            "req = {first}"
        );
        assert!(
            first.contains(
                "<CurrentURI>http://127.0.0.1:8080/media/%E6%9B%B2%E7%9B%AE</CurrentURI>"
            ),
            "req = {first}"
        );
        // DIDL-Lite 嵌进 CurrentURIMetaData 时整体再转义一层（title 双重转义）
        assert!(
            first.contains("<CurrentURIMetaData>&lt;DIDL-Lite xmlns=&quot;urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/&quot;"),
            "req = {first}"
        );
        assert!(
            first.contains("&lt;dc:title&gt;曲目 &amp;amp; &amp;lt;1&amp;gt;&lt;/dc:title&gt;"),
            "req = {first}"
        );
        assert!(
            first.contains("&lt;res protocolInfo=&quot;http-get:*:audio/mpeg:*&quot;&gt;"),
            "req = {first}"
        );
        assert!(
            first.contains("&lt;upnp:class&gt;object.item.audioItem.musicTrack&lt;/upnp:class&gt;"),
            "req = {first}"
        );
        let (cl, body_len) = content_length_and_body(&first);
        assert_eq!(cl, body_len, "CONTENT-LENGTH must match UTF-8 body bytes");

        // 第二步：Play
        assert!(
            second.contains("SOAPACTION: \"urn:schemas-upnp-org:service:AVTransport:1#Play\""),
            "req = {second}"
        );
        assert!(
            second.contains("<u:Play xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\"><InstanceID>0</InstanceID><Speed>1</Speed></u:Play>"),
            "req = {second}"
        );
    }

    #[test]
    fn set_volume_and_stop_pause_resume_against_fake_device() {
        let ok_body = "<?xml version=\"1.0\"?><s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\"><s:Body><u:SetVolumeResponse xmlns:u=\"urn:schemas-upnp-org:service:RenderingControl:1\"/></s:Body></s:Envelope>";
        let ok_response = format!(
            "HTTP/1.1 200 OK\r\nCONTENT-LENGTH: {}\r\nConnection: close\r\n\r\n{ok_body}",
            ok_body.len()
        );
        let (port, rx) = fake_upnp_device(ok_response, 4);
        let r = Renderer {
            id: "fake".to_string(),
            name: "Fake TV".to_string(),
            location: format!("http://127.0.0.1:{port}/desc.xml"),
            av_transport: format!("http://127.0.0.1:{port}/AVTransport/ctrl"),
            render_control: format!("http://127.0.0.1:{port}/RenderingControl/ctrl"),
        };

        assert!(set_volume(&r, 250).is_ok(), "volume 250 must clamp to 100");
        let req = rx.recv_timeout(Duration::from_secs(5)).expect("volume req");
        assert!(
            req.contains(
                "SOAPACTION: \"urn:schemas-upnp-org:service:RenderingControl:1#SetVolume\""
            ),
            "req = {req}"
        );
        assert!(
            req.contains("<DesiredVolume>100</DesiredVolume>"),
            "req = {req}"
        );
        assert!(req.contains("<Channel>Master</Channel>"), "req = {req}");

        assert!(set_volume(&r, 0).is_ok());
        let req = rx
            .recv_timeout(Duration::from_secs(5))
            .expect("volume0 req");
        assert!(
            req.contains("<DesiredVolume>0</DesiredVolume>"),
            "req = {req}"
        );

        assert!(stop(&r).is_ok());
        let req = rx.recv_timeout(Duration::from_secs(5)).expect("stop req");
        assert!(
            req.contains("SOAPACTION: \"urn:schemas-upnp-org:service:AVTransport:1#Stop\""),
            "req = {req}"
        );
        assert!(req.contains("<u:Stop xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\"><InstanceID>0</InstanceID></u:Stop>"), "req = {req}");

        assert!(pause(&r).is_ok());
        let req = rx.recv_timeout(Duration::from_secs(5)).expect("pause req");
        assert!(
            req.contains("SOAPACTION: \"urn:schemas-upnp-org:service:AVTransport:1#Pause\""),
            "req = {req}"
        );
        assert!(req.contains("<u:Pause xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\"><InstanceID>0</InstanceID></u:Pause>"), "req = {req}");
    }

    /// 真实网络冒烟测试：本机可能没有任何渲染器，允许返回空，
    /// 但不得 panic、不得无限阻塞。默认不运行，需 `cargo test -- --ignored`。
    #[test]
    #[ignore = "real network: sends SSDP M-SEARCH on the LAN"]
    fn real_network_discover_does_not_panic_or_hang() {
        let start = Instant::now();
        let found = discover(2000);
        let elapsed = start.elapsed();
        println!(
            "discover(2000) took {elapsed:?}, found {} renderer(s)",
            found.len()
        );
        for r in &found {
            println!(
                "  {} @ {} (av={}, rc={})",
                r.name, r.location, r.av_transport, r.render_control
            );
        }
        assert!(
            elapsed < Duration::from_secs(10),
            "discover blocked too long: {elapsed:?}"
        );
    }
}
