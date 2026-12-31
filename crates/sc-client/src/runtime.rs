mod clipboard;
use clipboard::Clipboard;
mod snapshot;
#[cfg(test)]
mod tests;
use crate::{Credentials, Socket, Transport};
use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use sc_core::vault::{Recovery, StreamKey, wire_len};
use sc_core::{
    Capture, ContentPolicy, Image, LocalCapture, Notice, SyncCoordinator, Write, files, tree,
};
use sc_core::{
    ClipboardFile,
    tree::preflight::{Limits, PreflightOutcome, preflight},
};
use sc_model::{
    BlobId, ClipItem, EventSeq, HeadRev, IMAGE_LIMIT, ItemId, Mime, OpId, Payload, Representation,
    image_size,
};
use sc_model::{HistoryPage, HistoryQuery, RecordPatch};
use sc_protocol::encrypted::Roster;
use sc_protocol::{BLOB_LIMIT, INLINE_LIMIT, WireMessage as Msg};
use std::sync::{
    Arc,
    atomic::{AtomicU32, AtomicU64, Ordering},
};
use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinSet,
    time::{Duration, Instant, sleep_until, timeout},
};
use tokio_tungstenite::tungstenite::Message;

fn primary(item: &ClipItem) -> Result<&Representation> {
    item.representations
        .iter()
        .find(|rep| rep.mime != Mime::Html)
        .or_else(|| item.representations.first())
        .context("empty item")
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(Clone, Debug)]
pub struct Status {
    pub online: bool,
    pub cursor: EventSeq,
    pub head_rev: HeadRev,
    pub head: Option<ItemId>,
    pub pending: i64,
    pub vault_admin: bool,
    pub approved: bool,
    pub membership_rev: u64,
    pub pending_approvals: u32,
    pub pending_devices: Vec<sc_model::DeviceInfo>,
    pub history_revision: i64,
    pub notice: Option<Notice>,
    pub error: Option<String>,
}

pub enum Command {
    Capture {
        text: String,
        sensitive: bool,
        receipt: Option<u64>,
    },
    Push(String),
    Rich {
        text: String,
        html: String,
    },
    CapturePath(PathBuf),
    Receive(ClipboardFile, PathBuf),
    PushFile(PathBuf),
    PushDir(PathBuf),
    PullDir(PathBuf),
    SubmitFile(std::fs::File, String, String),
    Snapshot(ClipItem),
    PullFile(PathBuf),
    Image(Image),
    PullAndApply,
    Pull,
    History,
    Query(HistoryQuery, oneshot::Sender<Result<HistoryPage>>),
    ImageSource(ItemId, oneshot::Sender<Result<(Mime, PathBuf)>>),
    PurgeItems(Vec<ItemId>),
    Patch {
        item_id: ItemId,
        expected_record_rev: i64,
        patch: RecordPatch,
    },
    Activate {
        item_id: ItemId,
        expected_head_rev: Option<u64>,
        plain_text_only: bool,
    },
    Wake,
    Screen(bool),
    RevokeEncrypted(sc_model::DeviceId),
    Approve(sc_model::DeviceId),
    Rotate,
    Recover(Recovery),
    RecoveryCode,
    SyncOnce(Instant),
    RecordRevision(ItemId, oneshot::Sender<Result<EventSeq>>),
    Endpoint(String),
    Network(bool),
    Describe(ItemId, oneshot::Sender<Result<ClipItem>>),
}

type Reply = oneshot::Sender<Result<String>>;
struct Request {
    command: Command,
    prepared: Option<ClipItem>,
    stream: Option<StreamKey>,
    tree: Option<(Box<tree::Graph>, String)>,
    captured: i64,
    sequence: u64,
    reply: Reply,
}

#[derive(Clone)]
pub struct Client {
    clipboard: Arc<Clipboard>,
    requests: mpsc::Sender<Request>,
    actor: tokio::task::AbortHandle,
    sequence: Arc<AtomicU64>,
    cas: sc_storage::Cas,
    policy: ContentPolicy,
    encrypted: Option<(sc_model::SpaceId, Arc<AtomicU32>)>,
    pub transport: Transport,
    pub status: watch::Receiver<Status>,
    pub writes: watch::Receiver<Option<Write>>,
}

impl Client {
    pub fn start(root: &Path, credentials: Credentials, policy: ContentPolicy) -> Result<Self> {
        Self::start_with_peer(root, credentials, policy, false)
    }

    pub fn start_with_peer(
        root: &Path,
        credentials: Credentials,
        policy: ContentPolicy,
        local_peer: bool,
    ) -> Result<Self> {
        Self::start_plain(root, credentials, policy, local_peer, true)
    }

    pub fn start_plain(
        root: &Path,
        credentials: Credentials,
        policy: ContentPolicy,
        local_peer: bool,
        network: bool,
    ) -> Result<Self> {
        ensure!(
            !credentials.encrypted && !root.join("vault").try_exists()?,
            "unlock the encrypted profile"
        );
        let core = SyncCoordinator::open(root, credentials.space, policy, now())?;
        let transport = Transport::new(credentials)?.local_peer(local_peer);
        Self::launch(root, core, transport, network)
    }

    pub fn start_encrypted(
        root: &Path,
        session: crate::EncryptedSession,
        policy: ContentPolicy,
    ) -> Result<Self> {
        Self::start_vault(root, session, policy, true)
    }
    pub fn start_vault(
        root: &Path,
        session: crate::EncryptedSession,
        policy: ContentPolicy,
        network: bool,
    ) -> Result<Self> {
        let crate::EncryptedSession { vault, transport } = session;
        ensure!(
            transport.credentials.encrypted
                && transport.credentials.space == vault.space
                && transport.credentials.device == vault.device.public().device_id(),
            "mismatched vault"
        );
        let core = SyncCoordinator::open_vault(root, vault, policy, now())?;
        Self::launch(root, core, transport, network)
    }
    pub fn key_epoch(&self) -> Option<u32> {
        self.encrypted
            .as_ref()
            .map(|(_, epoch)| epoch.load(Ordering::Acquire))
    }
    pub async fn remove_device(&self, id: &str) -> Result<()> {
        if !self.encrypted() {
            return self.transport.remove_device(id).await;
        }
        let mut raw = [0; 16];
        hex::decode_to_slice(id, &mut raw)?;
        self.request(Command::RevokeEncrypted(sc_model::DeviceId(raw)))
            .await?;
        Ok(())
    }

    pub async fn set_endpoint(&mut self, ep: &str) -> Result<()> {
        self.request(Command::Endpoint(ep.into())).await?;
        self.transport.credentials.set_endpoint(ep)
    }
    pub fn encrypted(&self) -> bool {
        self.encrypted.is_some()
    }

