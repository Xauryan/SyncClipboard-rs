use crate::{
    App, Principal, db,
    http::{blob, failure},
    now_ms, quota,
};
use axum::{
    Extension,
    body::{Body, Bytes, to_bytes},
    extract::{Path, Request, State},
    http::{StatusCode as Status, header},
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate, params};
use sc_model::{BlobId, SpaceId, TreeContent, TreeSize};
use sc_protocol::{
    CHUNK_MANIFEST_LIMIT, HAVE_LIMIT, HaveBlobs, KNOWN_LIMIT, TREE_LIMIT, TreePlan, TreeRequest,
};
use sc_storage::{Cas, UPLOAD_TTL_SECS};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::{Duration, Instant},
};

async fn read(body: Body, limit: usize) -> Result<Bytes, Status> {
    tokio::time::timeout(Duration::from_secs(30), to_bytes(body, limit))
        .await
        .map_err(|_| Status::REQUEST_TIMEOUT)?
        .map_err(|_| Status::PAYLOAD_TOO_LARGE)
}

fn cbor(data: Vec<u8>) -> Response {
    ([(header::CONTENT_TYPE, "application/cbor")], data).into_response()
}

// Check again in the transaction: the request body and CAS work can outlive
// a device's authorization or a change of space mode.
pub async fn have(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    body: Body,
) -> Result<Response, Status> {
    let mut page =
        HaveBlobs::decode(&read(body, HAVE_LIMIT).await?).map_err(|_| Status::BAD_REQUEST)?;
    let data = app
        .query(move |db| {
            let tx = db.transaction_with_behavior(Immediate)?;
            if !db::writable(&tx, peer)? {
                return Ok(None);
            }
            let expires = now_ms() / 1000 + UPLOAD_TTL_SECS;
            {
                let mut pin = tx.prepare(
                    "UPDATE blobs SET lease_expires_at=max(lease_expires_at,?1)
                 WHERE blob_id=?2 AND state=1 AND EXISTS (
                    SELECT 1 FROM blob_spaces WHERE blob_id=?2 AND space_id=?3)
                 AND (?4 IS NULL OR EXISTS (
                    SELECT 1 FROM tree_nodes WHERE space_id=?3 AND blob_id=?2 AND directory=?4))",
                )?;
                for (group, role) in [
                    (&mut page.blobs, None),
                    (&mut page.chunks, Some(false)),
                    (&mut page.trees, Some(true)),
                ] {
                    for id in std::mem::take(group) {
                        if pin.execute(params![expires, id.0, peer.space.0, role])? == 0 {
                            group.push(id);
                        } else {
                            tx.execute("UPDATE blob_spaces SET expires_at=max(expires_at,?) WHERE space_id=? AND blob_id=?",params![expires,peer.space.0,id.0])?;
                        }
                    }
                }
            }
            tx.commit()?;
            Ok(Some(page))
        })
        .await
        .map_err(failure)?
        .ok_or(Status::FORBIDDEN)?;
    Ok(cbor(
        data.encode().map_err(|_| Status::INTERNAL_SERVER_ERROR)?,
    ))
}

pub fn summary(
    db: &Connection,
    space: SpaceId,
    id: BlobId,
    directory: bool,
) -> rusqlite::Result<Option<TreeSize>> {
    db.prepare_cached(
        "SELECT logical_bytes,entries,depth FROM tree_nodes JOIN blobs USING(blob_id)
        WHERE space_id=? AND blob_id=? AND directory=? AND state=1",
    )?
    .query_row(params![space.0, id.0, directory], |r| {
        Ok(TreeSize {
            bytes: r.get::<_, i64>(0)? as u64,
            entries: r.get::<_, i64>(1)? as u64,
            depth: r.get::<_, i64>(2)? as usize,
        })
    })
    .optional()
}

pub async fn seal_tree(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(hex): Path<String>,
    req: Request,
) -> Result<Status, Status> {
    seal(app, peer, blob(&hex)?, req, true).await
}

pub async fn seal_chunks(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(hex): Path<String>,
    req: Request,
) -> Result<Status, Status> {
    seal(app, peer, blob(&hex)?, req, false).await
}

// Keep only the metadata needed for the final transaction. A physical leaf
// needs one stat, but every logical reference contributes to the size.
#[derive(Default)]
struct Checked {
    edges: HashSet<BlobId>,
    references: Vec<TreeContent>,
    size: TreeSize,
}

