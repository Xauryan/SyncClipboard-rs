use crate::{Error, Result};
use minicbor::{Decoder, Encoder, data::Type, encode};
use std::collections::BTreeSet;

pub(crate) type Writer = Encoder<Buffer>;

pub(crate) struct Buffer {
    pub bytes: Vec<u8>,
    cap: usize,
}

pub(crate) fn writer(cap: usize) -> Writer {
    Encoder::new(Buffer {
        bytes: Vec::new(),
        cap,
    })
}

impl encode::Write for Buffer {
    type Error = &'static str;
    fn write_all(&mut self, bytes: &[u8]) -> std::result::Result<(), Self::Error> {
        if bytes.len() > self.cap - self.bytes.len() {
            return Err("frame too large");
        }
        self.bytes.extend_from_slice(bytes);
        Ok(())
    }
}

impl From<encode::Error<&'static str>> for Error {
    fn from(_: encode::Error<&'static str>) -> Self {
        Self::Limit
    }
}

pub(crate) fn root<T>(
    bytes: &[u8],
    cap: usize,
    read: impl FnOnce(&mut Decoder<'_>) -> Result<T>,
) -> Result<T> {
    if bytes.len() > cap {
        return Err(Error::Limit);
    }
    let mut d = Decoder::new(bytes);
    let value = read(&mut d)?;
    if d.position() != bytes.len() {
        return Err(Error::Invalid("trailing bytes"));
    }
    Ok(value)
}

fn definite(len: Option<u64>, depth: u8) -> Result<u64> {
    if depth >= 16 {
        return Err(Error::Limit);
    }
    len.ok_or(Error::Invalid("indefinite CBOR"))
}

// The common integer keys fit in one word. BTreeSet allocates only when
// the first extended key appears. Keys compare by value, not CBOR width.
pub(crate) struct Keys {
    remaining: u64,
    seen: u64,
    extended: BTreeSet<i128>,
}

impl Keys {
    pub fn new(d: &mut Decoder<'_>, depth: u8) -> Result<Self> {
        Ok(Self {
            remaining: definite(d.map()?, depth)?,
            seen: 0,
            extended: BTreeSet::new(),
        })
    }

    pub fn next(&mut self, d: &mut Decoder<'_>) -> Result<Option<i128>> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        let key = i128::from(d.int()?);
        let fresh = if (0..64).contains(&key) {
            let bit = 1_u64 << key;
            let fresh = self.seen & bit == 0;
            self.seen |= bit;
            fresh
        } else {
            self.extended.insert(key)
        };
        if !fresh {
            return Err(Error::Invalid("duplicate map key"));
        }
        Ok(Some(key))
    }

    // Our encoder writes the discriminator first. Only reordered messages
    // need a bounded lookahead over the prefix whose types are not known yet.
    pub fn message_kind(&mut self, d: &mut Decoder<'_>) -> Result<u8> {
        if self.remaining > 0 && i128::from(d.probe().int()?) == 0 {
            self.next(d)?;
            return Ok(d.u8()?);
        }
        let mut probe = d.probe();
        for _ in 0..self.remaining {
            if i128::from(probe.int()?) == 0 {
                return Ok(probe.u8()?);
            }
            check_unknown(&mut probe, 1)?;
        }
        Err(Error::Invalid("missing message kind"))
    }
}

pub(crate) fn check_unknown(d: &mut Decoder<'_>, depth: u8) -> Result<()> {
    match d.datatype()? {
        Type::Map => {
            let mut keys = Keys::new(d, depth)?;
            while keys.next(d)?.is_some() {
                check_unknown(d, depth + 1)?;
            }
        }
        Type::Array => {
            for _ in 0..definite(d.array()?, depth)? {
                check_unknown(d, depth + 1)?;
            }
        }
        Type::Tag => {
            if depth >= 16 {
                return Err(Error::Limit);
            }
            d.tag()?;
            check_unknown(d, depth + 1)?;
        }
        Type::Break | Type::MapIndef | Type::ArrayIndef | Type::BytesIndef | Type::StringIndef => {
            return Err(Error::Invalid("indefinite CBOR"));
        }
        _ => d.skip()?,
    }
    Ok(())
}

pub(crate) fn required<T>(value: Option<T>) -> Result<T> {
    value.ok_or(Error::Invalid("missing required field"))
}

pub(crate) fn id<const N: usize>(d: &mut Decoder<'_>) -> Result<[u8; N]> {
    d.bytes()?
        .try_into()
        .map_err(|_| Error::Invalid("identifier length"))
}

pub(crate) fn null(d: &mut Decoder<'_>) -> Result<bool> {
    if d.datatype()? == Type::Null {
        d.null()?;
        return Ok(true);
    }
    Ok(false)
}

pub(crate) fn list<T>(
    d: &mut Decoder<'_>,
    depth: u8,
    mut read: impl FnMut(&mut Decoder<'_>, u8) -> Result<T>,
) -> Result<Vec<T>> {
    let mut items = Vec::new();
    for _ in 0..definite(d.array()?, depth)? {
        items.push(read(d, depth + 1)?);
    }
    Ok(items)
}

pub(crate) fn strings(d: &mut Decoder<'_>, depth: u8) -> Result<Vec<String>> {
    list(d, depth, |d, _| Ok(d.str()?.to_owned()))
}
