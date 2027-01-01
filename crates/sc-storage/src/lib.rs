//! Storage primitives for one database with its own private CAS.
mod cas;
mod database;
mod gc;
mod lease;

pub use cas::{BlobLease, Cas, Transfer};
pub use database::{
    UPLOAD_TTL_SECS, Upload, add_root, begin_upload, open, release_root_upload, remove_root,
    remove_roots, seal, seal_in, seal_manifest_in,
};
pub use gc::{cached_blobs, detach_cached, mark, mark_client_in, mark_in, sweep, sweep_limited};
pub use lease::SnapshotLease;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Sql(#[from] rusqlite::Error),
    #[error("blob digest mismatch")]
    Digest,
    #[error("invalid blob state")]
    State,
    #[error("blob is being deleted; retry after collection")]
    Deleting,
    #[error("expired or missing snapshot lease")]
    Lease,
    #[error("WAL is unavailable")]
    Wal,
}

/// Create an application-owned data directory before writing credentials or a DB.
/// Never change the permissions of an existing, possibly shared directory.
pub fn private_dir(path: &std::path::Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = path.symlink_metadata()?;
        if !meta.is_dir()
            || meta.uid() != rustix::process::getuid().as_raw()
            || meta.mode() & 0o777 != 0o700
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("expected private 0700 directory: {}", path.display()),
            ));
        }
    }
    Ok(())
}
