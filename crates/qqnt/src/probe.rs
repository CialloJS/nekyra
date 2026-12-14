//! 媒体尺寸探测：只读文件头，不解码，不引第三方库。
//!
//! 发图不带宽高时客户端把图按 0×0 排版，缩略图糊成一团。这里从字节里
//! 把尺寸抠出来塞进 picElement，客户端就能正常显示。支持的格式：
//! PNG / GIF / JPEG / WebP / BMP / MP4。认不出就返回 None，照旧发 0，
//! 不挡发送。

use std::path::Path;

/// 图片尺寸（像素）。
pub fn image(path: &Path) -> Option<(u32, u32)> {
    let bytes = std::fs::read(path).ok()?;
    image_bytes(&bytes)
}

/// 视频尺寸（像素）与时长（秒），只有 MP4 能读。
pub fn video(path: &Path) -> (Option<(u32, u32)>, Option<u32>) {
    mp4(path).unwrap_or((None, None))
}

fn image_bytes(bytes: &[u8]) -> Option<(u32, u32)> {
    match bytes.first()? {
        // PNG：8 字节签名 + IHDR（宽高在 16..24，大端）
        0x89 if bytes.starts_with(&[0x89, b'P', b'N', b'G']) => {
            if bytes.len() < 24 {
                return None;
            }
            Some((be32(&bytes[16..20]), be32(&bytes[20..24])))
        }
        // GIF：'GIF8' + 6 字节版本，宽高在 6..10，小端
        b'G' if bytes.starts_with(b"GIF8") && bytes.len() >= 10 => Some((
            u32::from(le16(&bytes[6..8])),
            u32::from(le16(&bytes[8..10])),
        )),
        // BMP：'BM' + 文件头，宽高在 18..26（有符号，负高度是翻转图）
        b'B' if bytes.starts_with(b"BM") && bytes.len() >= 26 => {
            let width = be32(&bytes[18..22]) as i32;
            let height = be32(&bytes[22..26]) as i32;
            Some((width.max(0) as u32, height.unsigned_abs()))
        }
        // JPEG：FF D8 开头，扫段找 SOF0~SOF15（DHT/DAC 除外），段里带高宽
        0xFF if bytes.starts_with(&[0xFF, 0xD8]) => jpeg(bytes),
        // WebP：'RIFF....WEBP'，按具体块 VP8/VP8L/VP8X 分三种
        b'R' if bytes.len() >= 16 && &bytes[8..12] == b"WEBP" => webp(bytes),
        _ => None,
    }
}

fn jpeg(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    while i + 4 <= bytes.len() {
        // 每段以 FF 开头，连续填充字节逐个跳过
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = *bytes.get(i + 1)?;
        match marker {
            0xFF => i += 1,
            // SOF0..SOF15：DHT(0xC4)、JPG(0xC8)、DAC(0xCC) 不是帧头
            0xC0..=0xCF if marker != 0xC4 && marker != 0xC8 && marker != 0xCC => {
                // 段头之后：长度(2) 精度(1) 高(2) 宽(2)
                if i + 9 > bytes.len() {
                    return None;
                }
                let height = be16(&bytes[i + 5..i + 7]);
                let width = be16(&bytes[i + 7..i + 9]);
                return Some((u32::from(width), u32::from(height)));
            }
            // 独立段（无长度字段）：TEM / RSTn
            0x01 | 0xD0..=0xD7 => i += 2,
            // 普通段：跳过整段（长度含自身两字节）
            _ => {
                let length = usize::from(be16(bytes.get(i + 2..i + 4)?));
                if length < 2 {
                    return None;
                }
                i += 2 + length;
            }
        }
    }
    None
}

