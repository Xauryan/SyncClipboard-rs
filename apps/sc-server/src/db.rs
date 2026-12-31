use crate::{App, Principal, now_ms};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior::Immediate, params};
use sc_model::*;
use sc_protocol::{
    CHANGES_LIMIT, Change, ObjectIds, TOTAL_INLINE_LIMIT, WireMessage as Msg, decode_item,
    encode_item,
};

fn owner(space: SpaceId, item: ItemId) -> [u8; 48] {
    let mut owner = [0; 48];
    owner[..16].copy_from_slice(&space.0);
    owner[16..].copy_from_slice(&item.0);
    owner
}

pub fn sealed(db: &Connection, space: SpaceId, id: BlobId) -> Result<bool> {
    Ok(db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM blob_spaces JOIN blobs USING(blob_id)
        WHERE space_id=? AND blob_id=? AND state=1)",
        )?
        .query_row(params![space.0, id.0], |r| r.get(0))?)
}

pub fn grant(tx: &rusqlite::Transaction<'_>, space: SpaceId, id: BlobId, bytes: u64) -> Result<()> {
    tx.execute(
        "INSERT INTO blob_sizes VALUES (?,?) ON CONFLICT(blob_id) DO UPDATE SET bytes=excluded.bytes",
        params![id.0,i64::try_from(bytes)?],
    )?;
    tx.execute(
        "INSERT INTO blob_spaces(blob_id,space_id,expires_at) VALUES (?,?,?)
         ON CONFLICT(blob_id,space_id) DO UPDATE SET expires_at=max(expires_at,excluded.expires_at)",
        params![id.0, space.0, now_ms()/1000 + sc_storage::UPLOAD_TTL_SECS],
    )?;
    tx.execute(
        "UPDATE reservations SET bytes=0 WHERE upload_id IS NOT NULL AND blob_id=?
        AND device_id IN (SELECT device_id FROM devices WHERE space_id=?)",
        params![id.0, space.0],
    )?;
    Ok(())
}

pub(super) fn active(db: &Connection, peer: Principal) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM devices JOIN spaces USING(space_id) JOIN accounts USING(account_id)
         WHERE device_id=? AND space_id=? AND account_id=? AND revoked_at IS NULL AND NOT disabled
         AND space_mode=?)",
        params![peer.id.0, peer.space.0, peer.account_id,peer.key_epoch.is_some()],
        |r| r.get(0),
    )?)
}

pub(super) fn writable(db: &Connection, peer: Principal) -> Result<bool> {
    if !active(db, peer)? {
        return Ok(false);
    }
    let Some(epoch) = peer.key_epoch else {
        return Ok(true);
    };
    Ok(db.query_row(
        "SELECT key_epoch=? FROM spaces WHERE space_id=?",
        params![epoch, peer.space.0],
        |r| r.get(0),
    )?)
}

struct Space {
    state: SpaceState,
    head: Option<ItemId>,
    key: (i64, i64),
}

fn space(db: &Connection, id: SpaceId) -> Result<Space> {
    let (epoch, seq, rev, head, ts, head_seq, key, membership, mode) = db.query_row(
        "SELECT space_epoch,event_seq,head_rev,head_item_id,head_ts_ms,head_seq,
                key_epoch,membership_rev,space_mode FROM spaces WHERE space_id=?",
        [id.0],
        |r| {
            Ok((
                r.get::<_, i64>(0)? as u64,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)? as u64,
                r.get::<_, Option<[u8; 32]>>(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get::<_, u32>(6)?,
                r.get::<_, i64>(7)? as u64,
                r.get::<_, i64>(8)?,
            ))
        },
    )?;
    Ok(Space {
        state: SpaceState {
            mode: if mode == 0 {
                SpaceMode::Plain
            } else {
                SpaceMode::Encrypted
            },
            space_epoch: SpaceEpoch(epoch),
            event_seq: EventSeq::try_from(seq)?,
            head_rev: HeadRev(rev),
            key_epoch: KeyEpoch(key),
            membership_rev: MembershipRev(membership),
        },
        head: head.map(ItemId),
        key: (ts, head_seq),
    })
}

