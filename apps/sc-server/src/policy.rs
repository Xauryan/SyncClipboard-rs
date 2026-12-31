use crate::{App, Principal, db, http::failure, snapshots};
use axum::{Extension, Json, extract::State, http::StatusCode as Status};
use rusqlite::{Connection, TransactionBehavior::Immediate, params};
use sc_model::{EventSeq, ItemId, SpaceId, SpacePolicy};
use std::sync::Arc;

pub(super) fn authorized(db: &Connection, peer: Principal) -> anyhow::Result<bool> {
    Ok(matches!(
        peer.permissions,
        crate::Permissions::Manager | crate::Permissions::Member
    ) && db::active(db, peer)?)
}

pub(super) fn read(db: &Connection, sid: Option<SpaceId>) -> rusqlite::Result<SpacePolicy> {
    let query = if sid.is_some() {
        "SELECT enabled,max_items,retention_days,trash_days,protect_starred,protect_pinned,policy_rev FROM space_policies WHERE space_id=?"
    } else {
        "SELECT enabled,max_items,retention_days,trash_days,protect_starred,protect_pinned,policy_rev FROM default_policy WHERE ? IS NULL"
    };
    db.query_row(query, [sid.map(|s| s.0)], |r| {
        Ok(SpacePolicy {
            enabled: r.get(0)?,
            max_items: r.get(1)?,
            retention_days: r.get(2)?,
            trash_days: r.get(3)?,
            protect_starred: r.get(4)?,
            protect_pinned: r.get(5)?,
            policy_rev: r.get(6)?,
        })
    })
}

pub(super) fn update(
    tx: &rusqlite::Transaction<'_>,
    sid: Option<SpaceId>,
    p: SpacePolicy,
) -> rusqlite::Result<Status> {
    if p.max_items == 0 || p.retention_days == 0 {
        return Ok(Status::BAD_REQUEST);
    }
    let query = if sid.is_some() {
        "UPDATE space_policies SET enabled=?,max_items=?,retention_days=?,trash_days=?,protect_starred=?,protect_pinned=?,policy_rev=policy_rev+1 WHERE space_id=? AND policy_rev=?"
    } else {
        "UPDATE default_policy SET enabled=?,max_items=?,retention_days=?,trash_days=?,protect_starred=?,protect_pinned=?,policy_rev=policy_rev+1 WHERE ? IS NULL AND policy_rev=?"
    };
    let changed = tx.execute(
        query,
        params![
            p.enabled,
            p.max_items,
            p.retention_days,
            p.trash_days,
            p.protect_starred,
            p.protect_pinned,
            sid.map(|s| s.0),
            p.policy_rev
        ],
    )?;
    Ok(if changed == 1 {
        Status::NO_CONTENT
    } else {
        Status::CONFLICT
    })
}

pub async fn get(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
) -> Result<Json<SpacePolicy>, Status> {
    app.query(move |db| {
        if !authorized(db, peer)? {
            return Ok(Err(Status::FORBIDDEN));
        }
        Ok(Ok(Json(read(db, Some(peer.space))?)))
    })
    .await
    .map_err(failure)?
}

pub async fn put(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Json(p): Json<SpacePolicy>,
) -> Result<Json<SpacePolicy>, Status> {
    app.query(move |db| {
        let tx = db.transaction_with_behavior(Immediate)?;
        if !authorized(&tx, peer)? {
            return Ok(Err(Status::FORBIDDEN));
        }
        let status = update(&tx, Some(peer.space), p)?;
        if !status.is_success() {
            return Ok(Err(status));
        }
        let result = read(&tx, Some(peer.space))?;
        tx.commit()?;
        Ok(Ok(Json(result)))
    })
    .await
    .map_err(failure)?
}

pub(super) fn maintain(db: &mut Connection, app: &App, now: i64) -> anyhow::Result<()> {
    // Keep recently expired status for polling, then discard only a bounded
    // number of spent hashes per tick.
    db.execute("DELETE FROM pairing_codes WHERE rowid IN (SELECT rowid FROM pairing_codes WHERE expires_at_ms<? LIMIT 100)",[now.saturating_sub(86_400_000)])?;
    let spaces = db
        .prepare("SELECT space_id,event_seq FROM spaces")?
        .query_map([], |r| Ok((SpaceId(r.get(0)?), r.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (sid, seq) in spaces {
        {
            let tx = db.transaction_with_behavior(Immediate)?;
            let p = read(&tx, Some(sid))?;
            if p.enabled {
                let cutoff = |days: u32| now.saturating_sub(i64::from(days) * 86_400_000);
                // Count all live records toward the cap, but only evict eligible
                // records. Trash has its own clock and does not use that budget.
                let ids=tx.prepare("WITH eligible AS (
                    SELECT item_id,deleted,updated_at_ms,accessed_at_ms FROM server_items JOIN spaces USING(space_id)
                    WHERE space_id=?1 AND head_item_id IS NOT item_id AND NOT (?2 AND starred) AND NOT (?3 AND pinned)
                ), excess AS (
                    SELECT item_id FROM eligible WHERE NOT deleted ORDER BY accessed_at_ms,item_id
                    LIMIT (SELECT min(?7,max(0,count(*)-?4)) FROM server_items WHERE space_id=?1 AND NOT deleted)
                )
                SELECT item_id FROM eligible WHERE (deleted AND updated_at_ms<=?5)
                    OR (NOT deleted AND (accessed_at_ms<=?6 OR item_id IN excess))
                    ORDER BY deleted DESC,accessed_at_ms,item_id LIMIT ?7")?
                    .query_map(params![sid.0,p.protect_starred,p.protect_pinned,p.max_items,cutoff(p.trash_days),cutoff(p.retention_days),sc_protocol::PURGE_LIMIT as i64],|r|Ok(ItemId(r.get(0)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                db::purge(tx, app, sid, None, 0, &ids, now)?;
            }
        }
        // Retain a recent tail for incremental reconnects.
        if seq > 4096 {
            snapshots::compact(db, sid, EventSeq::try_from(seq - 4096)?, now / 1000)?;
        }
    }
    Ok(())
}