fn webp(bytes: &[u8]) -> Option<(u32, u32)> {
    match &bytes[12..16] {
        // VP8（有损）：帧描述符以 0x9D 0x01 0x2A 起头，宽高各 14 位小端
        b"VP8 " if bytes.len() >= 30 && bytes[23..26] == [0x9D, 0x01, 0x2A] => Some((
            u32::from(le16(&bytes[26..28])) & 0x3FFF,
            u32::from(le16(&bytes[28..30])) & 0x3FFF,
        )),
        // VP8L（无损）：签名字节 0x2F 之后 14 位宽、14 位高，各减一
        b"VP8L" if bytes.len() >= 25 && bytes[20] == 0x2F => {
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        // VP8X（扩展）：画布宽高各 24 位减一
        b"VP8X" if bytes.len() >= 30 => {
            let read24 = |i: usize| {
                u32::from(bytes[i]) | u32::from(bytes[i + 1]) << 8 | u32::from(bytes[i + 2]) << 16
            };
            Some((read24(24) + 1, read24(27) + 1))
        }
        _ => None,
    }
}

/// 视频探测结果：宽高与时长（秒），读不出的项是 `None`。
type VideoMeta = (Option<(u32, u32)>, Option<u32>);

/// MP4：走盒子树找第一个 tkhd 拿宽高（16.16 定点数），第一个 mdhd 拿时长换算成秒。
fn mp4(path: &Path) -> Option<VideoMeta> {
    let mut file = std::fs::File::open(path).ok()?;
    let end = std::fs::metadata(path).ok()?.len();
    let mut found = Found::default();
    walk_boxes(&mut file, 0, end, &mut found);
    Some((found.size, found.seconds))
}

/// 盒子树里捞到的结果。
#[derive(Default)]
struct Found {
    size: Option<(u32, u32)>,
    seconds: Option<u32>,
}

/// 深度优先遍历盒子树：容器往下钻，tkhd/mdhd 直接读。
///
/// 标准层级就五层（moov→trak→mdia→minf→stbl），为保险限了深度。
fn walk_boxes(file: &mut std::fs::File, start: u64, end: u64, found: &mut Found) {
    walk_inner(file, start, end, found, 8);
}

fn walk_inner(file: &mut std::fs::File, start: u64, end: u64, found: &mut Found, depth: u32) {
    if depth == 0 {
        return;
    }
    const CONTAINERS: [&[u8; 4]; 6] = [b"moov", b"trak", b"mdia", b"minf", b"stbl", b"edts"];
    let mut head = [0u8; 8];
    let mut cursor = start;
    while cursor + 8 <= end {
        if !read_at(file, cursor, &mut head) {
            return;
        }
        let mut size = u64::from(be32(&head[0..4]));
        let kind: [u8; 4] = head[4..8].try_into().unwrap();
        let mut body = cursor + 8;
        if size == 1 {
            // largesize：真实长度跟在后面
            let mut large = [0u8; 8];
            if !read_at(file, body, &mut large) {
                return;
            }
            size = u64::from_be_bytes(large);
            body += 8;
        } else if size == 0 {
            // 开到文件尾
            size = end - cursor;
        }
        if size < 8 || body + (size - 8) > end {
            return;
        }
        let body_len = size - 8;

        if CONTAINERS.contains(&&kind) {
            walk_inner(file, body, body + body_len, found, depth - 1);
        } else if &kind == b"tkhd" && found.size.is_none() {
            // 宽高是末尾的两个 16.16 定点数：v0 偏移 76，v1（64 位时间戳）偏移 88
            let mut version = [0u8; 1];
            let offset = if read_at(file, body, &mut version) && version[0] == 1 {
                88
            } else {
                76
            };
            found.size = read_tail_pair(file, body, body_len, offset)
                .map(|(width, height)| (width >> 16, height >> 16));
        } else if &kind == b"mdhd" && found.seconds.is_none() {
            // v0：4 字节版本/标志 + 8 字节时间戳之后是 timescale(4) + duration(4)；
            // v1：时间戳各 8 字节，timescale 挪到 20，duration 是 8 字节
            let mut version = [0u8; 1];
            let v1 = read_at(file, body, &mut version) && version[0] == 1;
            let (timescale_at, duration_at, duration_len) =
                if v1 { (20, 24, 8) } else { (12, 16, 4) };
            let mut timescale = [0u8; 4];
            let mut duration = [0u8; 8];
            if read_at(file, body + timescale_at, &mut timescale)
                && read_at(file, body + duration_at, &mut duration[..duration_len])
            {
                let timescale = u64::from(be32(&timescale));
                let duration = if v1 {
                    u64::from_be_bytes(duration)
                } else {
                    u64::from(be32(&duration[..4]))
                };
                if let Some(seconds) = duration.checked_div(timescale) {
                    found.seconds = Some(seconds.max(1).min(u64::from(u32::MAX)) as u32);
                }
            }
        }
        cursor = body + body_len;
    }
}

/// 从盒子体偏移处读 8 字节，拆成两个大端 u32。
fn read_tail_pair(
    file: &mut std::fs::File,
    body: u64,
    body_len: u64,
    offset: u64,
) -> Option<(u32, u32)> {
    if body_len < offset + 8 {
        return None;
    }
    let mut tail = [0u8; 8];
    if !read_at(file, body + offset, &mut tail) {
        return None;
    }
    Some((be32(&tail[0..4]), be32(&tail[4..8])))
}

fn read_at(file: &mut std::fs::File, offset: u64, buffer: &mut [u8]) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    file.seek(SeekFrom::Start(offset)).is_ok() && file.read_exact(buffer).is_ok()
}