impl Space {
    fn stale(
        &self,
        db: &Connection,
        id: SpaceId,
        epoch: SpaceEpoch,
        cursor: EventSeq,
    ) -> Result<bool> {
        if epoch != self.state.space_epoch || cursor > self.state.event_seq {
            return Ok(true);
        }
        Ok(cursor < self.state.event_seq
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM server_events WHERE space_id=? AND event_seq=?)",
                params![id.0, cursor.get() + 1],
                |r| r.get::<_, bool>(0),
            )?)
    }

    fn snapshot(&self) -> Msg {
        Msg::SnapshotRequired {
            space_epoch: self.state.space_epoch,
            cut_seq: self.state.event_seq,
        }
    }

    fn batch(&self, events: Vec<Change>, has_more: bool) -> Msg {
        Msg::Changes {
            events,
            head_rev: self.state.head_rev,
            head_item_id: self.head,
            has_more,
            mutation_ack: false,
        }
    }
}

fn since(db: &Connection, id: SpaceId, epoch: SpaceEpoch, cursor: EventSeq) -> Result<Msg> {
    let space = space(db, id)?;
    if space.stale(db, id, epoch, cursor)? {
        return Ok(space.snapshot());
    }
    let mut stmt = db.prepare(
        "SELECT event_cbor FROM server_events WHERE space_id=? AND event_seq>? ORDER BY event_seq LIMIT 256")?;
    let mut rows = stmt.query(params![id.0, cursor.get()])?;
    let mut events = Vec::new();
    // Each persisted envelope is a complete single-event Changes frame.
    // Counting its header again is conservative and avoids quadratic re-encoding.
    let (mut bytes, mut inline) = (64, 0);
    let mut last = cursor;
    while let Some(row) = rows.next()? {
        let frame: Vec<u8> = row.get(0)?;
        bytes += frame.len();
        if bytes > CHANGES_LIMIT {
            break;
        }
        let Msg::Changes {
            events: mut batch, ..
        } = Msg::decode(&frame)?
        else {
            anyhow::bail!("invalid event")
        };
        let change = batch.pop().ok_or_else(|| anyhow::anyhow!("empty event"))?;
        if let Some(e) = &change.encrypted {
            inline += e.ciphertext.len();
        }
        if let Some(item) = &change.item {
            for rep in &item.representations {
                if let Payload::Inline(data) = &rep.payload {
                    inline += data.len();
                }
            }
        }
        if inline > TOTAL_INLINE_LIMIT && !events.is_empty() {
            break;
        }
        if change.event_seq.get() != last.get() + 1 {
            return Ok(space.snapshot());
        }
        last = change.event_seq;
        events.push(change);
    }
    ensure!(
        !events.is_empty() || cursor == space.state.event_seq,
        "invalid event size"
    );
    Ok(space.batch(events, last < space.state.event_seq))
}

fn error(code: u16, message: &str) -> Msg {
    Msg::Error {
        code,
        message: message.to_owned(),
        current: None,
    }
}

fn receipt(db: &Connection, sid: SpaceId, device: DeviceId, op: OpId) -> Result<Option<Msg>> {
    let bytes: Option<Vec<u8>> = db
        .query_row(
            "SELECT ack_cbor FROM op_receipts WHERE space_id=? AND device_id=? AND op_id=?",
            params![sid.0, device.0, op.0],
            |r| r.get(0),
        )
        .optional()?;
    Ok(bytes.as_deref().map(Msg::decode).transpose()?)
}
fn record_exists(db: &Connection, sid: SpaceId, id: ItemId) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM server_items WHERE space_id=? AND item_id=?)",
        params![sid.0, id.0],
        |r| r.get(0),
    )?)
}
fn object_size(db: &Connection, app: &App, blob: BlobId) -> Result<u64> {
    Ok(
        match db
            .query_row(
                "SELECT total_size FROM chunk_manifests WHERE blob_id=?",
                [blob.0],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            Some(size) => u64::try_from(size)?,
            None => app.cas.path(blob).metadata()?.len(),
        },
    )
}

