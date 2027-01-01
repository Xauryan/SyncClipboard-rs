use super::*;
use sc_ipc::{
    IpcEvent, IpcFrame, IpcRequest as Request, IpcResponse as Response,
    asynchronous::{self as ipc, tokio},
};
use sc_model::{HistoryPage, HistoryQuery, RecordPatch};
use std::{collections::HashMap, io, path::PathBuf, sync::mpsc as sync, time::Duration};
use tokio::{
    runtime::Builder,
    sync::mpsc,
    task::{AbortHandle, Id, JoinSet},
    time::{Instant, sleep_until, timeout},
};

pub type UiRequest = (Request, tokio::sync::oneshot::Sender<io::Result<Response>>);

#[derive(Clone)]
enum Backend {
    Desktop(PathBuf),
    Embedded(
        mpsc::Sender<UiRequest>,
        tokio::sync::watch::Receiver<IpcEvent>,
    ),
}

pub struct Session {
    root: Backend,
    ttl_secs: u32,
    actions: mpsc::UnboundedSender<UiAction>,
    patches: std::sync::Mutex<sync::Receiver<UiPatch>>,
}

impl Session {
    pub fn local() -> io::Result<Self> {
        Self::open(sc_ipc::home()?, default_ttl())
    }

    pub fn open(root: PathBuf, ttl_secs: u32) -> io::Result<Self> {
        Self::start(Backend::Desktop(root), ttl_secs, HistoryQuery::default())
    }

    /// Same state machine as desktop, with in-process requests and revision events.
    pub fn embedded(
        send: mpsc::Sender<UiRequest>,
        events: tokio::sync::watch::Receiver<IpcEvent>,
    ) -> io::Result<Self> {
        Self::start(Backend::Embedded(send, events), 0, HistoryQuery::default())
    }

    fn start(root: Backend, ttl_secs: u32, query: HistoryQuery) -> io::Result<Self> {
        let (actions, rx) = mpsc::unbounded_channel();
        let (send, patches) = sync::channel();
        let runtime = Builder::new_current_thread().enable_all().build()?;
        let path = root.clone();
        std::thread::Builder::new()
            .name("sc-ui".into())
            .spawn(move || {
                runtime.block_on(run(path, ttl_secs, query, rx, send));
            })?;
        Ok(Self {
            root,
            ttl_secs,
            actions,
            patches: std::sync::Mutex::new(patches),
        })
    }

    /// A native window can be shown after the TTL elapsed but before its
    /// message loop drained ShouldExit. Drop the old inbox along with the sender.
    pub fn reopen(&mut self, text: String, filter: HistoryFilter) -> io::Result<()> {
        if self.send(UiAction::WindowShown).is_err() {
            let query = HistoryQuery {
                text,
                filter,
                ..Default::default()
            };
            *self = Self::start(self.root.clone(), self.ttl_secs, query)?;
        }
        Ok(())
    }

    pub fn send(&self, action: UiAction) -> io::Result<()> {
        self.actions
            .send(action)
            .map_err(|_| io::Error::other("UI session closed"))
    }
    pub fn poll(&self) -> Option<UiPatch> {
        self.patches.lock().ok()?.try_recv().ok()
    }
    pub fn wait(&self, timeout: Duration) -> Option<UiPatch> {
        self.recv_timeout(timeout).ok()
    }

    pub fn recv_timeout(&self, timeout: Duration) -> Result<UiPatch, sync::RecvTimeoutError> {
        self.patches
            .lock()
            .map_err(|_| sync::RecvTimeoutError::Disconnected)?
            .recv_timeout(timeout)
    }
}

#[derive(Default)]
struct ExitPolicy {
    ttl: Duration,
    burst: bool,
    hidden: bool,
    pressure: bool,
    handoff: bool,
    deadline: Option<Instant>,
}

impl ExitPolicy {
    fn show(&mut self) {
        self.hidden = false;
        self.pressure = false;
        self.deadline = None;
    }
    fn hide(&mut self) {
        self.hidden = true;
        self.deadline = (!self.handoff).then(|| {
            Instant::now()
                + if self.burst && !self.pressure {
                    self.ttl
                } else {
                    Duration::ZERO
                }
        });
    }
    fn pressure(&mut self) {
        self.pressure = true;
        if self.hidden {
            self.hide();
        }
    }
}

