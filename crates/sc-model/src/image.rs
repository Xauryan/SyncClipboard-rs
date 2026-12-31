use crate::Mime;

pub const IMAGE_LIMIT: usize = 64 * 1024 * 1024;
pub const JPEG_HEADER_LIMIT: usize = 512 * 1024;

/// Camera EXIF and ICC segments can precede SOF. Skip payloads by their
/// declared lengths, with independent byte and segment bounds.
fn jpeg_size(data: &[u8]) -> Option<(u32, u32)> {
    let mut rest = data.strip_prefix(&[0xff, 0xd8])?;
    for _ in 0..128 {
        rest = rest.strip_prefix(&[0xff])?;
        while rest.first() == Some(&0xff) {
            rest = &rest[1..];
        }
        let &[marker, a, b, ..] = rest else {
            return None;
        };
        let len = u16::from_be_bytes([a, b]) as usize;
        if len < 2 || matches!(marker, 0 | 0xd8..=0xda) {
            return None;
        }
        let segment = rest.get(1..=len)?;
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let &[_, _, _, h1, h2, w1, w2, ..] = segment else {
                return None;
            };
            return (len >= 8).then_some((
                u16::from_be_bytes([w1, w2]) as u32,
                u16::from_be_bytes([h1, h2]) as u32,
            ));
        }
        rest = &rest[len + 1..];
    }
    None
}

/// Bounded signature and dimension check only. No pixel allocation or decoding.
pub fn image_size(mime: Mime, data: &[u8]) -> Option<(u32, u32)> {
    let limit = if mime == Mime::Jpeg {
        JPEG_HEADER_LIMIT
    } else {
        32
    };
    let data = &data[..data.len().min(limit)];
    let le = |p: usize| u16::from_le_bytes([data[p], data[p + 1]]) as u32;
    let (w, h) = match mime {
        Mime::Png if data.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR") && data.len() >= 29 => (
            u32::from_be_bytes(data[16..20].try_into().ok()?),
            u32::from_be_bytes(data[20..24].try_into().ok()?),
        ),
        Mime::Gif if data.len() >= 10 && matches!(&data[..6], b"GIF87a" | b"GIF89a") => {
            (le(6), le(8))
        }
        Mime::Jpeg => jpeg_size(data)?,
        Mime::Webp if data.starts_with(b"RIFF") && data.get(8..12)? == b"WEBP" => {
            match data.get(12..16)? {
                b"VP8X" if data.len() >= 30 => {
                    let dim = |p: usize| 1 + le(p) + (u32::from(data[p + 2]) << 16);
                    (dim(24), dim(27))
                }
                b"VP8L" if data.len() >= 25 && data[20] == 0x2f => (
                    1 + (le(21) & 0x3fff),
                    1 + ((le(22) >> 6) | ((data[24] as u32 & 15) << 10)),
                ),
                b"VP8 " if data.len() >= 30 && data[23..26] == [0x9d, 1, 0x2a] => {
                    (le(26) & 0x3fff, le(28) & 0x3fff)
                }
                _ => return None,
            }
        }
        _ => return None,
    };
    (w > 0 && h > 0 && w <= 65535 && h <= 65535 && w.checked_mul(h)? <= 64 * 1024 * 1024)
        .then_some((w, h))
}