pub fn process(
    db: &mut Connection,
    app: &App,
    peer: Principal,
    connection: u64,
    msg: Msg,
) -> Result<Msg> {
    let sid = peer.space;
    ensure!(active(db, peer)?, "revoked");
    match msg {
        Msg::Hello {
            space_id,
            device_id,
            state,
        } => {
            ensure!(sid == space_id && peer.id == device_id, "device mismatch");
            let space = space(db, sid)?;
            if state.mode != space.state.mode
                || space.stale(db, sid, state.space_epoch, state.event_seq)?
            {
                return Ok(space.snapshot());
            }
            return Ok(Msg::Welcome {
                state: space.state,
                server_ts_ms: now_ms(),
                head_item_id: space.head,
            });
        }
        Msg::SyncSince {
            space_epoch,
            event_seq,
        } => return since(db, sid, space_epoch, event_seq),
        Msg::HaveBlobs { ids } => {
            let mode = space(db, sid)?.state.mode;
            let missing = match (mode, ids) {
                (SpaceMode::Plain, ObjectIds::Plain(ids)) => {
                    let mut missing = Vec::new();
                    for id in ids {
                        if !sealed(db, sid, id)? {
                            missing.push(id);
                        }
                    }
                    ObjectIds::Plain(missing)
                }
                (SpaceMode::Encrypted, ObjectIds::Ciphertext(ids)) => {
                    let mut missing = Vec::new();
                    for id in ids {
                        if !sealed(db, sid, BlobId(id.0))? {
                            missing.push(id);
                        }
                    }
                    ObjectIds::Ciphertext(missing)
                }
                _ => return Ok(error(403, "wrong object visibility")),
            };
            return Ok(Msg::BlobPlan { missing });
        }
        _ => {}
    }

    let tx = db.transaction_with_behavior(Immediate)?;
    let mut space = space(&tx, sid)?;
    let now = now_ms();
    if let Msg::PurgeItems { item_ids } = msg {
        if !crate::policy::authorized(&tx, peer)? {
            return Ok(error(403, "not authorized to purge"));
        }
        return purge(tx, app, sid, Some(peer.id), connection, &item_ids, now);
    }
    if (space.state.mode == SpaceMode::Encrypted) != matches!(msg, Msg::AppendEncrypted { .. }) {
        return Ok(error(403, "encrypted space"));
    }
    let seq = EventSeq::try_from(
        space
            .state
            .event_seq
            .get()
            .checked_add(1)
            .ok_or(sc_model::Invalid::EventSeq)?,
    )?;
    let mut op = None;
    let mut new_key = None;
    let mut encrypted = None;
    let (id, mut item, meta) = match msg {
        Msg::AppendEncrypted {
            envelope,
            client_ts_ms,
            is_live,
        } => {
            if envelope.epoch != space.state.key_epoch.0 {
                return Ok(error(409, "key epoch changed"));
            }
            let op_id = envelope.op;
            if let Some(ack) = receipt(&tx, sid, peer.id, op_id)? {
                return Ok(ack);
            }
            let id = envelope.item_id();
            if record_exists(&tx, sid, id)? {
                return Ok(error(409, "copy already exists"));
            }
            if let Some((object, size)) = envelope.object {
                let blob = BlobId(object.0);
                if !sealed(&tx, sid, blob)? || size != object_size(&tx, app, blob)? {
                    return Ok(error(422, "invalid ciphertext object"));
                }
                sc_storage::add_root(&tx, &owner(sid, id), blob)?;
            }
            op = Some(op_id);
            let key = (client_ts_ms.clamp(now - 5000, now + 1000), seq.get());
            if is_live && key > space.key {
                new_key = Some(key);
            }
            encrypted = Some(envelope);
            (
                id,
                None,
                RecordMeta {
                    accessed_at_ms: now,
                    ..Default::default()
                },
            )
        }
        Msg::AppendClip {
            op_id,
            item,
            client_ts_ms,
            is_live,
        } => {
            if let Some(ack) = receipt(&tx, sid, peer.id, op_id)? {
                return Ok(ack);
            }
            let id = item.item_id();
            if item.representations.is_empty() {
                return Ok(error(400, "empty item"));
            }
            for rep in &item.representations {
                if rep.mime == Mime::Tree
                    && !matches!(rep.payload, Payload::BlobRef { id, .. } if crate::trees::summary(&tx, sid, id, true)?.is_some())
                {
                    return Ok(error(422, "expected sealed tree"));
                }
                if let Payload::BlobRef { id: blob, size } = rep.payload {
                    if !sealed(&tx, sid, blob)? {
                        return Ok(error(422, "blob not sealed"));
                    }
                    let actual = object_size(&tx, app, blob)?;
                    if actual != size {
                        return Ok(error(422, "blob size mismatch"));
                    }
                    sc_storage::add_root(&tx, &owner(sid, id), blob)?;
                }
            }
            op = Some(op_id);
            let key = (client_ts_ms.clamp(now - 5000, now + 1000), seq.get());
            if is_live && key > space.key {
                new_key = Some(key);
            }
            let file_name = item
                .representations
                .iter()
                .any(|r| r.mime == Mime::File)
                .then(|| item.title.clone())
                .flatten();
            let (mut saved, mut meta) = match record(&tx, sid, id)? {
                Some((_, saved, meta)) => (saved, meta),
                None => (item, RecordMeta::default()),
            };
            if let Some(name) = file_name {
                if meta.file_name.is_none() || saved.title == meta.file_name {
                    saved.title = Some(name.clone());
                }
                meta.file_name = Some(name);
            }
            meta.accessed_at_ms = now;
            meta.deleted = false;
            (id, Some(saved), meta)
        }
        Msg::SetHead {
            item_id,
            expected_head_rev,
        } => {
            if expected_head_rev != space.state.head_rev {
                return Ok(error(
                    409,
                    &format!("head changed: {}", space.state.head_rev.0),
                ));
            }
            let Some((_, item, mut meta)) = record(&tx, sid, item_id)? else {
                return Ok(error(404, "unknown item"));
            };
            if meta.deleted {
                return Ok(error(410, "deleted item"));
            }
            meta.accessed_at_ms = now;
            new_key = Some((now, seq.get()));
            (item_id, Some(item), meta)
        }
        Msg::PatchRecord {
            item_id,
            expected_record_rev,
            title,
            tags,
            starred,
            pinned,
            deleted,
        } => {
            let Some((rev, mut item, mut meta)) = record(&tx, sid, item_id)? else {
                return Ok(error(404, "unknown item"));
            };
            if rev != expected_record_rev.get() {
                return Ok(Msg::Error {
                    code: 409,
                    message: "record changed".into(),
                    current: Some(Box::new(Change {
                        encrypted: None,
                        event_seq: EventSeq::try_from(rev)?,
                        item_id,
                        item: Some(item),
                        op_id: None,
                        meta,
                    })),
                });
            }
            if let Some(title) = title {
                item.title = (!title.is_empty()).then_some(title);
            }
            if let Some(tags) = tags {
                item.tags = tags;
            }
            if let Some(value) = starred {
                meta.starred = value;
            }
            if let Some(value) = pinned {
                meta.pinned = value;
            }
            if let Some(value) = deleted {
                meta.deleted = value;
            }
            if meta.deleted && space.head == Some(item_id) {
                space.head = None;
                space.state.head_rev.0 += 1;
                space.key = (now, seq.get());
            }
            (item_id, Some(item), meta)
        }
        _ => return Ok(error(400, "unsupported request")),
    };
    if let Some(item) = &mut item {
        if item
            .title
            .as_ref()
            .is_some_and(|s| s.len() > 4096 || s.contains('\0'))
            || item.tags.len() > 64
            || item
                .tags
                .iter()
                .any(|tag| tag.len() > 128 || tag.contains('\0'))
        {
            return Ok(error(400, "title or tags too large or invalid"));
        }
        item.tags = std::mem::take(&mut item.tags)
            .into_iter()
            .map(|tag| tag.trim().to_owned())
            .filter(|t| !t.is_empty())
            .collect();
        item.tags.sort();
        item.tags.dedup();
    }
    let stored = match (&item, &encrypted) {
        (Some(item), None) => encode_item(item)?,
        (None, Some(envelope)) => envelope.encode()?,
        _ => anyhow::bail!("invalid item"),
    };
    if let Some(key) = new_key {
        space.state.head_rev.0 += 1;
        space.head = Some(id);
        space.key = key;
    }
    tx.execute(
        "UPDATE spaces SET event_seq=?,head_rev=?,head_item_id=?,head_ts_ms=?,head_seq=?
         WHERE space_id=?",
        params![
            seq.get(),
            space.state.head_rev.0 as i64,
            space.head.map(|i| i.0),
            space.key.0,
            space.key.1,
            sid.0,
        ],
    )?;
    tx.execute(
        "INSERT INTO server_items (space_id,item_id,record_rev,deleted,item_cbor,updated_at_ms,accessed_at_ms,starred,pinned,file_name)
         VALUES (?,?,?,?,?,?,?,?,?,?)
         ON CONFLICT(space_id,item_id) DO UPDATE SET record_rev=excluded.record_rev,
         deleted=excluded.deleted,item_cbor=excluded.item_cbor,updated_at_ms=excluded.updated_at_ms,
         accessed_at_ms=excluded.accessed_at_ms,starred=excluded.starred,pinned=excluded.pinned,file_name=excluded.file_name",
        params![sid.0, id.0, seq.get(),meta.deleted,stored,now,meta.accessed_at_ms,meta.starred,meta.pinned,meta.file_name],
    )?;
    let mut event = space.batch(
        vec![Change {
            encrypted,
            meta,
            event_seq: seq,
            item_id: id,
            item,
            op_id: op,
        }],
        false,
    );
    let bytes = event.encode()?;
    tx.execute(
        "INSERT INTO server_events VALUES (?,?,?,?,?,?)",
        params![sid.0, seq.get(), op.map(|o| o.0), peer.id.0, id.0, bytes],
    )?;
    let reply = if let Some(op_id) = op {
        let ack = Msg::AppendAck {
            op_id,
            event_seq: seq,
            head_rev: space.state.head_rev,
            became_head: new_key.is_some(),
            head_item_id: space.head,
        };
        tx.execute(
            "INSERT INTO op_receipts VALUES (?,?,?,?)",
            params![sid.0, peer.id.0, op_id.0, ack.encode()?],
        )?;
        ack
    } else {
        if let Msg::Changes { mutation_ack, .. } = &mut event {
            *mutation_ack = true;
        }
        event
    };
    tx.commit()?;
    // Still under the DB lock, so subscribers see the same order as the log.
    let _ = app.changes.send((sid, connection, seq, bytes.into()));
    if op.is_some() {
        app.push.appended(peer);
    }
    Ok(reply)
}

