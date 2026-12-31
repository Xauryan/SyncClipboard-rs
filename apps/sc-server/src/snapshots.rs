use crate::{App, Principal, db, http::failure, now_ms};
use axum::{
    Extension,
    extract::{Path, Query, State},
    http::{StatusCode as Status, header},
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, TransactionBehavior::Immediate, params};
use sc_model::{EventSeq, HeadRev, ItemId, RecordMeta, SpaceEpoch};
use sc_protocol::{Change, Snapshot, SnapshotPage, TOTAL_INLINE_LIMIT, decode_item};
use sc_storage::SnapshotLease;
use std::sync::Arc;

const TTL: i64 = 1800;
const MAX_LEASES_PER_SPACE: i64 = 8;

fn cbor(data: sc_protocol::Result<Vec<u8>>) -> Result<Response, Status> {
    Ok((
        [(header::CONTENT_TYPE, "application/cbor")],
        data.map_err(|_| Status::INTERNAL_SERVER_ERROR)?,
    )
        .into_response())
}

pub async fn create(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
) -> Result<Response, Status> {
    let snapshot = app
        .query(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            let (epoch, seq, mode) = tx.query_row(
                "SELECT space_epoch,event_seq,space_mode FROM spaces WHERE space_id=?",
                [peer.space.0],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                },
            )?;
            if (mode != 0) != peer.key_epoch.is_some() {
                return Ok(Err(Status::FORBIDDEN));
            }
            // Delete the parent leases so retries also release the old GC/log cut.
            let now = now_ms() / 1000;
            tx.execute("DELETE FROM snapshot_leases WHERE expires_at <= ?", [now])?;
            tx.execute(
                "DELETE FROM snapshot_leases WHERE lease_id IN
                 (SELECT lease_id FROM snapshots WHERE device_id=?)",
                [peer.id.0],
            )?;
            let active: i64 = tx.query_row(
                "SELECT count(*) FROM snapshots WHERE space_id=?",
                [peer.space.0],
                |r| r.get(0),
            )?;
            if active >= MAX_LEASES_PER_SPACE {
                tx.commit()?;
                return Ok(Err(Status::TOO_MANY_REQUESTS));
            }
            let cut_seq = EventSeq::try_from(seq)?;
            let lease = SnapshotLease::acquire_in(&tx, Some(peer.space), cut_seq, now + TTL)?;
            tx.execute(
                "INSERT INTO snapshots(lease_id,device_id,space_id,space_epoch) VALUES(?,?,?,?)",
                params![lease.id(), peer.id.0, peer.space.0, epoch],
            )?;
            tx.commit()?;
            Ok(Ok(Snapshot {
                snapshot_id: lease.id(),
                space_epoch: SpaceEpoch(epoch as u64),
                cut_seq,
            }))
        })
        .await
        .map_err(failure)??;
    cbor(snapshot.encode())
}

