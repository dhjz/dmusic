//! WebDAV：PROPFIND 列目录、歌词拉取，以及给 Media Foundation 用的本地回环流代理（补 Authorization 头）。

use crate::config::WebdavConfig;
use crate::library::{
    LyricsSource, ScanMsg, SourceRef, Track, format_label, is_audio_ext, split_name, track_id,
};
use base64::Engine;
use quick_xml::Reader;
use quick_xml::events::Event;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const UA: &str = "DMusic/0.1";

pub fn auth_header(user: &str, pass: &str) -> Option<String> {
    if user.is_empty() && pass.is_empty() {
        None
    } else {
        let raw = format!("{user}:{pass}");
        Some(format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(raw)
        ))
    }
}

fn api_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_global(Some(Duration::from_secs(20)))
        .http_status_as_error(false)
        .proxy(None)
        .user_agent(UA)
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .build(),
        )
        .build()
        .into()
}

fn stream_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_global(None)
        .timeout_recv_response(Some(Duration::from_secs(20)))
        .timeout_recv_body(None)
        .http_status_as_error(false)
        .accept_encoding("identity")
        .proxy(None)
        .user_agent(UA)
        .tls_config(
            ureq::tls::TlsConfig::builder()
                .provider(ureq::tls::TlsProvider::NativeTls)
                .build(),
        )
        .build()
        .into()
}

/// 对 URL 的路径部分做百分号编码（保留已有的 `%XX`），避免中文/空格导致 URI 解析失败。
pub fn encode_url(url: &str) -> String {
    let Some(scheme_end) = url.find("://") else {
        return url.to_string();
    };
    let after = scheme_end + 3;
    let Some(rel) = url[after..].find('/') else {
        return url.to_string();
    };
    let path_start = after + rel;
    let mut out = String::with_capacity(url.len() + 24);
    out.push_str(&url[..path_start]);
    let bytes = url.as_bytes();
    let mut i = path_start;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'%'
            && i + 2 < bytes.len()
            && bytes[i + 1].is_ascii_hexdigit()
            && bytes[i + 2].is_ascii_hexdigit()
        {
            out.push_str(&url[i..i + 3]);
            i += 3;
            continue;
        }
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'.'
                    | b'_'
                    | b'~'
                    | b'/'
                    | b':'
                    | b'@'
                    | b'!'
                    | b'$'
                    | b'&'
                    | b'\''
                    | b'('
                    | b')'
                    | b'*'
                    | b'+'
                    | b','
                    | b';'
                    | b'='
                    | b'?'
                    | b'#'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
        i += 1;
    }
    out
}

/// 取 URL 路径最后一段并解码为显示名。
fn decode_url_name(url: &str) -> String {
    let path = match url.find("://") {
        Some(i) => {
            let rest = &url[i + 3..];
            match rest.find('/') {
                Some(j) => &rest[j..],
                None => "",
            }
        }
        None => url,
    };
    let path = path.split(['?', '#']).next().unwrap_or(path);
    let seg = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
    percent_decode(seg)
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push(h * 16 + l);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn origin_of(url: &str) -> &str {
    if let Some(i) = url.find("://") {
        let rest = &url[i + 3..];
        match rest.find('/') {
            Some(j) => &url[..i + 3 + j],
            None => url,
        }
    } else {
        url
    }
}

fn resolve_url(base: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") {
        return href.to_string();
    }
    if href.starts_with('/') {
        return format!("{}{}", origin_of(base), href);
    }
    if base.ends_with('/') {
        format!("{base}{href}")
    } else {
        format!("{base}/{href}")
    }
}

fn norm_key(url: &str) -> String {
    url.trim_end_matches('/').to_string()
}

fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i + 1..]),
        _ => (name, ""),
    }
}

pub struct DavEntry {
    pub href: String,
    pub is_dir: bool,
    pub size: u64,
}

