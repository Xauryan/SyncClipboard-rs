//! Single writer for local copies, durable cursors and clipboard write decisions.
//! Clocks and the transport are supplied by the runtime.
mod cache;
pub use cache::{ANDROID_CAS_MAX_BYTES, CacheStats, DESKTOP_CAS_MAX_BYTES};
pub mod files;
mod history;
pub mod tree;
pub mod vault;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, params};
use sc_model::*;
use sc_protocol::{BLOB_LIMIT, INLINE_LIMIT, WireMessage as Msg, decode_item, encode_item};
use sc_storage::Cas;
use std::path::Path;

const LIVE_MS: i64 = 15_000;

#[derive(Clone, Copy)]
pub struct ContentPolicy {
    pub max_bytes: usize,
}

impl Default for ContentPolicy {
    fn default() -> Self {
        Self {
            max_bytes: BLOB_LIMIT,
        }
    }
}

pub fn is_invitation(text: &str) -> bool {
    const PREFIX: &str = "syncclip://pair?";
    text.trim_start()
        .get(..PREFIX.len())
        .is_some_and(|s| s.eq_ignore_ascii_case(PREFIX))
}

impl ContentPolicy {
    pub fn read_text(self, cas: &Cas, item: ClipItem) -> Result<Option<String>> {
        let Some(rep) = item
            .representations
            .into_iter()
            .find(|r| r.mime == Mime::Text)
        else {
            return Ok(None);
        };
        let bytes = match rep.payload {
            Payload::Inline(bytes) => bytes,
            Payload::BlobRef { id, size } => {
                if size > self.max_bytes.min(BLOB_LIMIT) as u64 {
                    return Ok(None);
                }
                let bytes = std::fs::read(cas.path(id))?;
                ensure!(bytes.len() as u64 == size, "wrong blob length");
                bytes
            }
        };
        Ok(String::from_utf8(bytes)
            .ok()
            .filter(|text| self.allows(text, false)))
    }

