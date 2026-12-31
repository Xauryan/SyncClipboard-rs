use crate::{App, Principal, http::failure, now_ms};
use axum::{
    Extension,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::StatusCode as Status,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate, params};
use sc_model::SpaceId;
use sc_protocol::{
    CONTROL_LIMIT,
    encrypted::{EpochTransition, Identity, RECOVERY, Roster},
};
use std::{sync::Arc, time::Duration};

fn roster(db: &Connection, space: SpaceId) -> anyhow::Result<Roster> {
    let (epoch, revision) = db.query_row(
        "SELECT key_epoch,membership_rev FROM spaces WHERE space_id=?",
        [space.0],
        |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)),
    )?;
    let members = db
        .prepare(
            "SELECT signing,exchange,approved FROM devices JOIN device_keys USING(device_id)
                  WHERE space_id=? AND revoked_at IS NULL ORDER BY device_id",
        )?
        .query_map([space.0], |r| {
            let identity = Identity {
                signing: r.get(0)?,
                exchange: r.get(1)?,
            };
            Ok((identity, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Roster {
        epoch,
        revision,
        members,
    })
}

pub async fn list(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
) -> Result<Vec<u8>, Status> {
    app.query(move |db| Ok(roster(db, peer.space)?.encode()?))
        .await
        .map_err(failure)
}
pub async fn get(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(epoch): Path<u32>,
) -> Result<Vec<u8>, Status> {
    app.query(move |db| {
        Ok(db
            .query_row(
                "SELECT transition FROM epochs WHERE space_id=? AND epoch=?",
                params![peer.space.0, epoch],
                |r| r.get(0),
            )
            .optional()?)
    })
    .await
    .map_err(failure)?
    .ok_or(Status::NOT_FOUND)
}
pub async fn grant(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(epoch): Path<u32>,
) -> Result<Vec<u8>, Status> {
    app.query(move |db| {
        Ok(db
            .query_row(
                "SELECT supplement FROM grants WHERE space_id=? AND epoch=? AND device_id=?",
                params![peer.space.0, epoch, peer.id.0],
                |r| r.get(0),
            )
            .optional()?)
    })
    .await
    .map_err(failure)?
    .ok_or(Status::NOT_FOUND)
}

pub async fn submit(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    body: Body,
) -> Result<Status, Status> {
    let bytes = tokio::time::timeout(Duration::from_secs(8), to_bytes(body, CONTROL_LIMIT))
        .await
        .map_err(|_| Status::REQUEST_TIMEOUT)?
        .map_err(|_| Status::PAYLOAD_TOO_LARGE)?;
    let t = EpochTransition::decode(&bytes).map_err(|_| Status::BAD_REQUEST)?;
    let revoked = app.revoked.clone();
    app.query(move |db| {
        let result = apply(db, peer, &t, &bytes)?;
        if result == Status::NO_CONTENT
            && let Some(id) = t.revoke
        {
            let _ = revoked.send(crate::Revocation::Device(id));
        }
        Ok(result)
    })
    .await
    .map_err(failure)
}

// Validate the exact roster and chain tip under the same write lock as the
// token revocation. A losing candidate never changes either table.
pub(super) fn apply(
    db: &mut Connection,
    peer: Principal,
    t: &EpochTransition,
    bytes: &[u8],
) -> anyhow::Result<Status> {
    let tx = db.transaction_with_behavior(Immediate)?;
    if !crate::management::allowed(&tx, peer)? {
        return Ok(Status::FORBIDDEN);
    }
    let pk = tx.query_row(
        "SELECT signing FROM space_admin a JOIN device_keys k ON a.owner=k.device_id
         JOIN devices d ON d.device_id=a.owner WHERE a.space_id=? AND a.owner=? AND revoked_at IS NULL",
        params![peer.space.0, peer.id.0], |r| r.get::<_, [u8; 32]>(0),
    ).optional()?;
    let Some(pk) = pk else {
        return Ok(Status::FORBIDDEN);
    };
    let signer = ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, pk);
    if peer.space != t.space || signer.verify(&t.unsigned()?, &t.signature).is_err() {
        return Ok(Status::FORBIDDEN);
    }
    let roster = roster(&tx, peer.space)?;
    let Some(next) = t.expected_key_epoch.checked_add(1) else {
        return Ok(Status::CONFLICT);
    };
    if roster.revision != t.membership_rev
        || (!t.grant && t.expected_key_epoch != roster.epoch)
        || (t.grant && next > roster.epoch)
    {
        return Ok(Status::CONFLICT);
    }
    let anchor = if t.grant { next } else { roster.epoch };
    let previous = if anchor == 0 {
        [0; 32]
    } else {
        tx.query_row(
            "SELECT transition FROM epochs WHERE space_id=? AND epoch=?",
            params![peer.space.0, anchor],
            |r| Ok(*blake3::hash(r.get_ref(0)?.as_blob()?).as_bytes()),
        )?
    };
    if t.previous != previous {
        return Ok(Status::CONFLICT);
    }
    if t.grant {
        let [(recipient, _)] = t.boxes.as_slice() else {
            return Ok(Status::BAD_REQUEST);
        };
        if t.revoke.is_some()
            || !roster
                .members
                .iter()
                .any(|(m, active)| !active && m.device_id() == *recipient)
        {
            return Ok(Status::CONFLICT);
        }
        tx.execute(
            "INSERT OR REPLACE INTO grants VALUES(?,?,?,?)",
            params![peer.space.0, next, recipient.0, bytes],
        )?;
        let count = tx.query_row(
            "SELECT count(*) FROM grants WHERE space_id=? AND device_id=?",
            params![peer.space.0, recipient.0],
            |r| r.get::<_, u32>(0),
        )?;
        if count == roster.epoch {
            tx.execute(
                "UPDATE device_keys SET approved=1 WHERE device_id=?",
                [recipient.0],
            )?;
            tx.execute(
                "UPDATE spaces SET membership_rev=membership_rev+1 WHERE space_id=?",
                [peer.space.0],
            )?;
        }
    } else {
        if let Some(id) = t.revoke {
            let n = tx.execute(
                "UPDATE devices SET revoked_at=? WHERE space_id=? AND device_id=? AND revoked_at IS NULL",
                params![now_ms(), peer.space.0, id.0],
            )?;
            if id == peer.id || n != 1 {
                return Ok(Status::CONFLICT);
            }
        }
        let active = roster
            .members
            .iter()
            .filter(|(m, active)| *active && Some(m.device_id()) != t.revoke)
            .map(|(m, _)| m.device_id());
        let expected = std::iter::once(RECOVERY).chain(active);
        if !expected.eq(t.boxes.iter().map(|(id, _)| *id)) {
            return Ok(Status::CONFLICT);
        }
        let changed = tx.execute(
            "UPDATE spaces SET key_epoch=?,membership_rev=membership_rev+1 WHERE space_id=? AND key_epoch=?",
            params![next, peer.space.0, t.expected_key_epoch],
        )?;
        if changed != 1 {
            return Ok(Status::CONFLICT);
        }
        tx.execute(
            "INSERT INTO epochs VALUES(?,?,?)",
            params![peer.space.0, next, bytes],
        )?;
    }
    tx.commit()?;
    Ok(Status::NO_CONTENT)
}
