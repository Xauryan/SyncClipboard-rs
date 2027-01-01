use crate::{Error, Result};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use sc_model::{BlobId, EventSeq};
use std::path::Path;

pub const UPLOAD_TTL_SECS: i64 = 30 * 60;

pub fn open(path: impl AsRef<Path>) -> Result<Connection> {
    let mut db = Connection::open(path)?;
    db.execute_batch(
        "PRAGMA busy_timeout=5000;
                      PRAGMA foreign_keys=ON;
                      PRAGMA mmap_size=0;
                      PRAGMA cache_size=-4096;",
    )?;
    let mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(Error::Wal);
    }
    db.execute_batch(include_str!("schema.sql"))?;
    if !db.column_exists(Some("main"), "snapshot_leases", "space_id")? {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !tx.column_exists(Some("main"), "snapshot_leases", "space_id")? {
            tx.execute("ALTER TABLE snapshot_leases ADD COLUMN space_id BLOB CHECK(space_id IS NULL OR length(space_id)=16)", [])?;
            if tx.table_exists(Some("main"), "snapshots")? {
                tx.execute("UPDATE snapshot_leases SET space_id=(SELECT space_id FROM snapshots s WHERE s.lease_id=snapshot_leases.lease_id)", [])?;
            }
        }
        tx.commit()?;
    }
    db.execute(
        "CREATE INDEX IF NOT EXISTS lease_cut ON snapshot_leases(space_id,cut_seq,expires_at)",
        [],
    )?;
    Ok(db)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Upload {
    Pending,
    Sealed,
}

/// Start or renew a 30 minute lease (Unix seconds). Keep the lease on seal so
/// the object survives until its parent or root has been committed.
pub fn begin_upload(db: &Connection, id: BlobId, now: i64) -> Result<Upload> {
    let state: Option<i64> = db
        .query_row(
            "INSERT INTO blobs VALUES (?1, 0, ?2)
         ON CONFLICT(blob_id) DO UPDATE SET lease_expires_at =
           max(lease_expires_at, ?2) WHERE state<>2 RETURNING state",
            params![id.0, now.saturating_add(UPLOAD_TTL_SECS)],
            |r| r.get(0),
        )
        .optional()?;
    match state {
        Some(0) => Ok(Upload::Pending),
        Some(1) => Ok(Upload::Sealed),
        // The UPSERT's WHERE clause suppresses RETURNING only for state=2.
        None => Err(Error::Deleting),
        _ => Err(Error::State),
    }
}

/// A sealed node can only refer to previously sealed children, so no
/// transitive traversal is necessary on the write path.
pub fn seal(db: &mut Connection, id: BlobId, children: &[BlobId]) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    seal_in(&tx, id, children)?;
    tx.commit()?;
    Ok(())
}

/// Publish a manifest and its sealed edges in the caller's transaction.
pub fn seal_in(tx: &rusqlite::Transaction<'_>, id: BlobId, children: &[BlobId]) -> Result<()> {
    let state: Option<i64> = tx
        .query_row("SELECT state FROM blobs WHERE blob_id=?1", [id.0], |r| {
            r.get(0)
        })
        .optional()?;
    match state {
        Some(0) => {}
        Some(1) => return Ok(()),
        Some(2) => return Err(Error::Deleting),
        _ => return Err(Error::State),
    }
    {
        let mut add = tx.prepare(
            "INSERT OR REPLACE INTO blob_edges(parent_id, child_id)
             SELECT ?1, blob_id FROM blobs WHERE blob_id=?2 AND state=1",
        )?;
        for child in children {
            if add.execute(params![id.0, child.0])? != 1 {
                return Err(Error::State);
            }
        }
    }
    tx.execute("UPDATE blobs SET state=1 WHERE blob_id=?1", [id.0])?;
    Ok(())
}

/// Only for a verified content-addressed manifest. Its exact bytes may
/// already exist as an ordinary file. Add edges once in that case, without
/// changing any existing manifest's edges or reviving a deleting object.
pub fn seal_manifest_in(
    tx: &rusqlite::Transaction<'_>,
    id: BlobId,
    children: &[BlobId],
) -> Result<()> {
    if !children.is_empty() {
        tx.execute(
            "UPDATE blobs SET state=0 WHERE blob_id=?1 AND state=1
            AND NOT EXISTS(SELECT 1 FROM blob_edges WHERE parent_id=?1)",
            [id.0],
        )?;
    }
    seal_in(tx, id, children)
}

/// Call in the same transaction as the referencing record or event.
pub fn add_root(db: &Connection, owner: &[u8], id: BlobId) -> Result<()> {
    let added = db.execute(
        "INSERT INTO blob_roots(owner,blob_id)
         SELECT ?1,blob_id FROM blobs WHERE blob_id=?2 AND state=1
         ON CONFLICT(owner,blob_id) DO UPDATE SET removed_seq=NULL",
        params![owner, id.0],
    )?;
    if added != 1 {
        return Err(Error::State);
    }
    Ok(())
}

/// A client with a committed root no longer needs the temporary upload
/// grace period. Never shorten an in-progress download's state=0 lease.
pub fn release_root_upload(tx: &rusqlite::Transaction<'_>, owner: &[u8]) -> Result<()> {
    tx.execute(
        "UPDATE blobs SET lease_expires_at=0 WHERE state=1 AND blob_id IN
        (SELECT blob_id FROM blob_roots WHERE owner=? AND removed_seq IS NULL)",
        [owner],
    )?;
    Ok(())
}

pub fn remove_root(db: &Connection, owner: &[u8], id: BlobId, removed: EventSeq) -> Result<()> {
    db.execute(
        "UPDATE blob_roots SET removed_seq=?3
                WHERE owner=?1 AND blob_id=?2 AND removed_seq IS NULL",
        params![owner, id.0, removed.get()],
    )?;
    Ok(())
}

/// A single item can own several representations, including tree manifests.
pub fn remove_roots(db: &Connection, owner: &[u8], removed: EventSeq) -> Result<()> {
    let roots = db
        .prepare_cached("SELECT blob_id FROM blob_roots WHERE owner=? AND removed_seq IS NULL")?
        .query_map([owner], |r| Ok(BlobId(r.get(0)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for id in roots {
        remove_root(db, owner, id, removed)?;
    }
    Ok(())
}