#[derive(Default)]
struct State {
    query: HistoryQuery,
    query_id: Option<u64>,
    generation: u64,
    revision: u64,
    source: Option<i64>,
    head_rev: u64,
    rows: HashMap<ItemId, HistoryRow>,
    selection: Option<ItemId>,
    viewport_end: usize,
    fetch_at: Option<Instant>,
    loading: bool,
    thumbs: HashMap<ItemId, Thumbnail>,
    exit: ExitPolicy,
}

enum Thumbnail {
    Loading(AbortHandle),
    Ready,
    Reloaded,
    Failed,
}

enum Job {
    Page(u64),
    Command {
        id: Option<ItemId>,
        handoff: bool,
        activate: bool,
    },
    Thumbnail(ItemId, i64, bool),
    Opened,
}

// Keep job identity outside the future. A panic must complete the matching
// command, page or thumbnail just like an ordinary request error.
#[derive(Default)]
struct Jobs {
    tasks: JoinSet<io::Result<Response>>,
    pending: HashMap<Id, Job>,
}

impl Jobs {
    fn start(&mut self, root: &Backend, job: Job, req: Request) -> AbortHandle {
        let backend = root.clone();
        let task = self.tasks.spawn(async move {
            if let Request::Thumbnail(id) = req {
                return thumbnail(&backend, id).await;
            }
            request(&backend, req).await
        });
        self.pending.insert(task.id(), job);
        task
    }

    async fn next(&mut self) -> (Id, Job, io::Result<Response>) {
        let (id, result) = match self.tasks.join_next_with_id().await.expect("pending job") {
            Ok(result) => result,
            Err(error) => (error.id(), Err(io::Error::other(error))),
        };
        (
            id,
            self.pending.remove(&id).expect("registered job"),
            result,
        )
    }
}

async fn thumbnail(root: &Backend, id: ItemId) -> io::Result<Response> {
    let mut backoff = [50, 150].into_iter();
    loop {
        match request(root, Request::Thumbnail(id)).await {
            Ok(reply @ Response::Thumbnail { item_id, .. }) if item_id == id => return Ok(reply),
            Ok(Response::Error(error)) => return Err(io::Error::other(error)),
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid thumbnail response",
                ));
            }
            Err(error) => {
                use io::ErrorKind::*;
                if !matches!(
                    error.kind(),
                    WouldBlock
                        | TimedOut
                        | Interrupted
                        | ConnectionReset
                        | ConnectionRefused
                        | ConnectionAborted
                        | NotConnected
                        | BrokenPipe
                        | UnexpectedEof
                        | NotFound
                        | Other
                ) {
                    return Err(error);
                }
                let Some(ms) = backoff.next() else {
                    return Err(error);
                };
                tokio::time::sleep(Duration::from_millis(ms)).await;
            }
        }
    }
}

impl State {
    fn clear_thumbnails(&mut self) {
        for (_, entry) in self.thumbs.drain() {
            if let Thumbnail::Loading(task) = entry {
                task.abort();
            }
        }
    }

    fn reset(&mut self, delay: Duration) {
        self.clear_thumbnails();
        self.generation += 1;
        self.query.after = None;
        self.fetch_at = Some(Instant::now() + delay);
        self.loading = false;
    }

    fn load_thumbnail(&mut self, jobs: &mut Jobs, root: &Backend, id: ItemId, reload: bool) {
        let Some(row) = self.rows.get(&id) else {
            return;
        };
        if self.exit.hidden
            || row.kind != HistoryKind::Image
            || (self.query.after.is_none() && (self.loading || self.fetch_at.is_some()))
        {
            return;
        }
        let task = jobs.start(
            root,
            Job::Thumbnail(id, row.record_rev, reload),
            Request::Thumbnail(id),
        );
        self.thumbs.insert(id, Thumbnail::Loading(task));
    }

    fn prefetch(&mut self) {
        if self.query.after.is_some()
            && !self.loading
            && self.viewport_end.saturating_add(12) >= self.rows.len()
        {
            self.fetch_at = Some(Instant::now());
        }
    }

