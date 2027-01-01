use super::*;

const ID: ItemId = ItemId([7; 32]);
const WAIT: Duration = Duration::from_secs(2);

struct View {
    session: Session,
    rx: mpsc::Receiver<UiRequest>,
    _events: tokio::sync::watch::Sender<IpcEvent>,
}

impl View {
    fn new() -> Self {
        let (send, rx) = mpsc::channel(4);
        let (events, watch) = tokio::sync::watch::channel(IpcEvent::HistoryChanged);
        let session = Session::embedded(send, watch).expect("embedded");
        let mut view = Self {
            session,
            rx,
            _events: events,
        };
        view.page(1);
        view
    }

    fn request(&mut self) -> UiRequest {
        loop {
            let (req, reply) = Builder::new_current_thread()
                .enable_time()
                .build()
                .expect("runtime")
                .block_on(async { timeout(WAIT, self.rx.recv()).await })
                .expect("missing UI request")
                .expect("UI closed");
            if matches!(req, Request::UiOpened) {
                reply.send(Ok(Response::Reopened(false))).expect("open");
            } else {
                return (req, reply);
            }
        }
    }

    fn page(&mut self, revision: i64) {
        let (req, reply) = self.request();
        assert!(matches!(req, Request::Query(_)));
        let row = HistoryRow {
            item_id: ID,
            record_rev: revision,
            is_link: false,
            is_tree: false,
            size_bytes: 0,
            kind: HistoryKind::Image,
            preview: String::new(),
            title: None,
            tags: vec![],
            starred: false,
            pinned: false,
            deleted: false,
            accessed_at_ms: 0,
        };
        reply
            .send(Ok(Response::Page(HistoryPage {
                rows: vec![row],
                next: None,
                revision,
                head_rev: 0,
            })))
            .expect("query");
        assert!(matches!(
            self.session.wait(WAIT),
            Some(UiPatch::ResetSnapshot { .. })
        ));
    }

    fn thumbnail(&mut self) -> tokio::sync::oneshot::Sender<io::Result<Response>> {
        let (req, reply) = self.request();
        assert_eq!(req, Request::Thumbnail(ID));
        reply
    }

    fn load(&mut self) -> tokio::sync::oneshot::Sender<io::Result<Response>> {
        self.session
            .send(UiAction::RequestThumbnails(vec![ID, ID]))
            .expect("request");
        self.thumbnail()
    }

    fn patch(&self) -> UiPatch {
        self.session
            .recv_timeout(WAIT)
            .expect("missing thumbnail result")
    }
}

fn ready() -> io::Result<Response> {
    Ok(Response::Thumbnail {
        item_id: ID,
        path: "image.png".into(),
        cached: false,
    })
}

#[test]
fn thumbnail_transient_error_retries_then_succeeds() {
    let mut view = View::new();
    let reply = view.load();
    let start = std::time::Instant::now();
    reply
        .send(Err(io::ErrorKind::WouldBlock.into()))
        .expect("transient");
    view.thumbnail().send(ready()).expect("retry");
    assert!(matches!(
        view.patch(),
        UiPatch::ThumbnailReady {
            item_id: ID,
            content_rev: 1,
            ..
        }
    ));
    assert!(start.elapsed() >= Duration::from_millis(40));
}

#[test]
fn thumbnail_permanent_failure_and_exhausted_retry_return_json_error() {
    for (kind, retries) in [
        (io::ErrorKind::InvalidData, 0),
        (io::ErrorKind::TimedOut, 2),
    ] {
        let mut view = View::new();
        let fail = || Err(io::Error::new(kind, "thumbnail test"));
        view.load().send(fail()).expect("initial request");
        for _ in 0..retries {
            view.thumbnail().send(fail()).expect("retry");
        }
        let json = sc_ipc::serde_json::to_value(view.patch()).expect("FFI JSON");
        assert_eq!(json["ThumbnailFailed"]["error"], "thumbnail test");
        assert_eq!(json["ThumbnailFailed"]["content_rev"], 1);
        assert_eq!(
            json["ThumbnailFailed"]["item_id"],
            sc_ipc::serde_json::to_value(ID).expect("item")
        );
    }
}

#[test]
fn thumbnail_obsolete_revision_cannot_replace_current_result() {
    let mut view = View::new();
    let stale = view.load();
    view.session
        .send(UiAction::RevisionMismatch)
        .expect("reset");
    view.page(2);
    let new = view.load();
    let _ = stale.send(Err(io::ErrorKind::InvalidData.into()));
    new.send(ready()).expect("current");
    assert!(matches!(
        view.patch(),
        UiPatch::ThumbnailReady {
            item_id: ID,
            content_rev: 2,
            ..
        }
    ));
}

