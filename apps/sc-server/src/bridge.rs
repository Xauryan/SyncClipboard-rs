//! Scoped devices share the regular append transaction, receipts and WSS fan-out.
use crate::{
    App, Device, db, download,
    http::{blob, failure},
    now_ms,
};
use axum::{
    Extension,
    body::to_bytes,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode as Status, header},
    response::{IntoResponse, Response},
};
use rusqlite::{OptionalExtension, TransactionBehavior::Immediate, params};
use sc_model::{BlobId, ClipItem, Mime, OpId, Payload, Representation, image_size};
use sc_protocol::{BLOB_LIMIT, INLINE_LIMIT, WireMessage as Msg, decode_item};
use serde_json::json;
use std::{sync::Arc, time::Duration};

fn json_response(value: serde_json::Value) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        value.to_string(),
    )
        .into_response()
}

pub async fn issue(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Device>,
) -> Result<Response, Status> {
    let mut id = [0; 16];
    let mut token = [0; 32];
    getrandom::fill(&mut id).map_err(|_| Status::INTERNAL_SERVER_ERROR)?;
    getrandom::fill(&mut token).map_err(|_| Status::INTERNAL_SERVER_ERROR)?;
    let hash = *blake3::hash(&token).as_bytes();
    let issued = app
        .query(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            let changed = tx.execute(
                "UPDATE spaces SET membership_rev=membership_rev+1
             WHERE space_id=? AND space_mode=0",
                [peer.space.0],
            )?;
            if changed == 0 {
                return Ok(false);
            }
            tx.execute(
                "INSERT INTO devices VALUES (?,?,'Shortcuts',?,NULL)",
                params![id, peer.space.0, hash],
            )?;
            tx.execute("INSERT INTO bridge_devices VALUES (?)", [id])?;
            tx.commit()?;
            Ok(true)
        })
        .await
        .map_err(failure)?;
    if !issued {
        return Err(Status::FORBIDDEN);
    }
    Ok(json_response(
        json!({"device_id":hex::encode(id),"token":hex::encode(token)}),
    ))
}

pub async fn append(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Device>,
    request: Request,
) -> Result<Status, Status> {
    let content = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let mime = match content.as_str() {
        "text/plain" => Mime::Text,
        other => other
            .parse::<Mime>()
            .ok()
            .filter(|m| m.compressed_media())
            .ok_or(Status::UNSUPPORTED_MEDIA_TYPE)?,
    };
    let bytes = tokio::time::timeout(
        Duration::from_secs(30),
        to_bytes(request.into_body(), BLOB_LIMIT),
    )
    .await
    .map_err(|_| Status::REQUEST_TIMEOUT)?
    .map_err(|_| Status::PAYLOAD_TOO_LARGE)?;
    let size = bytes.len() as u64;
    if bytes.is_empty()
        || (mime == Mime::Text && (std::str::from_utf8(&bytes).is_err() || bytes.contains(&0)))
        || (mime.compressed_media() && image_size(mime, &bytes).is_none())
    {
        return Err(Status::UNPROCESSABLE_ENTITY);
    }
    let payload = if mime == Mime::Text && bytes.len() <= INLINE_LIMIT {
        Payload::Inline(bytes.to_vec())
    } else {
        let id = BlobId::digest(&bytes);
        app.query(move |db| Ok(sc_storage::begin_upload(db, id, now_ms() / 1000)?))
            .await
            .map_err(failure)?;
        let cas = app.cas.clone();
        tokio::task::spawn_blocking(move || cas.put(id, &bytes[..]))
            .await
            .map_err(|_| Status::INTERNAL_SERVER_ERROR)?
            .map_err(|e| failure(e.into()))?;
        app.query(move |db| db::seal_leaf(db, peer.space, id))
            .await
            .map_err(failure)?;
        Payload::BlobRef { id, size }
    };
    let mut op_id = OpId([0; 16]);
    getrandom::fill(&mut op_id.0).map_err(|_| Status::INTERNAL_SERVER_ERROR)?;
    let item = ClipItem {
        representations: vec![Representation { mime, payload }],
        title: None,
        tags: vec![],
    };
    let state = app.clone();
    let reply = app
        .query(move |db| {
            db::process(
                db,
                &state,
                peer,
                0,
                Msg::AppendClip {
                    op_id,
                    item,
                    client_ts_ms: now_ms(),
                    is_live: true,
                },
            )
        })
        .await
        .map_err(failure)?;
    match reply {
        Msg::AppendAck { .. } => Ok(Status::NO_CONTENT),
        Msg::Error { code: 403, .. } => Err(Status::FORBIDDEN),
        _ => Err(Status::UNPROCESSABLE_ENTITY),
    }
}

