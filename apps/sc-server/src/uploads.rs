use crate::{
    App, Principal,
    http::{failure, store},
    now_ms, quota,
};
use axum::{
    Extension,
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    http::{StatusCode as Status, header},
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate, params};
use sc_model::{BlobId, ChunkManifest};
use sc_protocol::{
    CHUNK_MANIFEST_LIMIT, STREAM_BUFFER, UploadPlan, UploadRequest, decode_chunks, encode_chunks,
};
use sc_storage::UPLOAD_TTL_SECS;
use std::{io::Read, sync::Arc, time::Duration};
use tokio::time::timeout;

struct Session {
    id: [u8; 16],
    blob: BlobId,
    manifest: ChunkManifest,
}

impl Session {
    // Pin even the chunks skipped by the uploader until this session expires.
    fn plan(
        &self,
        db: &Connection,
        device: sc_model::DeviceId,
        space: sc_model::SpaceId,
        expires: i64,
    ) -> anyhow::Result<UploadPlan> {
        let mut pin = db.prepare(
            "UPDATE blobs SET lease_expires_at=max(lease_expires_at,?)
            WHERE blob_id=?2 AND state=1 AND EXISTS (
                SELECT 1 FROM blob_spaces WHERE blob_id=?2 AND space_id=?3)",
        )?;
        let mut hold = db.prepare(
            "INSERT OR IGNORE INTO reservations(device_id,upload_id,blob_id,bytes) VALUES(?,?,?,?)",
        )?;
        let mut grant = db.prepare(
            "UPDATE blob_spaces SET expires_at=max(expires_at,?) WHERE space_id=? AND blob_id=?",
        )?;
        let mut missing_chunks = Vec::new();
        for (index, chunk) in self.manifest.chunks().iter().enumerate() {
            if pin.execute(params![expires, chunk.0, space.0])? == 0 {
                hold.execute(params![
                    device.0,
                    self.id,
                    chunk.0,
                    self.manifest.chunk_len(index).map(|n| n as i64)
                ])?;
                missing_chunks.push(index);
            } else {
                // Keep a zero-byte pin until completion so purging a shared
                // parent cannot remove a part already skipped by this client.
                hold.execute(params![device.0, self.id, chunk.0, 0])?;
                grant.execute(params![expires, space.0, chunk.0])?;
            }
        }
        Ok(UploadPlan {
            upload_id: self.id,
            missing_chunks,
        })
    }
}

pub(super) fn recover(tx: &rusqlite::Transaction<'_>) -> anyhow::Result<()> {
    let mut active = tx.prepare(
        "SELECT upload_id,blob_id,manifest,expires_at,device_id,space_id
         FROM uploads JOIN devices USING(device_id) WHERE NOT completed",
    )?;
    let mut rows = active.query([])?;
    while let Some(row) = rows.next()? {
        let session = Session {
            id: row.get(0)?,
            blob: BlobId(row.get(1)?),
            manifest: decode_chunks(row.get_ref(2)?.as_blob()?)?,
        };
        session.plan(
            tx,
            sc_model::DeviceId(row.get(4)?),
            sc_model::SpaceId(row.get(5)?),
            row.get(3)?,
        )?;
    }
    Ok(())
}

fn response(plan: UploadPlan) -> Result<Response, Status> {
    Ok((
        [(header::CONTENT_TYPE, "application/cbor")],
        plan.encode().map_err(|_| Status::INTERNAL_SERVER_ERROR)?,
    )
        .into_response())
}

