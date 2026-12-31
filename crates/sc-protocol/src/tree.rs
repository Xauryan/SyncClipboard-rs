//! HTTPS data-plane messages. A 4096-ID page exceeds the WSS control budget.
use crate::{Error, Result, cbor::*};
use sc_model::BlobId;

pub const HAVE_PAGE: usize = 4096;
pub const HAVE_LIMIT: usize = 144 * 1024;
pub const PLAN_LIMIT: usize = 48 * 1024 * 1024;
pub const KNOWN_LIMIT: usize = 8 * 1024 * 1024;

/// Roles are separate: an ordinary file can contain exactly the bytes of
/// a manifest, without the corresponding children having been sealed yet.
#[derive(Default, Debug, PartialEq, Eq)]
pub struct HaveBlobs {
    pub blobs: Vec<BlobId>,
    pub chunks: Vec<BlobId>,
    pub trees: Vec<BlobId>,
}

fn write_ids(e: &mut Writer, key: u8, ids: &[BlobId]) -> Result<()> {
    e.u8(key)?.array(ids.len() as u64)?;
    for id in ids {
        e.bytes(&id.0)?;
    }
    Ok(())
}

fn ids(d: &mut minicbor::Decoder<'_>) -> Result<Vec<BlobId>> {
    list(d, 1, |d, _| Ok(BlobId(id(d)?)))
}

impl HaveBlobs {
    pub fn len(&self) -> usize {
        self.blobs.len() + self.chunks.len() + self.trees.len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.len() > HAVE_PAGE {
            return Err(Error::Limit);
        }
        let mut e = writer(HAVE_LIMIT);
        e.map(3)?;
        write_ids(&mut e, 0, &self.blobs)?;
        write_ids(&mut e, 1, &self.chunks)?;
        write_ids(&mut e, 2, &self.trees)?;
        Ok(e.into_writer().bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, HAVE_LIMIT, |d| {
            let mut keys = Keys::new(d, 0)?;
            let mut out = Self::default();
            while let Some(k) = keys.next(d)? {
                match k {
                    0 => out.blobs = ids(d)?,
                    1 => out.chunks = ids(d)?,
                    2 => out.trees = ids(d)?,
                    _ => check_unknown(d, 1)?,
                }
            }
            if out.len() > HAVE_PAGE {
                return Err(Error::Limit);
            }
            Ok(out)
        })
    }
}

#[derive(Default, Debug)]
pub struct TreeRequest {
    pub known_subtrees: Vec<BlobId>,
    pub known_blobs: Vec<BlobId>,
}

impl TreeRequest {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut e = writer(KNOWN_LIMIT);
        e.map(2)?;
        write_ids(&mut e, 0, &self.known_subtrees)?;
        write_ids(&mut e, 1, &self.known_blobs)?;
        Ok(e.into_writer().bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, KNOWN_LIMIT, |d| {
            let mut keys = Keys::new(d, 0)?;
            let mut out = Self::default();
            while let Some(k) = keys.next(d)? {
                match k {
                    0 => out.known_subtrees = ids(d)?,
                    1 => out.known_blobs = ids(d)?,
                    _ => check_unknown(d, 1)?,
                }
            }
            Ok(out)
        })
    }
}

#[derive(Default, Debug)]
pub struct TreePlan {
    // IDs are the digests of these exact CBOR bytes.
    pub trees: Vec<Vec<u8>>,
    pub chunks: Vec<Vec<u8>>,
    pub leaves: Vec<BlobId>,
}

impl TreePlan {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut e = writer(PLAN_LIMIT);
        e.map(3)?;
        for (key, group) in [(0, &self.trees), (1, &self.chunks)] {
            e.u8(key)?.array(group.len() as u64)?;
            for data in group {
                e.bytes(data)?;
            }
        }
        write_ids(&mut e, 2, &self.leaves)?;
        Ok(e.into_writer().bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, PLAN_LIMIT, |d| {
            let mut keys = Keys::new(d, 0)?;
            let mut out = Self::default();
            while let Some(k) = keys.next(d)? {
                match k {
                    0 | 1 => {
                        if d.probe().array()?.is_some_and(|n| n > 100_001) {
                            return Err(Error::Limit);
                        }
                        let group = list(d, 1, |d, _| Ok(d.bytes()?.to_vec()))?;
                        if k == 0 {
                            out.trees = group;
                        } else {
                            out.chunks = group;
                        }
                    }
                    2 => out.leaves = ids(d)?,
                    _ => check_unknown(d, 1)?,
                }
            }
            Ok(out)
        })
    }
}