fn inspect(cas: &Cas, id: BlobId, data: &[u8], directory: bool) -> Result<Checked, Status> {
    if BlobId::digest(data) != id {
        return Err(Status::UNPROCESSABLE_ENTITY);
    }
    let mut checked = Checked::default();
    let mut lengths = HashMap::new();
    let mut leaf = |id: BlobId, len: u64| -> Result<(), Status> {
        if lengths
            .insert(id, len)
            .is_some_and(|previous| previous != len)
        {
            return Err(Status::CONFLICT);
        }
        Ok(())
    };
    if directory {
        let tree = sc_protocol::decode_tree(data).map_err(|_| Status::BAD_REQUEST)?;
        tree.check_level().map_err(|_| Status::BAD_REQUEST)?;
        if sc_protocol::encode_tree(&tree).ok().as_deref() != Some(data) {
            return Err(Status::BAD_REQUEST);
        }
        for entry in tree.entries {
            match entry.content() {
                TreeContent::File { blob, size } => {
                    leaf(blob, size)?;
                    checked
                        .size
                        .add_entry(TreeSize {
                            bytes: size,
                            ..Default::default()
                        })
                        .map_err(|_| Status::PAYLOAD_TOO_LARGE)?;
                }
                content => checked.references.push(content),
            }
        }
    } else {
        let chunks = sc_protocol::decode_chunks(data).map_err(|_| Status::BAD_REQUEST)?;
        if chunks.size() > sc_model::TREE_BYTES
            || sc_protocol::encode_chunks(&chunks).ok().as_deref() != Some(data)
        {
            return Err(Status::BAD_REQUEST);
        }
        checked.size.bytes = chunks.size();
        for (i, &child) in chunks.chunks().iter().enumerate() {
            leaf(child, chunks.chunk_len(i).expect("chunk index"))?;
        }
    }
    for (child, len) in lengths {
        if !cas
            .path(child)
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() == len)
        {
            return Err(Status::CONFLICT);
        }
        checked.edges.insert(child);
    }
    Ok(checked)
}

async fn seal(
    app: Arc<App>,
    peer: Principal,
    id: BlobId,
    req: Request,
    directory: bool,
) -> Result<Status, Status> {
    let max = if directory {
        TREE_LIMIT
    } else {
        CHUNK_MANIFEST_LIMIT
    };
    let length = quota::length(req.headers(), max)?;
    let ticket = quota::reserve(&app, peer, Some(id), length, max, None).await?;
    let checked = async {
        let data = read(req.into_body(), ticket.limit)
            .await
            .map_err(|status| {
                if status == Status::PAYLOAD_TOO_LARGE {
                    ticket.overflow
                } else {
                    status
                }
            })?;
        let cas = app.cas.clone();
        tokio::task::spawn_blocking(move || {
            inspect(&cas, id, &data, directory).map(|checked| (data, checked))
        })
        .await
        .map_err(|_| Status::INTERNAL_SERVER_ERROR)?
    }
    .await;
    let (data, checked) = match checked {
        Ok(pair) => pair,
        Err(status) => {
            ticket.release(&app).await?;
            return Err(status);
        }
    };
    quota::publish(
        &app,
        peer,
        id,
        ticket,
        move |cas| cas.put(id, data.as_ref()).map_err(|e| failure(e.into())),
        move |tx, bytes| finish(tx, peer, id, directory, checked, bytes),
    )
    .await
}

// This phase only touches SQLite. A stale preflight cannot revive a child
// marked for deletion or publish a reference from another space.
fn finish(
    tx: &rusqlite::Transaction<'_>,
    peer: Principal,
    id: BlobId,
    directory: bool,
    mut checked: Checked,
    bytes: u64,
) -> anyhow::Result<Status> {
    for &child in &checked.edges {
        if !db::sealed(tx, peer.space, child)? {
            return Ok(Status::CONFLICT);
        }
    }
    for content in checked.references {
        let child = content.id();
        let directory = matches!(content, TreeContent::Subtree(_));
        let Some(sub) = summary(tx, peer.space, child, directory)? else {
            return Ok(Status::CONFLICT);
        };
        if checked.size.add_entry(sub).is_err() {
            return Ok(Status::PAYLOAD_TOO_LARGE);
        }
        checked.edges.insert(child);
    }
    sc_storage::seal_manifest_in(tx, id, &checked.edges.into_iter().collect::<Vec<_>>())?;
    db::grant(tx, peer.space, id, bytes)?;
    let size = checked.size;
    tx.execute(
        "INSERT OR IGNORE INTO tree_nodes(space_id,blob_id,directory,logical_bytes,entries,depth)
         VALUES (?,?,?,?,?,?)",
        params![
            peer.space.0,
            id.0,
            directory,
            size.bytes as i64,
            size.entries as i64,
            size.depth as i64
        ],
    )?;
    Ok(Status::NO_CONTENT)
}

pub async fn plan(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Path(hex): Path<String>,
    body: Body,
) -> Result<Response, Status> {
    let id = blob(&hex)?;
    let known =
        TreeRequest::decode(&read(body, KNOWN_LIMIT).await?).map_err(|_| Status::BAD_REQUEST)?;
    app.query(move |db| {
        let tx = db.transaction_with_behavior(Immediate)?;
        if !db::writable(&tx, peer)? {
            return Ok(Err(Status::FORBIDDEN));
        }
        if summary(&tx, peer.space, id, true)?.is_none() {
            return Ok(Err(Status::NOT_FOUND));
        }
        let now = now_ms() / 1000;
        sc_storage::begin_upload(&tx, id, now)?;
        tx.execute(
            "UPDATE blob_spaces SET expires_at=max(expires_at,?) WHERE space_id=? AND blob_id=?",
            params![now + UPLOAD_TTL_SECS, peer.space.0, id.0],
        )?;
        tx.commit()?;
        Ok(Ok(()))
    })
    .await
    .map_err(failure)??;
    let permit = app
        .verifiers
        .clone()
        .try_acquire_owned()
        .map_err(|_| Status::SERVICE_UNAVAILABLE)?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        expand(&app.cas, id, known, deadline)
    });
    let data = tokio::time::timeout_at(deadline.into(), task)
        .await
        .map_err(|_| Status::REQUEST_TIMEOUT)?
        .map_err(|_| Status::INTERNAL_SERVER_ERROR)??;
    Ok(cbor(data))
}