    fn launch(
        root: &Path,
        core: SyncCoordinator,
        transport: Transport,
        network: bool,
    ) -> Result<Self> {
        let policy = core.policy;
        let encrypted = core
            .vault
            .as_ref()
            .map(|_| (core.space, transport.epoch.clone()));
        let cas = core.cas.clone();
        let (requests, rx) = mpsc::channel(32);
        let (writes, write_rx) = watch::channel(None);
        let state = core.state()?;
        let (status, status_rx) = watch::channel(Status {
            online: false,
            cursor: state.event_seq,
            head_rev: state.head_rev,
            head: core.head()?,
            pending: core.pending_count()?,
            vault_admin: core
                .vault
                .as_ref()
                .is_some_and(|v| v.device.recovery_public().is_some()),
            // A recovery code supplies content keys, never server approval.
            // Only an authenticated Welcome persists a membership revision.
            approved: core.vault.as_ref().is_none_or(|v| {
                v.device.recovery_public().is_some() || state.membership_rev.0 != 0
            }),
            membership_rev: state.membership_rev.0,
            pending_approvals: 0,
            pending_devices: Vec::new(),
            history_revision: core.history_revision()?,
            notice: None,
            error: None,
        });
        let path = core
            .vault
            .as_ref()
            .map(|v| v.path().to_owned())
            .unwrap_or_else(|| root.join("client.db"));
        let pool = cas.clone();
        let mut closed = status_rx.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _=closed.wait_for(|_|false)=>break,
                    _=tokio::time::sleep(Duration::from_secs(300))=>{}
                }
                let (path, cas) = (path.clone(), pool.clone());
                let result =
                    tokio::task::spawn_blocking(move || sc_core::collect(&path, &cas, now())).await;
                if let Ok(Err(e)) = result {
                    eprintln!("client gc: {e}");
                }
            }
        });
        let clipboard = Arc::new(Clipboard::new(root, encrypted.is_some())?);
        let actor = tokio::spawn(
            Actor {
                clipboard: clipboard.clone(),
                core,
                transport: transport.clone(),
                rx,
                writes,
                status,
                pulls: Vec::new(),
                images: JoinSet::new(),
                latest_capture: 0,
                plain_head: None,
                activated: None,
                screen: true,
                network,
                purge: None,
                once: None,
                applies: Vec::new(),
            }
            .run(),
        );
        Ok(Self {
            requests,
            clipboard,
            actor: actor.abort_handle(),
            sequence: Default::default(),
            cas,
            policy,
            encrypted,
            transport,
            status: status_rx,
            writes: write_rx,
        })
    }

    /// Cancel socket I/O and outstanding commands even if an IPC task still
    /// holds a client clone. The status channel closes when the actor drops.
    pub async fn stop(mut self) {
        self.actor.abort();
        let _ = self.status.wait_for(|_| false).await;
    }

    /// Force a replay from the durable cursor. A sleeping client borrows a
    /// connection for this request only, without changing the screen policy.
    pub async fn sync_once(&self, limit: Duration) -> Result<()> {
        let deadline = Instant::now()
            .checked_add(limit)
            .context("invalid sync deadline")?;
        tokio::time::timeout_at(deadline, self.request(Command::SyncOnce(deadline)))
            .await
            .context("sync timed out")??;
        Ok(())
    }

    pub async fn batch_patch(&self, ids: Vec<ItemId>, patch: RecordPatch) -> Result<u32> {
        ensure!(!self.encrypted(), "patch unavailable in encrypted spaces");
        ensure!(
            (1..=sc_protocol::PURGE_LIMIT).contains(&ids.len()),
            "batch must contain 1..=100 items"
        );
        ensure!(
            patch.title.is_none()
                && patch.tags.is_none()
                && (patch.starred.is_some() || patch.pinned.is_some() || patch.deleted.is_some()),
            "expected star, pin, delete or restore"
        );
        let mut seen = std::collections::HashSet::new();
        let mut rows = Vec::new();
        for id in ids {
            if seen.insert(id) {
                let (tx, rx) = oneshot::channel();
                self.request(Command::RecordRevision(id, tx)).await?;
                rows.push((id, rx.await??.get()));
            }
        }
        let mut count = 0;
        for (item_id, expected_record_rev) in rows {
            self.request(Command::Patch {
                item_id,
                expected_record_rev,
                patch: patch.clone(),
            })
            .await
            .with_context(|| format!("batch interrupted after {count} updates"))?;
            count += 1;
        }
        Ok(count)
    }

    pub async fn query(&self, query: HistoryQuery) -> Result<HistoryPage> {
        let (send, rx) = oneshot::channel();
        self.request(Command::Query(query, send)).await?;
        rx.await?
    }

    pub async fn describe(&self, id: ItemId) -> Result<ClipItem> {
        let (tx, rx) = oneshot::channel();
        self.request(Command::Describe(id, tx)).await?;
        rx.await?
    }

    pub async fn image_source(&self, id: ItemId) -> Result<(Mime, PathBuf)> {
        let (send, rx) = oneshot::channel();
        self.request(Command::ImageSource(id, send)).await?;
        rx.await?
    }

    pub async fn request(&self, command: Command) -> Result<String> {
        self.request_at(command, now()).await
    }

    async fn request_at(&self, command: Command, captured: i64) -> Result<String> {
        // Reserve order before any import, hashing, directory scan or encryption.
        // Only successful captures advance the actor's high water mark.
        let sequence = self.sequence.fetch_add(1, Ordering::Relaxed) + 1;
        let mut tree = None;
        let mut stream = None;
        let vault = self
            .encrypted
            .as_ref()
            .map(|(id, e)| (*id, e.load(Ordering::Acquire)));
        if vault.is_some() {
            ensure!(
                !matches!(
                    command,
                    Command::PushDir(_)
                        | Command::PullDir(_)
                        | Command::ImageSource(..)
                        | Command::PurgeItems(_)
                        | Command::Patch { .. }
                        | Command::Activate { .. }
                ),
                "operation unavailable in encrypted spaces"
            );
        }
        let (command, admission) = if let Command::CapturePath(path) = command {
            let Some((command, generation, limits)) = self.admit_path(path).await? else {
                return Ok(String::new());
            };
            (command, Some((generation, limits)))
        } else {
            (command, None)
        };
        let command = match command {
            Command::SubmitFile(file, _, name) if vault.is_some() => {
                files::check_name(&name)?;
                let (space, epoch) = vault.context("missing vault")?;
                let cas = self.cas.clone();
                let (key, id, size) = tokio::task::spawn_blocking(move || {
                    StreamKey::import(space, epoch, &cas, file)
                })
                .await??;
                stream = Some(key);
                Command::Snapshot(files::blob_item(Mime::File, id, size, Some(name)))
            }
            Command::SubmitFile(file, mime, name) => {
                let cas = self.cas.clone();
                let item = tokio::task::spawn_blocking(move || {
                    files::import_stream(&cas, file, &mime, &name)
                })
                .await??;
                Command::Snapshot(item)
            }
            Command::PushDir(path) => {
                let cas = self.cas.clone();
                let (item, graph, skipped) = tokio::task::spawn_blocking(move || -> Result<_> {
                    let scan =
                        tree::scan_with_limits(&cas, &path, admission.map(|(_, limits)| limits))?;
                    let graph = tree::Graph::load(&cas, tree::descriptor(&scan.item)?.0)?;
                    let skipped = scan
                        .skipped
                        .iter()
                        .map(|p| format!("skipped: {}", p.display()))
                        .collect::<Vec<_>>()
                        .join("\n");
                    Ok((scan.item, graph, skipped))
                })
                .await??;
                tree = Some((Box::new(graph), skipped));
                Command::Snapshot(item)
            }
            Command::Rich { text, html }
                if text.len() > INLINE_LIMIT || html.len() > INLINE_LIMIT =>
            {
                Command::Capture {
                    text,
                    sensitive: false,
                    receipt: None,
                }
            }
            Command::Image(ref image) if !image.mime.compressed_media() => {
                anyhow::bail!("expected encoded image")
            }
            command => command,
        };
        let cas = self.cas.clone();
        let policy = self.policy;
        let bulk = match &command {
            Command::PushFile(_) | Command::Image(_) => true,
            Command::Capture {
                text, sensitive, ..
            } => text.len() > INLINE_LIMIT && policy.allows(text, *sensitive),
            Command::Push(text) => text.len() > INLINE_LIMIT && policy.allows(text, false),
            _ => false,
        };
        let (command, prepared) = if let Some((space, epoch)) = vault
            && bulk
        {
            let (command, key, item) = tokio::task::spawn_blocking(move || -> Result<_> {
                let (mime, name, (key, id, size)) = match &command {
                    Command::PushFile(path) => {
                        let (file, name, size) = files::open_snapshot(path)?;
                        ensure!(
                            admission.is_none_or(|(_, l)| size <= l.max_file_bytes),
                            "file grew during capture"
                        );
                        (
                            Mime::File,
                            Some(name),
                            StreamKey::import(space, epoch, &cas, file)?,
                        )
                    }
                    Command::Image(image) => {
                        ensure!(
                            image.bytes.len() <= IMAGE_LIMIT
                                && image_size(image.mime, &image.bytes).is_some(),
                            "invalid image"
                        );
                        (
                            image.mime,
                            None,
                            StreamKey::import(space, epoch, &cas, image.bytes.as_ref())?,
                        )
                    }
                    Command::Capture { text, .. } | Command::Push(text) => (
                        Mime::Text,
                        None,
                        StreamKey::import(space, epoch, &cas, text.as_bytes())?,
                    ),
                    _ => unreachable!(),
                };
                Ok((command, key, files::blob_item(mime, id, size, name)))
            })
            .await??;
            stream = Some(key);
            (command, Some(item))
        } else if bulk {
            tokio::task::spawn_blocking(move || {
                let item = match &command {
                    Command::PushFile(path) => {
                        let (input, name, size) = files::open_snapshot(path)?;
                        ensure!(
                            admission.is_none_or(|(_, l)| size <= l.max_file_bytes),
                            "file grew during capture"
                        );
                        files::blob_item(Mime::File, cas.import(input)?, size, Some(name))
                    }
                    Command::Image(image) => files::store_bytes(&cas, image.mime, &image.bytes)?,
                    Command::Capture { text, .. } | Command::Push(text) => {
                        files::store_bytes(&cas, Mime::Text, text.as_bytes())?
                    }
                    _ => unreachable!(),
                };
                Ok::<_, anyhow::Error>((command, Some(item)))
            })
            .await??
        } else {
            (command, None)
        };
        if admission.is_some_and(|(generation, _)| {
            generation != self.clipboard.generation.load(Ordering::Acquire)
        }) {
            return Ok(String::new());
        }
        let (reply, rx) = oneshot::channel();
        self.requests
            .send(Request {
                command,
                prepared,
                stream,
                tree,
                captured,
                sequence,
                reply,
            })
            .await
            .map_err(|_| anyhow::anyhow!("client stopped"))?;
        rx.await?
    }
}

