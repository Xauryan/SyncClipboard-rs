//! A payload is either raw bytes or a single sized zstd frame.
use crate::{Error, Result};
use sc_model::ObjectVisibility;
use std::{borrow::Cow, io::Read};
use zstd::zstd_safe::{find_frame_compressed_size, get_frame_content_size};

pub const MAX_RATIO: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Encoding {
    Raw,
    Zstd,
}

pub fn pack(
    bytes: &[u8],
    visibility: ObjectVisibility,
    compressed_media: bool,
) -> Result<(Encoding, Cow<'_, [u8]>)> {
    if visibility == ObjectVisibility::Plain && !compressed_media && bytes.len() >= 8192 {
        let packed = zstd::bulk::compress(bytes, 1)?;
        // Highly repetitive input may exceed our own receiver's expansion budget.
        if packed.len() <= bytes.len() - 64 && bytes.len() <= packed.len().saturating_mul(MAX_RATIO)
        {
            return Ok((Encoding::Zstd, Cow::Owned(packed)));
        }
    }
    Ok((Encoding::Raw, Cow::Borrowed(bytes)))
}

pub fn unpack(bytes: &[u8], encoding: Encoding, cap: usize) -> Result<Vec<u8>> {
    if encoding == Encoding::Raw {
        if bytes.len() > cap {
            return Err(Error::Limit);
        }
        return Ok(bytes.to_vec());
    }
    let size = get_frame_content_size(bytes)
        .ok()
        .flatten()
        .ok_or(Error::Invalid("missing zstd content size"))?;
    let cap = cap.min(bytes.len().saturating_mul(MAX_RATIO));
    if size > cap as u64 {
        return Err(Error::Limit);
    }
    if find_frame_compressed_size(bytes) != Ok(bytes.len()) {
        return Err(Error::Invalid("expected one zstd frame"));
    }
    let mut decoder = zstd::Decoder::with_buffer(bytes)?;
    decoder.window_log_max(
        cap.clamp(512 * 1024, 16 * 1024 * 1024)
            .next_power_of_two()
            .ilog2(),
    )?;
    let mut out = Vec::new();
    decoder
        .take((cap as u64).saturating_add(1))
        .read_to_end(&mut out)?;
    if out.len() as u64 != size {
        return Err(Error::Invalid("wrong zstd content size"));
    }
    Ok(out)
}
