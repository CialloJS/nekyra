//! 媒体落盘。
//!
//! 客户端发图片、语音、视频、文件时只认本地绝对路径（`picPath` / `filePath`），
//! 而 OneBot 上游给的可能是 `http(s)://` 直链、`base64://`，或者已经是本机路径。
//! 这一层把三种来源统一成「一个存在的本地文件」，顺带算出 md5 与大小——
//! 客户端上传时要拿它们跟服务端对账。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Once;

use nekyra_core::{Error, Result};

/// 媒体种类：决定下载后给什么扩展名，也决定大小上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Image,
    Voice,
    Video,
    File,
}

impl Kind {
    /// 拿不到原始文件名时用的兜底扩展名。
    fn default_ext(self) -> &'static str {
        match self {
            Kind::Image => "png",
            Kind::Voice => "silk",
            Kind::Video => "mp4",
            Kind::File => "bin",
        }
    }

    /// 单文件上限：图片可以给大一点，其余按 100MB 卡住，别把内存吃穿。
    fn limit(self) -> u64 {
        match self {
            Kind::Image => 32 * 1024 * 1024,
            _ => 100 * 1024 * 1024,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Kind::Image => "图片",
            Kind::Voice => "语音",
            Kind::Video => "视频",
            Kind::File => "文件",
        }
    }
}

/// 媒体来源 → 本地绝对路径。
///
/// `hint_name` 是上游给的文件名（OneBot 的 `file` 字段），只用来定扩展名。
pub fn materialize(source: &str, kind: Kind, hint_name: Option<&str>) -> Result<PathBuf> {
    let source = source.trim();
    if source.is_empty() {
        return Err(Error::Protocol(format!(
            "{}段缺少 file 或 url",
            kind.name()
        )));
    }

    if let Some(body) = source.strip_prefix("base64://") {
        let bytes = decode_base64(body)
            .map_err(|why| Error::Protocol(format!("{}的 base64 解不开: {why}", kind.name())))?;
        return write_temp(&bytes, kind, hint_name, source);
    }

    if let Some(path) = strip_file_scheme(source) {
        return existing(path, kind);
    }

    if source.starts_with("http://") || source.starts_with("https://") {
        let bytes = download(source, kind)?;
        return write_temp(&bytes, kind, hint_name, source);
    }

    // 剩下的当本地路径
    existing(source.to_string(), kind)
}

/// 本地文件是否存在、是否绝对路径。
fn existing(path: String, kind: Kind) -> Result<PathBuf> {
    let path = PathBuf::from(path);
    if !path.is_file() {
        return Err(Error::Protocol(format!(
            "{}文件不存在: {}",
            kind.name(),
            path.display()
        )));
    }
    if !path.is_absolute() {
        return Err(Error::Protocol(format!(
            "{}路径必须是绝对路径: {}",
            kind.name(),
            path.display()
        )));
    }
    Ok(path)
}

/// `file:///C:/a.png` → `C:/a.png`。不是这个协议就返回 None。
fn strip_file_scheme(source: &str) -> Option<String> {
    let rest = source.strip_prefix("file://")?;
    // Windows 上是 file:///C:/…，去掉多余的那条斜杠
    let trimmed = rest
        .strip_prefix('/')
        .filter(|tail| tail.as_bytes().get(1) == Some(&b':'))
        .unwrap_or(rest);
    Some(percent_decode(trimmed))
}

/// 下载远程媒体。ureq 是同步的，放到阻塞线程池里跑，别堵住运行时。
fn download(url: &str, kind: Kind) -> Result<Vec<u8>> {
    install_crypto();

    let result = std::thread::spawn({
        let url = url.to_string();
        move || -> Result<Vec<u8>> {
            let mut response = ureq::get(&url)
                .call()
                .map_err(|why| Error::Protocol(format!("下载失败 {url}: {why}")))?;
            let status = response.status();
            if !status.is_success() {
                return Err(Error::Protocol(format!("下载失败 {url}: HTTP {status}")));
            }
            let bytes = response
                .body_mut()
                .read_to_vec()
                .map_err(|why| Error::Protocol(format!("读取下载内容失败 {url}: {why}")))?;
            Ok(bytes)
        }
    })
    .join()
    .map_err(|_| Error::Protocol("下载线程崩溃".to_string()))?;

    let bytes = result?;
    if bytes.len() as u64 > kind.limit() {
        return Err(Error::Protocol(format!(
            "{}太大: {} 字节，超过上限 {} 字节",
            kind.name(),
            bytes.len(),
            kind.limit()
        )));
    }
    Ok(bytes)
}

