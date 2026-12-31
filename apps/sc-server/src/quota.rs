//! Physical sizes belong to CAS objects. A grant charges that size independently
//! to every space, even if another account uploaded identical bytes earlier.
use crate::{App, Principal, db, http::failure, now_ms};
use anyhow::{Result, ensure};
use axum::http::{HeaderMap, StatusCode as Status, header};
use rusqlite::{Connection, Transaction, TransactionBehavior::Immediate, params};
use sc_model::{BlobId, EventSeq, SpaceId};
use sc_storage::Cas;
use std::{io, path::PathBuf, sync::Arc};

#[derive(Clone)]
pub(super) struct Quota {
    pub path: PathBuf,
    pub limit: Option<u64>,
}

pub(super) fn physical(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("SELECT coalesce(sum(bytes),0) FROM blob_sizes", [], |r| {
        r.get(0)
    })
}

pub(super) fn logical(db: &Connection, account: i64) -> rusqlite::Result<i64> {
    db.query_row(
        "SELECT coalesce(sum(bytes),0) FROM spaces JOIN blob_spaces USING(space_id)
        JOIN blob_sizes USING(blob_id) WHERE account_id=?",
        [account],
        |r| r.get(0),
    )
}

pub(super) fn expire(tx: &Transaction<'_>, now: i64) -> Result<()> {
    tx.execute("DELETE FROM uploads WHERE expires_at<=?", [now])?;
    tx.execute("DELETE FROM reservations WHERE expires_at<=?", [now])?;
    Ok(())
}

// Mark/sweep can keep a physical object alive for another account. Its lease
// must not extend this account's access or bill it indefinitely.
pub(super) fn expire_grants(tx: &Transaction<'_>, now: i64) -> Result<()> {
    tx.execute("WITH RECURSIVE live(space_id,blob_id) AS (
        SELECT substr(owner,1,16),blob_id FROM blob_roots WHERE length(owner)=48 AND removed_seq IS NULL
        UNION SELECT space_id,blob_id FROM blob_spaces WHERE expires_at>?
        UNION SELECT space_id,child_id FROM live JOIN blob_edges ON parent_id=live.blob_id
    ) DELETE FROM blob_spaces WHERE (space_id,blob_id) NOT IN live",[now])?;
    Ok(())
}

// Only detach the purged closure. Other live roots, independently staged
// parents and chunks of ongoing resumable uploads can share its descendants.
pub(super) fn release_purged(tx: &Transaction<'_>, sid: SpaceId, previous: EventSeq) -> Result<()> {
    tx.execute(
        "WITH RECURSIVE gone(id) AS (
         SELECT blob_id FROM blob_roots WHERE substr(owner,1,16)=?1 AND removed_seq>?2
         UNION SELECT child_id FROM gone JOIN blob_edges ON parent_id=gone.id
    ), keep(id) AS (
         SELECT blob_id FROM blob_roots WHERE substr(owner,1,16)=?1 AND removed_seq IS NULL
         UNION SELECT blob_id FROM blob_spaces WHERE space_id=?1 AND blob_id NOT IN gone
         UNION SELECT blob_id FROM reservations JOIN devices USING(device_id)
               WHERE space_id=?1 AND blob_id IS NOT NULL AND bytes=0
         UNION SELECT child_id FROM keep JOIN blob_edges ON parent_id=keep.id
    ) DELETE FROM blob_spaces WHERE space_id=?1 AND blob_id IN gone AND blob_id NOT IN keep",
        params![sid.0, previous.get()],
    )?;
    Ok(())
}

pub(super) fn rebuild(tx: &Transaction<'_>, cas: &Cas) -> Result<()> {
    let mut objects = tx.prepare(
        "SELECT b.blob_id,b.state,m.blob_id IS NOT NULL FROM blobs b
        LEFT JOIN chunk_manifests m USING(blob_id)",
    )?;
    let mut rows = objects.query([])?;
    let mut save = tx.prepare("INSERT OR REPLACE INTO blob_sizes VALUES (?,?)")?;
    while let Some(row) = rows.next()? {
        let id = BlobId(row.get(0)?);
        let bytes = if row.get::<_, bool>(2)? {
            0
        } else {
            match cas.path(id).metadata() {
                Ok(meta) => meta.len(),
                Err(e) if e.kind() == io::ErrorKind::NotFound && row.get::<_, i64>(1)? != 1 => 0,
                Err(e) => return Err(e.into()),
            }
        };
        save.execute(params![id.0, i64::try_from(bytes)?])?;
    }
    Ok(())
}