pub async fn create(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    body: Body,
) -> Result<Response, Status> {
    let bytes = timeout(Duration::from_secs(8), to_bytes(body, CHUNK_MANIFEST_LIMIT))
        .await
        .map_err(|_| Status::REQUEST_TIMEOUT)?
        .map_err(|_| Status::PAYLOAD_TOO_LARGE)?;
    let req = UploadRequest::decode(&bytes).map_err(|_| Status::BAD_REQUEST)?;
    let quota = app.quota.clone();
    let plan = app
        .query(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            if !crate::db::writable(&tx, peer)? {
                return Ok(Err(Status::CONFLICT));
            }
            let now = now_ms() / 1000;
            quota::expire(&tx, now)?;
            let expires = now + UPLOAD_TTL_SECS;
            tx.execute(
                "DELETE FROM uploads WHERE device_id=? AND blob_id=?",
                params![peer.id.0, req.blob_id.0],
            )?;
            let id = tx.query_row(
                "INSERT INTO uploads(device_id,blob_id,manifest,expires_at) VALUES (?,?,?,?)
                 RETURNING upload_id",
                params![
                    peer.id.0,
                    req.blob_id.0,
                    encode_chunks(&req.manifest)?,
                    expires
                ],
                |r| r.get(0),
            )?;
            let session = Session {
                id,
                blob: req.blob_id,
                manifest: req.manifest,
            };
            let plan = session.plan(&tx, peer.id, peer.space, expires)?;
            if quota.available(&tx, peer.account_id)?.is_none() {
                return Ok(Err(Status::INSUFFICIENT_STORAGE));
            }
            tx.commit()?;
            Ok(Ok(plan))
        })
        .await
        .map_err(failure)??;
    response(plan)
}

/// A PUT renews only the session. Refresh older chunks once per GC pass
/// instead of updating the entire manifest for every received chunk.
pub(super) fn protect_active(tx: &rusqlite::Transaction<'_>, now: i64) -> anyhow::Result<()> {
    quota::expire(tx, now)?;
    recover(tx)?;
    Ok(())
}

fn renew(
    db: &Connection,
    peer: Principal,
    id: [u8; 16],
    now: i64,
) -> anyhow::Result<Option<(Session, i64)>> {
    let row = db
        .query_row(
            "UPDATE uploads SET expires_at=max(expires_at,?)
         WHERE upload_id=? AND device_id=? AND completed=0 AND expires_at>?
         RETURNING blob_id,manifest,expires_at",
            params![now + UPLOAD_TTL_SECS, id, peer.id.0, now],
            |r| Ok((BlobId(r.get(0)?), r.get::<_, Vec<u8>>(1)?, r.get(2)?)),
        )
        .optional()?;
    row.map(|(blob, bytes, expires)| {
        let session = Session {
            id,
            blob,
            manifest: decode_chunks(&bytes)?,
        };
        Ok((session, expires))
    })
    .transpose()
}

fn parse_id(hex: &str) -> Result<[u8; 16], Status> {
    let mut id = [0; 16];
    hex::decode_to_slice(hex, &mut id).map_err(|_| Status::BAD_REQUEST)?;
    Ok(id)
}

async fn refresh(
    app: &Arc<App>,
    peer: Principal,
    hex: &str,
) -> Result<(UploadPlan, Option<Session>), Status> {
    let id = parse_id(hex)?;
    app.query(move |db| {
        let tx = db.transaction_with_behavior(Immediate)?;
        if !crate::db::writable(&tx, peer)? {
            return Ok(None);
        }
        let now = now_ms() / 1000;
        // A completed receipt is immutable until expiry. A different device may
        // also have sealed the same object since this session was created.
        let ready = tx
            .query_row(
                "SELECT blob_id,completed FROM uploads u
             WHERE upload_id=? AND device_id=? AND expires_at>? AND (completed=1 OR EXISTS(
                 SELECT 1 FROM chunk_manifests m JOIN blobs b USING(blob_id)
                 JOIN blob_spaces s USING(blob_id)
                 WHERE m.blob_id=u.blob_id AND b.state=1 AND s.space_id=?))",
                params![id, peer.id.0, now, peer.space.0],
                |r| Ok((BlobId(r.get(0)?), r.get::<_, bool>(1)?)),
            )
            .optional()?;
        if let Some((blob, completed)) = ready {
            if !completed {
                sc_storage::begin_upload(&tx, blob, now)?;
                tx.execute("UPDATE blob_spaces SET expires_at=max(expires_at,?) WHERE space_id=? AND blob_id=?",
                    params![now+UPLOAD_TTL_SECS,peer.space.0,blob.0])?;
                tx.execute("UPDATE uploads SET completed=1 WHERE upload_id=?", [id])?;
                tx.execute("DELETE FROM reservations WHERE upload_id=?", [id])?;
            }
            tx.commit()?;
            return Ok(Some((
                UploadPlan {
                    upload_id: id,
                    missing_chunks: vec![],
                },
                None,
            )));
        }
        let Some((session, expires)) = renew(&tx, peer, id, now)? else {
            return Ok(None);
        };
        let plan = session.plan(&tx, peer.id, peer.space, expires)?;
        tx.commit()?;
        Ok(Some((plan, Some(session))))
    })
    .await
    .map_err(failure)?
    .ok_or(Status::NOT_FOUND)
}

