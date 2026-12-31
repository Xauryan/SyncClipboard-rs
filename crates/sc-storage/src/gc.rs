use crate::{Cas, Result, SnapshotLease};
use rusqlite::{Connection, TransactionBehavior};
use sc_model::BlobId;
use std::fs::File;

/// Phase one. All roots, upload leases and edges are observed under one
/// writer lock. Previously marked rows cannot be revived by a new uploader.
pub fn mark(db: &mut Connection, now: i64) -> Result<usize> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let count = mark_in(&tx, now)?;
    tx.commit()?;
    Ok(count)
}

/// Let the server pin active upload manifests under this same writer lock.
pub fn mark_in(tx: &rusqlite::Transaction<'_>, now: i64) -> Result<usize> {
    tx.execute("DELETE FROM snapshot_leases WHERE expires_at<=?1", [now])?;
    let cut = SnapshotLease::oldest_cut(tx, now)?.map_or(i64::MAX, |s| s.get());
    tx.execute("DELETE FROM blob_roots WHERE removed_seq<=?1", [cut])?;
    let count = tx.execute(
        "WITH RECURSIVE live(id) AS (
             SELECT blob_id FROM blob_roots
             UNION SELECT blob_id FROM blobs WHERE lease_expires_at>?1 AND state<>2
             UNION SELECT child_id FROM blob_edges JOIN live ON parent_id=live.id
         )
         UPDATE blobs SET state=2 WHERE state<>2 AND blob_id NOT IN (SELECT id FROM live)",
        [now],
    )?;
    Ok(count)
}

/// Phase two. Serialize sweepers across processes so that an old deletion
/// list can never unlink a freshly re-uploaded ID. An interrupted pass is
/// restartable, including after unlink but before the row was removed.
pub fn sweep(db: &mut Connection, cas: &Cas) -> Result<usize> {
    sweep_limited(db, cas, usize::MAX)
}

/// Periodic collectors yield after a bounded number of unlinks.
pub fn sweep_limited(db: &mut Connection, cas: &Cas, limit: usize) -> Result<usize> {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(cas.root.join(".gc.lock"))?;
    lock.lock()?;
    let mut count = 0;
    while count < limit {
        let ids = db
            .prepare("SELECT blob_id FROM blobs WHERE state=2 LIMIT ?")?
            .query_map([(limit - count).min(500) as i64], |r| Ok(BlobId(r.get(0)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if ids.is_empty() {
            return Ok(count);
        }
        for id in &ids {
            cas.unlink(*id)?;
        }
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut delete = tx.prepare("DELETE FROM blobs WHERE blob_id=?1 AND state=2")?;
            for id in ids {
                count += delete.execute([id.0])?;
            }
        }
        tx.commit()?;
    }
    Ok(count)
}