struct ImageDownload {
    owner: ItemId,
    blob: BlobId,
    result: Result<(Mime, PathBuf)>,
    reply: oneshot::Sender<Result<(Mime, PathBuf)>>,
}

struct Actor {
    clipboard: Arc<Clipboard>,
    images: JoinSet<ImageDownload>,
    latest_capture: u64,
    core: SyncCoordinator,
    transport: Transport,
    rx: mpsc::Receiver<Request>,
    writes: watch::Sender<Option<Write>>,
    status: watch::Sender<Status>,
    purge: Option<(EventSeq, Reply)>,
    once: Option<(Instant, Reply)>,
    applies: Vec<Reply>,
    pulls: Vec<Reply>,
    plain_head: Option<HeadRev>,
    activated: Option<HeadRev>,
    screen: bool,
    network: bool,
}

enum Transfer {
    Uploaded,
    FailedPull,
    RepairFailed(HeadRev, anyhow::Error),
    File(ItemId, BlobId, ClipItem, PathBuf, Reply),
    Tree(ItemId, BlobId, Box<tree::Graph>, PathBuf, Reply),
    Downloaded(ItemId, BlobId, Vec<u8>),
}

impl Drop for Actor {
    fn drop(&mut self) {
        // A receiver in an outstanding IPC task can outlive the unlocked actor.
        if self.core.vault.is_some() {
            self.writes.send_replace(None);
        }
    }
}

impl Actor {
    fn update(&mut self) -> Result<()> {
        let state = self.core.state()?;
        let head = self.core.head()?;
        let pending = self.core.pending_count()?;
        let history_revision = self.core.history_revision()?;
        self.status.send_modify(|s| {
            s.head = head;
            s.head_rev = state.head_rev;
            s.cursor = state.event_seq;
            s.pending = pending;
            s.history_revision = history_revision;
        });
        if let Some((_, reply)) = self.purge.take_if(|(seq, _)| *seq <= state.event_seq) {
            let _ = reply.send(Ok(String::new()));
        }
        Ok(())
    }

    // Image previews are local requests, independent of the control socket.
    // Complete the lease on the single SQLite writer before returning a path.
    async fn next_request(&mut self) -> Option<Request> {
        loop {
            tokio::select! {
                request = self.rx.recv() => return request,
                Some(job) = self.images.join_next(), if !self.images.is_empty() => {
                    match job {
                        Ok(image) => {
                            let result = image.result.and_then(|source| {
                                self.core.downloaded(image.owner, image.blob)?;
                                self.update()?;
                                Ok(source)
                            });
                            let _ = image.reply.send(result);
                        }
                        Err(error) => eprintln!("image source: {error}"),
                    }
                }
            }
        }
    }

    fn roster(&self, roster: Roster) {
        let device = self.transport.credentials.device;
        self.status.send_if_modified(|s| {
            let approved = roster
                .members
                .iter()
                .any(|(key, ok)| *ok && key.device_id() == device);
            let pending = roster
                .members
                .iter()
                .filter(|(_, approved)| s.vault_admin && !approved)
                .map(|(key, _)| sc_model::DeviceInfo {
                    device_id: hex::encode(key.device_id().0),
                    name: "encrypted".into(),
                    current: false,
                    admin: false,
                    bridge: false,
                    approved: false,
                    revoked_at_ms: None,
                })
                .collect::<Vec<_>>();
            if s.membership_rev == roster.revision
                && s.approved == approved
                && s.pending_devices == pending
            {
                return false;
            }
            s.approved = approved;
            s.membership_rev = roster.revision;
            s.pending_approvals = pending.len() as u32;
            s.pending_devices = pending;
            true
        });
    }