pub(super) fn recover(db: &mut Connection, cas: &Cas) -> Result<()> {
    let tx = db.transaction_with_behavior(Immediate)?;
    expire(&tx, now_ms() / 1000)?;
    // No body writer survives a server restart. Resumable transfers instead
    // retain their IDs and reclaim just the parts still missing in their space.
    tx.execute("DELETE FROM reservations", [])?;
    rebuild(&tx, cas)?;
    crate::uploads::recover(&tx)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn configured() -> Result<Option<u64>> {
    Ok(std::env::var("SC_INSTANCE_QUOTA_BYTES")
        .ok()
        .map(|n| n.parse())
        .transpose()?)
}

impl Quota {
    // Caller holds BEGIN IMMEDIATE. A globally known digest never buys
    // admission: only grants already visible to this space can be reused.
    pub fn available(&self, tx: &Transaction<'_>, account: i64) -> Result<Option<u64>> {
        let (all, own): (i64, i64) = tx.query_row(
            "SELECT coalesce(sum(bytes),0),coalesce(sum(bytes) FILTER(WHERE account_id=?),0)
            FROM reservations JOIN devices USING(device_id) JOIN spaces USING(space_id)",
            [account],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let mut available = fs2::available_space(&self.path)?.checked_sub(all as u64);
        if let Some(cap) = self.limit {
            available = available.min(
                cap.checked_sub(physical(tx)? as u64)
                    .and_then(|n| n.checked_sub(all as u64)),
            );
        }
        if let Some(cap) = tx.query_row(
            "SELECT quota_bytes FROM accounts WHERE account_id=?",
            [account],
            |r| r.get::<_, Option<i64>>(0),
        )? {
            available = available.min(
                (cap as u64)
                    .checked_sub(logical(tx, account)? as u64)
                    .and_then(|n| n.checked_sub(own as u64)),
            );
        }
        Ok(available)
    }
}

pub(super) fn length(headers: &HeaderMap, limit: usize) -> Result<Option<u64>, Status> {
    let n = headers
        .get(header::CONTENT_LENGTH)
        .map(|v| {
            v.to_str()
                .ok()
                .and_then(|v| v.parse::<u64>().ok())
                .ok_or(Status::BAD_REQUEST)
        })
        .transpose()?;
    if n.is_some_and(|n| n > limit as u64) {
        return Err(Status::PAYLOAD_TOO_LARGE);
    }
    Ok(n)
}

pub(super) struct Ticket {
    app: Option<Arc<App>>,
    id: i64,
    upload: Option<[u8; 16]>,
    pub limit: usize,
    pub overflow: Status,
}

pub(super) async fn reserve(
    app: &Arc<App>,
    peer: Principal,
    blob: Option<BlobId>,
    length: Option<u64>,
    limit: usize,
    upload: Option<[u8; 16]>,
) -> Result<Ticket, Status> {
    let owner = app.clone();
    app.query(move |db| {
        let tx = db.transaction_with_behavior(Immediate)?;
        if !db::writable(&tx, peer)? {
            return Ok(Err(Status::CONFLICT));
        }
        let now = now_ms() / 1000;
        expire(&tx, now)?;
        let Some(available) = owner.quota.available(&tx, peer.account_id)? else {
            return Ok(Err(Status::INSUFFICIENT_STORAGE));
        };
        let mut prepaid = false;
        if let Some(id) = blob {
            if let Some(session) = upload {
                if !active_upload(&tx, peer, session, now)? {
                    return Ok(Err(Status::NOT_FOUND));
                }
                prepaid = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM reservations
                     WHERE upload_id=? AND blob_id=? AND bytes=?)",
                    params![session, id.0, length.map(|n| n as i64)],
                    |r| r.get(0),
                )?;
            }
            prepaid |= db::sealed(&tx, peer.space, id)?;
        }
        // Even a duplicate is streamed into a temporary file and verified.
        let budget = if prepaid {
            fs2::available_space(&owner.quota.path)?
        } else {
            available
        };
        if length.is_some_and(|n| n > budget) || (length.is_none() && budget == 0) {
            return Ok(Err(Status::INSUFFICIENT_STORAGE));
        }
        let bound = length.unwrap_or_else(|| budget.min(limit as u64));
        if let Some(id) = blob {
            sc_storage::begin_upload(&tx, id, now)?;
        }
        let bytes = if prepaid { 0 } else { bound as i64 };
        let id = tx.query_row(
            "INSERT INTO reservations(device_id,blob_id,bytes,expires_at)
             VALUES(?,?,?,?) RETURNING id",
            params![peer.id.0, blob.map(|b| b.0), bytes, now + 120],
            |r| r.get(0),
        )?;
        tx.commit()?;
        let overflow = if length.is_none() && bound < limit as u64 {
            Status::INSUFFICIENT_STORAGE
        } else {
            Status::PAYLOAD_TOO_LARGE
        };
        Ok(Ok(Ticket {
            app: Some(owner),
            id,
            upload,
            limit: bound as usize,
            overflow,
        }))
    })
    .await
    .map_err(failure)?
}