fn expand(cas: &Cas, id: BlobId, known: TreeRequest, deadline: Instant) -> Result<Vec<u8>, Status> {
    let read_node = |id| {
        if Instant::now() >= deadline {
            return Err(Status::REQUEST_TIMEOUT);
        }
        std::fs::read(cas.path(id)).map_err(|e| failure(e.into()))
    };
    let mut seen: HashSet<_> = known.known_subtrees.into_iter().collect();
    let known: HashSet<_> = known.known_blobs.into_iter().collect();
    let mut chunks = HashSet::new();
    let mut leaves = HashSet::new();
    let mut out = TreePlan::default();
    let mut stack = vec![id];
    while let Some(id) = stack.pop() {
        if Instant::now() >= deadline {
            return Err(Status::REQUEST_TIMEOUT);
        }
        if !seen.insert(id) {
            continue;
        }
        let data = read_node(id)?;
        for entry in sc_protocol::decode_tree(&data)
            .map_err(|e| failure(e.into()))?
            .entries
        {
            let id = entry.content().id();
            match entry.content() {
                TreeContent::Subtree(_) => stack.push(id),
                TreeContent::Chunked { .. } if chunks.insert(id) => {
                    let bytes = read_node(id)?;
                    let manifest =
                        sc_protocol::decode_chunks(&bytes).map_err(|e| failure(e.into()))?;
                    leaves.extend(manifest.chunks().iter().copied());
                    if !known.contains(&id) {
                        out.chunks.push(bytes);
                    }
                }
                TreeContent::File { .. } => {
                    leaves.insert(id);
                }
                _ => {}
            }
        }
        out.trees.push(data);
    }
    out.leaves = leaves.difference(&known).copied().collect();
    out.leaves.sort_unstable();
    out.encode().map_err(|e| failure(e.into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_model::{DeviceId, TreeEntry, TreeManifest};

    #[test]
    fn stale_leaf_preflight_cannot_publish_a_tree() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let cas = Cas::new(tmp.path())?;
        let mut db = sc_storage::open(tmp.path().join("server.db"))?;
        db::initialize(&mut db, false)?;
        let peer = Principal {
            account_id: 1,
            permissions: crate::Permissions::Manager,
            key_epoch: None,
            id: DeviceId([1; 16]),
            space: SpaceId(db.query_row("SELECT space_id FROM spaces", [], |r| r.get(0))?),
        };
        db.execute(
            "INSERT INTO devices VALUES(?,?,'test',zeroblob(32),NULL)",
            params![peer.id.0, peer.space.0],
        )?;
        let child = cas.import(&b"data"[..])?;
        sc_storage::begin_upload(&db, child, 0)?;
        let tx = db.transaction()?;
        sc_storage::seal_in(&tx, child, &[])?;
        db::grant(&tx, peer.space, child, 4)?;
        tx.commit()?;
        let data = sc_protocol::encode_tree(&TreeManifest {
            entries: vec![TreeEntry::new(
                vec!["file".into()],
                TreeContent::File {
                    blob: child,
                    size: 4,
                },
            )?],
        })?;
        let root = BlobId::digest(&data);
        let checked = inspect(&cas, root, &data, true).expect("valid leaf on disk");
        sc_storage::begin_upload(&db, root, UPLOAD_TTL_SECS)?;
        cas.put(root, data.as_slice())?;
        assert_eq!(sc_storage::mark(&mut db, UPLOAD_TTL_SECS)?, 1);
        assert_eq!(
            finish(
                &db.transaction()?,
                peer,
                root,
                true,
                checked,
                data.len() as u64
            )?,
            Status::CONFLICT
        );
        assert!(!db::sealed(&db, peer.space, root)?);
        assert!(summary(&db, peer.space, root, true)?.is_none());
        assert_eq!(sc_storage::mark(&mut db, 2 * UPLOAD_TTL_SECS)?, 1);
        assert_eq!(sc_storage::sweep(&mut db, &cas)?, 2);
        Ok(())
    }

    #[test]
    fn expired_plan_stops_before_reading_the_next_node() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let cas = Cas::new(tmp.path())?;
        assert_eq!(
            expand(
                &cas,
                BlobId([0; 32]),
                TreeRequest::default(),
                Instant::now()
            ),
            Err(Status::REQUEST_TIMEOUT)
        );
        Ok(())
    }
}