    fn page(&mut self, page: HistoryPage) -> Option<UiPatch> {
        let append = self.query.after.is_some();
        if append && self.source != Some(page.revision) {
            self.reset(Duration::ZERO);
            return None;
        }
        self.source = Some(page.revision);
        self.head_rev = page.head_rev;
        self.query.after = page.next;
        if !append {
            self.rows.clear();
            self.clear_thumbnails();
        }
        for row in &page.rows {
            self.rows.insert(row.item_id, row.clone());
        }
        self.selection = self
            .selection
            .filter(|id| self.rows.contains_key(id))
            .or_else(|| page.rows.first().map(|r| r.item_id));
        let base_revision = self.revision;
        self.revision += 1;
        let has_more = page.next.is_some();
        self.prefetch();
        Some(if append {
            UiPatch::ApplyPatch {
                base_revision,
                new_revision: self.revision,
                ops: vec![RowOp::Append {
                    rows: page.rows,
                    has_more,
                }],
            }
        } else {
            UiPatch::ResetSnapshot {
                revision: self.revision,
                rows: page.rows,
                has_more,
            }
        })
    }

    fn mutation(&self, action: UiAction) -> io::Result<(Option<ItemId>, Request, bool)> {
        use UiAction::*;
        let mut patch = RecordPatch::default();
        let row = |id: &ItemId| {
            self.rows
                .get(id)
                .ok_or_else(|| io::Error::other("item no longer in current results"))
        };
        let batch = |item_ids, patch| Ok((None, Request::BatchPatch { item_ids, patch }, false));
        let (id, request, handoff) = match action {
            BatchStar(ids, value) => {
                return batch(
                    ids,
                    RecordPatch {
                        starred: Some(value),
                        ..patch
                    },
                );
            }
            BatchPin(ids, value) => {
                return batch(
                    ids,
                    RecordPatch {
                        pinned: Some(value),
                        ..patch
                    },
                );
            }
            BatchDelete(ids, value) => {
                return batch(
                    ids,
                    RecordPatch {
                        deleted: Some(value),
                        ..patch
                    },
                );
            }
            BatchPurge(ids) => return Ok((None, Request::PurgeItems(ids), false)),
            Activate {
                item_id,
                plain_text_only,
            }
            | CloseRequested {
                handoff_paste:
                    Some(Activation {
                        item_id,
                        plain_text_only,
                    }),
            } => {
                row(&item_id)?;
                (
                    item_id,
                    Request::Activate {
                        item_id,
                        expected_head_rev: Some(self.head_rev),
                        plain_text_only,
                    },
                    matches!(action, CloseRequested { .. }),
                )
            }
            _ => {
                let id = match action {
                    ToggleStar(id) => {
                        patch.starred = Some(!row(&id)?.starred);
                        id
                    }
                    TogglePin(id) => {
                        patch.pinned = Some(!row(&id)?.pinned);
                        id
                    }
                    SetTitle { item_id, title } => {
                        patch.title = Some(title);
                        item_id
                    }
                    SetTags { item_id, tags } => {
                        patch.tags = Some(tags);
                        item_id
                    }
                    Delete(id) | Restore(id) => {
                        patch.deleted = Some(matches!(action, Delete(_)));
                        id
                    }
                    _ => return Err(io::Error::other("unknown command")),
                };
                (
                    id,
                    Request::Patch {
                        item_id: id,
                        expected_record_rev: row(&id)?.record_rev,
                        patch,
                    },
                    false,
                )
            }
        };
        Ok((Some(id), request, handoff))
    }
}

async fn request(root: &Backend, req: Request) -> io::Result<Response> {
    let seconds = if matches!(req, Request::Ping) { 1 } else { 35 };
    timeout(Duration::from_secs(seconds), async {
        match root {
            Backend::Desktop(path) => {
                let request = match req {
                    Request::Query(q) if q == HistoryQuery::default() => Request::PanelPage,
                    other => other,
                };
                ipc::request(path, request).await
            }
            Backend::Embedded(sender, _) => {
                let (reply, rx) = tokio::sync::oneshot::channel();
                sender
                    .send((req, reply))
                    .await
                    .map_err(|_| io::Error::other("engine stopped"))?;
                rx.await.map_err(io::Error::other)?
            }
        }
    })
    .await?
}

async fn subscribe(root: &Backend, events: &mpsc::Sender<IpcEvent>) -> io::Result<()> {
    let root = match root {
        Backend::Desktop(path) => path,
        Backend::Embedded(_, rx) => {
            let mut rx = rx.clone();
            loop {
                let event = rx.borrow_and_update().clone();
                if events.send(event).await.is_err() || rx.changed().await.is_err() {
                    return Ok(());
                }
            }
        }
    };
    let mut stream = ipc::connect(&sc_ipc::endpoint(root)).await?;
    ipc::write_frame(&mut stream, &IpcFrame::Request(Request::Subscribe)).await?;
    while let IpcFrame::Event(event) = ipc::read_frame(&mut stream).await? {
        if events.send(event).await.is_err() {
            break;
        }
    }
    Ok(())
}