pub(super) fn read_meta(r: &rusqlite::Row<'_>) -> rusqlite::Result<RecordMeta> {
    Ok(RecordMeta {
        starred: r.get(2)?,
        pinned: r.get(3)?,
        deleted: r.get(4)?,
        accessed_at_ms: r.get(5)?,
        file_name: r.get(6)?,
    })
}

fn record(
    db: &Connection,
    sid: SpaceId,
    id: ItemId,
) -> Result<Option<(i64, ClipItem, RecordMeta)>> {
    let row = db.query_row(
        "SELECT record_rev,item_cbor,starred,pinned,deleted,accessed_at_ms,file_name FROM server_items
         WHERE space_id=? AND item_id=?",params![sid.0,id.0],
        |r| Ok((r.get::<_,i64>(0)?,r.get::<_,Vec<u8>>(1)?,read_meta(r)?)),
    ).optional()?;
    row.map(|(rev, data, meta)| Ok((rev, decode_item(&data)?, meta)))
        .transpose()
}

pub fn primary(db: &Connection) -> rusqlite::Result<(SpaceId, bool)> {
    // Row order is stable across additions. Old databases have no account column yet.
    db.query_row(
        "SELECT space_id,space_mode FROM spaces ORDER BY rowid LIMIT 1",
        [],
        |r| Ok((SpaceId(r.get(0)?), r.get(1)?)),
    )
}

