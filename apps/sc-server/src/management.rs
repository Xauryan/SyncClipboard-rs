use crate::{
    App, Principal, Server,
    http::{self, failure},
    now_ms,
};
use anyhow::{Result, ensure};
use axum::{
    Extension, Json,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{StatusCode as Status, header},
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate, params};
use sc_model::{
    Capabilities, DeviceInfo, Invitation, InvitationStatus, IssueInvitation, SpaceId, SpaceMode,
};
use sc_protocol::{PairingUri, valid_endpoint};
use std::sync::Arc;

pub(super) struct Code {
    pub id: [u8; 16],
    pub token: [u8; 32],
    pub expires: i64,
    pub admin: Option<[u8; 32]>,
}

impl Code {
    pub(super) fn uri(
        &self,
        sid: SpaceId,
        pin: [u8; 32],
        mode: Option<SpaceMode>,
        endpoint: &str,
        alt: &[String],
    ) -> Result<String> {
        Ok(PairingUri {
            space_id: sid,
            pin,
            mode,
            token: self.token,
            endpoint: endpoint.into(),
            alt: alt.to_vec(),
            admin: self.admin,
            exp: Some((self.expires + 999) / 1000),
        }
        .encode()?)
    }
}

pub(super) fn allowed(db: &Connection, peer: Principal) -> Result<bool> {
    Ok(peer.permissions == crate::Permissions::Manager && crate::db::active(db, peer)?)
}

fn create(
    db: &mut Connection,
    sid: SpaceId,
    issuer: Option<Principal>,
    bootstrap: bool,
    ttl: u32,
) -> Result<Result<Code, Status>> {
    if !(1..=86400).contains(&ttl) {
        return Ok(Err(Status::BAD_REQUEST));
    }
    let tx = db.transaction_with_behavior(Immediate)?;
    if let Some(peer) = issuer
        && (peer.space != sid || !allowed(&tx, peer)?)
    {
        return Ok(Err(Status::FORBIDDEN));
    }
    let code = create_in(&tx, sid, issuer.map(|p| p.id), bootstrap, ttl)?;
    tx.commit()?;
    Ok(code)
}