pub async fn status(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(hex): Path<String>,
) -> Result<Response, Status> {
    let (plan, _) = refresh(&app, peer, &hex).await?;
    response(plan)
}

pub async fn chunk(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path((hex, index)): Path<(String, usize)>,
    req: Request,
) -> Result<Status, Status> {
    let id = parse_id(&hex)?;
    let (session, _) = app
        .query(move |db| renew(db, peer, id, now_ms() / 1000))
        .await
        .map_err(failure)?
        .ok_or(Status::NOT_FOUND)?;
    let len = session
        .manifest
        .chunk_len(index)
        .ok_or(Status::BAD_REQUEST)?;
    store(
        &app,
        peer,
        session.manifest.chunks()[index],
        req,
        len as usize,
        Some(id),
    )
    .await
}

pub async fn complete(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(hex): Path<String>,
) -> Result<Status, Status> {
    let (plan, session) = refresh(&app, peer, &hex).await?;
    let Some(session) = session else {
        return Ok(Status::NO_CONTENT);
    };
    if !plan.missing_chunks.is_empty() {
        return Err(Status::CONFLICT);
    }
    #[cfg(feature = "test-barriers")]
    app.complete_upload.reached().await;
    let permit = app
        .verifiers
        .clone()
        .try_acquire_owned()
        .map_err(|_| Status::SERVICE_UNAVAILABLE)?;
    let cas = app.cas.clone();
    // The logical ID hashes the original byte stream. Never hash a list of IDs.
    let session = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let deadline = std::time::Instant::now()
            + Duration::from_secs(30 + session.manifest.size() / (40 * 1024 * 1024));
        let mut hash = blake3::Hasher::new();
        let mut buf = [0; STREAM_BUFFER];
        for (i, chunk) in session.manifest.chunks().iter().enumerate() {
            if std::time::Instant::now() > deadline {
                return Err(Status::REQUEST_TIMEOUT);
            }
            let mut file = cas.open(*chunk).map_err(|_| Status::CONFLICT)?;
            let len = file
                .metadata()
                .map_err(|_| Status::INTERNAL_SERVER_ERROR)?
                .len();
            if Some(len) != session.manifest.chunk_len(i) {
                return Err(Status::UNPROCESSABLE_ENTITY);
            }
            loop {
                let n = file
                    .read(&mut buf)
                    .map_err(|_| Status::INTERNAL_SERVER_ERROR)?;
                if n == 0 {
                    break;
                }
                hash.update(&buf[..n]);
            }
        }
        if hash.finalize().as_bytes() != &session.blob.0 {
            return Err(Status::UNPROCESSABLE_ENTITY);
        }
        Ok(session)
    })
    .await
    .map_err(|_| Status::INTERNAL_SERVER_ERROR)??;
    app.query(move |db| {
        let tx = db.transaction_with_behavior(Immediate)?;
        if !crate::db::writable(&tx, peer)? {
            return Ok(Status::CONFLICT);
        }
        let now = now_ms() / 1000;
        if tx.execute(
            "UPDATE uploads SET completed=1 WHERE upload_id=? AND device_id=? AND expires_at>?",
            params![session.id, peer.id.0, now],
        )? == 0
        {
            return Ok(Status::NOT_FOUND);
        }
        sc_storage::begin_upload(&tx, session.blob, now)?;
        sc_storage::seal_in(&tx, session.blob, session.manifest.chunks())?;
        for part in session.manifest.chunks() {
            if !crate::db::sealed(&tx, peer.space, *part)? {
                return Ok(Status::CONFLICT);
            }
        }
        crate::db::grant(&tx, peer.space, session.blob, 0)?;
        tx.execute("DELETE FROM reservations WHERE upload_id=?", [session.id])?;
        tx.execute(
            "INSERT OR IGNORE INTO chunk_manifests VALUES (?,?,?)",
            params![
                session.blob.0,
                session.manifest.size() as i64,
                encode_chunks(&session.manifest)?
            ],
        )?;
        tx.commit()?;
        Ok(Status::NO_CONTENT)
    })
    .await
    .map_err(failure)
}
