//! Immutable directory snapshots. Validate the logical expansion independently
//! of the physical transfer graph before touching the destination.
mod directory;
mod materialize;
pub mod preflight;
use anyhow::{Context, Result, ensure};
use directory::Directory;
pub use materialize::{Target, TreeMaterializer};
use sc_model::*;
use sc_protocol::{TREE_LIMIT, decode_chunks, decode_tree, encode_chunks, encode_tree};
use sc_storage::Cas;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

pub struct Scan {
    pub item: ClipItem,
    pub skipped: Vec<PathBuf>,
}

pub fn descriptor(item: &ClipItem) -> Result<(BlobId, u64)> {
    let [
        Representation {
            mime: Mime::Tree,
            payload: Payload::BlobRef { id, size },
        },
    ] = item.representations.as_slice()
    else {
        anyhow::bail!("expected directory")
    };
    ensure!(*size <= TREE_LIMIT as u64, "manifest too large");
    Ok((*id, *size))
}

pub fn scan(cas: &Cas, path: &Path) -> Result<Scan> {
    scan_with_limits(cas, path, None)
}

pub fn scan_with_limits(cas: &Cas, path: &Path, limits: Option<preflight::Limits>) -> Result<Scan> {
    let mut scanner = Scanner {
        limits,
        cas,
        skipped: Vec::new(),
        size: TreeSize::default(),
    };
    let (id, len) = scanner.visit(Directory::open(path, false)?, path, 0)?;
    let item = crate::files::blob_item(
        Mime::Tree,
        id,
        len,
        path.file_name().and_then(|n| n.to_str()).map(str::to_owned),
    );
    Ok(Scan {
        item,
        skipped: scanner.skipped,
    })
}

struct Scanner<'a> {
    limits: Option<preflight::Limits>,
    cas: &'a Cas,
    skipped: Vec<PathBuf>,
    size: TreeSize,
}
impl Scanner<'_> {
    fn visit(&mut self, dir: Directory, path: &Path, depth: usize) -> Result<(BlobId, u64)> {
        let mut entries = Vec::new();
        for (name, kind) in dir.list()? {
            if let Some(limits) = self.limits {
                ensure!(
                    depth < limits.max_depth
                        && self.skipped.len() + (self.size.entries as usize) < limits.max_entries,
                    "directory limits changed"
                );
            }
            let Some(is_dir) = kind else {
                self.skipped.push(path.join(name));
                continue;
            };
            ensure!(depth < MAX_DEPTH, "directory too deep");
            let content = if is_dir {
                self.size.add_entry(TreeSize::default())?;
                let (id, _) = self.visit(dir.child(&name, false)?, &path.join(&name), depth + 1)?;
                TreeContent::Subtree(SubtreeRef(id))
            } else {
                self.snapshot(dir.file(&name, false)?, || {})?
            };
            entries.push(TreeEntry::new(vec![name], content)?);
        }
        let data = encode_tree(&TreeManifest { entries })?;
        Ok((self.cas.import(data.as_slice())?, data.len() as u64))
    }

    fn snapshot(&mut self, mut file: File, before_restat: impl FnOnce()) -> Result<TreeContent> {
        let before = file.metadata()?;
        ensure!(before.is_file(), "not a regular file");
        let size = before.len();
        self.size.add_entry(TreeSize {
            bytes: size,
            ..Default::default()
        })?;
        if let Some(limits) = self.limits {
            ensure!(
                size <= limits.max_file_bytes && self.size.bytes <= limits.max_total_bytes,
                "file limits changed"
            );
        }
        let content = if size <= SINGLE_BLOB_LIMIT {
            TreeContent::File {
                blob: self.cas.import((&mut file).take(size))?,
                size,
            }
        } else {
            let mut chunks = Vec::new();
            for start in (0..size).step_by(CHUNK_SIZE as usize) {
                chunks.push(
                    self.cas
                        .import((&mut file).take(CHUNK_SIZE.min(size - start)))?,
                );
            }
            let bytes = encode_chunks(&ChunkManifest::new(size, chunks)?)?;
            TreeContent::Chunked {
                manifest: self.cas.import(bytes.as_slice())?,
            }
        };
        before_restat();
        use std::io::Seek;
        ensure!(
            file.stream_position()? == size && crate::files::unchanged(&before, &file.metadata()?)?,
            "file changed during scan"
        );
        Ok(content)
    }
}

/// Unique physical nodes, postorder directories. Sizes are memoized, never
/// multiplied by walking an untrusted DAG recursively for each reference.
#[derive(Default)]
pub struct Graph {
    pub leaves: BTreeMap<BlobId, u64>,
    pub chunks: BTreeMap<BlobId, ChunkManifest>,
    pub trees: HashMap<BlobId, TreeManifest>,
    pub order: Vec<BlobId>,
    sizes: HashMap<BlobId, TreeSize>,
}