/// 大端 u16 / u32 读取。
fn be16(bytes: &[u8]) -> u16 {
    u16::from_be_bytes(bytes.try_into().unwrap())
}

fn be32(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes.try_into().unwrap())
}

fn le16(bytes: &[u8]) -> u16 {
    u16::from_le_bytes(bytes.try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png尺寸() {
        // 8 字节签名 + 长度 + 'IHDR' + 4+4 宽高
        let png = [
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0,
            0, 1, 0, 0, 0, 0, 80,
        ];
        assert_eq!(image_bytes(&png), Some((256, 80)));
    }

    #[test]
    fn gif尺寸() {
        let gif = b"GIF89a\x20\x01\xF0\x00";
        assert_eq!(image_bytes(gif), Some((0x0120, 0x00F0)));
    }

    #[test]
    fn jpeg尺寸() {
        // SOF0：FF C0 长度11 精度8 高2 宽2
        let jpeg = [
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0xF0, 0x01, 0x20, 0x03, 0x01,
        ];
        assert_eq!(image_bytes(&jpeg), Some((0x0120, 0x00F0)));
    }

    #[test]
    fn vp8l尺寸() {
        // RIFF + WEBP + VP8L + 长度 + 签名 0x2F + 14位宽 + 14位高
        let webp = [
            b'R', b'I', b'F', b'F', 0, 0, 0, 0, b'W', b'E', b'B', b'P', b'V', b'P', b'8', b'L', 0,
            0, 0, 0, 0x2F, 0x1F, 0x00, 0x00, 0x00,
        ];
        let bits = u32::from_le_bytes([0x1F, 0x00, 0x00, 0x00]);
        let want = ((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1);
        assert_eq!(image_bytes(&webp), Some(want));
    }

    #[test]
    fn 不认识的格式给不出尺寸() {
        assert_eq!(image_bytes(b"hello"), None);
        assert_eq!(image_bytes(&[]), None);
    }

    #[test]
    fn mp4尺寸与时长() {
        // 一个最小盒子树：moov → trak → (tkhd + mdia → mdhd)
        fn box_of(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
            let mut out = Vec::with_capacity(8 + body.len());
            out.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
            out.extend_from_slice(kind);
            out.extend_from_slice(body);
            out
        }
        // tkhd v0：84 字节体，末尾 8 字节是 16.16 定点的宽高
        let mut tkhd = vec![0u8; 84];
        tkhd[76..80].copy_from_slice(&(1920u32 << 16).to_be_bytes());
        tkhd[80..84].copy_from_slice(&(1080u32 << 16).to_be_bytes());
        // mdhd v0：版本/标志(4) + 时间戳(8) + timescale(4) + duration(4) + 语言等(4)
        let mut mdhd = vec![0u8; 24];
        mdhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
        mdhd[16..20].copy_from_slice(&5000u32.to_be_bytes());
        let mut trak = box_of(b"tkhd", &tkhd);
        trak.extend(box_of(b"mdia", &box_of(b"mdhd", &mdhd)));
        let moov = box_of(b"moov", &box_of(b"trak", &trak));

        let path = std::env::temp_dir().join("nekyra_probe_test.mp4");
        std::fs::write(&path, &moov).unwrap();
        let (size, seconds) = video(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(size, Some((1920, 1080)));
        assert_eq!(seconds, Some(5));
    }
}