    async fn command(&mut self, req: Request) -> bool {
        let Request {
            command,
            prepared,
            stream,
            tree,
            captured,
            sequence,
            reply,
        } = req;
        if let Command::SyncOnce(deadline) = command {
            if self.once.as_ref().is_some_and(|(_, old)| !old.is_closed())
                || deadline <= Instant::now()
            {
                let _ = reply.send(Err(anyhow::anyhow!("sync busy or deadline expired")));
                return false;
            }
            self.once = Some((deadline, reply));
            return true;
        }
        if let Command::Recover(recovery) = command {
            let result = async {
                let roster = self.transport.roster().await?;
                let vault = self.core.vault.as_mut().context("unlock the vault first")?;
                self.transport
                    .catch_up(vault, roster.epoch, Some(&recovery))
                    .await?;
                self.roster(roster);
                Ok(String::new())
            }
            .await;
            let _ = reply.send(result);
            return true;
        }
        let captured = LocalCapture {
            at_ms: captured,
            superseded: sequence < self.latest_capture,
        };
        let wake = matches!(
            command,
            Command::Wake | Command::Screen(true) | Command::Network(true) | Command::Endpoint(_)
        );
        let push = matches!(command, Command::Push(_));
        if matches!(command, Command::Pull) && self.status.borrow().online {
            self.pulls.retain(|reply| !reply.is_closed());
            self.pulls.push(reply);
            return false;
        }
        if matches!(
            command,
            Command::Pull | Command::PullFile(_) | Command::PullDir(_)
        ) {
            if self.core.vault.is_some() && matches!(command, Command::Pull) {
                let _ = reply.send((|| {
                    self.core
                        .text(self.core.head()?.context("no head")?)?
                        .context("head unavailable")
                })());
                return false;
            }
            let key = if self.core.vault.is_some() {
                match self
                    .core
                    .head()
                    .and_then(|head| self.core.stream_key(head.context("no head")?))
                {
                    Ok(key) => key,
                    Err(e) => {
                        let _ = reply.send(Err(e));
                        return false;
                    }
                }
            } else {
                None
            };
            // An offline pull can still use a completed local snapshot.
            let item = self
                .core
                .head()
                .and_then(|head| self.core.item(head.context("no head")?));
            let cas = self.core.cas.clone();
            let policy = self.core.policy;
            tokio::task::spawn_blocking(move || {
                let result = item.and_then(|item| match command {
                    Command::PullDir(dir) => {
                        materialize_tree(&cas, tree::descriptor(&item)?.0, &dir)
                    }
                    Command::PullFile(dir) => materialize_file(&cas, &item, &dir, key),
                    _ => policy
                        .read_text(&cas, item)?
                        .context("head is not available as text"),
                });
                let _ = reply.send(result);
            });
            return false;
        }
        let result = (|| {
            let mut report = String::new();
            let mut write = None;
            if matches!(
                command,
                Command::Capture { .. } | Command::Rich { .. } | Command::Image(_)
            ) {
                for reply in self.applies.drain(..) {
                    let _ = reply.send(Err(anyhow::anyhow!("local clipboard changed")));
                }
            }
            let outcome = match command {
                Command::Rich { text, html } => {
                    let item = ClipItem {
                        representations: vec![
                            Representation {
                                mime: Mime::Text,
                                payload: Payload::Inline(text.as_bytes().to_vec()),
                            },
                            Representation {
                                mime: Mime::Html,
                                payload: Payload::Inline(html.into_bytes()),
                            },
                        ],
                        title: None,
                        tags: vec![],
                    };
                    self.core
                        .capture_prepared(&text, false, None, captured, Some(item), None)?
                }
                Command::Push(text) => {
                    let outcome = self
                        .core
                        .capture_prepared(&text, false, None, captured, prepared, stream)?;
                    if !captured.superseded && matches!(outcome, Capture::Queued(_)) {
                        write = Some(self.core.write(text));
                    }
                    outcome
                }
                Command::Capture {
                    text,
                    sensitive,
                    receipt,
                } => self
                    .core
                    .capture_prepared(&text, sensitive, receipt, captured, prepared, stream)?,
                Command::PushFile(_) | Command::Image(_) => self.core.queue_prepared(
                    prepared.context("missing snapshot")?,
                    captured,
                    None,
                    stream,
                )?,
                Command::Snapshot(item) => {
                    if let Some((graph, skipped)) = tree {
                        report = skipped;
                        self.core
                            .queue_prepared(item, captured, Some(&graph), None)?
                    } else {
                        self.core.queue_prepared(item, captured, None, stream)?
                    }
                }
                Command::Receive(..) => anyhow::bail!("not connected"),
                Command::CapturePath(_)
                | Command::Pull
                | Command::PullFile(_)
                | Command::PullDir(_)
                | Command::PushDir(_)
                | Command::SubmitFile(..) => unreachable!(),
                Command::Query(query, send) => {
                    let _ = send.send(self.core.query(&query));
                    return Ok(String::new());
                }
                Command::ImageSource(owner, send) => {
                    let item = self.core.item(owner)?;
                    let rep = primary(&item)?;
                    let mime = rep.mime;
                    ensure!(
                        matches!(mime, Mime::Png | Mime::Jpeg),
                        "unsupported thumbnail format"
                    );
                    let (blob, size, inline) = match &rep.payload {
                        Payload::BlobRef { id, size } => (*id, *size, None),
                        Payload::Inline(bytes) => (
                            BlobId::digest(bytes),
                            bytes.len() as u64,
                            Some(bytes.clone()),
                        ),
                    };
                    ensure!(size <= IMAGE_LIMIT as u64, "image too large");
                    self.core.begin_download(blob, now())?;
                    let cas = self.core.cas.clone();
                    let transport = self.transport.clone();
                    self.images.spawn(async move {
                        let result = async {
                            let path = cas.path(blob);
                            if let Some(bytes) = inline {
                                if !tokio::fs::metadata(&path)
                                    .await
                                    .is_ok_and(|m| m.is_file() && m.len() == size)
                                {
                                    tokio::task::spawn_blocking(move || {
                                        cas.put(blob, bytes.as_slice())
                                    })
                                    .await??;
                                }
                            } else {
                                transport.get(cas, blob, size).await?;
                            }
                            Ok((mime, path))
                        }
                        .await;
                        ImageDownload {
                            owner,
                            blob,
                            result,
                            reply: send,
                        }
                    });
                    return Ok(String::new());
                }
                Command::RecoveryCode => {
                    let mut code = self
                        .core
                        .vault
                        .as_ref()
                        .context("unlock the vault first")?
                        .device
                        .recovery_code()?;
                    return Ok(std::mem::take(&mut *code));
                }
                Command::RecordRevision(id, send) => {
                    let _ = send.send(self.core.record_rev(id));
                    return Ok(String::new());
                }
                Command::SyncOnce(_) | Command::Recover(_) => unreachable!(),
                Command::PullAndApply
                | Command::Approve(_)
                | Command::Rotate
                | Command::RevokeEncrypted(_) => {
                    anyhow::bail!("not connected to the server")
                }
                Command::Activate { .. } | Command::PurgeItems(_) | Command::Patch { .. } => {
                    anyhow::bail!("not connected to the server")
                }
                Command::History => return Ok(self.core.history()?.join("\n")),
                Command::Describe(id, reply) => {
                    let _ = reply.send(self.core.item(id));
                    return Ok(String::new());
                }
                Command::Screen(on) => {
                    self.screen = on;
                    return Ok(String::new());
                }
                Command::Endpoint(endpoint) => {
                    self.transport.credentials.set_endpoint(&endpoint)?;
                    return Ok(String::new());
                }
                Command::Network(on) => {
                    self.network = on;
                    return Ok(String::new());
                }
                Command::Wake => return Ok(String::new()),
            };
            match outcome {
                Capture::Queued(_) => {
                    if !captured.superseded {
                        self.latest_capture = sequence;
                        self.writes.send_replace(write);
                        self.status.send_modify(|s| s.notice = None);
                    }
                    self.update()?;
                }
                Capture::Ignored if push => anyhow::bail!("text rejected by content policy"),
                _ => {}
            }
            Ok(report)
        })();
        let _ = reply.send(result);
        wake
    }

