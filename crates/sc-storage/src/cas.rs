use crate::{Error, Result};
use sc_model::BlobId;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tempfile::{Builder, TempPath};

#[derive(Debug, Clone)]
pub struct Cas {
    pub(crate) root: PathBuf,
    link_limit: u64,
    readers: Arc<Mutex<HashMap<BlobId, usize>>>,
}

/// Client exports are live only until the last reader closes. Cloned CAS
/// handles in the same engine share these pins, with no persisted deadline.
#[must_use]
pub struct BlobLease {
    readers: Arc<Mutex<HashMap<BlobId, usize>>>,
    id: BlobId,
}

impl Drop for BlobLease {
    fn drop(&mut self) {
        let mut readers = self.readers.lock().expect("CAS readers");
        let count = readers.get_mut(&self.id).expect("active reader");
        *count -= 1;
        if *count == 0 {
            readers.remove(&self.id);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transfer {
    Reflink,
    HardLink,
    Copy,
}

impl Cas {
    pub fn new(root: impl AsRef<Path>) -> io::Result<Self> {
        let root = root.as_ref().join("blobs");
        fs::create_dir_all(&root)?;
        Ok(Self {
            root,
            link_limit: u64::MAX,
            readers: Default::default(),
        })
    }

    pub fn path(&self, id: BlobId) -> PathBuf {
        let hex = blake3::Hash::from_bytes(id.0).to_hex();
        self.root
            .join(&hex[..2])
            .join(&hex[2..4])
            .join(hex.as_str())
    }

    pub fn read_lease(&self, id: BlobId) -> BlobLease {
        *self
            .readers
            .lock()
            .expect("CAS readers")
            .entry(id)
            .or_default() += 1;
        BlobLease {
            readers: self.readers.clone(),
            id,
        }
    }

    pub(crate) fn active_readers(&self) -> Vec<BlobId> {
        self.readers
            .lock()
            .expect("CAS readers")
            .keys()
            .copied()
            .collect()
    }

    pub fn is_leased(&self, id: BlobId) -> bool {
        self.readers.lock().expect("CAS readers").contains_key(&id)
    }

    pub fn open(&self, id: BlobId) -> io::Result<File> {
        File::open(self.path(id))
    }

    /// Stream to a private sibling first. Only verified, synced, read-only
    /// files are published. An identical upload never edits an existing inode.
    pub fn put(&self, expected: BlobId, source: impl Read) -> Result<()> {
        self.ingest(Some(expected), source)?;
        Ok(())
    }

    /// Snapshot a stream whose content ID is not known until EOF.
    pub fn import(&self, source: impl Read) -> Result<BlobId> {
        self.ingest(None, source)
    }

    fn ingest(&self, expected: Option<BlobId>, mut source: impl Read) -> Result<BlobId> {
        let dest = expected.map(|id| self.path(id));
        let dir = dest.as_deref().and_then(Path::parent).unwrap_or(&self.root);
        fs::create_dir_all(dir)?;
        let mut part = Builder::new()
            .suffix(".part")
            .make_in(dir, |p| File::create_new(p))?;
        let mut hasher = blake3::Hasher::new();
        let mut buf = [0; 64 * 1024];
        loop {
            let n = match source.read(&mut buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                other => other?,
            };
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
            part.write_all(&buf[..n])?;
        }
        let id = BlobId(hasher.finalize().into());
        if expected.is_some_and(|expected| expected != id) {
            return Err(Error::Digest);
        }
        let (file, path) = part.into_parts();
        self.commit(id, file, path)?;
        Ok(id)
    }

    /// Resume files live in the private shard and are never trusted on restart.
    pub fn download_part(&self, id: BlobId) -> io::Result<File> {
        let path = self.path(id).with_extension("part");
        fs::create_dir_all(path.parent().expect("sharded CAS path"))?;
        let file = File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        file.try_lock()?;
        Ok(file)
    }

    pub fn finish_download(&self, id: BlobId, mut file: File, size: u64) -> Result<()> {
        let path = TempPath::try_from_path(self.path(id).with_extension("part"))?;
        file.rewind()?;
        let mut hash = blake3::Hasher::new();
        if file.metadata()?.len() != size
            || hash.update_reader(&mut file)?.finalize().as_bytes() != &id.0
        {
            drop(file); // Release the Windows lock before TempPath removes the failed download.
            return Err(Error::Digest);
        }
        self.commit(id, file, path)
    }

    fn commit(&self, id: BlobId, file: File, part: TempPath) -> Result<()> {
        let dest = self.path(id);
        fs::create_dir_all(dest.parent().expect("sharded CAS path"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o444))?;
        }
        #[cfg(windows)]
        {
            let mut permissions = file.metadata()?.permissions();
            permissions.set_readonly(true);
            file.set_permissions(permissions)?;
        }
        file.sync_all()?;
        drop(file);
        publish(part, &dest)?;
        Ok(())
    }

    /// Never create the injected peer directory or use it as a write target.
    pub fn peer(root: &Path, link_limit: u64) -> Self {
        Self {
            root: root.join("blobs"),
            link_limit,
            readers: Default::default(),
        }
    }

    pub fn link_or_copy_blob(
        &self,
        source: &Cas,
        id: BlobId,
        allow_hard_link: bool,
    ) -> Result<Transfer> {
        let limit = source.link_limit;
        #[cfg(unix)]
        {
            use rustix::fs::{Mode, OFlags, open, openat};
            use std::os::unix::fs::MetadataExt;
            let hex = blake3::Hash::from_bytes(id.0).to_hex();
            let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
            let dirflags = flags | OFlags::DIRECTORY;
            let mode = Mode::empty();
            let root = source
                .root
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(Path::new("."));
            let mut parent = open(root, dirflags, mode).map_err(io::Error::from)?;
            for shard in ["blobs", &hex[..2], &hex[2..4]] {
                parent = openat(parent, shard, dirflags, mode).map_err(io::Error::from)?;
            }
            let mut file =
                File::from(openat(&parent, hex.as_str(), flags, mode).map_err(io::Error::from)?);
            let meta = file.metadata()?;
            let uid = rustix::process::geteuid().as_raw();
            if !meta.is_file()
                || meta.uid() != uid
                || !meta.permissions().readonly()
                || meta.len() > limit
            {
                return Err(Error::State);
            }
            let digest = blake3::Hasher::new()
                .update_reader((&mut file).take(limit.saturating_add(1)))?
                .finalize();
            if digest.as_bytes() != &id.0 {
                return Err(Error::Digest);
            }
            file.rewind()?;
            let dest = self.path(id);
            let dir = dest.parent().expect("sharded CAS path");
            fs::create_dir_all(dir)?;
            let mut builder = Builder::new();
            builder.suffix(".part");
            if let Ok(part) = builder.make_in(dir, |p| reflink_copy::reflink_file_to_path(&file, p))
            {
                // The clone has its own inode. Apply the same 0444 + fsync
                // publication path as a streamed import, regardless of umask.
                self.commit(id, File::open(part.path())?, part.into_temp_path())?;
                return Ok(Transfer::Reflink);
            }
            if allow_hard_link
                && dir.metadata()?.uid() == uid
                && let Ok(part) = builder.make_in(dir, |p| {
                    rustix::fs::linkat(
                        &parent,
                        hex.as_str(),
                        rustix::fs::CWD,
                        p,
                        rustix::fs::AtFlags::empty(),
                    )
                    .map_err(io::Error::from)
                })
            {
                // linkat resolves the name again. Verify the private link before publication.
                let linked = part.path().symlink_metadata()?;
                if (linked.dev(), linked.ino()) != (meta.dev(), meta.ino()) {
                    return Err(Error::State);
                }
                publish(part.into_temp_path(), &dest)?;
                return Ok(Transfer::HardLink);
            }
            self.put(id, file)?;
            Ok(Transfer::Copy)
        }
        #[cfg(not(unix))]
        {
            let _ = allow_hard_link;
            let src = source.path(id);
            let meta = src.symlink_metadata()?;
            if !meta.is_file() || !meta.permissions().readonly() || meta.len() > limit {
                return Err(Error::State);
            }
            self.put(id, File::open(src)?)?;
            Ok(Transfer::Copy)
        }
    }

    pub(crate) fn unlink(&self, id: BlobId) -> io::Result<()> {
        let path = self.path(id);
        #[cfg(windows)]
        if path.try_exists()? {
            prepare_for_delete(&path)?;
        }
        match fs::remove_file(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}

#[cfg(unix)]
fn publish(part: TempPath, dest: &Path) -> io::Result<()> {
    // Uses renameat2(RENAME_NOREPLACE) on Linux.
    match part.persist_noclobber(dest) {
        Ok(()) => File::open(dest.parent().expect("sharded CAS path"))?.sync_all(),
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e.error),
    }
}

#[cfg(windows)]
fn publish(part: TempPath, dest: &Path) -> io::Result<()> {
    // tempfile's Windows persist resets the read-only file attribute.
    if let Err(e) = fs::rename(&part, dest) {
        prepare_for_delete(&part)?;
        if !dest.try_exists()? {
            return Err(e);
        }
    }
    Ok(())
}

// Windows CAS files are never hard-linked. Clearing FILE_ATTRIBUTE_READONLY
// is required for DeleteFileW, including cleanup of a duplicate .part file.
#[cfg(windows)]
#[expect(
    clippy::permissions_set_readonly_false,
    reason = "Windows file attribute only"
)]
fn prepare_for_delete(path: &Path) -> io::Result<()> {
    let mut permissions = path.metadata()?.permissions();
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions)
}