pub(super) fn create_in(
    tx: &rusqlite::Transaction<'_>,
    sid: SpaceId,
    issuer: Option<sc_model::DeviceId>,
    bootstrap: bool,
    ttl: u32,
) -> Result<Result<Code, Status>> {
    let now = now_ms();
    let count: i64 = tx.query_row(
        "SELECT count(*) FROM pairing_codes WHERE space_id=? AND expires_at_ms>?
        AND consumed_at_ms IS NULL AND revoked_at_ms IS NULL",
        params![sid.0, now],
        |r| r.get(0),
    )?;
    if count >= 10 {
        return Ok(Err(Status::TOO_MANY_REQUESTS));
    }
    let admin=tx.query_row("SELECT signing FROM space_admin a JOIN device_keys k ON a.owner=k.device_id WHERE a.space_id=?",[sid.0],|r|r.get(0)).optional()?;
    let mut code = Code {
        id: [0; 16],
        token: [0; 32],
        expires: now + i64::from(ttl) * 1000,
        admin,
    };
    getrandom::fill(&mut code.id)?;
    getrandom::fill(&mut code.token)?;
    tx.execute("INSERT INTO pairing_codes(code_hash,space_id,expires_at_ms,invitation_id,purpose,issued_by,created_at_ms)
        VALUES(?,?,?,?,?,?,?)",params![blake3::hash(&code.token).as_bytes(),sid.0,code.expires,code.id,if bootstrap{"bootstrap"}else{"join"},issuer.map(|id|id.0),now])?;
    Ok(Ok(code))
}
impl Server {
    pub(super) async fn local_code(
        &self,
        ep: &str,
        ttl: u32,
        bootstrap: bool,
    ) -> Result<Code, Status> {
        if !valid_endpoint(ep) {
            return Err(Status::BAD_REQUEST);
        }
        let sid = self.app.space;
        self.app
            .query(move |db| create(db, sid, None, bootstrap, ttl))
            .await
            .map_err(failure)?
    }
}

/// Local operator provisioning for extra spaces. A new vault starts without
/// any administrator key until the first device consumes its invitation.
pub fn create_space(root: &std::path::Path, username: &str, encrypted: bool) -> Result<SpaceId> {
    ensure!(
        root.join("server.db").is_file(),
        "initialize the server first"
    );
    sc_storage::private_dir(root)?;
    let db = sc_storage::open(root.join("server.db"))?;
    let id = db
        .query_row(
            "INSERT INTO spaces(space_id,account_id,space_mode)
         SELECT randomblob(16),account_id,? FROM accounts WHERE username=? AND NOT disabled
         RETURNING space_id",
            params![encrypted, username],
            |r| Ok(SpaceId(r.get(0)?)),
        )
        .optional()?
        .ok_or_else(|| anyhow::anyhow!("unknown or disabled account"))?;
    Ok(id)
}

pub fn offline_invite(root: &std::path::Path, ep: &str) -> Result<String> {
    ensure!(valid_endpoint(ep), "expected host:port");
    ensure!(
        root.join("server.db").is_file()
            && root.join("cert.der").is_file()
            && root.join("key.der").is_file(),
        "server is not initialized"
    );
    sc_storage::private_dir(root)?;
    let (_, pin) = crate::tls(root)?;
    let mut db = sc_storage::open(root.join("server.db"))?;
    let (sid, encrypted) = crate::db::primary(&db)?;
    if !db.column_exists(None, "spaces", "account_id")?
        || !db.column_exists(None, "pairing_codes", "invitation_id")?
    {
        crate::db::initialize(&mut db, encrypted)?;
    }
    let code =
        create(&mut db, sid, None, false, 300)?.map_err(|s| anyhow::anyhow!("invitation: {s}"))?;
    code.uri(
        sid,
        pin,
        Some(if encrypted {
            SpaceMode::Encrypted
        } else {
            SpaceMode::Plain
        }),
        ep,
        &[],
    )
}

pub async fn capabilities(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
) -> Result<Json<Capabilities>, Status> {
    let can_manage = app
        .query(move |db| allowed(db, peer))
        .await
        .map_err(failure)?;
    let encrypted = peer.key_epoch.is_some();
    Ok(Json(Capabilities {
        encrypted,
        can_manage,
        can_purge: true,
        policy: true,
        invitation_version: 2,
        fcm: app.push.config.clone(),
    }))
}

pub async fn issue(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Json(req): Json<IssueInvitation>,
) -> Result<Response, Status> {
    if !valid_endpoint(&req.endpoint)
        || req.alt.len() > 4
        || !req.alt.iter().all(|e| valid_endpoint(e))
    {
        return Err(Status::BAD_REQUEST);
    }
    let code = app
        .query(move |db| create(db, peer.space, Some(peer), false, req.ttl_secs))
        .await
        .map_err(failure)??;
    let mode = if peer.key_epoch.is_some() {
        SpaceMode::Encrypted
    } else {
        SpaceMode::Plain
    };
    let uri = code
        .uri(
            peer.space,
            app.spki_pin,
            Some(mode),
            &req.endpoint,
            &req.alt,
        )
        .map_err(failure)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(Invitation {
            invitation_id: hex::encode(code.id),
            expires_at_ms: code.expires,
            uri,
        }),
    )
        .into_response())
}