    fn deliver(&mut self, id: ItemId, item: ClipItem, bytes: Option<Vec<u8>>) -> Result<()> {
        let rep = primary(&item)?;
        let mut text = None;
        let mut image = None;
        if let Some(bytes) = bytes {
            if rep.mime == Mime::Text {
                text = String::from_utf8(bytes)
                    .ok()
                    .filter(|s| self.core.policy.allows(s, false));
            } else if image_size(rep.mime, &bytes).is_some() {
                image = Some(Image {
                    mime: rep.mime,
                    bytes: bytes.into(),
                });
            }
        }
        for reply in self.pulls.drain(..) {
            let _ = reply.send(text.clone().context("head is not available as text"));
        }
        let manual = !self.applies.is_empty();
        let wanted = self.core.consume_write(id)? || manual;
        let file = if wanted && matches!(rep.mime, Mime::File | Mime::Tree) {
            self.file_offer(id, &item)?
        } else {
            None
        };
        let available = image.is_some() || text.is_some() || file.is_some();
        if wanted && available {
            let mut write = self.core.write(text.unwrap_or_default());
            write.file = file;
            write.image = image;
            write.activated = self.activated.take() == Some(self.core.state()?.head_rev);
            if write.image.is_none() && self.plain_head.take() != Some(self.core.state()?.head_rev)
            {
                write.html = item.representations.iter().find_map(|r| match &r.payload {
                    Payload::Inline(data) if r.mime == Mime::Html => {
                        String::from_utf8(data.clone()).ok()
                    }
                    _ => None,
                });
            }
            self.writes.send_replace(Some(write));
        }
        for reply in self.applies.drain(..) {
            let _ = reply.send(if available {
                Ok(String::new())
            } else {
                Err(anyhow::anyhow!("head cannot be applied to the clipboard"))
            });
        }
        Ok(())
    }

    async fn run(mut self) {
        let mut backoff = 250u64;
        loop {
            while (!self.network || !self.screen) && self.once.is_none() {
                let Some(req) = self.next_request().await else {
                    return;
                };
                self.command(req).await;
            }
            // Bound the complete borrowed connection, including an epoch catch-up
            // or a paged snapshot that could otherwise outlive the wake window.
            let borrowed = self
                .once
                .as_ref()
                .filter(|_| !self.network || !self.screen)
                .map(|v| v.0);
            let attempt = if let Some(end) = borrowed {
                match tokio::time::timeout_at(end, self.sync_cycle()).await {
                    Ok(result) => result,
                    Err(e) => {
                        if let Err(error) = self.core.abort_snapshot() {
                            eprintln!("discard expired snapshot: {error}");
                        }
                        Err(anyhow::Error::from(e).context("sync timed out"))
                    }
                }
            } else {
                self.sync_cycle().await
            };
            let error = match attempt {
                Ok(SessionEnd::Stop) => return,
                Ok(SessionEnd::Idle) => {
                    self.core.disconnected(now());
                    self.status.send_modify(|s| s.online = false);
                    continue;
                }
                Ok(SessionEnd::Snapshot) => continue,
                Err(e) => e,
            };
            if let Some((_, reply)) = self.once.take() {
                let _ = reply.send(Err(anyhow::anyhow!("{error:#}")));
            }
            if self.status.borrow().online {
                backoff = 250;
            }
            for reply in self.pulls.drain(..).chain(self.applies.drain(..)) {
                let _ = reply.send(Err(anyhow::anyhow!("disconnected during pull")));
            }
            if let Some((_, reply)) = self.purge.take() {
                let _ = reply.send(Err(anyhow::anyhow!(
                    "purged on server, local sync interrupted"
                )));
            }
            self.core.disconnected(now());
            self.status.send_modify(|s| {
                s.online = false;
                s.error = Some(format!("{error:#}"));
            });
            let mut random = [0; 2];
            let _ = getrandom::fill(&mut random);
            let deadline = Instant::now()
                + Duration::from_millis(
                    backoff / 2 + u16::from_le_bytes(random) as u64 % (backoff / 2),
                );
            backoff = (backoff * 2).min(
                if self.core.vault.is_some() && !self.status.borrow().approved {
                    2000
                } else {
                    30_000
                },
            );
            loop {
                tokio::select! {
                    _ = sleep_until(deadline) => break,
                    request = self.next_request() => {
                        let Some(req)=request else { return };
                        if self.command(req).await { break; }
                    }
                }
            }
        }
    }

    async fn sync_cycle(&mut self) -> Result<SessionEnd> {
        let result = self.session().await?;
        if matches!(result, SessionEnd::Snapshot) {
            self.restore().await.context("restore snapshot")?;
        }
        Ok(result)
    }

    async fn session(&mut self) -> Result<SessionEnd> {
        let transport = self.transport.clone();
        let opening = timeout(Duration::from_secs(8), transport.connect());
        tokio::pin!(opening);
        let mut socket = loop {
            tokio::select! {
                result = &mut opening => break result??,
                request = self.next_request() => {
                    let Some(req)=request else { return Ok(SessionEnd::Stop) };
                    let moved=matches!(req.command,Command::Endpoint(_));
                    self.command(req).await;
                    ensure!(!moved && (self.network || self.once.is_some()),"network changed");
                }
            }
        };
        let sent = now();
        send(
            &mut socket,
            Msg::Hello {
                space_id: self.core.space,
                device_id: transport.credentials.device,
                state: self.core.state()?,
            },
        )
        .await?;
        let mut session = Session {
            socket,
            sent,
            welcomed: false,
            syncing: true,
            sync_target: EventSeq::ZERO,
            sync_in_flight: None,
            in_flight: None,
            mutation: None,
            downloading: false,
            failed_repair: None,
            uploading: false,
            uploaded: false,
            transfers: JoinSet::new(),
            ping_at: Instant::now() + Duration::from_secs(8),
            pong: None,
            nonce: 0,
        };
        session.run(self).await
    }
}

// Dropping a session cancels both transfer tasks. The durable queue and local
// fence live in the coordinator and survive every transport reconnect.
enum SessionEnd {
    Stop,
    Idle,
    Snapshot,
}

struct Session {
    socket: Socket,
    sent: i64,
    welcomed: bool,
    syncing: bool,
    sync_target: EventSeq,
    // Target at the time SyncSince was sent. Broadcasts can raise the target
    // while that request is still in flight.
    sync_in_flight: Option<EventSeq>,
    in_flight: Option<OpId>,
    mutation: Option<(Reply, bool, bool)>,
    uploading: bool,
    uploaded: bool,
    downloading: bool,
    failed_repair: Option<HeadRev>,
    transfers: JoinSet<Result<Transfer>>,
    ping_at: Instant,
    pong: Option<u64>,
    nonce: u64,
}

