use crate::{
    Error, INLINE_LIMIT, Result, TOTAL_INLINE_LIMIT,
    cbor::*,
    compression::{self, Encoding, MAX_RATIO},
};
use minicbor::Decoder;
use sc_model::{BlobId, ClipItem, Mime, ObjectVisibility, Payload, Representation};

/// Shared by every record in one message. Charge encoded bytes, before inflation.
#[derive(Default)]
pub(crate) struct InlineBudget(usize);

impl InlineBudget {
    fn charge(&mut self, len: usize) -> Result<()> {
        if len > INLINE_LIMIT || len > TOTAL_INLINE_LIMIT - self.0 {
            return Err(Error::Limit);
        }
        self.0 += len;
        Ok(())
    }

    pub fn write(
        &mut self,
        e: &mut Writer,
        item: &ClipItem,
        visibility: ObjectVisibility,
    ) -> Result<()> {
        e.map(3)?.u8(0)?.array(item.representations.len() as u64)?;
        for rep in &item.representations {
            e.map(3)?.u8(0)?.str(rep.mime.as_str())?.u8(1)?;
            match &rep.payload {
                Payload::Inline(data) => {
                    if data.len() > INLINE_LIMIT * MAX_RATIO {
                        return Err(Error::Limit);
                    }
                    let (encoding, bytes) =
                        compression::pack(data, visibility, rep.mime.compressed_media())?;
                    self.charge(bytes.len())?;
                    e.u8(if encoding == Encoding::Raw { 0 } else { 1 })?
                        .u8(2)?
                        .bytes(&bytes)?;
                }
                Payload::BlobRef { id, size } => {
                    e.u8(2)?
                        .u8(2)?
                        .map(2)?
                        .u8(0)?
                        .bytes(&id.0)?
                        .u8(1)?
                        .u64(*size)?;
                }
            }
        }
        e.u8(1)?.encode(&item.title)?.u8(2)?.encode(&item.tags)?;
        Ok(())
    }

    pub fn read(&mut self, d: &mut Decoder<'_>, depth: u8) -> Result<ClipItem> {
        let mut keys = Keys::new(d, depth)?;
        let (mut representations, mut title, mut tags) = (None, None, None);
        while let Some(key) = keys.next(d)? {
            match key {
                0 => {
                    representations =
                        Some(list(d, depth + 1, |d, n| self.read_representation(d, n))?)
                }
                1 => title = Some(d.decode()?),
                2 => tags = Some(strings(d, depth + 1)?),
                _ => check_unknown(d, depth + 1)?,
            }
        }
        Ok(ClipItem {
            representations: required(representations)?,
            title: required(title)?,
            tags: required(tags)?,
        })
    }

    fn read_representation(&mut self, d: &mut Decoder<'_>, depth: u8) -> Result<Representation> {
        let mut keys = Keys::new(d, depth)?;
        let (mut mime, mut kind, mut inline, mut blob) = (None, None, None, None);
        while let Some(key) = keys.next(d)? {
            match key {
                0 => mime = Some(d.str()?.parse::<Mime>()?),
                1 => kind = Some(d.u8()?),
                // The payload may precede both the MIME and encoding.
                2 if d.datatype()? == minicbor::data::Type::Map => {
                    blob = Some(read_blob(d, depth + 1)?)
                }
                2 => inline = Some(d.bytes()?),
                _ => check_unknown(d, depth + 1)?,
            }
        }
        let mime = required(mime)?;
        let payload = match required(kind)? {
            kind @ (0 | 1) => {
                let bytes = required(inline)?;
                self.charge(bytes.len())?;
                let encoding = if kind == 0 {
                    Encoding::Raw
                } else {
                    Encoding::Zstd
                };
                if encoding == Encoding::Zstd && mime.compressed_media() {
                    return Err(Error::Invalid("compressed media wrapped in zstd"));
                }
                Payload::Inline(compression::unpack(
                    bytes,
                    encoding,
                    INLINE_LIMIT * MAX_RATIO,
                )?)
            }
            2 => required(blob)?,
            _ => return Err(Error::Invalid("representation kind")),
        };
        Ok(Representation { mime, payload })
    }
}

fn read_blob(d: &mut Decoder<'_>, depth: u8) -> Result<Payload> {
    let mut keys = Keys::new(d, depth)?;
    let (mut blob, mut size) = (None, None);
    while let Some(key) = keys.next(d)? {
        match key {
            0 => blob = Some(BlobId(id(d)?)),
            1 => size = Some(d.u64()?),
            _ => check_unknown(d, depth + 1)?,
        }
    }
    Ok(Payload::BlobRef {
        id: required(blob)?,
        size: required(size)?,
    })
}