fn active_upload(
    tx: &Transaction<'_>,
    peer: Principal,
    session: [u8; 16],
    now: i64,
) -> rusqlite::Result<bool> {
    tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM uploads WHERE upload_id=? AND device_id=?
         AND NOT completed AND expires_at>?)",
        params![session, peer.id.0, now],
        |r| r.get(0),
    )
}

impl Drop for Ticket {
    fn drop(&mut self) {
        let Some(app) = self.app.take() else { return };
        // A cancelled request may drop its result on a worker holding the DB
        // lock. Never re-enter it here. Expiry/recovery covers runtime shutdown.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let id = self.id;
        runtime.spawn_blocking(move || {
            let db = app.db.lock().expect("database lock");
            if let Err(error) = db.execute("DELETE FROM reservations WHERE id=?", [id]) {
                eprintln!("release upload reservation: {error}");
            }
        });
    }
}

impl Ticket {
    fn consume(&self, tx: &Transaction<'_>, peer: Principal, bytes: u64) -> Result<bool> {
        ensure!(bytes <= self.limit as u64, "upload exceeds reservation");
        let now = now_ms() / 1000;
        if let Some(session) = self.upload
            && !active_upload(tx, peer, session, now)?
        {
            return Ok(false);
        }
        Ok(db::writable(tx, peer)?
            && tx.execute(
                "DELETE FROM reservations WHERE id=? AND device_id=? AND expires_at>?",
                params![self.id, peer.id.0, now],
            )? == 1)
    }

    fn release(self, tx: Transaction<'_>) -> Result<()> {
        tx.execute("DELETE FROM reservations WHERE id=?", [self.id])?;
        self.commit(tx)
    }

    fn commit(mut self, tx: Transaction<'_>) -> Result<()> {
        // A seal or commit error rolls back consume's DELETE too.
        tx.commit()?;
        self.app = None;
        Ok(())
    }
}

// Finish in the blocking writer, even if the HTTP future is dropped during
// fsync. A failed publish never grants read access to an unverified object.
pub(super) async fn write(
    app: &Arc<App>,
    peer: Principal,
    id: BlobId,
    ticket: Ticket,
    put: impl FnOnce(&Cas) -> Result<(), Status> + Send + 'static,
) -> Result<Status, Status> {
    publish(app, peer, id, ticket, put, move |tx, bytes| {
        sc_storage::seal_in(tx, id, &[])?;
        db::grant(tx, peer.space, id, bytes)?;
        Ok(Status::NO_CONTENT)
    })
    .await
}

pub(super) async fn publish(
    app: &Arc<App>,
    peer: Principal,
    id: BlobId,
    ticket: Ticket,
    put: impl FnOnce(&Cas) -> Result<(), Status> + Send + 'static,
    seal: impl FnOnce(&Transaction<'_>, u64) -> Result<Status> + Send + 'static,
) -> Result<Status, Status> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || -> Result<Result<Status, Status>> {
        let written = put(&app.cas);
        let mut db = app.db.lock().expect("database lock");
        let tx = db.transaction_with_behavior(Immediate)?;
        if let Err(status) = written {
            ticket.release(tx)?;
            return Ok(Err(status));
        }
        let bytes = app.cas.path(id).metadata()?.len();
        let status = if ticket.consume(&tx, peer, bytes)? {
            seal(&tx, bytes)?
        } else {
            Status::CONFLICT
        };
        if !status.is_success() {
            tx.execute(
                "INSERT OR REPLACE INTO blob_sizes VALUES(?,?)",
                params![id.0, i64::try_from(bytes)?],
            )?;
            ticket.release(tx)?;
            return Ok(Err(status));
        }
        ticket.commit(tx)?;
        Ok(Ok(status))
    })
    .await
    .map_err(|_| Status::INTERNAL_SERVER_ERROR)?
    .map_err(failure)?
}