fn owned(db: &Connection, peer: Principal, id: [u8; 16]) -> anyhow::Result<Option<SnapshotLease>> {
    let now = now_ms() / 1000;
    let valid: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM snapshots JOIN spaces USING(space_id,space_epoch)
        WHERE snapshots.lease_id=? AND device_id=? AND space_id=? AND space_mode=?)",
        params![id, peer.id.0, peer.space.0, peer.key_epoch.is_some()],
        |r| r.get(0),
    )?;
    if !valid {
        return Ok(None);
    }
    match SnapshotLease::load(db, id, now) {
        Ok(lease) => Ok(Some(lease)),
        Err(sc_storage::Error::Lease) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn parse<const N: usize>(raw: &str) -> Result<[u8; N], Status> {
    let mut id = [0; N];
    hex::decode_to_slice(raw, &mut id).map_err(|_| Status::BAD_REQUEST)?;
    Ok(id)
}

#[derive(serde::Deserialize)]
pub struct Paging {
    after_item: Option<String>,
    limit: Option<usize>,
}

struct Row {
    id: ItemId,
    rev: i64,
    item: Vec<u8>,
    meta: RecordMeta,
}

/// Copy only the current page inside the transaction. No decoding, compression,
/// network I/O, or record_rev filter here. The last page also freezes Head.
fn scan(
    db: &Connection,
    peer: Principal,
    after: &[u8],
    limit: usize,
) -> anyhow::Result<(Vec<Row>, SnapshotPage)> {
    let mut stmt = db.prepare_cached(
        "SELECT record_rev,item_cbor,starred,pinned,deleted,accessed_at_ms,file_name,item_id
         FROM server_items WHERE space_id=? AND item_id>? ORDER BY item_id ASC LIMIT ?",
    )?;
    let mut rows = stmt.query(params![peer.space.0, after, limit as i64 + 1])?;
    let mut records = Vec::new();
    let mut size = 0;
    let mut last = true;
    while let Some(r) = rows.next()? {
        let bytes = r.get_ref(1)?.as_blob()?;
        // Bounding encoded item bytes also bounds total encoded inline data.
        size += bytes.len() + r.get_ref(6)?.as_str_or_null()?.map_or(0, str::len);
        if records.len() == limit || (!records.is_empty() && size > TOTAL_INLINE_LIMIT) {
            last = false;
            break;
        }
        records.push(Row {
            id: ItemId(r.get(7)?),
            rev: r.get(0)?,
            item: bytes.to_vec(),
            meta: db::read_meta(r)?,
        });
    }
    let (seq, rev, head) = db.query_row(
        "SELECT event_seq,head_rev,head_item_id FROM spaces WHERE space_id=?",
        [peer.space.0],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<[u8; 32]>>(2)?,
            ))
        },
    )?;
    Ok((
        records,
        SnapshotPage {
            rows: vec![],
            snapshot_end_seq: last.then_some(EventSeq::try_from(seq)?),
            head_rev: HeadRev(rev as u64),
            head_item_id: head.map(ItemId),
        },
    ))
}

pub async fn page(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(raw): Path<String>,
    Query(query): Query<Paging>,
) -> Result<Response, Status> {
    let id = parse(&raw)?;
    let after = query.after_item.as_deref().map(parse::<32>).transpose()?;
    let limit = query.limit.unwrap_or(500);
    if !(1..=500).contains(&limit) {
        return Err(Status::BAD_REQUEST);
    }
    #[cfg(feature = "test-barriers")]
    if after.is_some() {
        app.next_page.reached().await;
    }
    let (rows, mut page) = app
        .query(move |db| {
            let tx = db.transaction()?;
            if owned(&tx, peer, id)?.is_none() {
                return Ok(None);
            }
            let page = scan(
                &tx,
                peer,
                after.as_ref().map_or(&[], |a| a.as_slice()),
                limit,
            )?;
            tx.commit()?;
            Ok(Some(page))
        })
        .await
        .map_err(failure)?
        .ok_or(Status::GONE)?;
    let encoded = tokio::task::spawn_blocking(move || {
        for row in rows {
            let encrypted = peer
                .key_epoch
                .map(|_| sc_protocol::encrypted::Envelope::decode(&row.item))
                .transpose()?;
            page.rows.push(Change {
                op_id: encrypted.as_ref().map(|e| e.op),
                encrypted,
                event_seq: EventSeq::try_from(row.rev)?,
                item_id: row.id,
                item: if peer.key_epoch.is_none() {
                    Some(decode_item(&row.item)?)
                } else {
                    None
                },
                meta: row.meta,
            });
        }
        page.encode()
    })
    .await
    .map_err(|_| Status::INTERNAL_SERVER_ERROR)?;
    cbor(encoded)
}

pub async fn release(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(raw): Path<String>,
) -> Result<Status, Status> {
    let id = parse(&raw)?;
    app.query(move |db| {
        let tx = db.transaction_with_behavior(Immediate)?;
        let Some(lease) = owned(&tx, peer, id)? else {
            return Ok(Status::GONE);
        };
        lease.release(&tx)?;
        tx.commit()?;
        Ok(Status::NO_CONTENT)
    })
    .await
    .map_err(failure)
}

