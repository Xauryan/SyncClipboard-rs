use crate::{Cas, Result};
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
    mark_with_readers(tx, now, &[])
}

/// A purge can retire the last durable root while an export is still
/// reading. Include the client's live readers in the same reachability pass.
pub fn mark_client_in(tx: &rusqlite::Transaction<'_>, cas: &Cas, now: i64) -> Result<usize> {
    mark_with_readers(tx, now, &cas.active_readers())
}

fn mark_with_readers(
    tx: &rusqlite::Transaction<'_>,
    now: i64,
    readers: &[BlobId],
) -> Result<usize> {
    tx.execute("DELETE FROM snapshot_leases WHERE expires_at<=?1", [now])?;
    // A 48-byte server owner starts with its space. Local owners share
    // the NULL lease scope, including stores created before spaces existed.
    tx.execute(
        "DELETE FROM blob_roots WHERE removed_seq IS NOT NULL AND NOT EXISTS (
        SELECT 1 FROM snapshot_leases WHERE space_id IS
        CASE WHEN length(owner)=48 THEN substr(owner,1,16) END AND cut_seq<removed_seq)",
        [],
    )?;
    let pinned = if readers.is_empty() {
        String::new()
    } else {
        format!(
            " OR blob_id IN ({})",
            std::iter::repeat_n("?", readers.len())
                .collect::<Vec<_>>()
                .join(",")
        )
    };
    let args = std::iter::once(&now as &dyn rusqlite::ToSql)
        .chain(readers.iter().map(|id| &id.0 as &dyn rusqlite::ToSql));
    let count = tx.execute(
        &format!(
            "WITH RECURSIVE live(id) AS (
             SELECT blob_id FROM blob_roots
             UNION SELECT blob_id FROM blobs WHERE (lease_expires_at>?1{pinned}) AND state<>2
             UNION SELECT child_id FROM blob_edges JOIN live ON parent_id=live.id
         )
         UPDATE blobs SET state=2 WHERE state<>2 AND blob_id NOT IN (SELECT id FROM live)"
        ),
        rusqlite::params_from_iter(args),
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

/// Count actual CAS bytes by database identity. Temporary downloads and
/// already missing files do not contribute to the published cache.
pub fn cached_blobs(db: &Connection, cas: &Cas) -> Result<Vec<(BlobId, u64)>> {
    let mut result = Vec::new();
    let mut stmt = db.prepare("SELECT blob_id FROM blobs WHERE state=1")?;
    for row in stmt.query_map([], |r| Ok(BlobId(r.get(0)?)))? {
        let id = row?;
        match cas.path(id).metadata() {
            Ok(m) if m.is_file() => result.push((id, m.len())),
            Ok(_) => return Err(crate::Error::State),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(result)
}

/// Detach only independent blobs. Keep shared graph nodes, active upload
/// leases and roots retained by a snapshot. The caller owns the writer lock
/// and checks every owner, then runs mark_in before committing.
pub fn detach_cached(tx: &rusqlite::Transaction<'_>, id: BlobId, now: i64) -> Result<bool> {
    Ok(tx.execute(
        "DELETE FROM blob_roots WHERE blob_id=?1
         AND EXISTS(SELECT 1 FROM blobs WHERE blob_id=?1 AND state=1 AND lease_expires_at<=?2)
         AND NOT EXISTS(SELECT 1 FROM blob_edges WHERE child_id=?1 OR parent_id=?1)
         AND NOT EXISTS(SELECT 1 FROM blob_roots WHERE blob_id=?1 AND removed_seq IS NOT NULL)
         AND NOT EXISTS(SELECT 1 FROM snapshot_leases WHERE expires_at>?2)",
        rusqlite::params![id.0, now],
    )? != 0)
}
