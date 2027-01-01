use super::*;
use std::collections::HashMap;

pub const DESKTOP_CAS_MAX_BYTES: u64 = 1024 * 1024 * 1024;
pub const ANDROID_CAS_MAX_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
pub struct CacheStats {
    pub bytes: u64,
    pub blobs: usize,
    pub cas_max_bytes: u64,
}

impl SyncCoordinator {
    pub fn cache_stats(&self) -> Result<CacheStats> {
        stats(&self.db, &self.cas, self.cas_max_bytes)
    }

    pub fn trim_cache(&mut self, target_bytes: u64, now_ms: i64) -> Result<CacheStats> {
        trim(
            &mut self.db,
            &self.cas,
            self.vault.as_ref(),
            target_bytes,
            now_ms,
        )?;
        self.cache_stats()
    }
}

fn stats(db: &Connection, cas: &Cas, cas_max_bytes: u64) -> Result<CacheStats> {
    let blobs = sc_storage::cached_blobs(db, cas)?;
    Ok(CacheStats {
        bytes: blobs.iter().map(|(_, len)| len).sum(),
        blobs: blobs.len(),
        cas_max_bytes,
    })
}

/// Client-only GC. All spaces sharing this database must agree before an
/// object can be evicted. Sealed profiles have no plaintext type column.
fn trim(
    db: &mut Connection,
    cas: &Cas,
    vault: Option<&vault::Vault>,
    target: u64,
    now_ms: i64,
) -> Result<()> {
    let now = now_ms / 1000;
    // Size immutable objects before taking the writer lock. Recheck
    // ownership, state and all leases inside the eviction transaction.
    let sizes: HashMap<_, _> = sc_storage::cached_blobs(db, cas)?.into_iter().collect();
    let mut bytes: u64 = sizes.values().sum();
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    super::release_orphans(&tx)?;
    if bytes > target {
        let media = if vault.is_none() {
            " AND min(i.kind IN (1,2) AND i.is_tree=0)=1"
        } else {
            ""
        };
        let mut candidates = tx.prepare(&format!(
            "SELECT r.blob_id FROM blob_roots r
             LEFT JOIN client_items i ON i.item_id=r.owner
             GROUP BY r.blob_id
             HAVING count(i.record_rev)=count(*) AND min(i.record_rev)>0
             AND max(EXISTS(SELECT 1 FROM pending_ops p WHERE p.item_id=r.owner))=0
             AND max(EXISTS(SELECT 1 FROM client_space_state s WHERE s.head_item_id=r.owner))=0
             {media} ORDER BY max(i.accessed_at_ms),r.blob_id"
        ))?;
        let ids = candidates
            .query_map([], |r| Ok(BlobId(r.get(0)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let before = bytes;
        let mut owners = tx.prepare("SELECT owner FROM blob_roots WHERE blob_id=?")?;
        'candidate: for id in ids {
            if bytes <= target {
                break;
            }
            if cas.is_leased(id) {
                continue;
            }
            if let Some(vault) = vault {
                // Keep the type private even in the quota index. Large text
                // may have a stream too and is not an evictable media blob.
                for owner in owners.query_map([id.0], |r| Ok(ItemId(r.get(0)?)))? {
                    let (item, _) = vault.read(&tx, owner?)?;
                    if !item
                        .representations
                        .iter()
                        .any(|r| r.mime.compressed_media() || r.mime == Mime::File)
                    {
                        continue 'candidate;
                    }
                }
            }
            if let Some(len) = sizes.get(&id)
                && sc_storage::detach_cached(&tx, id, now)?
            {
                bytes = bytes.saturating_sub(*len);
            }
        }
        if bytes < before {
            tx.execute(
                "UPDATE client_space_state SET history_revision=history_revision+1",
                [],
            )?;
        }
    }
    sc_storage::mark_client_in(&tx, cas, now)?;
    tx.commit()?;
    sc_storage::sweep(db, cas)?;
    Ok(())
}