#[test]
fn evicted_path_is_requested_only_once_and_second_failure_is_visible() {
    let mut view = View::new();
    view.load().send(ready()).expect("initial");
    assert!(matches!(view.patch(), UiPatch::ThumbnailReady { .. }));
    let missing = || UiAction::ThumbnailUnavailable {
        item_id: ID,
        content_rev: 1,
    };
    view.session.send(missing()).expect("missing path");
    view.thumbnail().send(ready()).expect("refreshed");
    assert!(matches!(view.patch(), UiPatch::ThumbnailReady { .. }));
    view.session.send(missing()).expect("bad refreshed path");
    assert!(matches!(
        view.patch(),
        UiPatch::ThumbnailFailed {
            item_id: ID,
            content_rev: 1,
            ..
        }
    ));
}

#[test]
fn joined_panic_retains_job_identity() {
    Builder::new_current_thread()
        .build()
        .expect("runtime")
        .block_on(async {
            let mut jobs = Jobs::default();
            let task = jobs.tasks.spawn(async { panic!("test UI job") });
            jobs.pending.insert(task.id(), Job::Thumbnail(ID, 3, false));
            let (id, job, result) = jobs.next().await;
            assert_eq!(id, task.id());
            assert!(matches!(job, Job::Thumbnail(ID, 3, false)));
            assert!(
                result
                    .expect_err("job failed")
                    .to_string()
                    .contains("test UI job")
            );
            assert!(jobs.pending.is_empty());
        });
}

#[test]
fn hiding_drops_pending_thumbnails_without_a_failure_patch() {
    let mut view = View::new();
    let pending = view.load();
    view.session.send(UiAction::WindowHidden).expect("hide");
    assert!(matches!(view.patch(), UiPatch::ShouldExit));
    let _ = pending.send(Err(io::ErrorKind::InvalidData.into()));
    assert!(view.session.poll().is_none());
}

#[test]
fn roster_event_does_not_invalidate_history() {
    let view = View::new();
    for pending in [2, 0] {
        view._events
            .send_replace(IpcEvent::RosterChanged { pending });
        assert_eq!(
            sc_ipc::serde_json::to_string(&view.patch()).expect("roster"),
            format!(r#"{{"RosterChanged":{{"pending":{pending}}}}}"#)
        );
    }
}

#[test]
fn batches_include_checked_ids_outside_the_loaded_page() {
    let mut view = View::new();
    let other = ItemId([8; 32]);
    let mut selection = SelectionSet::default();
    selection.toggle(ID);
    selection.toggle(other);
    let ids = selection.ids();
    assert_eq!(ids.len(), 2);
    for (action, expected) in [
        (
            UiAction::BatchStar(ids.clone(), true),
            RecordPatch {
                starred: Some(true),
                ..Default::default()
            },
        ),
        (
            UiAction::BatchPin(ids.clone(), false),
            RecordPatch {
                pinned: Some(false),
                ..Default::default()
            },
        ),
        (
            UiAction::BatchDelete(ids.clone(), true),
            RecordPatch {
                deleted: Some(true),
                ..Default::default()
            },
        ),
        (
            UiAction::BatchDelete(ids.clone(), false),
            RecordPatch {
                deleted: Some(false),
                ..Default::default()
            },
        ),
    ] {
        let json = sc_ipc::serde_json::to_vec(&action).expect("serialize");
        view.session
            .send(sc_ipc::serde_json::from_slice(&json).expect("deserialize"))
            .expect("batch");
        let (req, reply) = view.request();
        assert_eq!(
            req,
            Request::BatchPatch {
                item_ids: ids.clone(),
                patch: expected
            }
        );
        reply.send(Ok(Response::BatchUpdated(2))).expect("reply");
        assert!(matches!(
            view.patch(),
            UiPatch::CommandResult(CommandResult {
                item_id: None,
                error: None,
                handoff: false,
                copied: false
            })
        ));
        view.page(2);
        assert!(selection.contains(&other));
    }
    view.session
        .send(UiAction::BatchPurge(ids.clone()))
        .expect("purge");
    let (req, reply) = view.request();
    assert_eq!(req, Request::PurgeItems(ids));
    reply
        .send(Ok(Response::Error("denied".into())))
        .expect("reply");
    assert!(
        matches!(view.patch(), UiPatch::CommandResult(CommandResult { error: Some(s), .. }) if s=="denied")
    );
    selection.toggle(other);
    assert_eq!(selection.ids(), [ID]);
    selection.clear();
    assert!(selection.is_empty());
}

#[test]
fn copy_feedback_requires_success_and_does_not_confuse_same_item_edits() {
    for (action, reply, copied) in [
        (
            UiAction::Activate {
                item_id: ID,
                plain_text_only: true,
            },
            Response::Ok,
            true,
        ),
        (
            UiAction::Activate {
                item_id: ID,
                plain_text_only: false,
            },
            Response::Error("denied".into()),
            false,
        ),
        (UiAction::ToggleStar(ID), Response::Ok, false),
    ] {
        let mut view = View::new();
        view.session.send(action).expect("send");
        let (_, answer) = view.request();
        answer.send(Ok(reply)).expect("answer");
        let UiPatch::CommandResult(result) = view.patch() else {
            panic!("expected acknowledgement")
        };
        assert_eq!(result.item_id, Some(ID));
        assert_eq!(result.copied, copied);
        assert!(!result.handoff);
    }
}