pub fn initialize(db: &mut Connection, encrypted: bool) -> Result<()> {
    let tx = db.transaction_with_behavior(Immediate)?;
    tx.execute("DROP TRIGGER IF EXISTS revoke_access", [])?;
    let legacy_tree = tx.query_row(
        "SELECT count(*)=1 FROM pragma_table_info('tree_nodes')
        WHERE name IN ('blob_id','space_id')",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    let legacy_blobs = tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='blob_spaces')",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    if legacy_tree {
        tx.execute("ALTER TABLE tree_nodes RENAME TO old_tree_nodes", [])?;
    }
    let legacy_events=tx.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('server_events') WHERE name='device_id' AND [notnull]=1)",[],|r|r.get::<_,bool>(0))?;
    if legacy_events {
        tx.execute("ALTER TABLE server_events RENAME TO old_events", [])?;
    }
    let legacy_codes = tx.table_exists(None, "pairing_codes")?
        && !tx.column_exists(None, "pairing_codes", "invitation_id")?;
    if legacy_codes {
        tx.execute("ALTER TABLE pairing_codes RENAME TO old_codes", [])?;
    }
    tx.execute_batch(include_str!("schema.sql"))?;
    if legacy_codes {
        tx.execute_batch("INSERT INTO pairing_codes(code_hash,space_id,expires_at_ms,invitation_id,purpose,created_at_ms)
            SELECT code_hash,space_id,expires_at_ms,randomblob(16),'join',expires_at_ms-300000 FROM old_codes;
            DROP TABLE old_codes;")?;
    }
    if legacy_events {
        tx.execute_batch(
            "INSERT INTO server_events SELECT * FROM old_events; DROP TABLE old_events;",
        )?;
    }
    if !tx.column_exists(None, "spaces", "account_id")? {
        // SQLite requires a NULL default when adding a foreign key to populated rows.
        tx.execute_batch(
            "ALTER TABLE spaces ADD COLUMN account_id INTEGER REFERENCES accounts;
            UPDATE spaces SET account_id=1;
            CREATE TRIGGER legacy_default_account AFTER INSERT ON spaces WHEN NEW.account_id IS NULL
            BEGIN UPDATE spaces SET account_id=1 WHERE space_id=NEW.space_id; END;",
        )?;
    }
    if !tx.column_exists(None, "uploads", "completed")? {
        tx.execute("ALTER TABLE uploads ADD COLUMN completed INTEGER NOT NULL DEFAULT 0 CHECK(completed IN (0,1))", [])?;
    }
    if !tx.column_exists(None, "blob_spaces", "expires_at")? {
        tx.execute_batch("ALTER TABLE blob_spaces ADD COLUMN expires_at INTEGER NOT NULL DEFAULT 0;
            UPDATE blob_spaces SET expires_at=(SELECT lease_expires_at FROM blobs WHERE blobs.blob_id=blob_spaces.blob_id);")?;
    }
    tx.execute(
        "INSERT OR IGNORE INTO space_policies(space_id) SELECT space_id FROM spaces",
        [],
    )?;
    tx.execute("INSERT INTO spaces(space_id,space_mode,account_id) SELECT randomblob(16),?,1 WHERE NOT EXISTS (SELECT 1 FROM spaces)",[encrypted])?;
    ensure!(
        primary(&tx)?.1 == encrypted,
        "use the original mode of the default space"
    );
    if legacy_blobs {
        // V1 had a single space, including unreferenced uploads. If several
        // spaces already exist, only grant the closure of each one's records.
        tx.execute_batch("WITH RECURSIVE owned(blob_id,space_id) AS (
            SELECT blob_id,space_id FROM blobs,spaces WHERE state=1
                AND (SELECT count(*) FROM spaces)=1
            UNION SELECT r.blob_id,i.space_id FROM server_items i JOIN blob_roots r ON r.owner=i.item_id
                JOIN spaces USING(space_id)
            UNION SELECT e.child_id,o.space_id FROM owned o JOIN blob_edges e ON e.parent_id=o.blob_id
        ) INSERT INTO blob_spaces SELECT blob_id,space_id,lease_expires_at FROM owned JOIN blobs USING(blob_id);")?;
    }
    // Expand one legacy owner into every space that still references it.
    // CAST is required because SQLite concatenation yields TEXT for BLOBs.
    tx.execute_batch(
        "INSERT OR IGNORE INTO blob_roots(owner,blob_id,removed_seq)
        SELECT CAST(i.space_id || r.owner AS BLOB),r.blob_id,r.removed_seq
        FROM blob_roots r JOIN server_items i ON r.owner=i.item_id WHERE length(r.owner)=32;
        DELETE FROM blob_roots WHERE length(owner)=32;",
    )?;
    if legacy_tree {
        tx.execute_batch(
            "INSERT INTO tree_nodes(space_id,blob_id,directory,logical_bytes,entries,depth)
            SELECT space_id,blob_id,directory,logical_bytes,entries,depth
            FROM old_tree_nodes JOIN blob_spaces USING(blob_id);
            DROP TABLE old_tree_nodes;",
        )?;
    }
    if tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM pragma_table_info('server_items') WHERE name='starred')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        tx.execute_batch(
            "ALTER TABLE server_items ADD COLUMN accessed_at_ms INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE server_items ADD COLUMN starred INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE server_items ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE server_items ADD COLUMN file_name TEXT;
            UPDATE server_items SET accessed_at_ms=updated_at_ms;
            UPDATE spaces SET space_epoch=space_epoch+1;",
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Both manual deletion and retention hold the writer lock from authorization
/// or selection through publication. Each tombstone has its own log position.
pub(super) fn purge(
    tx: rusqlite::Transaction<'_>,
    app: &App,
    sid: SpaceId,
    source: Option<DeviceId>,
    connection: u64,
    ids: &[ItemId],
    now: i64,
) -> Result<Msg> {
    ensure!(ids.len() <= sc_protocol::PURGE_LIMIT, "purge limit");
    let mut space = space(&tx, sid)?;
    let previous = space.state.event_seq;
    let mut events = Vec::new();
    let mut floor = 0;
    for id in ids {
        let Some(rev) = tx
            .query_row(
                "DELETE FROM server_items WHERE space_id=? AND item_id=? RETURNING record_rev",
                params![sid.0, id.0],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        else {
            continue;
        };
        floor = floor.max(rev);
        let seq = EventSeq::try_from(
            space
                .state
                .event_seq
                .get()
                .checked_add(1)
                .ok_or(Invalid::EventSeq)?,
        )?;
        space.state.event_seq = seq;
        sc_storage::remove_roots(&tx, &owner(sid, *id), seq)?;
        if space.head == Some(*id) {
            space.head = None;
            space.state.head_rev.0 += 1;
            space.key = (now, seq.get());
        }
        let change = Change {
            event_seq: seq,
            item_id: *id,
            item: None,
            op_id: None,
            encrypted: None,
            meta: RecordMeta {
                deleted: true,
                ..Default::default()
            },
        };
        tx.execute(
            "INSERT INTO server_events VALUES(?,?,NULL,?,?,?)",
            params![
                sid.0,
                seq.get(),
                source.map(|d| d.0),
                id.0,
                space.batch(vec![change.clone()], false).encode()?
            ],
        )?;
        events.push(change);
    }
    let seq = space.state.event_seq;
    let ack = Msg::PurgeAck {
        event_seq: seq,
        purged: events.len() as u8,
    };
    if !events.is_empty() {
        // Remove a complete prefix through the newest purged revision. Missing
        // cursor+1 forces SnapshotRequired, even during an older leased replay.
        tx.execute(
            "DELETE FROM server_events WHERE space_id=? AND event_seq<=?",
            params![sid.0, floor],
        )?;
        tx.execute("UPDATE spaces SET event_seq=?,head_rev=?,head_item_id=?,head_ts_ms=?,head_seq=? WHERE space_id=?",
            params![seq.get(),space.state.head_rev.0 as i64,space.head.map(|id|id.0),space.key.0,space.key.1,sid.0])?;
        crate::quota::release_purged(&tx, sid, previous)?;
        let frame = space.batch(events, false).encode()?;
        tx.commit()?;
        let _ = app.changes.send((sid, connection, seq, frame.into()));
    }
    Ok(ack)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_storage::SnapshotLease;
    #[test]
    fn migrate_event_provenance_and_live_legacy_codes_once() -> Result<()> {
        let root = tempfile::tempdir()?;
        let mut db = sc_storage::open(root.path().join("server.db"))?;
        initialize(&mut db, false)?;
        db.execute_batch("DROP TABLE pairing_codes;
            CREATE TABLE pairing_codes(code_hash BLOB PRIMARY KEY,space_id BLOB NOT NULL REFERENCES spaces,expires_at_ms INTEGER NOT NULL);
            INSERT INTO pairing_codes SELECT zeroblob(32),space_id,300123 FROM spaces;
            DROP TABLE server_events;
            CREATE TABLE server_events(space_id BLOB NOT NULL REFERENCES spaces,event_seq INTEGER NOT NULL,
                op_id BLOB,device_id BLOB NOT NULL REFERENCES devices,item_id BLOB NOT NULL,
                event_cbor BLOB NOT NULL,PRIMARY KEY(space_id,event_seq)) WITHOUT ROWID;
            INSERT INTO devices SELECT zeroblob(16),space_id,'legacy',zeroblob(32),NULL FROM spaces;
            INSERT INTO server_events SELECT space_id,1,NULL,zeroblob(16),zeroblob(32),x'ff' FROM spaces;")?;
        initialize(&mut db, false)?;
        let invitation = |db: &Connection| {
            db.query_row("SELECT invitation_id FROM pairing_codes WHERE code_hash=zeroblob(32) AND created_at_ms=123 AND purpose='join' AND consumed_at_ms IS NULL",[],|r|r.get::<_,[u8;16]>(0))
        };
        let id = invitation(&db)?;
        initialize(&mut db, false)?;
        assert_eq!(invitation(&db)?, id);
        assert_eq!(
            db.query_row(
                "SELECT event_cbor FROM server_events WHERE device_id=zeroblob(16)",
                [],
                |r| r.get::<_, Vec<u8>>(0)
            )?,
            [255]
        );
        db.execute(
            "INSERT INTO server_events SELECT space_id,2,NULL,NULL,zeroblob(32),x'' FROM spaces",
            [],
        )?;
        assert!(db.execute("INSERT INTO server_events SELECT space_id,3,NULL,randomblob(16),zeroblob(32),x'' FROM spaces",[]).is_err());
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
        Ok(())
    }

    #[test]
    fn legacy_shared_root_and_lease_expand_per_space() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("server.db");
        let mut db = sc_storage::open(&path)?;
        initialize(&mut db, false)?;
        let a = SpaceId(db.query_row("SELECT space_id FROM spaces", [], |r| r.get(0))?);
        let b = SpaceId([2; 16]);
        let item = ItemId([3; 32]);
        let blob = BlobId([4; 32]);
        db.execute("INSERT INTO spaces(space_id) VALUES(?)", [b.0])?;
        db.execute_batch("DELETE FROM space_policies;
            DROP INDEX lease_cut; ALTER TABLE snapshot_leases DROP COLUMN space_id;
            INSERT INTO snapshot_leases VALUES(zeroblob(16),1,100);
            INSERT INTO server_items(space_id,item_id,record_rev,item_cbor,updated_at_ms,accessed_at_ms)
                SELECT space_id,zeroblob(32),2,x'',0,0 FROM spaces;
            INSERT INTO server_events SELECT space_id,2,NULL,NULL,zeroblob(32),x'' FROM spaces;")?;
        db.execute(
            "INSERT INTO devices VALUES(zeroblob(16),?,'test',zeroblob(32),NULL)",
            [a.0],
        )?;
        db.execute(
            "INSERT INTO snapshots VALUES(zeroblob(16),zeroblob(16),?,1)",
            [a.0],
        )?;
        db.execute("UPDATE server_items SET item_id=?", [item.0])?;
        db.execute("INSERT INTO blobs VALUES(?,1,0)", [blob.0])?;
        sc_storage::add_root(&db, &item.0, blob)?;
        drop(db);
        let mut db = sc_storage::open(&path)?;
        initialize(&mut db, false)?;
        initialize(&mut db, false)?;
        assert_eq!(
            db.query_row("SELECT sum(enabled) FROM space_policies", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM blob_roots WHERE length(owner)=48",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            2
        );
        let through = EventSeq::try_from(2_i64)?;
        assert_eq!(crate::snapshots::compact(&mut db, a, through, 10)?, 0);
        assert_eq!(crate::snapshots::compact(&mut db, b, through, 10)?, 1);
        assert!(SnapshotLease::oldest_cut_in(&db, Some(b), 10)?.is_none());
        sc_storage::remove_roots(&db, &owner(b, item), through)?;
        assert_eq!(sc_storage::mark(&mut db, 10)?, 0);
        assert_eq!(
            db.query_row("SELECT owner FROM blob_roots", [], |r| r
                .get::<_, [u8; 48]>(0))?,
            owner(a, item)
        );
        sc_storage::remove_roots(&db, &owner(a, item), through)?;
        assert_eq!(sc_storage::mark(&mut db, 10)?, 0);
        assert_eq!(sc_storage::mark(&mut db, 100)?, 1);
        Ok(())
    }
}