async fn timer(at: Option<Instant>) {
    if let Some(at) = at {
        sleep_until(at).await;
    } else {
        std::future::pending::<()>().await;
    }
}

fn failure(message: impl ToString) -> UiPatch {
    UiPatch::CommandResult(CommandResult {
        item_id: None,
        error: Some(message.to_string()),
        copied: false,
        handoff: false,
    })
}

async fn run(
    root: Backend,
    ttl: u32,
    query: HistoryQuery,
    mut actions: mpsc::UnboundedReceiver<UiAction>,
    out: sync::Sender<UiPatch>,
) {
    let mut state = State {
        query,
        ..Default::default()
    };
    state.exit.ttl = Duration::from_secs(ttl.min(30).into());
    state.reset(Duration::ZERO);
    let mut jobs = Jobs::default();
    jobs.start(&root, Job::Opened, Request::UiOpened);
    let (send, mut events) = mpsc::channel(8);
    let watch_root = root.clone();
    let notifications = out.clone();
    tokio::spawn(async move {
        while !send.is_closed() {
            if let Err(e) = subscribe(&watch_root, &send).await
                && notifications
                    .send(failure(format!("事件订阅断开，正在重连 · {e}")))
                    .is_err()
            {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
    let mut status = None;
    let mut observed = None;
    loop {
        tokio::select! {
            action=actions.recv()=>{
                let Some(action)=action else {break};
                match action {
                    UiAction::SetQuery{query_id,text}=>{
                        if state.query_id.is_some_and(|id|query_id<=id){continue;}
                        state.query_id=Some(query_id);
                        state.query.text=text;
                        state.viewport_end=0;
                        state.reset(Duration::from_millis(120));
                    }
                    UiAction::SetFilter(filter)=>{state.query.filter=filter;state.viewport_end=0;state.reset(Duration::ZERO);}
                    UiAction::ViewportChanged{first_index,visible_count}=>{
                        state.viewport_end=first_index.min(state.rows.len()).saturating_add(visible_count.min(500));
                        state.prefetch();
                    }
                    UiAction::Select(id)=>state.selection=Some(id),
                    UiAction::RevisionMismatch=>state.reset(Duration::ZERO),
                    UiAction::RequestThumbnails(ids)=>{
                        for id in ids.into_iter().take(64) {
                            if !state.thumbs.contains_key(&id) {
                                state.load_thumbnail(&mut jobs, &root, id, false);
                            }
                        }
                    }
                    UiAction::ThumbnailUnavailable{item_id, content_rev}=>{
                        if state.exit.hidden || !state.rows.get(&item_id).is_some_and(|r| r.record_rev==content_rev) {continue;}
                        match state.thumbs.get(&item_id) {
                            Some(Thumbnail::Ready) => state.load_thumbnail(&mut jobs, &root, item_id, true),
                            Some(Thumbnail::Reloaded) => {
                                state.thumbs.insert(item_id, Thumbnail::Failed);
                                let _=out.send(UiPatch::ThumbnailFailed{item_id, content_rev, error:"cannot load refreshed thumbnail".into()});
                            }
                            _ => (),
                        }
                    }
                    UiAction::WindowShown=>{
                        state.exit.show();
                        jobs.start(&root, Job::Opened, Request::UiOpened);
                        state.reset(Duration::ZERO);
                    }
                    UiAction::MemoryPressure=>state.exit.pressure(),
                    UiAction::WindowHidden|UiAction::CloseRequested{handoff_paste:None}=>{
                        state.exit.hide();
                        state.clear_thumbnails();
                    }
                    _=>{
                        if state.exit.handoff {continue;}
                        match state.mutation(action){
                            Err(e)=>{let _=out.send(failure(e));}
                            Ok((id,req,handoff))=>{
                                if handoff {state.exit.handoff=true;state.exit.deadline=None;}
                                jobs.start(&root, Job::Command { id, handoff, activate: matches!(req, Request::Activate { .. }) }, req);
                            }
                        }
                    }
                }
            }
            Some(event)=events.recv()=>{
                let IpcEvent::Revision{revision,online,pending,..}=event else {
                    if let IpcEvent::RosterChanged{pending}=event {
                        let _=out.send(UiPatch::RosterChanged{pending});
                    }
                    continue;
                };
                let next=Status{online,pending};
                if status.as_ref()!=Some(&next){
                    status=Some(Status{online,pending});
                    let _=out.send(UiPatch::StatusUpdated(next));
                }
                if observed.replace(revision)!=Some(revision) && state.source!=Some(revision) && state.fetch_at.is_none() {
                    state.reset(Duration::ZERO);
                }
            }
            _=timer(state.fetch_at)=>{
                state.fetch_at=None;
                state.loading=true;
                jobs.start(&root, Job::Page(state.generation), Request::Query(state.query.clone()));
            }
            (task,job,result)=jobs.next(), if !jobs.tasks.is_empty()=>{
                match job {
                    Job::Opened=>match result {
                        Ok(Response::Reopened(burst))=>state.exit.burst=burst,
                        Err(error)=>{let _=out.send(failure(error));}
                        _=>{let _=out.send(failure("missing UI open acknowledgement"));}
                    }
                    Job::Page(generation)=>{
                        if generation!=state.generation {continue;}
                        state.loading=false;
                        let patch=match result{
                            Ok(Response::Page(page))=>state.page(page),
                            Err(e)=>Some(failure(e)),
                            _=>Some(failure("expected history page")),
                        };
                        if let Some(patch)=patch{let _=out.send(patch);}
                    }
                    Job::Thumbnail(item_id,content_rev,reload)=>{
                        if state.exit.hidden ||
                            !matches!(state.thumbs.get(&item_id),Some(Thumbnail::Loading(handle)) if handle.id()==task) ||
                            !state.rows.get(&item_id).is_some_and(|r| r.record_rev==content_rev) {
                            continue;
                        }
                        let patch = match result {
                            Ok(Response::Thumbnail{path,..}) => {
                                state.thumbs.insert(item_id, if reload { Thumbnail::Reloaded } else { Thumbnail::Ready });
                                UiPatch::ThumbnailReady{item_id,content_rev,path}
                            }
                            Err(error) => {
                                state.thumbs.insert(item_id, Thumbnail::Failed);
                                UiPatch::ThumbnailFailed{item_id,content_rev,error:error.to_string()}
                            }
                            _ => unreachable!("validated thumbnail response"),
                        };
                        let _=out.send(patch);
                    }
                    Job::Command { id, handoff, activate }=>{
                        let error=match result {
                            Ok(Response::Ok)=>None,
                            Ok(Response::BatchUpdated(_)) if id.is_none()=>None,
                            Ok(Response::Error(message))=>Some(message),
                            Err(e)=>Some(e.to_string()),
                            _=>Some("missing daemon acknowledgement".into())
                        };
                        let success=error.is_none();
                        let _=out.send(UiPatch::CommandResult(CommandResult{item_id:id,error,handoff,copied: activate && success}));
                        if handoff {
                            state.exit.handoff=false;
                            if success {state.exit.hide();state.clear_thumbnails();}else{state.exit.show();}
                        }
                        if !state.exit.hidden {state.reset(Duration::ZERO);}
                    }
                }
            }
            _=timer(state.exit.deadline)=>{
                drop(actions);
                let _=out.send(UiPatch::ShouldExit);
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn idle_burst_pressure_and_handoff() {
        let mut policy = ExitPolicy {
            ttl: Duration::from_secs(12),
            ..Default::default()
        };
        policy.hide();
        assert!(policy.deadline.is_some_and(|d| d <= Instant::now()));
        policy.show();
        policy.burst = true;
        policy.hide();
        assert!(
            policy
                .deadline
                .is_some_and(|d| d > Instant::now() + Duration::from_secs(10))
        );
        policy.pressure();
        assert!(policy.deadline.is_some_and(|d| d <= Instant::now()));
        policy.show();
        policy.handoff = true;
        policy.hide();
        policy.pressure();
        assert!(policy.deadline.is_none());
    }
}

#[cfg(test)]
#[path = "session/tests.rs"]
mod thumbnail_tests;

pub(super) async fn desktop_control(
    root: &std::path::Path,
    req: Request,
) -> io::Result<ControlReply> {
    ControlReply::new(request(&Backend::Desktop(root.to_owned()), req).await?)
}
