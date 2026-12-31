use crate::{
    App, Device,
    http::{failure, store},
    now_ms,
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
    fn plan(&self, db: &Connection, peer: Device, expires: i64) -> anyhow::Result<UploadPlan> {
        let mut pin = db.prepare(
            "UPDATE blobs SET lease_expires_at=max(lease_expires_at,?)
            WHERE blob_id=?2 AND state=1 AND EXISTS (
                SELECT 1 FROM blob_spaces WHERE blob_id=?2 AND space_id=?3)",
        )?;
        let mut missing_chunks = Vec::new();
        for (index, chunk) in self.manifest.chunks().iter().enumerate() {
            if pin.execute(params![expires, chunk.0, peer.space.0])? == 0 {
                missing_chunks.push(index);
            }
        }
        Ok(UploadPlan {
            upload_id: self.id,
            missing_chunks,
        })
    }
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
    Extension(peer): Extension<Device>,
    body: Body,
) -> Result<Response, Status> {
    let bytes = timeout(Duration::from_secs(8), to_bytes(body, CHUNK_MANIFEST_LIMIT))
        .await
        .map_err(|_| Status::REQUEST_TIMEOUT)?
        .map_err(|_| Status::PAYLOAD_TOO_LARGE)?;
    let req = UploadRequest::decode(&bytes).map_err(|_| Status::BAD_REQUEST)?;
    let plan = app
        .query(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            if !crate::db::writable(&tx, peer)? {
                return Ok(None);
            }
            let expires = now_ms() / 1000 + UPLOAD_TTL_SECS;
            let id = tx.query_row(
                "INSERT INTO uploads(device_id,blob_id,manifest,expires_at) VALUES (?,?,?,?)
                 ON CONFLICT(device_id,blob_id) DO UPDATE SET upload_id=randomblob(16),
                 manifest=excluded.manifest,expires_at=excluded.expires_at,completed=0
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
            let plan = session.plan(&tx, peer, expires)?;
            tx.commit()?;
            Ok(Some(plan))
        })
        .await
        .map_err(failure)?
        .ok_or(Status::CONFLICT)?;
    response(plan)
}

/// A PUT renews only the session. Refresh older chunks once per GC pass
/// instead of updating the entire manifest for every received chunk.
pub(super) fn protect_active(tx: &rusqlite::Transaction<'_>, now: i64) -> anyhow::Result<()> {
    tx.execute("DELETE FROM uploads WHERE expires_at<=?", [now])?;
    let mut active = tx.prepare("SELECT manifest,expires_at,space_id FROM uploads JOIN devices USING(device_id) WHERE completed=0")?;
    let mut rows = active.query([])?;
    let mut pin = tx.prepare(
        "UPDATE blobs SET lease_expires_at=?1
         WHERE blob_id=?2 AND state=1 AND lease_expires_at<?1
         AND EXISTS(SELECT 1 FROM blob_spaces WHERE blob_id=?2 AND space_id=?3)",
    )?;
    while let Some(row) = rows.next()? {
        let manifest = decode_chunks(row.get_ref(0)?.as_blob()?)?;
        let expires: i64 = row.get(1)?;
        let space: [u8; 16] = row.get(2)?;
        for chunk in manifest.chunks() {
            pin.execute(params![expires, chunk.0, space])?;
        }
    }
    Ok(())
}

fn renew(
    db: &Connection,
    peer: Device,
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
    peer: Device,
    hex: &str,
) -> Result<(UploadPlan, Option<Session>), Status> {
    let id = parse_id(hex)?;
    app.query(move |db| {
        let tx = db.transaction_with_behavior(Immediate)?;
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
                tx.execute("UPDATE uploads SET completed=1 WHERE upload_id=?", [id])?;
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
        let plan = session.plan(&tx, peer, expires)?;
        tx.commit()?;
        Ok(Some((plan, Some(session))))
    })
    .await
    .map_err(failure)?
    .ok_or(Status::NOT_FOUND)
}

pub async fn status(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Device>,
    Path(hex): Path<String>,
) -> Result<Response, Status> {
    let (plan, _) = refresh(&app, peer, &hex).await?;
    response(plan)
}

pub async fn chunk(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Device>,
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
        Some(len),
    )
    .await
}

pub async fn complete(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Device>,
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
        crate::db::grant(&tx, peer.space, session.blob)?;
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
