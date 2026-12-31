use crate::{
    App, Principal,
    http::{blob, failure},
};
use axum::{
    Extension,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode as Status, header},
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, TryStreamExt, stream};
use rusqlite::OptionalExtension;
use sc_model::{BlobId, CHUNK_SIZE};
use sc_protocol::{STREAM_BUFFER, decode_chunks};
use std::{io, sync::Arc};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio_util::io::ReaderStream;

pub async fn download(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(hex): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, Status> {
    send(&app, peer, blob(&hex)?, &headers, method == Method::HEAD).await
}

fn range(value: &str, len: u64) -> Option<(u64, u64)> {
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    let start = start.parse::<u64>().ok()?;
    let end = if end.is_empty() {
        len
    } else {
        end.parse::<u64>().ok()?.saturating_add(1).min(len)
    };
    (start < end).then_some((start, end))
}

pub async fn send(
    app: &Arc<App>,
    peer: Principal,
    id: BlobId,
    headers: &HeaderMap,
    head: bool,
) -> Result<Response, Status> {
    let manifest = app
        .query(move |db| {
            Ok(db
                .query_row(
                    "SELECT manifest FROM blobs JOIN blob_spaces USING(blob_id) LEFT JOIN chunk_manifests USING(blob_id)
            WHERE blob_id=? AND state=1 AND space_id=?",
                    rusqlite::params![id.0,peer.space.0],
                    |r| r.get::<_, Option<Vec<u8>>>(0),
                )
                .optional()?)
        })
        .await
        .map_err(failure)?
        .ok_or(Status::NOT_FOUND)?;
    let cas = app.cas.clone();
    let (len, part_size, parts) = if let Some(bytes) = manifest {
        let manifest = decode_chunks(&bytes).map_err(|_| Status::INTERNAL_SERVER_ERROR)?;
        (manifest.size(), CHUNK_SIZE, manifest.chunks().to_vec())
    } else {
        let n = tokio::fs::metadata(cas.path(id))
            .await
            .map_err(|_| Status::NOT_FOUND)?
            .len();
        (n, n.max(1), vec![id])
    };
    let etag = format!("\"{}\"", hex::encode(id.0));
    let mut response = Response::builder()
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::ETAG, &etag);
    let (start, end) = if !head
        && let Some(value) = headers.get(header::RANGE)
        && headers.get(header::IF_RANGE).is_none_or(|v| v == &etag)
    {
        let Some((start, end)) = value.to_str().ok().and_then(|v| range(v, len)) else {
            return Ok((
                Status::RANGE_NOT_SATISFIABLE,
                [(header::CONTENT_RANGE, format!("bytes */{len}"))],
            )
                .into_response());
        };
        response = response.status(Status::PARTIAL_CONTENT).header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{}/{len}", end - 1),
        );
        (start, end)
    } else {
        (0, len)
    };
    let body = if head {
        Body::empty()
    } else {
        // Open just the current part and stop at its boundary, also for a partial last chunk.
        let streams = stream::iter(
            parts
                .into_iter()
                .enumerate()
                .skip((start / part_size) as usize)
                .take_while(move |(i, _)| (*i as u64) * part_size < end),
        )
        .map(Ok::<_, io::Error>)
        .and_then(move |(i, id)| {
            let path = cas.path(id);
            async move {
                let base = i as u64 * part_size;
                let offset = start.saturating_sub(base);
                let mut file = tokio::fs::File::open(path).await?;
                if offset > 0 {
                    file.seek(io::SeekFrom::Start(offset)).await?;
                }
                let size = (end - base).min(part_size) - offset;
                Ok(ReaderStream::with_capacity(file.take(size), STREAM_BUFFER))
            }
        })
        .try_flatten();
        Body::from_stream(streams)
    };
    response
        .header(header::CONTENT_LENGTH, end - start)
        .body(body)
        .map_err(|_| Status::INTERNAL_SERVER_ERROR)
}