pub fn compact(
    db: &mut Connection,
    space: sc_model::SpaceId,
    through: EventSeq,
    now: i64,
) -> anyhow::Result<usize> {
    let tx = db.transaction_with_behavior(Immediate)?;
    let keep = SnapshotLease::oldest_cut_in(&tx, Some(space), now)?
        .map_or(through, |cut| cut.min(through));
    let n = tx.execute(
        "DELETE FROM server_events WHERE space_id=? AND event_seq<=?",
        params![space.0, keep.get()],
    )?;
    tx.commit()?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_model::{ClipItem, DeviceId, Mime, Payload, Representation, SpaceId};
    use std::time::Instant;

    // Measure the short SQLite read, including lease validation and the final
    // Head lookup. No CBOR work or network waits are inside this interval.
    #[test]
    fn leased_page_scan_50k() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let mut db = sc_storage::open(dir.path().join("server.db"))?;
        db::initialize(&mut db, false)?;
        let peer = Principal {
            account_id: 1,
            permissions: crate::Permissions::Manager,
            key_epoch: None,
            id: DeviceId([1; 16]),
            space: SpaceId(db.query_row("SELECT space_id FROM spaces", [], |r| r.get(0))?),
        };
        let tx = db.transaction_with_behavior(Immediate)?;
        tx.execute(
            "INSERT INTO devices VALUES(?,?,'test',zeroblob(32),NULL)",
            params![peer.id.0, peer.space.0],
        )?;
        let count = 50_000_i64;
        {
            let mut insert=tx.prepare("INSERT INTO server_items(space_id,item_id,record_rev,item_cbor,updated_at_ms,accessed_at_ms)
                VALUES(?1,?2,?3,?4,?3,?3)")?;
            for n in 1..=count {
                let clip = ClipItem {
                    representations: vec![Representation {
                        mime: Mime::Text,
                        payload: Payload::Inline(format!("历史记录 {n}").into_bytes()),
                    }],
                    title: None,
                    tags: vec![],
                };
                insert.execute(params![
                    peer.space.0,
                    clip.item_id().0,
                    n,
                    sc_protocol::encode_item(&clip)?
                ])?;
            }
        }
        tx.execute("UPDATE spaces SET event_seq=?", [count])?;
        let cut = EventSeq::try_from(count)?;
        let lease = SnapshotLease::acquire_in(&tx, Some(peer.space), cut, now_ms() / 1000 + TTL)?;
        tx.execute(
            "INSERT INTO snapshots VALUES(?,?,?,1)",
            params![lease.id(), peer.id.0, peer.space.0],
        )?;
        tx.commit()?;
        let mut times = Vec::new();
        let mut after = Vec::new();
        loop {
            let start = Instant::now();
            let tx = db.transaction()?;
            assert!(owned(&tx, peer, lease.id())?.is_some());
            let (rows, page) = scan(&tx, peer, &after, 500)?;
            tx.commit()?;
            times.push(start.elapsed());
            assert_eq!(rows.len(), 500);
            assert!(rows.windows(2).all(|r| r[0].id < r[1].id));
            assert!(rows[0].id.0.as_slice() > after.as_slice());
            after = rows[499].id.0.to_vec();
            if let Some(end) = page.snapshot_end_seq {
                assert_eq!(end, cut);
                break;
            }
        }
        assert_eq!(times.len(), 100);
        times.sort_unstable();
        eprintln!(
            "50,000 rows, 500/page, p50={:?} p95={:?} max={:?}",
            times[49], times[94], times[99]
        );
        db.execute("UPDATE snapshot_leases SET expires_at=0", [])?;
        assert!(owned(&db, peer, lease.id())?.is_none());
        sc_storage::mark(&mut db, now_ms() / 1000)?;
        assert_eq!(
            db.query_row("SELECT COUNT(*) FROM snapshots", [], |r| r.get::<_, i64>(0))?,
            0
        );
        Ok(())
    }
}