    pub fn allows(self, text: &str, sensitive: bool) -> bool {
        !sensitive
            && !is_invitation(text)
            && !text.is_empty()
            && !text.contains('\0')
            && text.len() <= self.max_bytes.min(BLOB_LIMIT)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardFile {
    pub owner: ItemId,
    pub head_rev: HeadRev,
    pub generation: u64,
    pub directory: bool,
    // A validated single component until the receiver materializes it.
    pub path: std::path::PathBuf,
}

#[derive(Clone, Debug)]
pub struct Write {
    pub file: Option<ClipboardFile>,
    pub receipt: u64,
    pub activated: bool,
    pub text: String,
    pub image: Option<Image>,
    pub html: Option<String>,
}

#[derive(Clone, Debug)]
pub struct Image {
    pub mime: Mime,
    pub bytes: std::sync::Arc<[u8]>,
}

/// A capture that finished preparation out of order must never become live,
/// even when a server clock clamp would make it appear newer.
#[derive(Clone, Copy)]
pub struct LocalCapture {
    pub at_ms: i64,
    pub superseded: bool,
}

impl From<i64> for LocalCapture {
    fn from(at_ms: i64) -> Self {
        Self {
            at_ms,
            superseded: false,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Capture {
    Ignored,
    Echo,
    Queued(OpId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Notice {
    HistoryOnly,
    LostHead,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CaptureOrigin {
    Clipboard,
    Share,
    Screenshot,
    Otp,
    ManualUpload,
}

impl CaptureOrigin {
    pub fn online_only(self) -> bool {
        matches!(self, Self::Screenshot | Self::Otp)
    }
}

/// Owned by the live connection only. There is deliberately no outbox row,
/// durable history placeholder, or local clipboard fence to recover.
pub struct OnlineOnly {
    pub op: OpId,
    pub item_id: ItemId,
    pub blob: Option<BlobId>,
    pub message: Msg,
    _lease: Option<sc_storage::BlobLease>,
}

pub struct SyncCoordinator {
    db: Connection,
    pub vault: Option<vault::Vault>,
    pub cas: Cas,
    pub space: SpaceId,
    pub policy: ContentPolicy,
    pub cas_max_bytes: u64,
    local_fence: Option<OpId>,
    // An early replay page can carry the local operation while a later
    // page supplies the authoritative Head. Never restore this on restart.
    replay_online: Option<(OpId, ItemId)>,
    receipt: Option<(u64, BlobId)>,
    writes: u64,
    offline_since: Option<i64>,
    clock_delta: i64,
}

impl SyncCoordinator {
    pub fn cas_dir(root: &Path) -> std::path::PathBuf {
        let old = root.join("client-cas");
        if old.is_dir() {
            old
        } else {
            root.join("client/cas")
        }
    }

    pub fn open(root: &Path, space: SpaceId, policy: ContentPolicy, now: i64) -> Result<Self> {
        Self::open_inner(root, space, policy, now, None)
    }
    pub fn open_vault(
        root: &Path,
        vault: vault::Vault,
        policy: ContentPolicy,
        now: i64,
    ) -> Result<Self> {
        Self::open_inner(root, vault.space, policy, now, Some(vault))
    }
    fn open_inner(
        root: &Path,
        space: SpaceId,
        policy: ContentPolicy,
        now: i64,
        vault: Option<vault::Vault>,
    ) -> Result<Self> {
        sc_storage::private_dir(root)?;
        let mut db = sc_storage::open(
            vault
                .as_ref()
                .map(|v| v.path().to_owned())
                .unwrap_or_else(|| root.join("client.db")),
        )?;
        db.execute_batch("PRAGMA synchronous=NORMAL;")?;
        let cas = if vault.is_some() {
            vault::Vault::initialize(&db)?;
            Cas::new(root.join("client/cas").join(hex::encode(space.0)))?
        } else {
            let cas = Cas::new(Self::cas_dir(root))?;
            history::initialize(&mut db, &cas)?;
            cas
        };
        db.execute(
            "INSERT OR IGNORE INTO client_space_state(space_id) VALUES (?)",
            [space.0],
        )?;
        let local_fence = db
            .query_row(
                "SELECT op_id FROM pending_ops WHERE space_id=? ORDER BY rowid DESC LIMIT 1",
                [space.0],
                |r| r.get(0).map(OpId),
            )
            .optional()?;
        Ok(Self {
            db,
            vault,
            cas,
            space,
            policy,
            cas_max_bytes: DESKTOP_CAS_MAX_BYTES,
            local_fence,
            replay_online: None,
            receipt: None,
            writes: 0,
            offline_since: Some(now),
            clock_delta: 0,
        })
    }

    pub fn state(&self) -> Result<SpaceState> {
        let (epoch, seq, rev, key, membership) = self.db.query_row(
            "SELECT space_epoch,event_seq,head_rev,key_epoch,membership_rev
             FROM client_space_state WHERE space_id=?",
            [self.space.0],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            },
        )?;
        Ok(SpaceState {
            mode: if self.vault.is_some() {
                SpaceMode::Encrypted
            } else {
                SpaceMode::Plain
            },
            space_epoch: SpaceEpoch(epoch as u64),
            event_seq: EventSeq::try_from(seq)?,
            head_rev: HeadRev(rev as u64),
            key_epoch: KeyEpoch(
                self.vault
                    .as_ref()
                    .map_or(u32::try_from(key)?, vault::Vault::epoch),
            ),
            membership_rev: MembershipRev(membership as u64),
        })
    }

    pub fn head(&self) -> Result<Option<ItemId>> {
        Ok(self.db.query_row(
            "SELECT head_item_id FROM client_space_state WHERE space_id=?",
            [self.space.0],
            |r| r.get::<_, Option<_>>(0).map(|id| id.map(ItemId)),
        )?)
    }

    pub fn disconnected(&mut self, now: i64) {
        self.replay_online = None;
        self.offline_since.get_or_insert(now);
    }

    pub fn welcome(
        &mut self,
        state: SpaceState,
        server_ms: i64,
        local_midpoint_ms: i64,
        now: i64,
    ) -> Result<()> {
        ensure!(
            state.mode == self.state()?.mode && state.space_epoch == self.state()?.space_epoch,
            "snapshot required"
        );
        self.clock_delta = server_ms.saturating_sub(local_midpoint_ms);
        self.db.execute(
            "UPDATE client_space_state SET key_epoch=?,membership_rev=? WHERE space_id=?",
            params![
                i64::from(state.key_epoch.0),
                i64::try_from(state.membership_rev.0)?,
                self.space.0
            ],
        )?;
        // Also covers an operation queued just before an outage or a process restart.
        self.db.execute(
            "UPDATE pending_ops SET is_live=0 WHERE space_id=? AND captured_ms<?",
            params![self.space.0, now.saturating_sub(LIVE_MS)],
        )?;
        self.offline_since = None;
        Ok(())
    }

    pub fn capture(
        &mut self,
        text: &str,
        sensitive: bool,
        receipt: Option<u64>,
        now: i64,
    ) -> Result<Capture> {
        self.capture_text(text, sensitive, receipt, now, None)
    }

    pub fn capture_text(
        &mut self,
        text: &str,
        sensitive: bool,
        receipt: Option<u64>,
        now: i64,
        prepared: Option<ClipItem>,
    ) -> Result<Capture> {
        self.capture_prepared(text, sensitive, receipt, now, prepared, None)
    }
    pub fn capture_prepared(
        &mut self,
        text: &str,
        sensitive: bool,
        receipt: Option<u64>,
        now: impl Into<LocalCapture>,
        prepared: Option<ClipItem>,
        stream: Option<vault::StreamKey>,
    ) -> Result<Capture> {
        // A backend may report an older write after we issued its successor.
        // Untagged copies always go through, even if the bytes are identical.
        if receipt.is_some_and(|token| token < self.writes) {
            return Ok(Capture::Ignored);
        }
        if let Some(token) = receipt
            && self
                .receipt
                .take_if(|(id, _)| *id == token)
                .is_some_and(|(_, hash)| hash == BlobId::digest(text.as_bytes()))
        {
            return Ok(Capture::Echo);
        }
        if !self.policy.allows(text, sensitive) {
            return Ok(Capture::Ignored);
        }
        let item = match prepared {
            Some(item) => item,
            None if text.len() > INLINE_LIMIT => {
                ensure!(
                    self.vault.is_none(),
                    "encrypted text requires streaming import"
                );
                files::store_bytes(&self.cas, Mime::Text, text.as_bytes())?
            }
            None => ClipItem {
                representations: vec![Representation {
                    mime: Mime::Text,
                    payload: Payload::Inline(text.as_bytes().to_vec()),
                }],
                title: None,
                tags: vec![],
            },
        };
        self.queue_prepared(item, now, None, stream)
    }

    pub fn pin_tree(&mut self, owner: ItemId, graph: &tree::Graph, now: i64) -> Result<()> {
        self.record_rev(owner)?;
        let tx = self.db.transaction()?;
        graph.pin(&tx, now)?;
        sc_storage::add_root(
            &tx,
            &owner.0,
            *graph
                .order
                .last()
                .ok_or_else(|| anyhow::anyhow!("empty graph"))?,
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn online_only(
        &mut self,
        origin: CaptureOrigin,
        item: ClipItem,
        stream: Option<vault::StreamKey>,
        now: i64,
    ) -> Result<OnlineOnly> {
        ensure!(self.offline_since.is_none(), "online connection required");
        let blob = match (origin, item.representations.as_slice()) {
            (
                CaptureOrigin::Screenshot,
                [
                    Representation {
                        mime,
                        payload: Payload::BlobRef { id, size },
                    },
                ],
            ) if mime.compressed_media() && (1..=20 * 1024 * 1024).contains(size) => Some(*id),
            (
                CaptureOrigin::Otp,
                [
                    Representation {
                        mime: Mime::Text,
                        payload: Payload::Inline(bytes),
                    },
                ],
            ) if bytes.len() <= INLINE_LIMIT
                && self.policy.allows(std::str::from_utf8(bytes)?, false) =>
            {
                None
            }
            _ => anyhow::bail!("unexpected transient capture"),
        };
        let mut op = OpId([0; 16]);
        getrandom::fill(&mut op.0)?;
        let client_ts_ms = now.saturating_add(self.clock_delta);
        let (item_id, message) = if let Some(v) = &self.vault {
            let envelope = v.encrypt(op, &item, stream.as_ref())?;
            (
                envelope.item_id(),
                Msg::AppendEncrypted {
                    envelope,
                    client_ts_ms,
                    is_live: true,
                },
            )
        } else {
            (
                item.item_id(),
                Msg::AppendClip {
                    op_id: op,
                    item,
                    client_ts_ms,
                    is_live: true,
                },
            )
        };
        message.encode()?;
        if let Some(id) = blob {
            // Unacknowledged ciphertext is collectible after the upload lease.
            let tx = self.db.transaction()?;
            sc_storage::begin_upload(&tx, id, now / 1000)?;
            sc_storage::seal_in(&tx, id, &[])?;
            tx.commit()?;
        }
        Ok(OnlineOnly {
            op,
            item_id,
            blob,
            message,
            _lease: blob.map(|id| self.cas.read_lease(id)),
        })
    }

    pub fn acknowledge_online(&mut self, sent: &OnlineOnly, ack: &Msg) -> Result<()> {
        let Msg::AppendAck {
            op_id,
            head_rev,
            head_item_id,
            became_head,
            ..
        } = ack
        else {
            anyhow::bail!("expected AppendAck")
        };
        ensure!(*op_id == sent.op, "unexpected online receipt");
        let tx = self.db.transaction()?;
        if let Some(id) = sent.blob {
            sc_storage::add_root(&tx, &sent.item_id.0, id)?;
            sc_storage::release_root_upload(&tx, &sent.item_id.0)?;
        }
        // A losing receipt names another device's Head. Only Changes can
        // install that item and request the corresponding clipboard write.
        let own_head = *became_head && *head_item_id == Some(sent.item_id);
        if own_head {
            set_head(&tx, self.space, *head_rev, *head_item_id, false)?;
        }
        tx.commit()?;
        if !own_head && self.replay_online.is_some_and(|(op, _)| op == sent.op) {
            self.replay_online = None;
        }
        Ok(())
    }

    pub fn queue(&mut self, item: ClipItem, now: i64) -> Result<Capture> {
        self.queue_snapshot(item, now, None)
    }

    pub fn queue_snapshot(
        &mut self,
        item: ClipItem,
        now: i64,
        graph: Option<&tree::Graph>,
    ) -> Result<Capture> {
        self.queue_prepared(item, now, graph, None)
    }
    pub fn queue_prepared(
        &mut self,
        item: ClipItem,
        capture: impl Into<LocalCapture>,
        graph: Option<&tree::Graph>,
        stream: Option<vault::StreamKey>,
    ) -> Result<Capture> {
        let LocalCapture {
            at_ms: now,
            superseded,
        } = capture.into();
        let mut op = OpId([0; 16]);
        getrandom::fill(&mut op.0)?;
        let envelope = self
            .vault
            .as_ref()
            .map(|v| v.encrypt(op, &item, stream.as_ref()))
            .transpose()?;
        let id = envelope
            .as_ref()
            .map_or_else(|| item.item_id(), |e| e.item_id());
        let live = !superseded
            && self
                .offline_since
                .is_none_or(|start| now.saturating_sub(start) <= LIVE_MS);
        let tx = self.db.transaction()?;
        if let Some(graph) = graph {
            ensure!(
                graph.order.last() == Some(&tree::descriptor(&item)?.0),
                "wrong directory root"
            );
            graph.pin(&tx, now)?;
        }
        for rep in &item.representations {
            if let Payload::BlobRef { id: blob, .. } = rep.payload {
                sc_storage::begin_upload(&tx, blob, now / 1000)?;
                sc_storage::seal_in(&tx, blob, &[])?;
                sc_storage::add_root(&tx, &id.0, blob)?;
            }
        }
        let encoded = if let (Some(v), Some(e)) = (&self.vault, &envelope) {
            v.save(&tx, e, 0, now, false)?
        } else {
            let encoded = encode_item(&item)?;
            history::put(
                &tx,
                &self.cas,
                self.space,
                &sc_protocol::Change {
                    encrypted: None,
                    event_seq: EventSeq::ZERO,
                    item_id: id,
                    item: Some(item),
                    op_id: Some(op),
                    meta: RecordMeta {
                        accessed_at_ms: now,
                        ..Default::default()
                    },
                },
                false,
            )?;
            encoded
        };
        tx.execute(
            "INSERT INTO pending_ops(space_id,op_id,item_id,captured_ms,is_live,item_cbor) VALUES (?,?,?,?,?,?)",
            params![self.space.0, op.0, id.0, now, live,encoded],
        )?;
        tx.execute(
            "UPDATE client_space_state SET needs_write=needs_write AND ?,history_revision=history_revision+1 WHERE space_id=?",
            params![superseded, self.space.0],
        )?;
        tx.commit()?;
        if !superseded {
            self.local_fence = Some(op);
        }
        Ok(Capture::Queued(op))
    }

    pub fn pending_count(&self) -> Result<i64> {
        Ok(self.db.query_row(
            "SELECT count(*) FROM pending_ops WHERE space_id=?",
            [self.space.0],
            |r| r.get(0),
        )?)
    }

    pub fn next_append(&self) -> Result<Option<Msg>> {
        self.pending(false)
    }

    /// Inline appends may pass an unfinished upload. Demote the earlier copies
    /// durably so they cannot reclaim Head after a reconnect or a clock clamp.
    pub fn next_inline(&self) -> Result<Option<Msg>> {
        let next = self.pending(true)?;
        if let Some(op_id) = match &next {
            Some(Msg::AppendClip {
                op_id,
                is_live: true,
                ..
            }) => Some(*op_id),
            Some(Msg::AppendEncrypted {
                envelope,
                is_live: true,
                ..
            }) => Some(envelope.op),
            _ => None,
        } {
            self.db.execute(
                "UPDATE pending_ops SET is_live=0
                 WHERE space_id=? AND rowid<(SELECT rowid FROM pending_ops WHERE op_id=?)",
                params![self.space.0, op_id.0],
            )?;
        }
        Ok(next)
    }

    fn pending(&self, inline_only: bool) -> Result<Option<Msg>> {
        let next = self
            .db
            .query_row(
                "SELECT op_id,item_cbor,captured_ms,is_live FROM pending_ops p
            WHERE space_id=?
               AND (NOT ? OR NOT EXISTS(SELECT 1 FROM blob_roots WHERE owner=p.item_id))
               ORDER BY p.rowid LIMIT 1",
                params![self.space.0, inline_only],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get(3)?,
                    ))
                },
            )
            .optional()?;
        next.map(|(op, bytes, time, is_live)| {
            if let Some(v) = &self.vault {
                let op = OpId(op);
                let mut envelope = v.load(sc_protocol::encrypted::Envelope::id_for(op), &bytes)?;
                if envelope.epoch != v.epoch() {
                    let (item, stream) = v.decrypt(&envelope)?;
                    envelope = v.encrypt(op, &item, stream.as_ref())?;
                }
                return Ok(Msg::AppendEncrypted {
                    envelope,
                    client_ts_ms: time.saturating_add(self.clock_delta),
                    is_live,
                });
            }
            Ok(Msg::AppendClip {
                op_id: OpId(op),
                item: decode_item(&bytes)?,
                client_ts_ms: time.saturating_add(self.clock_delta),
                is_live,
            })
        })
        .transpose()
    }

    pub fn acknowledge(&mut self, ack: &Msg) -> Result<Option<Notice>> {
        let Msg::AppendAck {
            op_id,
            head_rev,
            became_head,
            head_item_id,
            event_seq,
        } = ack
        else {
            anyhow::bail!("expected AppendAck")
        };
        let tx = self.db.transaction()?;
        let (live, id) = tx.query_row(
            "DELETE FROM pending_ops WHERE space_id=? AND op_id=? RETURNING is_live,item_id",
            params![self.space.0, op_id.0],
            |r| Ok((r.get::<_, bool>(0)?, ItemId(r.get(1)?))),
        )?;
        sc_storage::release_root_upload(&tx, &id.0)?;
        // A lost acknowledgement can be retried after a snapshot that no
        // longer contains the purged copy. Discard only its outbox placeholder.
        if self.vault.is_none()
            && tx.query_row("SELECT event_seq>=?1 AND NOT EXISTS(SELECT 1 FROM pending_ops WHERE space_id=?2 AND item_id=?3)
                AND EXISTS(SELECT 1 FROM client_items WHERE space_id=?2 AND item_id=?3 AND record_rev=0)
                FROM client_space_state WHERE space_id=?2",params![event_seq.get(),self.space.0,id.0],|r|r.get::<_,bool>(0))? {
            history::put(&tx,&self.cas,self.space,&sc_protocol::Change{
                item_id:id,event_seq:*event_seq,item:None,encrypted:None,meta:Default::default(),op_id:None
            },false)?;
            tx.execute("UPDATE client_space_state SET history_revision=history_revision+1 WHERE space_id=?",[self.space.0])?;
        }
        // The receipt does not prove we have seen every preceding event. Only
        // Changes advances the cursor, including for copies originating here.
        set_head(&tx, self.space, *head_rev, *head_item_id, false)?;
        tx.commit()?;
        if self.local_fence == Some(*op_id) {
            self.local_fence = None;
        }
        Ok(if *became_head {
            None
        } else if live {
            Some(Notice::LostHead)
        } else {
            Some(Notice::HistoryOnly)
        })
    }

    pub fn changes(&mut self, message: &Msg) -> Result<()> {
        self.changes_during(message, None)
    }

    pub fn changes_during(&mut self, message: &Msg, online: Option<&OnlineOnly>) -> Result<()> {
        let Msg::Changes {
            events,
            head_rev,
            head_item_id,
            has_more,
            ..
        } = message
        else {
            anyhow::bail!("expected Changes")
        };
        let mut cursor = self.state()?.event_seq;
        let tx = self.db.transaction()?;
        for event in events {
            if event.event_seq <= cursor {
                continue;
            }
            ensure!(
                event.event_seq.get() == cursor.get() + 1,
                "non-contiguous event stream"
            );
            if let Some(v) = &self.vault {
                v.apply(&tx, event, false)?;
            } else {
                ensure!(event.encrypted.is_none(), "unexpected encrypted change");
                history::put(&tx, &self.cas, self.space, event, false)?;
            }
            cursor = event.event_seq;
        }
        tx.execute(
            "UPDATE client_space_state SET history_revision=history_revision+(event_seq<>?1),event_seq=?1 WHERE space_id=?2",
            params![cursor.get(), self.space.0],
        )?;
        let seen = online
            .filter(|sent| {
                events
                    .iter()
                    .any(|e| e.op_id == Some(sent.op) && e.item_id == sent.item_id)
            })
            .map(|sent| (sent.op, sent.item_id))
            .or(self.replay_online);
        if !has_more {
            let own_head = online.is_some_and(|sent| Some(sent.item_id) == *head_item_id)
                || seen.is_some_and(|(_, id)| Some(id) == *head_item_id);
            set_head(
                &tx,
                self.space,
                *head_rev,
                *head_item_id,
                self.local_fence.is_none() && !own_head,
            )?;
        }
        tx.commit()?;
        self.replay_online = if *has_more { seen } else { None };
        Ok(())
    }

    pub fn stream_key(&self, id: ItemId) -> Result<Option<vault::StreamKey>> {
        match &self.vault {
            None => Ok(None),
            Some(v) => Ok(v.read(&self.db, id)?.1),
        }
    }
    pub fn item(&self, id: ItemId) -> Result<ClipItem> {
        if let Some(v) = &self.vault {
            return Ok(v.read(&self.db, id)?.0);
        }
        let (bytes, file_name) = self.db.query_row(
            "SELECT item_cbor,file_name FROM client_items WHERE space_id=? AND item_id=?",
            params![self.space.0, id.0],
            |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Option<String>>(1)?)),
        )?;
        let mut item = decode_item(&bytes)?;
        if file_name.is_some() {
            item.title = file_name;
        }
        Ok(item)
    }

    pub fn wanted(&self) -> Result<Option<ItemId>> {
        if self.local_fence.is_some() {
            return Ok(None);
        }
        Ok(self
            .db
            .query_row(
                "SELECT head_item_id FROM client_space_state
             WHERE space_id=? AND needs_write=1 AND head_item_id IS NOT NULL",
                [self.space.0],
                |r| r.get(0).map(ItemId),
            )
            .optional()?)
    }

    pub fn begin_download(&self, id: BlobId, now: i64) -> Result<bool> {
        // A cached fetch can be cancelled before downloaded(). Its live
        // guard is enough; do not re-arm the 30 minute upload grace period.
        if self.cas.is_leased(id)
            && self.db.query_row(
                "SELECT EXISTS(SELECT 1 FROM blobs b JOIN blob_roots r USING(blob_id)
             WHERE b.blob_id=? AND b.state=1 AND r.removed_seq IS NULL)",
                [id.0],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(false);
        }
        Ok(sc_storage::begin_upload(&self.db, id, now / 1000)? == sc_storage::Upload::Pending)
    }

    pub fn downloaded(&mut self, owner: ItemId, id: BlobId) -> Result<()> {
        self.record_rev(owner)?;
        let tx = self
            .db
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        sc_storage::seal_in(&tx, id, &[])?;
        sc_storage::add_root(&tx, &owner.0, id)?;
        sc_storage::release_root_upload(&tx, &owner.0)?;
        tx.commit()?;
        self.index_download(owner, id)?;
        Ok(())
    }

    /// Mobile snapshots include cache presence. Desktop thumbnail requests
    /// must not invalidate the very UI generation awaiting their response.
    pub fn downloaded_media(&mut self, owner: ItemId, id: BlobId) -> Result<()> {
        self.downloaded(owner, id)?;
        if self.vault.is_none() && text_blob(&self.item(owner)?).is_none() {
            self.db.execute("UPDATE client_space_state SET history_revision=history_revision+1 WHERE space_id=?",[self.space.0])?;
        }
        Ok(())
    }

    pub fn text(&self, id: ItemId) -> Result<Option<String>> {
        let item = self.item(id)?;
        if let Some(key) = self.stream_key(id)? {
            let Some((blob, size)) = text_blob(&item) else {
                return Ok(None);
            };
            if size > self.policy.max_bytes.min(BLOB_LIMIT) as u64 {
                return Ok(None);
            }
            let mut bytes = Vec::new();
            key.decrypt(self.cas.open(blob)?, &mut bytes, size)?;
            return Ok(String::from_utf8(bytes)
                .ok()
                .filter(|s| self.policy.allows(s, false)));
        }
        self.policy.read_text(&self.cas, item)
    }

    /// Re-check the current head and fence after asynchronous Blob I/O.
    pub fn take_write(&mut self, id: ItemId) -> Result<Option<Write>> {
        if self.wanted()? != Some(id) {
            return Ok(None);
        }
        let text = self.text(id)?;
        self.consume_write(id)?;
        Ok(text.map(|text| self.write(text)))
    }

    pub fn consume_write(&self, id: ItemId) -> Result<bool> {
        if self.wanted()? != Some(id) {
            return Ok(false);
        }
        self.db.execute(
            "UPDATE client_space_state SET needs_write=0 WHERE space_id=?",
            [self.space.0],
        )?;
        Ok(true)
    }

    pub fn write(&mut self, text: String) -> Write {
        self.writes += 1;
        self.receipt = Some((self.writes, BlobId::digest(text.as_bytes())));
        Write {
            file: None,
            receipt: self.writes,
            activated: false,
            text,
            image: None,
            html: None,
        }
    }

    pub fn history(&self) -> Result<Vec<String>> {
        Ok(self
            .query(&HistoryQuery::default())?
            .rows
            .into_iter()
            .map(|r| r.preview)
            .collect())
    }
}

fn set_head(
    db: &Connection,
    space: SpaceId,
    rev: HeadRev,
    id: Option<ItemId>,
    write: bool,
) -> Result<()> {
    db.execute(
        "UPDATE client_space_state SET head_rev=?1,head_item_id=?2,needs_write=?3
        WHERE space_id=?4 AND head_rev<?1",
        params![i64::try_from(rev.0)?, id.map(|i| i.0), write, space.0],
    )?;
    Ok(())
}

pub fn text_blob(item: &ClipItem) -> Option<(BlobId, u64)> {
    item.representations.iter().find_map(|rep| match rep {
        Representation {
            mime: Mime::Text,
            payload: Payload::BlobRef { id, size },
        } => Some((*id, *size)),
        _ => None,
    })
}

fn release_orphans(db: &Connection) -> Result<()> {
    db.execute(
        "DELETE FROM blob_roots WHERE removed_seq IS NULL AND owner NOT IN (
        SELECT item_id FROM client_items UNION SELECT item_id FROM pending_ops
        UNION SELECT head_item_id FROM client_space_state WHERE head_item_id IS NOT NULL)",
        [],
    )?;
    Ok(())
}

/// Collect only local objects. A snapshot swap can remove rows while their
/// offline appends still need the original content.
pub fn collect(path: &Path, cas: &Cas, now: i64) -> Result<()> {
    collect_and_measure(path, cas, now, u64::MAX).map(|_| ())
}

/// Check disk usage off the actor. Only the single writer can authenticate
/// sealed metadata before evicting media in an unlocked space.
pub fn collect_and_measure(path: &Path, cas: &Cas, now: i64, limit: u64) -> Result<bool> {
    let mut db = sc_storage::open(path)?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    release_orphans(&tx)?;
    sc_storage::mark_client_in(&tx, cas, now / 1000)?;
    tx.commit()?;
    sc_storage::sweep_limited(&mut db, cas, 500)?;
    Ok(limit != u64::MAX
        && sc_storage::cached_blobs(&db, cas)?
            .iter()
            .map(|(_, n)| n)
            .sum::<u64>()
            > limit)
}

pub mod cf_html;
