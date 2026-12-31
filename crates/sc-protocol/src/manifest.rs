use crate::{CHUNK_MANIFEST_LIMIT, Error, Result, TREE_LIMIT, cbor::*};
use sc_model::{
    BlobId, ChunkManifest, MAX_DEPTH, SubtreeRef, TreeContent, TreeEntry, TreeManifest,
};

pub fn encode_tree(tree: &TreeManifest) -> Result<Vec<u8>> {
    let mut e = writer(TREE_LIMIT);
    e.map(1)?.u8(0)?.array(tree.entries.len() as u64)?;
    for entry in &tree.entries {
        let (kind, id, size) = match entry.content() {
            TreeContent::File { blob, size } => (0, blob, Some(size)),
            TreeContent::Chunked { manifest } => (1, manifest, None),
            TreeContent::Subtree(SubtreeRef(tree)) => (2, tree, None),
        };
        e.map(if size.is_some() { 4 } else { 3 })?
            .u8(0)?
            .array(entry.path().len() as u64)?;
        for segment in entry.path() {
            e.str(segment)?;
        }
        e.u8(1)?.u8(kind)?.u8(2)?.bytes(&id.0)?;
        if let Some(size) = size {
            e.u8(3)?.u64(size)?;
        }
    }
    Ok(e.into_writer().bytes)
}

pub fn decode_tree(bytes: &[u8]) -> Result<TreeManifest> {
    root(bytes, TREE_LIMIT, |d| {
        let mut keys = Keys::new(d, 0)?;
        let mut entries = None;
        while let Some(key) = keys.next(d)? {
            match key {
                0 => entries = Some(list(d, 1, read_entry)?),
                _ => check_unknown(d, 1)?,
            }
        }
        Ok(TreeManifest {
            entries: required(entries)?,
        })
    })
}

fn read_entry(d: &mut minicbor::Decoder<'_>, depth: u8) -> Result<TreeEntry> {
    let mut keys = Keys::new(d, depth)?;
    let (mut path, mut kind, mut blob, mut size) = (None, None, None, None);
    while let Some(key) = keys.next(d)? {
        match key {
            0 => {
                if d.probe().array()?.is_some_and(|n| n > MAX_DEPTH as u64) {
                    return Err(Error::Limit);
                }
                path = Some(strings(d, depth + 1)?);
            }
            1 => kind = Some(d.u8()?),
            2 => blob = Some(BlobId(id(d)?)),
            3 => size = Some(d.u64()?),
            _ => check_unknown(d, depth + 1)?,
        }
    }
    let blob = required(blob)?;
    let content = match required(kind)? {
        0 => TreeContent::File {
            blob,
            size: required(size)?,
        },
        1 => TreeContent::Chunked { manifest: blob },
        2 => TreeContent::Subtree(SubtreeRef(blob)),
        _ => return Err(Error::Invalid("tree entry kind")),
    };
    Ok(TreeEntry::new(required(path)?, content)?)
}

pub fn encode_chunks(manifest: &ChunkManifest) -> Result<Vec<u8>> {
    let mut e = writer(CHUNK_MANIFEST_LIMIT);
    e.map(2)?
        .u8(0)?
        .u64(manifest.size())?
        .u8(1)?
        .array(manifest.chunks().len() as u64)?;
    for chunk in manifest.chunks() {
        e.bytes(&chunk.0)?;
    }
    Ok(e.into_writer().bytes)
}

pub fn decode_chunks(bytes: &[u8]) -> Result<ChunkManifest> {
    root(bytes, CHUNK_MANIFEST_LIMIT, |d| {
        let mut keys = Keys::new(d, 0)?;
        let (mut size, mut chunks) = (None, None);
        while let Some(key) = keys.next(d)? {
            match key {
                0 => size = Some(d.u64()?),
                1 => chunks = Some(list(d, 1, |d, _| Ok(BlobId(id(d)?)))?),
                _ => check_unknown(d, 1)?,
            }
        }
        Ok(ChunkManifest::new(required(size)?, required(chunks)?)?)
    })
}