impl Session {
    async fn run(&mut self, actor: &mut Actor) -> Result<SessionEnd> {
        // Pairing does not append a clipboard event. Poll the authenticated
        // roster only for an online administrator, independently of WSS I/O.
        let api = actor.transport.clone();
        let admin = actor.status.borrow().vault_admin;
        let mut roster = Box::pin(poll_roster(&api, Duration::ZERO));
        loop {
            if !self.syncing {
                self.advance(actor).await?;
                if actor.once.is_some()
                    && !self.downloading
                    && actor.core.pending_count()? == 0
                    && let Some((_, reply)) = actor.once.take()
                {
                    let _ = reply.send(if self.failed_repair.is_some() {
                        Err(anyhow::anyhow!("failed to repair the clipboard head"))
                    } else {
                        Ok(String::new())
                    });
                    if !actor.screen || !actor.network {
                        return Ok(SessionEnd::Idle);
                    }
                }
            }
            let deadline = actor.once.as_ref().map(|v| v.0);
            tokio::select! {
                _ = async { if let Some(end) = deadline { sleep_until(end).await; } else { std::future::pending().await } } => {
                    if let Some((_,reply))=actor.once.take(){let _=reply.send(Err(anyhow::anyhow!("sync timed out")));}
                    if !actor.screen || !actor.network { return Ok(SessionEnd::Idle); }
                }
                result = &mut roster, if admin && self.welcomed => {
                    if let Ok(value) = result { actor.roster(value); }
                    roster = Box::pin(poll_roster(&api, Duration::from_secs(2)));
                }
                request = actor.next_request() => {
                    let Some(request) = request else { return Ok(SessionEnd::Stop) };
                    if matches!(request.command,Command::RevokeEncrypted(_)|Command::Rotate|Command::Approve(_)) {
                        let result=async {
                            ensure!(self.welcomed && !self.syncing && self.in_flight.is_none() && !self.uploading,"sync in progress");
                            let vault=actor.core.vault.as_mut().context("encrypted profile required")?;
                            match request.command {
                                Command::RevokeEncrypted(id) => actor.transport.revoke_encrypted(vault,id).await?,
                                Command::Rotate => actor.transport.rotate(vault, None).await?,
                                Command::Approve(id) => actor.transport.admit(vault,id).await?,
                                _ => unreachable!(),
                            }
                            if let Ok(value) = actor.transport.roster().await { actor.roster(value); }
                            Ok(String::new())
                        }.await;
                        let _=request.reply.send(result);
                        roster = Box::pin(poll_roster(&api, Duration::from_secs(2)));
                    } else if matches!(request.command,Command::PullAndApply) {
                        if !self.welcomed || self.syncing || actor.core.pending_count()?!=0 {
                            let _=request.reply.send(Err(anyhow::anyhow!("sync in progress")));
                            continue;
                        }
                        actor.applies.push(request.reply);
                        self.failed_repair=None;
                        let state=actor.core.state()?;
                        send(&mut self.socket,Msg::SyncSince{space_epoch:state.space_epoch,event_seq:state.event_seq}).await?;
                        self.sync_in_flight=Some(self.sync_target);
                        self.syncing=true;
                    } else if matches!(request.command,Command::PurgeItems(_)|Command::Patch{..}|Command::Activate{..}) {
                        self.mutate(actor,request).await?;
                    } else if let Command::Receive(file,dir)=request.command {
                        self.receive_file(actor,file,dir,request.reply);
                    } else if let Command::PullDir(dir)=request.command{
                        self.pull_tree(actor,dir,request.reply,None);
                    } else if let Command::PullFile(dir) = request.command {
                        self.pull_file(actor, dir, request.reply);
                    } else {
                        let moved=matches!(request.command,Command::Endpoint(_));
                        let wake=actor.command(request).await;
                        ensure!(!moved,"endpoint changed");
                        ensure!(actor.network || actor.once.is_some(),"network offline");
                        if wake && (actor.screen || actor.once.is_some()) && self.welcomed{
                            self.failed_repair = None;
                            self.ping(2).await?;
                            if self.sync_in_flight.is_none(){
                                let state=actor.core.state()?;
                                send(&mut self.socket,Msg::SyncSince{space_epoch:state.space_epoch,event_seq:state.event_seq}).await?;
                                self.sync_in_flight=Some(self.sync_target);
                                self.syncing=true;
                            }
                        }
                    }
                }
                _ = sleep_until(self.ping_at), if actor.screen || !self.welcomed => {
                    ensure!(self.pong.is_none(), "WSS heartbeat timeout");
                    self.ping(5).await?;
                }
                Some(result) = self.transfers.join_next(), if !self.transfers.is_empty() => {
                    match result?? {
                        Transfer::FailedPull => {}
                        Transfer::RepairFailed(revision, error) => {
                            self.downloading = false;
                            if actor.core.state()?.head_rev == revision {
                                // Keep the control connection and durable write intent.
                                // Only a wake, explicit pull or new Head may retry.
                                self.failed_repair = Some(revision);
                                actor.activated = None;
                                for reply in actor.pulls.drain(..).chain(actor.applies.drain(..)) {
                                    let _ = reply.send(Err(anyhow::anyhow!("{error:#}")));
                                }
                                actor.status.send_modify(|s| s.error = Some(format!("CAS repair: {error:#}")));
                            }
                        }
                        Transfer::Uploaded => {
                            self.uploading = false;
                            self.uploaded = true;
                        }
                        Transfer::Tree(owner,root,graph,dir,reply)=>{
                            if reply.is_closed() { continue; }
                            actor.core.pin_tree(owner,&graph,now())?;
                            let cas=actor.core.cas.clone();
                            tokio::task::spawn_blocking(move||{let _=reply.send(materialize_tree(&cas,root,&dir));});
                        }
                        Transfer::File(owner, blob, item, dir, reply) => {
                            if reply.is_closed() {continue;}
                            actor.core.downloaded(owner, blob)?;
                            actor.update()?;
                            let key=actor.core.stream_key(owner)?;
                            let cas = actor.core.cas.clone();
                            tokio::task::spawn_blocking(move || {
                                let result = materialize_file(&cas,&item,&dir,key);
                                let _ = reply.send(result);
                            });
                        }
                        Transfer::Downloaded(id, blob, bytes) => {
                            self.downloading = false;
                            if self.failed_repair.take().is_some() {
                                actor.status.send_modify(|s| s.error = None);
                            }
                            actor.core.downloaded(id, blob)?;
                            actor.update()?;
                            if !self.syncing && actor.core.head()? == Some(id) {
                                actor.deliver(id, actor.core.item(id)?, Some(bytes))?;
                            }
                        }
                    }
                }
                packet = self.socket.next() => {
                    let packet=packet.context("WSS disconnected")??;
                    if matches!(self.packet(actor,packet).await?,Some(SessionEnd::Snapshot)){return Ok(SessionEnd::Snapshot);}
                }
            }
        }
    }