pub async fn current(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Device>,
    request: Request,
) -> Result<Response, Status> {
    let item = app
        .query(move |db| {
            let row = db
                .query_row(
                    "SELECT item_cbor FROM spaces s JOIN server_items i
             ON i.space_id=s.space_id AND i.item_id=s.head_item_id
             WHERE s.space_id=? AND s.space_mode=0 AND i.deleted=0",
                    [peer.space.0],
                    |r| r.get::<_, Vec<u8>>(0),
                )
                .optional()?;
            Ok(row.as_deref().map(decode_item).transpose()?)
        })
        .await
        .map_err(failure)?
        .ok_or(Status::NOT_FOUND)?;
    let rep = item
        .representations
        .iter()
        .find(|r| r.mime == Mime::Text || r.mime.compressed_media() || r.mime == Mime::File)
        .ok_or(Status::UNSUPPORTED_MEDIA_TYPE)?;
    let raw = request.uri().query() == Some("format=raw");
    let mut url = None;
    let mut text = None;
    match &rep.payload {
        Payload::Inline(bytes) => {
            if raw {
                return Ok(
                    ([(header::CONTENT_TYPE, rep.mime.as_str())], bytes.clone()).into_response()
                );
            }
            if rep.mime == Mime::Text {
                text = std::str::from_utf8(bytes).ok()
            }
        }
        Payload::BlobRef { id, .. } => {
            if raw {
                return serve(&app, peer, *id, rep.mime, request.headers()).await;
            }
            url = Some(format!("/bridge/v1/attachments/{}", hex::encode(id.0)));
        }
    }
    Ok(json_response(json!({
        "item_id": hex::encode(item.item_id().0),
        "mime": rep.mime.as_str(),
        "text": text,
        "attachment_url": url
    })))
}

pub async fn attachment(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Device>,
    Path(hex): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Status> {
    let id = blob(&hex)?;
    // A known digest alone does not grant access to an orphan or an internal chunk.
    let mime = app
        .query(move |db| {
            let row = db
                .query_row(
                    "SELECT item_cbor FROM blob_roots r JOIN server_items i ON r.owner=CAST(i.space_id || i.item_id AS BLOB) AND r.removed_seq IS NULL
                     WHERE r.blob_id=? AND i.space_id=? AND i.deleted=0
                     AND r.removed_seq IS NULL LIMIT 1",
                    params![id.0, peer.space.0],
                    |r| r.get::<_, Vec<u8>>(0),
                )
                .optional()?;
            Ok(row
                .as_deref()
                .map(decode_item)
                .transpose()?
                .and_then(|item| {
                    item.representations
                        .into_iter()
                        .find(|rep| matches!(rep.payload, Payload::BlobRef { id: blob, .. } if blob == id))
                        .map(|rep| rep.mime)
                }))
        })
        .await
        .map_err(failure)?
        .ok_or(Status::NOT_FOUND)?;
    serve(&app, peer, id, mime, &headers).await
}

async fn serve(
    app: &Arc<App>,
    peer: Device,
    id: BlobId,
    mime: Mime,
    headers: &HeaderMap,
) -> Result<Response, Status> {
    let mut response = download::send(app, peer, id, headers, false).await?;
    let ty = if mime.compressed_media() || mime == Mime::Text {
        mime.as_str()
    } else {
        "application/octet-stream"
    };
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, ty.parse().expect("static type"));
    Ok(response)
}
