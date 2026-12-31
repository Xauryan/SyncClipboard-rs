use crate::{BlobId, Invalid};

pub const CHUNK_SIZE: u64 = 2 * 1024 * 1024;
pub const SINGLE_BLOB_LIMIT: u64 = 4 * 1024 * 1024;
pub const MAX_DEPTH: usize = 64;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeManifest {
    pub entries: Vec<TreeEntry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SubtreeRef(pub BlobId);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeContent {
    File { blob: BlobId, size: u64 },
    Chunked { manifest: BlobId },
    Subtree(SubtreeRef),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    path: Vec<String>,
    content: TreeContent,
}

impl TreeEntry {
    pub fn new(path: Vec<String>, content: TreeContent) -> Result<Self, Invalid> {
        if path.is_empty()
            || path.len() > MAX_DEPTH
            || path.iter().any(|s| {
                matches!(s.as_str(), "" | "." | "..")
                    || s.len() > 255
                    || s.contains(['/', '\\', '\0'])
            })
        {
            return Err(Invalid::Path);
        }
        if matches!(content, TreeContent::File { size, .. } if size > SINGLE_BLOB_LIMIT) {
            return Err(Invalid::FileLayout);
        }
        Ok(Self { path, content })
    }

    pub fn path(&self) -> &[String] {
        &self.path
    }

    pub fn content(&self) -> TreeContent {
        self.content
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkManifest {
    size: u64,
    chunks: Vec<BlobId>,
}

impl ChunkManifest {
    /// All chunks except the last have exactly CHUNK_SIZE bytes.
    pub fn new(size: u64, chunks: Vec<BlobId>) -> Result<Self, Invalid> {
        if size <= SINGLE_BLOB_LIMIT {
            return Err(Invalid::FileLayout);
        }
        if size.div_ceil(CHUNK_SIZE) != chunks.len() as u64 {
            return Err(Invalid::ChunkCount);
        }
        Ok(Self { size, chunks })
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn chunks(&self) -> &[BlobId] {
        &self.chunks
    }
}

impl ChunkManifest {
    pub fn chunk_len(&self, index: usize) -> Option<u64> {
        self.chunks.get(index)?;
        Some((self.size - index as u64 * CHUNK_SIZE).min(CHUNK_SIZE))
    }
}

pub const TREE_BYTES: u64 = 10 * 1024 * 1024 * 1024;
pub const TREE_ENTRIES: u64 = 100_000;

/// A summary describes one expansion. Adding a child twice counts it twice,
/// even though the CAS and the garbage collector only need one edge.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TreeSize {
    pub bytes: u64,
    pub entries: u64,
    pub depth: usize,
}

impl TreeSize {
    pub fn add_entry(&mut self, child: Self) -> Result<(), Invalid> {
        self.bytes = self.bytes.saturating_add(child.bytes);
        self.entries = self.entries.saturating_add(child.entries).saturating_add(1);
        self.depth = self.depth.max(child.depth.saturating_add(1));
        if self.bytes > TREE_BYTES || self.entries > TREE_ENTRIES || self.depth > MAX_DEPTH {
            return Err(Invalid::TreeLimit);
        }
        Ok(())
    }
}

impl TreeManifest {
    /// M4 directories contain direct children only, in bytewise UTF-8 order.
    pub fn check_level(&self) -> Result<(), Invalid> {
        if self.entries.iter().any(|e| e.path.len() != 1)
            || self.entries.windows(2).any(|p| p[0].path >= p[1].path)
        {
            return Err(Invalid::Path);
        }
        Ok(())
    }
}

impl TreeContent {
    pub fn id(self) -> BlobId {
        match self {
            Self::File { blob, .. } => blob,
            Self::Chunked { manifest } => manifest,
            Self::Subtree(SubtreeRef(id)) => id,
        }
    }
}