fn push_entity(buf: &mut String, name: &str) {
    match name {
        "amp" => buf.push('&'),
        "lt" => buf.push('<'),
        "gt" => buf.push('>'),
        "quot" => buf.push('"'),
        "apos" => buf.push('\''),
        other => {
            if let Some(rest) = other.strip_prefix("#x").or_else(|| other.strip_prefix("#X")) {
                if let Ok(v) = u32::from_str_radix(rest, 16)
                    && let Some(c) = char::from_u32(v)
                {
                    buf.push(c);
                }
            } else if let Some(rest) = other.strip_prefix('#') {
                if let Ok(v) = rest.parse::<u32>()
                    && let Some(c) = char::from_u32(v)
                {
                    buf.push(c);
                }
            } else {
                buf.push('&');
                buf.push_str(other);
                buf.push(';');
            }
        }
    }
}

fn parse_multistatus(xml: &str) -> Vec<DavEntry> {
    #[derive(Default)]
    struct Partial {
        href: Option<String>,
        is_dir: bool,
        size: u64,
    }

    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut out: Vec<DavEntry> = Vec::new();
    let mut cur: Option<Partial> = None;
    let mut capture: Option<&'static str> = None;
    let mut buf = String::new();

    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = e.local_name();
                match name.as_ref() {
                    b"response" => cur = Some(Partial::default()),
                    b"href" => {
                        capture = Some("href");
                        buf.clear();
                    }
                    b"getcontentlength" => {
                        capture = Some("size");
                        buf.clear();
                    }
                    b"collection" => {
                        if let Some(c) = cur.as_mut() {
                            c.is_dir = true;
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Empty(e)) => {
                let name = e.local_name();
                if name.as_ref() == b"collection"
                    && let Some(c) = cur.as_mut()
                {
                    c.is_dir = true;
                }
            }
            Ok(Event::Text(e)) => {
                if capture.is_some()
                    && let Ok(t) = e.decode()
                {
                    buf.push_str(&t);
                }
            }
            Ok(Event::CData(e)) => {
                if capture.is_some() {
                    buf.push_str(&String::from_utf8_lossy(&e));
                }
            }
            Ok(Event::GeneralRef(e)) => {
                if capture.is_some() {
                    let name = String::from_utf8_lossy(&e);
                    push_entity(&mut buf, &name);
                }
            }
            Ok(Event::End(e)) => {
                let name = e.local_name();
                match name.as_ref() {
                    b"href" => {
                        if let Some(c) = cur.as_mut() {
                            c.href = Some(buf.trim().to_string());
                        }
                        capture = None;
                    }
                    b"getcontentlength" => {
                        if let Some(c) = cur.as_mut() {
                            c.size = buf.trim().parse().unwrap_or(0);
                        }
                        capture = None;
                    }
                    b"response" => {
                        if let Some(c) = cur.take()
                            && let Some(href) = c.href
                            && !href.is_empty()
                        {
                            out.push(DavEntry {
                                href,
                                is_dir: c.is_dir,
                                size: c.size,
                            });
                        }
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            _ => {}
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 最小 HTTP/1.1 客户端（仅用于 PROPFIND）
// ureq 3.x 的协议层只放行标准 HTTP 方法，WebDAV 的 PROPFIND 会被拒绝，
// 因此这里直接用 TcpStream / native-tls 发一个 `Connection: close` 的请求。

struct ParsedUrl {
    tls: bool,
    host: String,
    port: u16,
    path: String,
}

fn parse_http_url(url: &str) -> Result<ParsedUrl, String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| "地址需以 http:// 或 https:// 开头".to_string())?;
    let tls = match scheme.to_ascii_lowercase().as_str() {
        "http" => false,
        "https" => true,
        _ => return Err("地址需以 http:// 或 https:// 开头".into()),
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    let authority = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    let (host_part, port) = if let Some(stripped) = authority.strip_prefix('[') {
        let end = stripped.find(']').ok_or_else(|| "地址格式错误".to_string())?;
        let host = stripped[..end].to_string();
        let after = &stripped[end + 1..];
        let port = match after.strip_prefix(':') {
            Some(p) => p.parse::<u16>().map_err(|_| "端口无效".to_string())?,
            None => {
                if tls {
                    443
                } else {
                    80
                }
            }
        };
        (host, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (
            h.to_string(),
            p.parse::<u16>().map_err(|_| "端口无效".to_string())?,
        )
    } else {
        (
            authority.to_string(),
            if tls { 443 } else { 80 },
        )
    };
    if host_part.is_empty() {
        return Err("地址缺少主机名".into());
    }
    Ok(ParsedUrl {
        tls,
        host: host_part,
        port,
        path,
    })
}

fn exchange<S: Read + Write>(
    mut stream: S,
    req: &[u8],
) -> Result<(u16, Vec<(String, String)>, Vec<u8>), String> {
    stream
        .write_all(req)
        .map_err(|e| format!("发送请求失败：{e}"))?;
    let _ = stream.flush();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    let n = reader
        .read_line(&mut line)
        .map_err(|e| format!("读取响应失败：{e}"))?;
    if n == 0 {
        return Err("服务器未返回数据".into());
    }
    let status: u16 = line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("无法解析响应状态：{}", line.trim()))?;
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let mut h = String::new();
        let n = reader
            .read_line(&mut h)
            .map_err(|e| format!("读取响应头失败：{e}"))?;
        if n == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
        if headers.len() > 256 {
            break;
        }
    }
    let get = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    const MAX_BODY: usize = 64 * 1024 * 1024;
    let mut body: Vec<u8> = Vec::new();
    let chunked = get("transfer-encoding")
        .map(|v| v.to_ascii_lowercase().contains("chunked"))
        .unwrap_or(false);
    if chunked {
        loop {
            let mut sz = String::new();
            let n = reader
                .read_line(&mut sz)
                .map_err(|e| format!("读取响应体失败：{e}"))?;
            if n == 0 {
                break;
            }
            let hex = sz.trim().split(';').next().unwrap_or("");
            let size =
                usize::from_str_radix(hex, 16).map_err(|_| "响应分块格式错误".to_string())?;
            if size == 0 {
                let mut tail = String::new();
                let _ = reader.read_line(&mut tail);
                break;
            }
            let start = body.len();
            body.resize(start + size, 0);
            reader
                .read_exact(&mut body[start..])
                .map_err(|e| format!("读取响应体失败：{e}"))?;
            let mut crlf = String::new();
            let _ = reader.read_line(&mut crlf);
            if body.len() > MAX_BODY {
                return Err("响应过大".into());
            }
        }
    } else if let Some(len) = get("content-length").and_then(|v| v.parse::<usize>().ok()) {
        let want = len.min(MAX_BODY);
        body.resize(want, 0);
        let mut got = 0;
        while got < want {
            match reader.read(&mut body[got..]) {
                Ok(0) => break,
                Ok(k) => got += k,
                Err(e) => return Err(format!("读取响应体失败：{e}")),
            }
        }
        body.truncate(got);
    } else {
        let mut buf = [0u8; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(k) => {
                    body.extend_from_slice(&buf[..k]);
                    if body.len() > MAX_BODY {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    }
    Ok((status, headers, body))
}

fn propfind_raw(
    url: &str,
    auth: Option<&str>,
    depth: &str,
    body: &str,
) -> Result<(u16, Vec<(String, String)>, Vec<u8>), String> {
    let full = encode_url(url);
    let u = parse_http_url(&full)?;
    let addr = (u.host.as_str(), u.port)
        .to_socket_addrs()
        .map_err(|e| format!("解析主机失败：{e}"))?
        .next()
        .ok_or_else(|| "解析主机失败".to_string())?;
    let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(8))
        .map_err(|e| format!("连接失败：{e}"))?;
    let _ = tcp.set_read_timeout(Some(Duration::from_secs(20)));
    let _ = tcp.set_write_timeout(Some(Duration::from_secs(10)));
    let host_disp = if u.host.contains(':') {
        format!("[{}]", u.host)
    } else {
        u.host.clone()
    };
    let default_port = if u.tls { 443 } else { 80 };
    let host_header = if u.port == default_port {
        host_disp
    } else {
        format!("{host_disp}:{}", u.port)
    };
    let mut head = format!(
        "PROPFIND {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: {}\r\nAccept: */*\r\nDepth: {}\r\nContent-Type: application/xml; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n",
        u.path,
        host_header,
        UA,
        depth,
        body.len()
    );
    if let Some(a) = auth {
        head.push_str(&format!("Authorization: {a}\r\n"));
    }
    head.push_str("\r\n");
    let payload = format!("{head}{body}");
    if u.tls {
        let connector = native_tls::TlsConnector::builder()
            .build()
            .map_err(|e| format!("TLS 初始化失败：{e}"))?;
        let stream = connector
            .connect(&u.host, tcp)
            .map_err(|e| format!("TLS 握手失败：{e}"))?;
        exchange(stream, payload.as_bytes())
    } else {
        exchange(tcp, payload.as_bytes())
    }
}

fn propfind(url: &str, auth: &Option<String>, depth: &str) -> Result<Vec<DavEntry>, String> {
    const BODY: &str = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/></d:prop></d:propfind>"#;
    let mut target = url.to_string();
    for _ in 0..4 {
        let (status, headers, body) = propfind_raw(&target, auth.as_deref(), depth, BODY)?;
        if matches!(status, 301 | 302 | 303 | 307 | 308)
            && let Some((_, loc)) = headers.iter().find(|(k, _)| k == "location")
        {
            target = resolve_url(&target, loc);
            continue;
        }
        if status == 401 || status == 403 {
            return Err(format!("HTTP {status}（用户名或密码错误，或无权访问）"));
        }
        if status >= 400 {
            return Err(format!("HTTP {status}"));
        }
        let text = String::from_utf8_lossy(&body);
        return Ok(parse_multistatus(&text));
    }
    Err("重定向次数过多".into())
}

/// 列出 WebDAV 库下的全部音频文件，按批发送 `ScanMsg::Batch`。返回曲目数量。
pub fn list_library(
    lib_idx: usize,
    cfg: &WebdavConfig,
    generation: u64,
    tx: &Sender<ScanMsg>,
) -> Result<usize, String> {
    let raw = cfg.url.trim();
    if raw.is_empty() {
        return Err("地址为空".into());
    }
    if !(raw.starts_with("http://") || raw.starts_with("https://")) {
        return Err("地址需以 http:// 或 https:// 开头".into());
    }
    let base = if raw.ends_with('/') {
        raw.to_string()
    } else {
        format!("{raw}/")
    };
    let auth = auth_header(&cfg.username, &cfg.password);
    let source_key = format!("webdav:{raw}");
    let base_key = norm_key(&base);

    let mut out: Vec<Track> = Vec::new();
    let mut batch: Vec<Track> = Vec::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    queue.push_back((base.clone(), 0));
    let mut seen: HashSet<String> = HashSet::new();
    let mut dirs_done = 0usize;

    while let Some((dir_url, depth)) = queue.pop_front() {
        if !seen.insert(norm_key(&dir_url)) {
            continue;
        }
        dirs_done += 1;
        if dirs_done > 400 {
            break;
        }
        let entries = propfind(&dir_url, &auth, "1")?;
        let dir_key = norm_key(&dir_url);
        let mut audio: Vec<(String, u64)> = Vec::new();
        let mut lrcs: HashMap<String, String> = HashMap::new();

        for e in entries {
            let url = resolve_url(&dir_url, &e.href);
            let key = norm_key(&url);
            if e.is_dir {
                if key != dir_key && depth < 8 {
                    let child = if url.ends_with('/') {
                        url
                    } else {
                        format!("{url}/")
                    };
                    queue.push_back((child, depth + 1));
                }
            } else {
                let decoded = decode_url_name(&url);
                let (stem, ext) = split_ext(&decoded);
                let ext_l = ext.to_ascii_lowercase();
                if ext_l == "lrc" {
                    lrcs.insert(stem.to_lowercase(), url.clone());
                } else if is_audio_ext(&ext_l) {
                    audio.push((url, e.size));
                }
            }
        }

        let is_base = dir_key == base_key;
        let dir_name = if is_base {
            String::new()
        } else {
            decode_url_name(&dir_url)
        };

        for (url, size) in audio {
            let decoded = decode_url_name(&url);
            let (stem, ext) = split_ext(&decoded);
            let ext_l = ext.to_ascii_lowercase();
            let (artist, title) = split_name(stem, &dir_name);
            let tid = track_id(&source_key, &url);
            let lyrics = match lrcs.get(&stem.to_lowercase()) {
                Some(lrc_url) => LyricsSource::Remote {
                    url: lrc_url.clone(),
                    auth: auth.clone(),
                },
                None => {
                    // 在线搜索后缓存到 data/lyrics/<id>.lrc 的歌词
                    let cached = crate::config::lyrics_cache_dir().join(format!("{:016x}.lrc", tid));
                    match std::fs::read(&cached)
                        .ok()
                        .map(|b| crate::library::decode_text(&b))
                        .filter(|s| !s.trim().is_empty())
                    {
                        Some(text) => LyricsSource::Text(text),
                        None => LyricsSource::None,
                    }
                }
            };
            let track = Track {
                id: tid,
                source: SourceRef::WebDav(lib_idx),
                source_key: source_key.clone(),
                path: url,
                file_name: format!("{stem}.{ext}"),
                dir_name: dir_name.clone(),
                title,
                artist,
                album: String::new(),
                duration: 0.0,
                format: format_label(&ext_l),
                quality: String::new(),
                lyrics,
                has_cover: false,
                size,
            };
            batch.push(track.clone());
            out.push(track);
            if batch.len() >= 32 {
                let _ = tx.send(ScanMsg::Batch {
                    generation,
                    tracks: std::mem::take(&mut batch),
                });
            }
        }
    }
    if !batch.is_empty() {
        let _ = tx.send(ScanMsg::Batch {
            generation,
            tracks: batch,
        });
    }
    Ok(out.len())
}

/// 把远程音频文件流式下载到本地文件（先写 `.part` 临时文件，完成后再改名）。
/// `on_progress(已下载字节, 总字节)`。供远程曲目本地缓存后交给 Media Foundation 播放（HTTP 流上的 FLAC seek 不可用）。
pub fn download_to_file(
    url: &str,
    auth: Option<&str>,
    dest: &Path,
    mut on_progress: impl FnMut(u64, Option<u64>),
) -> Result<(), String> {
    let agent = stream_agent();
    let uri = encode_url(url);
    let mut builder = ureq::http::Request::builder().method("GET").uri(uri.as_str());
    if let Some(a) = auth {
        builder = builder.header("Authorization", a);
    }
    let req = builder.body(()).map_err(|e| format!("请求构造失败：{e}"))?;
    let res = agent.run(req).map_err(|e| format!("连接失败：{e}"))?;
    let status = res.status();
    if !status.is_success() {
        return Err(format!("服务器返回 {}", status.as_u16()));
    }
    let total = res
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("创建缓存目录失败：{e}"))?;
    }
    let part = dest.with_extension("part");
    let write_result = (|| -> Result<(), String> {
        let mut file =
            std::fs::File::create(&part).map_err(|e| format!("创建缓存文件失败：{e}"))?;
        let mut reader = res.into_body().into_reader();
        let mut buf = vec![0u8; 64 * 1024];
        let mut got: u64 = 0;
        loop {
            let n = reader
                .read(&mut buf)
                .map_err(|e| format!("读取数据失败：{e}"))?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])
                .map_err(|e| format!("写入缓存文件失败：{e}"))?;
            got += n as u64;
            on_progress(got, total);
        }
        file.flush().map_err(|e| format!("写入缓存文件失败：{e}"))?;
        Ok(())
    })();
    match write_result {
        Ok(()) => {
            if let Some(t) = total
                && std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0) != t
            {
                let _ = std::fs::remove_file(&part);
                return Err("下载数据不完整".to_string());
            }
            std::fs::rename(&part, dest).map_err(|e| format!("保存缓存文件失败：{e}"))?;
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

/// 拉取远程文本（WebDAV 歌词等）。
pub fn fetch_text(url: &str, auth: Option<&str>) -> Option<String> {
    let agent = api_agent();
    let uri = encode_url(url);
    let mut builder = ureq::http::Request::builder().method("GET").uri(uri.as_str());
    if let Some(a) = auth {
        builder = builder.header("Authorization", a);
    }
    let req = builder.body(()).ok()?;
    let mut res = agent.run(req).ok()?;
    if !res.status().is_success() {
        return None;
    }
    let bytes = res.body_mut().read_to_vec().ok()?;
    Some(crate::library::decode_text(&bytes))
}

// ---------------------------------------------------------------------------
// 本地回环流代理

struct Route {
    url: String,
    auth: Option<String>,
}

struct ProxyInner {
    routes: Mutex<HashMap<u64, Route>>,
    next: AtomicU64,
}

/// 本地回环代理：把 `http://127.0.0.1:<port>/s/<id>` 的 GET/HEAD/Range 请求转发到上游，
/// 并补上 Authorization 头，供不支持自定义请求头的 Media Foundation 播放 WebDAV 文件。
pub struct StreamProxy {
    port: u16,
    inner: Arc<ProxyInner>,
}

impl StreamProxy {
    pub fn start() -> Result<Self, String> {
        let listener =
            TcpListener::bind("127.0.0.1:0").map_err(|e| format!("本地代理端口绑定失败：{e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| e.to_string())?
            .port();
        let inner = Arc::new(ProxyInner {
            routes: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
        });
        let inner2 = inner.clone();
        std::thread::spawn(move || {
            for conn in listener.incoming() {
                let Ok(stream) = conn else { continue };
                let inner = inner2.clone();
                std::thread::spawn(move || {
                    let _ = handle_proxy_conn(stream, &inner);
                });
            }
        });
        Ok(Self { port, inner })
    }

    /// 注册一个上游地址，返回可交给播放器的本地代理 URL。
    pub fn register(&self, url: &str, auth: Option<String>) -> String {
        let id = self.inner.next.fetch_add(1, Ordering::Relaxed);
        self.inner
            .routes
            .lock()
            .unwrap()
            .insert(id, Route { url: url.to_string(), auth });
        format!("http://127.0.0.1:{}/s/{id}", self.port)
    }
}

fn handle_proxy_conn(mut stream: TcpStream, inner: &ProxyInner) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));
    let mut head: Vec<u8> = Vec::with_capacity(1024);
    let mut buf = [0u8; 2048];
    loop {
        let n = stream.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        head.extend_from_slice(&buf[..n]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") || head.len() > 32 * 1024 {
            break;
        }
    }
    let text = String::from_utf8_lossy(&head);
    let mut lines = text.split("\r\n");
    let Some(first) = lines.next() else {
        return Ok(());
    };
    let mut parts = first.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("");
    if method != "GET" && method != "HEAD" {
        return write_simple(&mut stream, 405, "Method Not Allowed", "只支持 GET/HEAD");
    }
    let mut range: Option<String> = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("range") {
                range = Some(v.trim().to_string());
            }
        }
    }
    let Some(id) = target
        .strip_prefix("/s/")
        .and_then(|s| s.split(['?', '#']).next())
        .and_then(|s| s.parse::<u64>().ok())
    else {
        return write_simple(&mut stream, 404, "Not Found", "未找到资源");
    };
    let route = {
        let routes = inner.routes.lock().unwrap();
        routes.get(&id).map(|r| Route { url: r.url.clone(), auth: r.auth.clone() })
    };
    let Some(route) = route else {
        return write_simple(&mut stream, 404, "Not Found", "未找到资源");
    };

    let agent = stream_agent();
    let uri = encode_url(&route.url);
    let mut builder = if method == "HEAD" {
        ureq::http::Request::builder().method("HEAD").uri(uri.as_str())
    } else {
        ureq::http::Request::builder().method("GET").uri(uri.as_str())
    };
    if let Some(a) = &route.auth {
        builder = builder.header("Authorization", a.as_str());
    }
    if let Some(r) = &range {
        builder = builder.header("Range", r.as_str());
    }
    let req = match builder.body(()) {
        Ok(r) => r,
        Err(e) => return write_simple(&mut stream, 502, "Bad Gateway", &format!("上游请求失败：{e}")),
    };
    let log = std::env::var_os("DMUSIC_PROXY_LOG").is_some();
    let res = match agent.run(req) {
        Ok(r) => r,
        Err(e) => {
            if log { eprintln!("[proxy] {method} {id} range={range:?} -> upstream error {e}"); }
            return write_simple(&mut stream, 502, "Bad Gateway", &format!("上游连接失败：{e}"));
        }
    };
    let status = res.status();
    if log {
        eprintln!("[proxy] {method} {id} range={range:?} -> upstream {} len={:?} cr={:?}", status.as_u16(), res.headers().get("content-length"), res.headers().get("content-range"));
    }
    let mut headers_out: Vec<(String, String)> = Vec::new();
    for name in [
        "content-type",
        "content-length",
        "content-range",
        "accept-ranges",
        "last-modified",
        "etag",
    ] {
        if let Some(v) = res.headers().get(name) {
            if let Ok(v) = v.to_str() {
                headers_out.push((name.to_string(), v.to_string()));
            }
        }
    }
    let reason = status.canonical_reason().unwrap_or("");
    let mut resp_head = format!("HTTP/1.1 {} {reason}\r\n", status.as_u16());
    for (k, v) in &headers_out {
        resp_head.push_str(&format!("{k}: {v}\r\n"));
    }
    resp_head.push_str("Connection: close\r\n\r\n");
    stream.write_all(resp_head.as_bytes())?;
    if method == "HEAD" {
        let _ = stream.flush();
        return Ok(());
    }
    let mut reader = res.into_body().into_reader();
    let mut copy_buf = [0u8; 64 * 1024];
    loop {
        match reader.read(&mut copy_buf) {
            Ok(0) => break,
            Ok(n) => stream.write_all(&copy_buf[..n])?,
            Err(_) => break,
        }
    }
    let _ = stream.flush();
    Ok(())
}

fn write_simple(stream: &mut TcpStream, code: u16, reason: &str, body: &str) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body.as_bytes())?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dav_multistatus() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:">
  <d:response>
    <d:href>/dav/%E5%91%A8%E6%9D%B0%E4%BC%A6/</d:href>
    <d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/%E5%91%A8%E6%9D%B0%E4%BC%A6/%E4%B8%83%E9%87%8C%E9%A6%99.flac</d:href>
    <d:propstat><d:prop><d:resourcetype/><d:getcontentlength>32123456</d:getcontentlength></d:prop></d:propstat>
  </d:response>
  <d:response>
    <d:href>/dav/A%20B&amp;C.mp3</d:href>
    <d:propstat><d:prop><d:getcontentlength>1234</d:getcontentlength></d:prop></d:propstat>
  </d:response>
</d:multistatus>"#;
        let entries = parse_multistatus(xml);
        assert_eq!(entries.len(), 3);
        assert!(entries[0].is_dir);
        assert_eq!(decode_url_name(&entries[1].href), "七里香.flac");
        assert_eq!(entries[1].size, 32123456);
        assert!(!entries[1].is_dir);
        assert_eq!(entries[2].href, "/dav/A%20B&C.mp3");
        assert_eq!(decode_url_name(&entries[2].href), "A B&C.mp3");
    }

    #[test]
    fn url_helpers() {
        assert_eq!(resolve_url("http://h:5244/dav/", "/dav/a%20b.mp3"), "http://h:5244/dav/a%20b.mp3");
        assert_eq!(resolve_url("http://h:5244/dav/", "c.mp3"), "http://h:5244/dav/c.mp3");
        assert_eq!(encode_url("http://h:5244/dav/周杰伦/a b.mp3"), "http://h:5244/dav/%E5%91%A8%E6%9D%B0%E4%BC%A6/a%20b.mp3");
        assert_eq!(encode_url("http://h/dav/a%20b.mp3"), "http://h/dav/a%20b.mp3");
    }
}