pub(super) fn parse(raw: &str) -> Result<[u8; 16], Status> {
    let mut id = [0; 16];
    hex::decode_to_slice(raw, &mut id).map_err(|_| Status::BAD_REQUEST)?;
    Ok(id)
}
pub async fn status(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(raw): Path<String>,
) -> Result<Json<InvitationStatus>, Status> {
    let id = parse(&raw)?;
    app.query(move |db|{
        if !allowed(db,peer)? {return Ok(Err(Status::FORBIDDEN));}
        Ok(db.query_row("SELECT purpose,issued_by,created_at_ms,expires_at_ms,consumed_at_ms,revoked_at_ms FROM pairing_codes
           WHERE space_id=? AND invitation_id=?",params![peer.space.0,id],|r|Ok(Json(InvitationStatus{
                invitation_id:hex::encode(id),purpose:r.get(0)?,issued_by:r.get::<_,Option<[u8;16]>>(1)?.map(hex::encode),
                created_at_ms:r.get(2)?,expires_at_ms:r.get(3)?,consumed_at_ms:r.get(4)?,revoked_at_ms:r.get(5)?
           }))).optional()?.ok_or(Status::NOT_FOUND))
    }).await.map_err(failure)?
}

pub async fn cancel(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(raw): Path<String>,
) -> Result<Status, Status> {
    let id = parse(&raw)?;
    app.query(move|db|{
        let tx=db.transaction_with_behavior(Immediate)?;
        if !allowed(&tx,peer)?{return Ok(Status::FORBIDDEN);}
        if tx.execute("UPDATE pairing_codes SET revoked_at_ms=coalesce(revoked_at_ms,?) WHERE space_id=? AND invitation_id=? AND consumed_at_ms IS NULL",params![now_ms(),peer.space.0,id])?==0{return Ok(Status::NOT_FOUND);}
        tx.commit()?;
        Ok(Status::NO_CONTENT)
    }).await.map_err(failure)
}
pub async fn devices(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
) -> Result<Json<Vec<DeviceInfo>>, Status> {
    app.query(move|db|{
        if !allowed(db,peer)?{return Ok(Err(Status::FORBIDDEN));}
        let devices=db.prepare("SELECT d.device_id,name,revoked_at,b.device_id IS NOT NULL,coalesce(k.approved,1),a.owner IS d.device_id
            FROM devices d LEFT JOIN bridge_devices b USING(device_id) LEFT JOIN device_keys k USING(device_id)
            LEFT JOIN space_admin a USING(space_id) WHERE d.space_id=? ORDER BY d.rowid")?
            .query_map([peer.space.0],|r|{
                let id=r.get::<_,[u8;16]>(0)?;
                Ok(DeviceInfo{device_id:hex::encode(id),current:peer.id.0==id,name:r.get(1)?,revoked_at_ms:r.get(2)?,bridge:r.get(3)?,approved:r.get(4)?,admin:r.get(5)?})
            })?.collect::<rusqlite::Result<_>>()?;
        Ok(Ok(Json(devices)))
    }).await.map_err(failure)?
}

pub async fn remove(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(raw): Path<String>,
    body: Body,
) -> Result<Status, Status> {
    if peer.key_epoch.is_none() {
        return http::revoke(State(app), Extension(peer), Path(raw)).await;
    }
    // An encrypted revocation must rotate the key epoch in the same transaction.
    if !app
        .query(move |db| allowed(db, peer))
        .await
        .map_err(failure)?
    {
        return Err(Status::FORBIDDEN);
    }
    let id = sc_model::DeviceId(parse(&raw)?);
    let data = tokio::time::timeout(
        std::time::Duration::from_secs(8),
        to_bytes(body, sc_protocol::CONTROL_LIMIT),
    )
    .await
    .map_err(|_| Status::REQUEST_TIMEOUT)?
    .map_err(|_| Status::PAYLOAD_TOO_LARGE)?;
    let t =
        sc_protocol::encrypted::EpochTransition::decode(&data).map_err(|_| Status::BAD_REQUEST)?;
    if t.revoke != Some(id) {
        return Err(Status::BAD_REQUEST);
    }
    let result = app
        .query(move |db| crate::epochs::apply(db, peer, &t, &data))
        .await
        .map_err(failure)?;
    if result == Status::NO_CONTENT {
        let _ = app.revoked.send(crate::Revocation::Device(id));
    }
    Ok(result)
}