impl Graph {
    pub fn load(cas: &Cas, root: BlobId) -> Result<Self> {
        Self::read(root, |id| Self::manifest(cas, id))
    }
    pub fn manifest(cas: &Cas, id: BlobId) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        cas.open(id)?
            .take(TREE_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= TREE_LIMIT, "manifest too large");
        Ok(bytes)
    }
    pub fn read(root: BlobId, mut load: impl FnMut(BlobId) -> Result<Vec<u8>>) -> Result<Self> {
        let mut graph = Self::default();
        graph.visit(root, 0, &mut load)?;
        Ok(graph)
    }
    fn leaf(&mut self, id: BlobId, size: u64) -> Result<()> {
        ensure!(
            self.leaves.insert(id, size).is_none_or(|n| n == size),
            "conflicting file sizes"
        );
        Ok(())
    }
    fn visit(
        &mut self,
        id: BlobId,
        depth: usize,
        load: &mut impl FnMut(BlobId) -> Result<Vec<u8>>,
    ) -> Result<TreeSize> {
        if let Some(size) = self.sizes.get(&id) {
            return Ok(*size);
        }
        ensure!(depth <= MAX_DEPTH, "directory too deep");
        let bytes = load(id)?;
        ensure!(BlobId::digest(&bytes) == id, "tree digest mismatch");
        let tree = decode_tree(&bytes)?;
        tree.check_level()?;
        let mut size = TreeSize::default();
        for entry in &tree.entries {
            let child = match entry.content() {
                TreeContent::File { blob, size } => {
                    self.leaf(blob, size)?;
                    TreeSize {
                        bytes: size,
                        ..Default::default()
                    }
                }
                TreeContent::Chunked { manifest } => {
                    if !self.chunks.contains_key(&manifest) {
                        let bytes = load(manifest)?;
                        ensure!(
                            BlobId::digest(&bytes) == manifest,
                            "chunk manifest digest mismatch"
                        );
                        let parts = decode_chunks(&bytes)?;
                        for (i, chunk) in parts.chunks().iter().enumerate() {
                            self.leaf(*chunk, parts.chunk_len(i).context("missing chunk")?)?;
                        }
                        self.chunks.insert(manifest, parts);
                    }
                    TreeSize {
                        bytes: self.chunks[&manifest].size(),
                        ..Default::default()
                    }
                }
                TreeContent::Subtree(SubtreeRef(id)) => self.visit(id, depth + 1, load)?,
            };
            size.add_entry(child)?;
        }
        self.sizes.insert(id, size);
        self.trees.insert(id, tree);
        self.order.push(id);
        Ok(size)
    }

    /// Count repeated subtrees by logical expansion, including empty folders.
    pub fn check_limits(&self, root: BlobId, limits: preflight::Limits) -> Result<()> {
        let size = self.sizes.get(&root).context("missing tree root")?;
        ensure!(
            size.entries <= limits.max_entries as u64
                && size.depth <= limits.max_depth
                && size.bytes <= limits.max_total_bytes
                && self.leaves.values().all(|&n| n <= limits.max_file_bytes)
                && self
                    .chunks
                    .values()
                    .all(|c| c.size() <= limits.max_file_bytes),
            "directory over clipboard limits"
        );
        Ok(())
    }

    pub fn needed(&self, root: BlobId, known: &HashSet<BlobId>) -> HashSet<BlobId> {
        let mut stack = vec![root];
        let mut needed = HashSet::new();
        while let Some(id) = stack.pop() {
            if known.contains(&id) || !needed.insert(id) {
                continue;
            }
            if let Some(tree) = self.trees.get(&id) {
                stack.extend(tree.entries.iter().map(|entry| entry.content().id()));
            }
            if let Some(parts) = self.chunks.get(&id) {
                stack.extend(parts.chunks());
            }
        }
        needed
    }
    pub fn pin(&self, tx: &rusqlite::Transaction<'_>, now: i64) -> Result<()> {
        let seal = |id, children: &[BlobId]| -> Result<()> {
            sc_storage::begin_upload(tx, id, now / 1000)?;
            sc_storage::seal_manifest_in(tx, id, children)?;
            Ok(())
        };
        for &id in self.leaves.keys() {
            seal(id, &[])?;
        }
        for (&id, parts) in &self.chunks {
            seal(id, parts.chunks())?;
        }
        for &id in &self.order {
            seal(
                id,
                &self.trees[&id]
                    .entries
                    .iter()
                    .map(|e| e.content().id())
                    .collect::<Vec<_>>(),
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn torn_read_never_returns_a_tree_entry() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("source");
        std::fs::write(&path, b"before")?;
        let cas = Cas::new(tmp.path())?;
        let mut scan = Scanner {
            limits: None,
            cas: &cas,
            skipped: vec![],
            size: TreeSize::default(),
        };
        assert!(
            scan.snapshot(File::open(&path)?, || std::fs::write(&path, b"after")
                .expect("rewrite"))
                .is_err()
        );
        Ok(())
    }
}