    async fn mutate(&mut self, actor: &mut Actor, request: Request) -> Result<()> {
        let result = (|| {
            ensure!(
                self.welcomed
                    && !self.syncing
                    && self.in_flight.is_none()
                    && self.mutation.is_none(),
                "sync in progress"
            );
            let state = actor.core.state()?;
            Ok::<_, anyhow::Error>(match request.command {
                Command::PurgeItems(item_ids) => {
                    ensure!(actor.core.pending_count()? == 0, "local copy pending");
                    (Msg::PurgeItems { item_ids }, false)
                }
                Command::Activate {
                    item_id,
                    expected_head_rev,
                    plain_text_only,
                } => {
                    ensure!(actor.core.pending_count()? == 0, "local copy pending");
                    let item = actor.core.item(item_id)?;
                    if plain_text_only {
                        ensure!(
                            primary(&item)?.mime == Mime::Text,
                            "no plain text available"
                        );
                    }
                    (
                        Msg::SetHead {
                            item_id,
                            expected_head_rev: expected_head_rev
                                .map(HeadRev)
                                .unwrap_or(state.head_rev),
                        },
                        plain_text_only,
                    )
                }
                Command::Patch {
                    item_id,
                    expected_record_rev,
                    patch,
                } => (
                    Msg::PatchRecord {
                        item_id,
                        expected_record_rev: EventSeq::try_from(expected_record_rev)?,
                        title: patch.title,
                        tags: patch.tags,
                        starred: patch.starred,
                        pinned: patch.pinned,
                        deleted: patch.deleted,
                    },
                    false,
                ),
                _ => unreachable!(),
            })
        })();
        match result {
            Ok((msg, plain)) => {
                if let Err(e) = msg.encode() {
                    let _ = request.reply.send(Err(e.into()));
                    return Ok(());
                }
                let activate = matches!(msg, Msg::SetHead { .. });
                send(&mut self.socket, msg).await?;
                self.mutation = Some((request.reply, plain, activate));
            }
            Err(e) => {
                let _ = request.reply.send(Err(e));
            }
        }
        Ok(())
    }

