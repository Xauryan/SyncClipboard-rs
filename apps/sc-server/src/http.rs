use crate::{App, Principal, bridge, download::download, now_ms, uploads, ws};
use crate::{Permissions, management, quota, snapshots};
use axum::{
    Extension, Router,
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    http::{StatusCode as Status, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use futures_util::{TryStreamExt, stream::try_unfold};
use http_body_util::{BodyExt, LengthLimitError, Limited};
use rusqlite::{OptionalExtension, TransactionBehavior::Immediate, params};
use sc_model::{BlobId, DeviceId};
use sc_protocol::{BLOB_LIMIT, PAIR_LIMIT, PairRequest, PairResponse};
use std::{
    collections::{HashMap, VecDeque},
    io,
    net::IpAddr,
    sync::Arc,
    time::Duration,
};
use tokio::time::{Instant, timeout, timeout_at};
use tokio_util::io::{StreamReader, SyncIoBridge};

pub fn routes(app: Arc<App>) -> Router {
    Router::new()
        .route(
            "/v1/policy",
            get(crate::policy::get).put(crate::policy::put),
        )
        .route("/v1/capabilities", get(management::capabilities))
        .route("/v1/invitations", post(management::issue))
        .route(
            "/v1/invitations/{id}",
            get(management::status).delete(management::cancel),
        )
        .route("/v1/devices", get(management::devices))
        .route(
            "/v1/devices/push-token",
            put(crate::push::register)
                .delete(crate::push::unregister)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        )
        .route(
            "/v1/devices/{id}",
            axum::routing::delete(management::remove),
        )
        .route("/v1/connect", get(ws::connect))
        .route(
            "/v1/epochs",
            get(crate::epochs::list).post(crate::epochs::submit),
        )
        .route("/v1/epochs/{epoch}", get(crate::epochs::get))
        .route("/v1/epochs/{epoch}/grant", get(crate::epochs::grant))
        .route("/v1/cipher/blobs/{id}", get(download).put(upload))
        .route("/v1/cipher/uploads", post(uploads::create))
        .route("/v1/cipher/uploads/{id}", get(uploads::status))
        .route(
            "/v1/cipher/uploads/{id}/chunks/{index}",
            put(uploads::chunk),
        )
        .route("/v1/cipher/uploads/{id}/complete", post(uploads::complete))
        .route("/v1/snapshots", post(snapshots::create))
        .route("/v1/snapshots/{id}/page", get(snapshots::page))
        .route(
            "/v1/snapshots/{id}",
            axum::routing::delete(snapshots::release),
        )
        .route("/v1/devices/{id}/revoke", post(revoke))
        .route("/v1/blobs/{id}", get(download).put(upload))
        .route("/v1/blobs/have", post(crate::trees::have))
        .route("/v1/trees/{id}", put(crate::trees::seal_tree))
        .route("/v1/trees/{id}/chunks", put(crate::trees::seal_chunks))
        .route("/v1/trees/{id}/plan", post(crate::trees::plan))
        .route("/v1/uploads", post(uploads::create))
        .route("/v1/uploads/{id}", get(uploads::status))
        .route("/v1/uploads/{id}/chunks/{index}", put(uploads::chunk))
        .route("/v1/uploads/{id}/complete", post(uploads::complete))
        .route("/v1/devices/bridge-token", post(bridge::issue))
        .route("/bridge/v1/current", get(bridge::current))
        .route("/bridge/v1/attachments/{id}", get(bridge::attachment))
        .route("/bridge/v1/clipboard", post(bridge::append))
        .route_layer(middleware::from_fn_with_state(app.clone(), authorize))
        .route("/v1/devices/pair", post(pair))
        .layer(middleware::from_fn(|req: Request, next: Next| async move {
            if req.headers().contains_key(header::ORIGIN) {
                Status::FORBIDDEN.into_response()
            } else {
                next.run(req).await
            }
        }))
        .with_state(app)
}

pub(super) fn failure(error: anyhow::Error) -> Status {
    match error.downcast_ref::<sc_storage::Error>() {
        Some(sc_storage::Error::Deleting) => Status::SERVICE_UNAVAILABLE,
        Some(sc_storage::Error::Digest) => Status::UNPROCESSABLE_ENTITY,
        Some(sc_storage::Error::Io(e)) if e.kind() == io::ErrorKind::FileTooLarge => {
            Status::PAYLOAD_TOO_LARGE
        }
        Some(sc_storage::Error::Io(e)) if e.kind() == io::ErrorKind::TimedOut => {
            Status::REQUEST_TIMEOUT
        }
        _ => {
            eprintln!("server: {error}");
            Status::INTERNAL_SERVER_ERROR
        }
    }
}

async fn authorize(
    State(app): State<Arc<App>>,
    mut request: Request,
    next: Next,
) -> Result<Response, Status> {
    let token = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
        .ok_or(Status::UNAUTHORIZED)?;
    let mut raw = [0; 32];
    hex::decode_to_slice(token, &mut raw).map_err(|_| Status::UNAUTHORIZED)?;
    let hash = *blake3::hash(&raw).as_bytes();
    let path = request.uri().path();
    let bridge = path.starts_with("/bridge/");
    let plain_data = bridge
        || path.starts_with("/v1/trees/")
        || path.starts_with("/v1/blobs/")
        || path.starts_with("/v1/uploads");
    let device = app
        .query(move |db| {
            Ok(db
                .query_row(
                    "SELECT d.device_id,d.space_id,s.account_id,s.space_mode,s.key_epoch,
                b.device_id IS NOT NULL,k.approved,a.owner IS d.device_id
             FROM devices d JOIN spaces s USING(space_id) JOIN accounts USING(account_id)
             LEFT JOIN bridge_devices b USING(device_id) LEFT JOIN device_keys k USING(device_id)
             LEFT JOIN space_admin a USING(space_id)
             WHERE token_hash=? AND revoked_at IS NULL AND NOT disabled",
                    [hash],
                    |r| {
                        let encrypted = r.get::<_, bool>(3)?;
                        let permissions = if r.get(5)? {
                            Permissions::Bridge
                        } else if !encrypted || r.get(7)? {
                            Permissions::Manager
                        } else if r.get::<_, Option<bool>>(6)? == Some(true) {
                            Permissions::Member
                        } else {
                            Permissions::Pending
                        };
                        Ok(Principal {
                            account_id: r.get(2)?,
                            permissions,
                            key_epoch: if encrypted { Some(r.get(4)?) } else { None },
                            id: DeviceId(r.get(0)?),
                            space: sc_model::SpaceId(r.get(1)?),
                        })
                    },
                )
                .optional()?)
        })
        .await
        .map_err(failure)?
        .ok_or(Status::UNAUTHORIZED)?;
    let cipher = path.starts_with("/v1/cipher/");
    let management = path.starts_with("/v1/epochs");
    let encrypted = device.key_epoch.is_some();
    if (device.permissions == Permissions::Bridge) != bridge
        || ((plain_data || path == "/v1/devices/bridge-token" || path.ends_with("/revoke"))
            && encrypted)
        || ((cipher || management) && !encrypted)
        || (!management && device.permissions == Permissions::Pending)
        || (cipher && request.headers().contains_key("x-local-peer-hint"))
    {
        return Err(Status::FORBIDDEN);
    }
    if cipher
        && matches!(
            *request.method(),
            axum::http::Method::POST | axum::http::Method::PUT
        )
        && (device.key_epoch == Some(0)
            || request
                .headers()
                .get("x-key-epoch")
                .and_then(|s| s.to_str().ok()?.parse().ok())
                != device.key_epoch)
    {
        return Err(Status::CONFLICT);
    }
    request.extensions_mut().insert(device);
    Ok(next.run(request).await)
}

#[derive(Default)]
pub(super) struct PairingLimit(HashMap<IpAddr, VecDeque<Instant>>);

impl PairingLimit {
    fn bucket(ip: IpAddr) -> IpAddr {
        match ip.to_canonical() {
            IpAddr::V6(v6) => IpAddr::V6((v6.to_bits() & (u128::MAX << 64)).into()),
            v4 => v4,
        }
    }

    pub(super) fn succeeded(&mut self, ip: IpAddr, started: Instant) {
        if let Some(attempts) = self.0.get_mut(&Self::bucket(ip))
            && let Some(i) = attempts.iter().position(|t| *t == started)
        {
            attempts.remove(i);
        }
    }

    pub(super) fn attempt(&mut self, ip: IpAddr, now: Instant) -> Result<(), Status> {
        let key = Self::bucket(ip);
        self.0.retain(|_, attempts| {
            while attempts
                .front()
                .is_some_and(|t| now.duration_since(*t) >= Duration::from_secs(60))
            {
                attempts.pop_front();
            }
            !attempts.is_empty()
        });
        if self.0.len() >= 1024 && !self.0.contains_key(&key) {
            return Err(Status::TOO_MANY_REQUESTS);
        }
        let attempts = self.0.entry(key).or_default();
        if attempts.len() >= 5 {
            return Err(Status::TOO_MANY_REQUESTS);
        }
        attempts.push_back(now);
        Ok(())
    }
}

async fn pair(
    State(app): State<Arc<App>>,
    Extension(ip): Extension<IpAddr>,
    body: Body,
) -> Result<Response, Status> {
    app.attempts
        .lock()
        .expect("pairing rate limit")
        .attempt(ip, Instant::now())?;
    let data = timeout(Duration::from_secs(8), to_bytes(body, PAIR_LIMIT))
        .await
        .map_err(|_| Status::REQUEST_TIMEOUT)?
        .map_err(|_| Status::PAYLOAD_TOO_LARGE)?;
    let req = PairRequest::decode(&data).map_err(|_| Status::BAD_REQUEST)?;
    if req.recovery.is_some() && req.identity.is_none() {
        return Err(Status::FORBIDDEN);
    }
    let local = ip.to_canonical().is_loopback() || ip.to_canonical() == app.listen_ip;
    let reply = app
        .query(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            if tx.execute(
                "UPDATE pairing_codes SET consumed_at_ms=?3 WHERE space_id=?1 AND code_hash=?2
                AND expires_at_ms>?3 AND consumed_at_ms IS NULL AND revoked_at_ms IS NULL
                AND (purpose='join' OR ?5)
                AND EXISTS(SELECT 1 FROM spaces JOIN accounts USING(account_id) WHERE space_id=?1 AND space_mode=?4 AND NOT disabled)
                AND (issued_by IS NULL OR EXISTS(SELECT 1 FROM devices WHERE device_id=issued_by AND revoked_at IS NULL AND space_id=?1))",
                params![req.space_id.0, blake3::hash(&req.code).as_bytes(), now_ms(),req.identity.is_some(),local],
            )? == 0
            {
                return Ok(None);
            }
            let mut reply = PairResponse {
                device_id: DeviceId([0; 16]),
                token: [0; 32],
            };
            if let Some(key) = req.identity {
                let (has_owner,n) = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM space_admin WHERE space_id=?1),count(*) FROM devices WHERE space_id=?1 AND revoked_at IS NULL",
                    [req.space_id.0], |r| Ok((r.get::<_,bool>(0)?,r.get::<_,u32>(1)?)),
                )?;
                reply.device_id = key.device_id();
                if has_owner == req.recovery.is_some()
                    || n as usize >= sc_protocol::encrypted::MAX_MEMBERS
                    || reply.device_id == sc_protocol::encrypted::RECOVERY
                    || tx.query_row("SELECT EXISTS(SELECT 1 FROM devices WHERE device_id=?)",
                        [reply.device_id.0],|r|r.get::<_,bool>(0))?
                {
                    return Ok(None);
                }
            } else {
                getrandom::fill(&mut reply.device_id.0)?;
            }
            getrandom::fill(&mut reply.token)?;
            tx.execute(
                "INSERT INTO devices VALUES (?,?,?,?,NULL)",
                params![
                    reply.device_id.0,
                    req.space_id.0,
                    if req.identity.is_some() { "encrypted" } else { &req.name },
                    blake3::hash(&reply.token).as_bytes()
                ],
            )?;
            if let Some(i) = req.identity {
                tx.execute(
                    "INSERT INTO device_keys VALUES (?,?,?,?)",
                    params![reply.device_id.0, i.signing, i.exchange, req.recovery.is_some()],
                )?;
                if let Some(pk) = req.recovery {
                    tx.execute(
                        "INSERT INTO space_admin VALUES(?,?,?)",
                        params![req.space_id.0, reply.device_id.0, pk],
                    )?;
                }
            }
            tx.execute(
                "UPDATE spaces SET membership_rev=membership_rev+1 WHERE space_id=?",
                [req.space_id.0],
            )?;
            tx.commit()?;
            Ok(Some(reply.encode()?))
        })
        .await
        .map_err(failure)?
        .ok_or(Status::UNAUTHORIZED)?;
    Ok((
        [
            (header::CONTENT_TYPE, "application/cbor"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        reply,
    )
        .into_response())
}

pub(super) async fn revoke(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(hex): Path<String>,
) -> Result<Status, Status> {
    let mut id = DeviceId([0; 16]);
    hex::decode_to_slice(hex, &mut id.0).map_err(|_| Status::BAD_REQUEST)?;
    let revoked = app.revoked.clone();
    app.query(move |db| {
        let tx = db.transaction_with_behavior(Immediate)?;
        if !management::allowed(&tx, peer)? {
            return Ok(Status::FORBIDDEN);
        }
        if !revoke_in(&tx, peer.space, id)? {
            return Ok(Status::NOT_FOUND);
        }
        tx.commit()?;
        let _ = revoked.send(crate::Revocation::Device(id));
        Ok(Status::NO_CONTENT)
    })
    .await
    .map_err(failure)
}

pub(super) fn revoke_in(
    tx: &rusqlite::Transaction<'_>,
    space: sc_model::SpaceId,
    id: DeviceId,
) -> anyhow::Result<bool> {
    if tx.execute(
        "UPDATE devices SET revoked_at=? WHERE space_id=? AND device_id=? AND revoked_at IS NULL",
        params![now_ms(), space.0, id.0],
    )? == 0
    {
        return Ok(false);
    }
    tx.execute(
        "UPDATE spaces SET membership_rev=membership_rev+1 WHERE space_id=?",
        [space.0],
    )?;
    Ok(true)
}

pub(super) fn blob(s: &str) -> Result<BlobId, Status> {
    Ok(BlobId(
        blake3::Hash::from_hex(s)
            .map_err(|_| Status::BAD_REQUEST)?
            .into(),
    ))
}

async fn upload(
    State(app): State<Arc<App>>,
    Extension(device): Extension<Principal>,
    Path(hex): Path<String>,
    request: Request,
) -> Result<Status, Status> {
    let id = blob(&hex)?;
    let mut hints = request.headers().get_all("x-local-peer-hint").iter();
    if let Some(hint) = hints.next() {
        if hint != "1" || hints.next().is_some() {
            return Err(Status::BAD_REQUEST);
        }
        let Some(peer) = app.peer.clone() else {
            return Err(Status::PRECONDITION_FAILED);
        };
        if !cfg!(unix)
            || device.space != app.space
            || !request
                .extensions()
                .get::<IpAddr>()
                .is_some_and(|ip| ip.to_canonical().is_loopback())
        {
            return Err(Status::PRECONDITION_FAILED);
        }
        let size = peer
            .path(id)
            .symlink_metadata()
            .map_err(|_| Status::PRECONDITION_FAILED)?
            .len();
        if size > BLOB_LIMIT as u64 {
            return Err(Status::PRECONDITION_FAILED);
        }
        let ticket = quota::reserve(&app, device, Some(id), Some(size), BLOB_LIMIT, None).await?;
        return quota::write(&app, device, id, ticket, move |cas| {
            cas.link_or_copy_blob(&peer, id, true)
                .map(|_| ())
                .map_err(|_| Status::PRECONDITION_FAILED)
        })
        .await;
    }
    store(&app, device, id, request, BLOB_LIMIT, None).await
}

pub(super) async fn store(
    app: &Arc<App>,
    device: Principal,
    id: BlobId,
    request: Request,
    limit: usize,
    upload: Option<[u8; 16]>,
) -> Result<Status, Status> {
    let declared = quota::length(request.headers(), limit)?;
    if upload.is_some() && declared.is_some_and(|n| n != limit as u64) {
        return Err(Status::UNPROCESSABLE_ENTITY);
    }
    let exact = upload.map(|_| limit as u64).or(declared);
    let ticket = quota::reserve(app, device, Some(id), exact, limit, upload).await?;
    let overflow = ticket.overflow;
    let stream = Limited::new(request.into_body(), ticket.limit)
        .into_data_stream()
        .map_err(|e| {
            if e.is::<LengthLimitError>() {
                io::Error::from(io::ErrorKind::FileTooLarge)
            } else {
                io::Error::other(e)
            }
        });
    // The blocking CAS writer can outlive this handler. Bound its reads directly.
    let deadline = Instant::now() + Duration::from_secs(30);
    let timed = try_unfold((stream, 0_u64), move |(mut stream, count)| async move {
        let next = timeout_at(deadline, stream.try_next()).await??;
        if next.is_none() && exact.is_some_and(|n| n != count) {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        Ok::<_, io::Error>(next.map(|chunk| {
            let total = count + chunk.len() as u64;
            (chunk, (stream, total))
        }))
    });
    let reader = SyncIoBridge::new(StreamReader::new(Box::pin(timed)));
    quota::write(app, device, id, ticket, move |cas| {
        cas.put(id, reader).map_err(|e| match e {
            sc_storage::Error::Io(e) if e.kind() == io::ErrorKind::FileTooLarge => overflow,
            sc_storage::Error::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof => {
                Status::UNPROCESSABLE_ENTITY
            }
            e => failure(e.into()),
        })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db, run_server};
    use axum::body::Bytes;
    use futures_util::stream;
    use tokio::time::{advance, pause, resume};

    #[test]
    fn ipv6_quota_is_shared_within_a_prefix() -> anyhow::Result<()> {
        let mut limit = PairingLimit::default();
        let now = Instant::now();
        for tail in 1..=5 {
            assert_eq!(
                limit.attempt(format!("2001:db8:1:2::{tail}").parse()?, now),
                Ok(())
            );
        }
        let sixth = "2001:db8:1:2:ffff::1".parse()?;
        assert_eq!(limit.attempt(sixth, now), Err(Status::TOO_MANY_REQUESTS));
        assert_eq!(limit.attempt("2001:db8:1:3::1".parse()?, now), Ok(()));
        assert_eq!(limit.attempt(sixth, now + Duration::from_secs(60)), Ok(()));
        Ok(())
    }

    #[test]
    fn full_table_preserves_existing_quotas_and_reclaims_expired_buckets() {
        let mut limit = PairingLimit::default();
        let now = Instant::now();
        let ip = |n: u32| IpAddr::V4(n.into());
        for n in 0..1024 {
            assert_eq!(limit.attempt(ip(n), now), Ok(()));
        }
        assert_eq!(limit.attempt(ip(1024), now), Err(Status::TOO_MANY_REQUESTS));
        assert_eq!(limit.attempt(ip(1), now), Ok(()));
        assert_eq!(
            limit.attempt(ip(1024), now + Duration::from_secs(60)),
            Ok(())
        );
        assert_eq!(limit.0.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_pair_body_returns_408() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let server = run_server(dir.path().join("server"), "127.0.0.1:0".parse()?).await?;
        let body = Body::from_stream(stream::pending::<io::Result<Bytes>>());
        let response = pair(
            State(server.app.clone()),
            Extension("127.0.0.1".parse()?),
            body,
        );
        let start = Instant::now();
        assert_eq!(
            timeout(Duration::from_secs(9), response).await?.err(),
            Some(Status::REQUEST_TIMEOUT)
        );
        assert_eq!(start.elapsed(), Duration::from_secs(8));
        Ok(())
    }

    #[tokio::test]
    async fn upload_uses_one_deadline_across_chunks() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let server = run_server(dir.path().join("server"), "127.0.0.1:0".parse()?).await?;
        let id = BlobId::digest(b"data");
        let (send, rx) = tokio::sync::mpsc::unbounded_channel::<Bytes>();
        let (polled, mut waiting) = tokio::sync::mpsc::unbounded_channel();
        let body = Body::from_stream(stream::unfold(rx, move |mut rx| {
            let _ = polled.send(());
            async move { rx.recv().await.map(|chunk| (Ok::<_, io::Error>(chunk), rx)) }
        }));
        let space = server.app.space;
        server
            .app
            .query(move |db| {
                db.execute(
                    "INSERT INTO devices VALUES(?,?,'test',zeroblob(32),NULL)",
                    params![[1u8; 16], space.0],
                )?;
                Ok(())
            })
            .await?;
        let request = tokio::spawn(upload(
            State(server.app.clone()),
            Extension(Principal {
                account_id: 1,
                permissions: crate::Permissions::Manager,
                key_epoch: None,
                id: DeviceId([1; 16]),
                space,
            }),
            Path(hex::encode(id.0)),
            Request::new(body),
        ));
        assert_eq!(waiting.recv().await, Some(()));
        pause();
        advance(Duration::from_secs(20)).await;
        send.send(Bytes::from_static(b"da"))?;
        assert_eq!(waiting.recv().await, Some(()));
        advance(Duration::from_secs(11)).await;
        resume();
        assert_eq!(
            timeout(Duration::from_secs(2), request).await??,
            Err(Status::REQUEST_TIMEOUT)
        );
        assert!(
            !server
                .app
                .query(move |db| db::sealed(db, space, id))
                .await?
        );
        assert!(!server.app.cas.path(id).exists());
        Ok(())
    }
}
