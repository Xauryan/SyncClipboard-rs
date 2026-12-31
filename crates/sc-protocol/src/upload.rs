use crate::{CHUNK_MANIFEST_LIMIT, Error, Result, cbor::*};
use sc_model::{BlobId, CHUNK_SIZE, ChunkManifest};

// Leave room for the CBOR envelope and each 34-byte chunk identifier.
pub const MAX_FILE_SIZE: u64 = 30_000 * CHUNK_SIZE;

pub struct UploadRequest {
    pub blob_id: BlobId,
    pub manifest: ChunkManifest,
}

impl UploadRequest {
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.manifest.size() > MAX_FILE_SIZE {
            return Err(Error::Limit);
        }
        let mut e = writer(CHUNK_MANIFEST_LIMIT);
        e.map(4)?
            .u8(0)?
            .u64(self.manifest.size())?
            .u8(1)?
            .bytes(&self.blob_id.0)?
            .u8(2)?
            .u64(CHUNK_SIZE)?
            .u8(3)?
            .array(self.manifest.chunks().len() as u64)?;
        for chunk in self.manifest.chunks() {
            e.bytes(&chunk.0)?;
        }
        Ok(e.into_writer().bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, CHUNK_MANIFEST_LIMIT, |d| {
            let mut keys = Keys::new(d, 0)?;
            let (mut size, mut blob, mut chunk_size, mut chunks) = (None, None, None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    0 => size = Some(d.u64()?),
                    1 => blob = Some(BlobId(id(d)?)),
                    2 => chunk_size = Some(d.u64()?),
                    3 => chunks = Some(list(d, 1, |d, _| Ok(BlobId(id(d)?)))?),
                    _ => check_unknown(d, 1)?,
                }
            }
            let size = required(size)?;
            if required(chunk_size)? != CHUNK_SIZE || size > MAX_FILE_SIZE {
                return Err(Error::Invalid("invalid chunk or file size"));
            }
            Ok(Self {
                blob_id: required(blob)?,
                manifest: ChunkManifest::new(size, required(chunks)?)?,
            })
        })
    }
}

pub struct UploadPlan {
    pub upload_id: [u8; 16],
    pub missing_chunks: Vec<usize>,
}

impl UploadPlan {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut e = writer(CHUNK_MANIFEST_LIMIT);
        e.map(2)?
            .u8(0)?
            .bytes(&self.upload_id)?
            .u8(1)?
            .array(self.missing_chunks.len() as u64)?;
        for index in &self.missing_chunks {
            e.u32(*index as u32)?;
        }
        Ok(e.into_writer().bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, CHUNK_MANIFEST_LIMIT, |d| {
            let mut keys = Keys::new(d, 0)?;
            let (mut upload_id, mut missing) = (None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    0 => upload_id = Some(id(d)?),
                    1 => missing = Some(list(d, 1, |d, _| Ok(d.u32()? as usize))?),
                    _ => check_unknown(d, 1)?,
                }
            }
            Ok(Self {
                upload_id: required(upload_id)?,
                missing_chunks: required(missing)?,
            })
        })
    }
}