    // Pin the file selection when the user requests it. A later text Head can
    // immediately reach the clipboard without redirecting an in-progress save.
    fn pull_file(&mut self, actor: &Actor, dir: PathBuf, reply: Reply) {
        let selected = (|| {
            let owner = actor.core.head()?.context("no head")?;
            let item = actor.core.item(owner)?;
            let (blob, size) = files::descriptor(&item)?;
            actor.core.begin_download(blob, now())?;
            let length = if actor.core.vault.is_some() {
                wire_len(size)
            } else {
                size
            };
            Ok::<_, anyhow::Error>((owner, item, blob, length))
        })();
        let (owner, item, blob, size) = match selected {
            Ok(file) => file,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let data = actor.transport.clone();
        let cas = actor.core.cas.clone();
        self.transfers.spawn(async move {
            if let Err(error) = data.get(cas, blob, size).await {
                let _ = reply.send(Err(error));
                return Ok(Transfer::FailedPull);
            }
            Ok(Transfer::File(owner, blob, item, dir, reply))
        });
    }

    fn pull_tree(&mut self, actor: &Actor, dir: PathBuf, reply: Reply, limits: Option<Limits>) {
        let selected = (|| -> Result<_> {
            let owner = actor.core.head()?.context("no head")?;
            Ok((owner, tree::descriptor(&actor.core.item(owner)?)?.0))
        })();
        let data = actor.transport.clone();
        let cas = actor.core.cas.clone();
        self.transfers.spawn(async move {
            let result = async {
                let (owner, root) = selected?;
                Ok::<_, anyhow::Error>((
                    owner,
                    root,
                    data.get_tree_limited(&cas, root, limits).await?,
                ))
            }
            .await;
            match result {
                Ok((owner, root, graph)) => {
                    Ok(Transfer::Tree(owner, root, Box::new(graph), dir, reply))
                }
                Err(e) => {
                    let _ = reply.send(Err(e));
                    Ok(Transfer::FailedPull)
                }
            }
        });
    }

    async fn ping(&mut self, seconds: u64) -> Result<()> {
        ensure!(self.welcomed, "missing Welcome");
        self.nonce += 1;
        let message = Message::Ping(self.nonce.to_be_bytes().to_vec().into());
        self.ping_at = Instant::now() + Duration::from_secs(seconds);
        tokio::time::timeout_at(self.ping_at, self.socket.send(message)).await??;
        self.pong = Some(self.nonce);
        Ok(())
    }

    async fn advance(&mut self, actor: &mut Actor) -> Result<()> {
        if self.in_flight.is_none() && self.mutation.is_none() {
            let next = if self.uploading {
                actor.core.next_inline()?
            } else {
                actor.core.next_append()?
            };
            if let Some(append) = next {
                let (op_id, blobs): (OpId, Vec<_>) = match &append {
                    Msg::AppendEncrypted { envelope, .. } => (
                        envelope.op,
                        envelope
                            .object
                            .map(|(id, _)| (BlobId(id.0), Mime::File))
                            .into_iter()
                            .collect(),
                    ),
                    Msg::AppendClip { op_id, item, .. } => (
                        *op_id,
                        item.representations
                            .iter()
                            .filter_map(|rep| match rep.payload {
                                Payload::BlobRef { id, .. } => Some((id, rep.mime)),
                                _ => None,
                            })
                            .collect(),
                    ),
                    _ => unreachable!(),
                };
                if !blobs.is_empty() && !self.uploaded {
                    self.uploading = true;
                    let data = actor.transport.clone();
                    let cas = actor.core.cas.clone();
                    self.transfers.spawn(async move {
                        for (id, mime) in blobs {
                            if mime == Mime::Tree {
                                data.put_tree(&cas, id).await?;
                            } else if !data.has(id).await? {
                                data.put(&cas, id).await?;
                            }
                        }
                        Ok(Transfer::Uploaded)
                    });
                } else {
                    self.uploaded = false;
                    self.in_flight = Some(op_id);
                    send(&mut self.socket, append).await?;
                }
            }
        }
        let target = if actor.pulls.is_empty() && actor.applies.is_empty() {
            actor.core.wanted()?
        } else {
            actor.core.head()?
        };
        let Some(id) = target else {
            for reply in actor.pulls.drain(..).chain(actor.applies.drain(..)) {
                let _ = reply.send(Err(anyhow::anyhow!("no head")));
            }
            return Ok(());
        };
        let item = actor.core.item(id)?;
        let Representation { mime, payload } = primary(&item)?;
        let cap = match mime {
            Mime::Text => actor.core.policy.max_bytes.min(BLOB_LIMIT) as u64,
            m if m.compressed_media() => IMAGE_LIMIT as u64,
            _ => return actor.deliver(id, item, None),
        };
        match *payload {
            Payload::BlobRef { id: blob, size } if size <= cap => {
                if self.downloading {
                    return Ok(());
                }
                let revision = actor.core.state()?.head_rev;
                if actor.pulls.is_empty()
                    && actor.applies.is_empty()
                    && self.failed_repair == Some(revision)
                {
                    return Ok(());
                }
                let pending = actor.core.begin_download(blob, now())?;
                let data = actor.transport.clone();
                let cas = actor.core.cas.clone();
                let key = actor.core.stream_key(id)?;
                self.downloading = true;
                self.transfers.spawn(async move {
                    // The database lease can outlive a missing CAS file. The
                    // transport checks the final length before doing any I/O on the wire.
                    let length = if key.is_some() { wire_len(size) } else { size };
                    if let Err(error) = data.get(cas.clone(), blob, length).await {
                        if !pending {
                            return Ok(Transfer::RepairFailed(revision, error));
                        }
                        return Err(error);
                    }
                    let bytes = if let Some(key) = key {
                        tokio::task::spawn_blocking(move || -> Result<_> {
                            let mut bytes = Vec::new();
                            key.decrypt(cas.open(blob)?, &mut bytes, size)?;
                            Ok(bytes)
                        })
                        .await??
                    } else {
                        tokio::fs::read(cas.path(blob)).await?
                    };
                    ensure!(bytes.len() as u64 == size, "wrong blob size");
                    Ok(Transfer::Downloaded(id, blob, bytes))
                });
            }
            Payload::Inline(ref bytes) if bytes.len() as u64 <= cap => {
                actor.deliver(id, item.clone(), Some(bytes.clone()))?
            }
            _ => actor.deliver(id, item, None)?,
        }
        Ok(())
    }

    async fn packet(&mut self, actor: &mut Actor, packet: Message) -> Result<Option<SessionEnd>> {
        let msg = match packet {
            Message::Binary(data) => Msg::decode(&data)?,
            Message::Pong(payload) => {
                if self
                    .pong
                    .is_some_and(|n| payload.as_ref() == n.to_be_bytes())
                {
                    self.pong = None;
                    self.ping_at = Instant::now() + Duration::from_secs(25);
                }
                return Ok(None);
            }
            Message::Ping(_) => return Ok(None), // tungstenite queues a Pong
            _ => anyhow::bail!("WSS closed"),
        };
        match &msg {
            Msg::Welcome {
                state,
                server_ts_ms,
                ..
            } if !self.welcomed => {
                let received = now();
                if let Some(v) = &mut actor.core.vault {
                    actor.transport.catch_up(v, state.key_epoch.0, None).await?;
                    actor.status.send_modify(|s| {
                        s.approved = true;
                        if !s.vault_admin {
                            s.membership_rev = state.membership_rev.0;
                        }
                    });
                }
                actor.core.welcome(
                    *state,
                    *server_ts_ms,
                    self.sent + (received - self.sent) / 2,
                    received,
                )?;
                self.welcomed = true;
                self.sync_target = self.sync_target.max(state.event_seq);
                self.ping_at = Instant::now() + Duration::from_secs(25);
            }
            Msg::Changes {
                events,
                has_more,
                mutation_ack,
                head_rev,
                ..
            } if self.welcomed => {
                if let Some(v) = &mut actor.core.vault
                    && let Some(target) = events
                        .iter()
                        .filter_map(|c| c.encrypted.as_ref().map(|e| e.epoch))
                        .max()
                    && target > v.epoch()
                {
                    actor.transport.catch_up(v, target, None).await?;
                }
                let cursor = actor.core.state()?.event_seq;
                if let Some(last) = events.last() {
                    self.sync_target = self.sync_target.max(last.event_seq);
                }
                if events
                    .first()
                    .is_some_and(|e| e.event_seq.get() > cursor.get().saturating_add(1))
                {
                    // Replay the gap from the durable cursor, including the skipped broadcast.
                    self.syncing = true;
                } else {
                    actor.core.changes(&msg)?;
                    let cursor = actor.core.state()?.event_seq;
                    // A single broadcast also carries has_more=false. It cannot
                    // complete a replay that was requested for a later sequence.
                    if *has_more || self.sync_in_flight.is_some_and(|target| cursor >= target) {
                        self.sync_in_flight = None;
                    }
                    self.syncing = *has_more || cursor < self.sync_target;
                }
                if *mutation_ack {
                    let (reply, plain, activate) = self
                        .mutation
                        .take()
                        .context("unexpected mutation response")?;
                    if activate {
                        actor.activated = Some(*head_rev);
                    }
                    if plain {
                        actor.plain_head = Some(*head_rev);
                    }
                    let _ = reply.send(Ok(String::new()));
                }
                if !self.syncing {
                    actor.status.send_modify(|s| {
                        s.online = true;
                        s.error = None;
                    });
                }
            }
            Msg::PurgeAck { event_seq, .. } => {
                let (reply, _, _) = self.mutation.take().context("unexpected purge response")?;
                self.sync_target = self.sync_target.max(*event_seq);
                self.syncing = true;
                // Expose success only after the durable cursor includes the
                // tombstones (also covers a concurrent snapshot restore).
                actor.purge = Some((*event_seq, reply));
            }
            Msg::AppendAck {
                op_id, event_seq, ..
            } if Some(*op_id) == self.in_flight => {
                if let Some(notice) = actor.core.acknowledge(&msg)? {
                    actor.status.send_modify(|s| s.notice = Some(notice));
                }
                self.in_flight = None;
                self.sync_target = self.sync_target.max(*event_seq);
                self.syncing = true;
            }
            Msg::SnapshotRequired { .. } => return Ok(Some(SessionEnd::Snapshot)),
            Msg::Error {
                code,
                message,
                current,
            } if self.mutation.is_some() => {
                let (reply, _, _) = self.mutation.take().context("no mutation pending")?;
                let detail = current
                    .as_ref()
                    .map(|row| format!(" (latest record_rev={})", row.event_seq.get()))
                    .unwrap_or_default();
                let _ = reply.send(Err(anyhow::anyhow!(
                    "server error {code}: {message}{detail}"
                )));
                self.syncing = true;
            }
            Msg::Error { code, message, .. } => anyhow::bail!("server error {code}: {message}"),
            _ => anyhow::bail!("unexpected control message"),
        }
        actor.update()?;
        if self.syncing && self.sync_in_flight.is_none() {
            let state = actor.core.state()?;
            send(
                &mut self.socket,
                Msg::SyncSince {
                    space_epoch: state.space_epoch,
                    event_seq: state.event_seq,
                },
            )
            .await?;
            self.sync_in_flight = Some(self.sync_target);
        }
        Ok(None)
    }
}

async fn poll_roster(transport: &Transport, after: Duration) -> Result<Roster> {
    tokio::time::sleep(after).await;
    transport.roster().await
}

async fn send(socket: &mut Socket, msg: Msg) -> Result<()> {
    timeout(
        Duration::from_secs(5),
        socket.send(Message::Binary(msg.encode()?.into())),
    )
    .await??;
    Ok(())
}

fn materialize_file(
    cas: &sc_storage::Cas,
    item: &ClipItem,
    dir: &Path,
    key: Option<StreamKey>,
) -> Result<String> {
    let path = if let Some(key) = key {
        let (id, size) = files::descriptor(item)?;
        files::save_file(item, dir, |out| key.decrypt(cas.open(id)?, out, size))?
    } else {
        files::materialize(cas, item, dir)?
    };
    Ok(path.display().to_string())
}

fn materialize_tree(cas: &sc_storage::Cas, root: BlobId, dir: &Path) -> Result<String> {
    tree::TreeMaterializer {
        cas,
        target: tree::Target::native(),
    }
    .materialize(root, dir)?;
    Ok(dir.display().to_string())
}