/// rustls 0.23 要求先装一个加密后端，装一次就够。
///
/// ring 后端没有后量子算法，官方标了 deprecated；这里只做普通 HTTPS 下载，
/// 没有后量子需求，继续用它（换成 aws-lc 会拖进 cmake，交叉编译更麻烦）。
#[allow(deprecated)]
pub(crate) fn install_crypto() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// 写进临时目录。文件名取内容的 md5，同样的内容不会重复落盘。
fn write_temp(bytes: &[u8], kind: Kind, hint_name: Option<&str>, source: &str) -> Result<PathBuf> {
    let dir = std::env::temp_dir().join("nekyra-media");
    std::fs::create_dir_all(&dir)
        .map_err(|why| Error::Protocol(format!("建临时目录失败 {}: {why}", dir.display())))?;

    let ext = extension(hint_name)
        .or_else(|| extension(source_path(source)))
        .unwrap_or_else(|| kind.default_ext().to_string());
    let digest = md5_hex(bytes);
    let path = dir.join(format!("{}.{}", &digest[..16], ext));

    // 同名同内容已经在了就直接用
    if path.is_file() {
        return Ok(path);
    }

    let mut file = std::fs::File::create(&path)
        .map_err(|why| Error::Protocol(format!("写临时文件失败 {}: {why}", path.display())))?;
    file.write_all(bytes)
        .map_err(|why| Error::Protocol(format!("写临时文件失败 {}: {why}", path.display())))?;
    Ok(path)
}

/// URL 里去掉查询串，只留路径部分。
fn source_path(source: &str) -> Option<&str> {
    if source.starts_with("http") || source.starts_with("file") {
        Some(source.split(['?', '#']).next().unwrap_or(source))
    } else {
        Some(source)
    }
}

/// 从文件名或路径里取扩展名。
fn extension(name: Option<&str>) -> Option<String> {
    let name = name?.rsplit(['/', '\\']).next().unwrap_or_default();
    let (_, ext) = name.rsplit_once('.')?;
    if ext.is_empty() || ext.len() > 8 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    Some(ext.to_ascii_lowercase())
}

/// 文件大小，客户端上传要对账。
pub fn size_of(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

/// 内容的 md5（小写十六进制），客户端用它标识一份媒体。
pub fn md5_hex(bytes: &[u8]) -> String {
    format!("{:x}", md5::compute(bytes))
}

/// 按路径算 md5。读不出来时给空串，让客户端自己算。
pub fn md5_of(path: &Path) -> String {
    match std::fs::read(path) {
        Ok(bytes) => md5_hex(&bytes),
        Err(_) => String::new(),
    }
}

/// 最小 base64 解码：只认标准字母表，忽略换行与空白。
fn decode_base64(input: &str) -> std::result::Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4 + 3);
    let mut buffer: u32 = 0;
    let mut bits = 0;

    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b'\r' | b'\n' | b' ' | b'\t' => continue,
            other => return Err(format!("非法字符 {:?}", other as char)),
        };
        buffer = (buffer << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    Ok(out)
}

/// `%E4%BD%A0` → `你`。只处理路径里常见的转义。
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(value) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes() {
        assert_eq!(decode_base64("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(decode_base64("aGVs\nbG8=").unwrap(), b"hello");
    }

    #[test]
    fn file_scheme_strips() {
        assert_eq!(
            strip_file_scheme("file:///C:/a/b.png").as_deref(),
            Some("C:/a/b.png")
        );
        assert_eq!(
            strip_file_scheme("file:///home/a.png").as_deref(),
            Some("/home/a.png")
        );
        assert_eq!(strip_file_scheme("https://a/b.png"), None);
    }

    #[test]
    fn extension_guesses() {
        assert_eq!(extension(Some("a.PNG")).as_deref(), Some("png"));
        assert_eq!(extension(Some("https://x/y.gif?z=1")), None);
        assert_eq!(extension(Some("noext")), None);
    }

    #[test]
    fn md5_matches_known_value() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
    }
}
