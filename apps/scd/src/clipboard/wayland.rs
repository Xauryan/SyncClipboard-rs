use super::*;
use anyhow::Context;
use sc_core::ContentPolicy;
use std::{
    collections::HashMap,
    os::fd::{AsFd, AsRawFd, OwnedFd},
    sync::{Arc, Weak},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::unix::pipe,
    time::timeout,
};
use wayland_client::{
    Connection, Dispatch, Proxy, QueueHandle,
    backend::{ObjectId, WaylandError},
    delegate_noop, event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry, wl_seat},
};

mod gnome;
const TEXT: [&str; 3] = ["text/plain;charset=utf-8", "UTF8_STRING", "text/plain"];
const IMAGES: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

impl Data {
    fn for_type(&self, name: &str) -> Option<Arc<[u8]>> {
        if self.mime == Mime::File {
            return (name == uri::LIST).then(|| self.bytes.clone());
        }
        if self.sensitive && name == "x-kde-passwordManagerHint" {
            return Some(Arc::from(b"secret".as_slice()));
        }
        if name == Mime::Html.as_str() {
            return self.html.clone();
        }
        (name == self.mime.as_str() || (self.mime == Mime::Text && TEXT.contains(&name)))
            .then(|| self.bytes.clone())
    }
}

enum Sampling {
    Monitor,
    Once,
    Taken,
}

struct State {
    sampling: Sampling,
    marker: String,
    reads: Reads,
    offers: HashMap<ObjectId, Vec<String>>,
    reading: Option<tokio::task::JoinHandle<()>>,
    finished: bool,
}

impl State {
    fn cancel_read(&mut self) {
        if let Some(task) = self.reading.take() {
            task.abort();
        }
    }

    fn selection(&mut self, id: Option<ObjectId>) -> Option<Vec<(String, OwnedFd)>> {
        let formats = id.and_then(|id| self.offers.remove(&id));
        // A single dispatch_pending can deliver several selections. Claim
        // the first even if empty, and never cancel its pipe for a later one.
        match self.sampling {
            Sampling::Taken => return None,
            Sampling::Once => self.sampling = Sampling::Taken,
            Sampling::Monitor => {}
        }
        // Our own offer can arrive after a newer remote file has begun downloading.
        if formats.as_ref().is_some_and(|f| f.contains(&self.marker)) {
            return None;
        }
        if matches!(self.sampling, Sampling::Monitor) {
            self.reads.changed();
            self.cancel_read();
        }
        let formats = formats?;
        if !self.reads.enabled() || formats.iter().any(|m| m == "x-kde-passwordManagerHint") {
            return None;
        }
        let mime = [uri::GNOME, uri::LIST]
            .iter()
            .chain(IMAGES.iter())
            .chain(TEXT.iter())
            .find_map(|name| formats.iter().find(|s| s.eq_ignore_ascii_case(name)))?
            .clone();
        let reads = self.reads.sender.clone();
        let files = [uri::GNOME, uri::LIST]
            .iter()
            .find(|s| s.eq_ignore_ascii_case(&mime))
            .copied();
        let kind = mime
            .to_ascii_lowercase()
            .parse::<Mime>()
            .unwrap_or(Mime::Text);
        let mut pipes = Vec::new();
        let mut receive = |name| {
            let (writer, reader) = pipe::pipe().ok()?;
            pipes.push((name, writer.into_blocking_fd().ok()?));
            Some(reader)
        };
        // Request the small operation flag first, even when a text fallback
        // is also offered. A failed flag read must never turn a cut into a copy.
        let kde = match formats
            .iter()
            .find(|m| m.eq_ignore_ascii_case(uri::KDE_CUT))
        {
            Some(name) => Some(receive(name.clone())?),
            None => None,
        };
        let reader = receive(mime)?;
        let html = if files.is_none()
            && kind == Mime::Text
            && formats.iter().any(|s| s == Mime::Html.as_str())
        {
            Some(receive(Mime::Html.as_str().into())?)
        } else {
            None
        };
        self.reading = Some(tokio::spawn(async move {
            if let Some(flag) = kde
                && read_pipe(flag, uri::CUT_LIMIT)
                    .await
                    .is_none_or(|bytes| bytes.starts_with(b"1"))
            {
                return;
            }
            if let Some(format) = files {
                if let Some(bytes) = read_pipe(reader, uri::LIST_LIMIT).await
                    && let Some(read) = uri::parse(&bytes, format == uri::GNOME)
                {
                    let _ = reads.send(read).await;
                }
                return;
            }
            let cap = if kind.compressed_media() {
                IMAGE_LIMIT
            } else {
                ContentPolicy::default().max_bytes
            };
            let (bytes, html) = tokio::join!(read_pipe(reader, cap), async {
                read_pipe(html?, 256 * 1024).await
            });
            if let Some(read) = bytes.and_then(|data| Read::external(kind, data)) {
                let read = match (read, html) {
                    (Read::Text(text), Some(html)) => Read::Rich(text, html),
                    (read, _) => read,
                };
                let _ = reads.send(read).await;
            }
        }));
        Some(pipes)
    }
}

async fn read_pipe(reader: pipe::Receiver, cap: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    let n = timeout(
        Duration::from_secs(10),
        reader.take(cap as u64 + 1).read_to_end(&mut bytes),
    )
    .await
    .ok()?
    .ok()?;
    (n <= cap).then_some(bytes)
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}
delegate_noop!(State: ignore wl_seat::WlSeat);

// ext-data-control and its wlroots predecessor have the same clipboard events.
// Keep their generated proxy types at the edge and share the pipe implementation.
macro_rules! handlers {
    () => {
        delegate_noop!(State: Manager);

        impl Dispatch<Offer, ()> for State {
            fn event(s: &mut State, p: &Offer, event: offer::Event, _: &(),
                     _: &Connection, _: &QueueHandle<Self>) {
                if let offer::Event::Offer { mime_type } = event {
                    s.offers.entry(p.id()).or_default().push(mime_type);
                }
            }
        }

        impl Dispatch<Device, ()> for State {
            event_created_child!(State, Device, [device::EVT_DATA_OFFER_OPCODE => (Offer, ())]);

            fn event(s: &mut State, _: &Device, event: device::Event, _: &(),
                     _: &Connection, _: &QueueHandle<Self>) {
                match event {
                    device::Event::Selection { id } => {
                        let pipes = s.selection(id.as_ref().map(Proxy::id));
                        if let Some(offer) = id {
                            if let Some(pipes) = pipes {
                                for (mime, fd) in pipes { offer.receive(mime, fd.as_fd()); }
                            }
                            offer.destroy();
                        }
                    }
                    device::Event::PrimarySelection { id: Some(offer) } => {
                        s.offers.remove(&offer.id());
                        offer.destroy();
                    }
                    device::Event::Finished => s.finished = true,
                    _ => {}
                }
            }
        }

        impl Dispatch<Source, Weak<Data>> for State {
            fn event(_: &mut State, p: &Source, event: source::Event, data: &Weak<Data>,
                     _: &Connection, _: &QueueHandle<Self>) {
                match event {
                    source::Event::Send { mime_type, fd } => {
                        let Some(bytes) = data.upgrade().and_then(|d|d.for_type(&mime_type)) else { return };
                        tokio::spawn(async move {
                            if let Ok(mut writer) = pipe::Sender::from_owned_fd(fd) {
                                let _ = timeout(Duration::from_secs(10), writer.write_all(&bytes)).await;
                            }
                        });
                    }
                    source::Event::Cancelled => p.destroy(),
                    _ => {}
                }
            }
        }

        pub(super) fn publish(manager: &Manager, device: &Device, q: &QueueHandle<State>,
                              data: &Arc<Data>, marker: &str) {
            let source = manager.create_data_source(q, Arc::downgrade(data));
            if data.mime == Mime::File { source.offer(uri::LIST.into()); } else if data.mime == Mime::Text {
                for mime in TEXT { source.offer(mime.into()); }
                if data.html.is_some() { source.offer(Mime::Html.as_str().into()); }
            } else { source.offer(data.mime.as_str().into()); }
            if data.sensitive{source.offer("x-kde-passwordManagerHint".into());}
            source.offer(marker.into());
            device.set_selection(Some(&source));
        }
    };
}

mod ext {
    use super::*;
    use offer::ExtDataControlOfferV1 as Offer;
    use source::ExtDataControlSourceV1 as Source;
    use wayland_protocols::ext::data_control::v1::client::{
        ext_data_control_device_v1 as device, ext_data_control_offer_v1 as offer,
        ext_data_control_source_v1 as source,
    };
    pub(super) use wayland_protocols::ext::data_control::v1::client::{
        ext_data_control_device_v1::ExtDataControlDeviceV1 as Device,
        ext_data_control_manager_v1::ExtDataControlManagerV1 as Manager,
    };
    handlers!();
}

mod wlr {
    use super::*;
    use offer::ZwlrDataControlOfferV1 as Offer;
    use source::ZwlrDataControlSourceV1 as Source;
    use wayland_protocols_wlr::data_control::v1::client::{
        zwlr_data_control_device_v1 as device, zwlr_data_control_offer_v1 as offer,
        zwlr_data_control_source_v1 as source,
    };
    pub(super) use wayland_protocols_wlr::data_control::v1::client::{
        zwlr_data_control_device_v1::ZwlrDataControlDeviceV1 as Device,
        zwlr_data_control_manager_v1::ZwlrDataControlManagerV1 as Manager,
    };
    handlers!();
}

enum Backend {
    Ext(ext::Manager, ext::Device),
    Wlr(wlr::Manager, wlr::Device),
}

pub(super) async fn current(capability: &str) -> Result<Read> {
    if capability == "gnome-bridge" {
        return gnome::current().await;
    }
    anyhow::ensure!(
        matches!(capability, "ext-data-control" | "wlr-data-control"),
        "clipboard unavailable"
    );
    // A fresh data-control device receives the compositor's current offer,
    // even when it predates daemon startup. It never claims the selection.
    let (send, mut reads) = mpsc::channel(1);
    let (_writes, rx) = mpsc::channel(1);
    let (state, _) = watch::channel(String::new());
    listen(
        Reads {
            sender: send,
            session: None,
        },
        rx,
        &state,
        Sampling::Once,
    )
    .await?;
    reads.try_recv().context("unsupported clipboard")
}

pub(super) async fn run(
    reads: Reads,
    writes: Writes,
    capability: &watch::Sender<String>,
) -> Result<()> {
    listen(reads, writes, capability, Sampling::Monitor).await
}

async fn listen(
    reads: Reads,
    mut writes: Writes,
    capability: &watch::Sender<String>,
    sampling: Sampling,
) -> Result<()> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let q = queue.handle();
    let seat = globals.bind::<wl_seat::WlSeat, _, _>(&q, 1..=1, ())?;
    let (name, backend) = if let Ok(manager) = globals.bind::<ext::Manager, _, _>(&q, 1..=1, ()) {
        let device = manager.get_data_device(&seat, &q, ());
        ("ext-data-control", Backend::Ext(manager, device))
    } else if let Ok(manager) = globals.bind::<wlr::Manager, _, _>(&q, 1..=2, ()) {
        let device = manager.get_data_device(&seat, &q, ());
        ("wlr-data-control", Backend::Wlr(manager, device))
    } else {
        anyhow::ensure!(
            matches!(sampling, Sampling::Monitor),
            "clipboard unavailable"
        );
        let bus = timeout(Duration::from_secs(3), zbus::Connection::session()).await??;
        return gnome::run(bus, reads, writes, capability).await;
    };
    let fd = monitor(conn.as_fd())?;
    let mut state = State {
        sampling,
        reads,
        offers: HashMap::new(),
        reading: None,
        finished: false,
        marker: format!(
            "application/x-syncclip-{}-{}",
            std::process::id(),
            fd.as_raw_fd()
        ),
    };
    let mut published = None;
    let mut private = false;
    capability.send_replace(name.into());
    loop {
        queue.dispatch_pending(&mut state)?;
        anyhow::ensure!(!state.finished, "Wayland data-control device retired");
        queue.flush()?;
        if matches!(state.sampling, Sampling::Taken) {
            state
                .reading
                .take()
                .context("empty, sensitive or unsupported clipboard")?
                .await?;
            return Ok(());
        }
        let Some(guard) = queue.prepare_read() else {
            continue;
        };
        tokio::select! {
            biased;
            result = state.reads.session_changed() => {
                result?;
                state.cancel_read();
                if private {
                    published.take();
                    private = false;
                }
            }
            ready = fd.readable() => {
                ready?.clear_ready();
                match guard.read() {
                    Ok(_) => {},
                    Err(WaylandError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {},
                    Err(e) => return Err(e.into()),
                }
            }
            write = writes.recv() => {
                drop(guard);
                let Some(write) = write else { return Ok(()) };
                if !state.reads.valid(&write) { continue; }
                state.cancel_read();
                private = state.reads.encrypted();
                let data = published.insert(Arc::new(Data::from(write)));
                match &backend {
                    Backend::Ext(m, d) => ext::publish(m, d, &q, data, &state.marker),
                    Backend::Wlr(m, d) => wlr::publish(m, d, &q, data, &state.marker),
                }
            }
        }
    }
}

#[cfg(test)]
fn test_state(sampling: Sampling) -> State {
    State {
        sampling,
        reads: Reads {
            sender: mpsc::channel(1).0,
            session: None,
        },
        marker: "application/x-test".into(),
        offers: HashMap::new(),
        reading: None,
        finished: false,
    }
}

#[tokio::test]
async fn manual_upload_never_reads_a_subsequent_selection() {
    let id = ObjectId::null();
    for first in [
        None,
        Some(vec![
            "text/plain".into(),
            "x-kde-passwordManagerHint".into(),
        ]),
        Some(vec!["text/html".into()]),
        Some(vec!["text/plain".into()]),
    ] {
        let mut state = test_state(Sampling::Once);
        let offer = first.map(|formats| {
            state.offers.insert(id.clone(), formats);
            id.clone()
        });
        let first_pipes = state.selection(offer);
        let task = state.reading.as_ref().map(tokio::task::JoinHandle::id);
        state.offers.insert(id.clone(), vec!["text/plain".into()]);
        assert!(state.selection(Some(id.clone())).is_none());
        assert_eq!(
            state.reading.as_ref().map(tokio::task::JoinHandle::id),
            task
        );
        drop(first_pipes);
        state.cancel_read();
    }
}

#[tokio::test]
#[ignore = "requires a dedicated Wayland data-control compositor"]
async fn current_rejects_unusable_selections_promptly() -> Result<()> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let q = queue.handle();
    let seat = globals.bind::<wl_seat::WlSeat, _, _>(&q, 1..=1, ())?;
    let manager = globals.bind::<ext::Manager, _, _>(&q, 1..=1, ())?;
    let device = manager.get_data_device(&seat, &q, ());
    let mut state = test_state(Sampling::Monitor);
    for offer in [None, Some((Mime::Text, true)), Some((Mime::Html, false))] {
        if let Some((mime, sensitive)) = offer {
            let data = Arc::new(Data {
                mime,
                sensitive,
                bytes: Arc::from(b"text".as_slice()),
                html: None,
            });
            ext::publish(&manager, &device, &q, &data, &state.marker);
        } else {
            device.set_selection(None);
        }
        queue.roundtrip(&mut state)?;
        let result = timeout(Duration::from_secs(2), current("ext-data-control")).await?;
        assert!(
            result.is_err_and(|err| err.to_string().contains("clipboard")),
            "{offer:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn own_selection_preserves_the_next_file_but_an_external_clear_invalidates_it() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let server = sc_server::run_server(root.join("server"), "127.0.0.1:0".parse()?).await?;
    let endpoint = server.address.to_string();
    let mut clients = Vec::new();
    for name in ["sender", "receiver"] {
        let creds = sc_client::pair(&server.pairing_uri(&endpoint).await?, name).await?;
        let mut client = Client::start(&root.join(name), creds, Default::default())?;
        client.configure_files(Some(Default::default()));
        let _ = timeout(Duration::from_secs(5), client.status.wait_for(|s| s.online)).await??;
        clients.push(client);
    }
    let path = root.join("data");
    std::fs::write(&path, b"hello")?;
    clients[0].request(Command::PushFile(path)).await?;
    let client = &mut clients[1];
    let offer = timeout(
        Duration::from_secs(5),
        client.writes.wait_for(Option::is_some),
    )
    .await??
    .as_ref()
    .and_then(|w| w.file.clone())
    .context("expected remote file")?;
    let mut state = test_state(Sampling::Monitor);
    let (_active, session) = watch::channel(Some(client.clone()));
    state.reads.session = Some(session);
    let id = ObjectId::null();
    state
        .offers
        .insert(id.clone(), vec![uri::LIST.into(), state.marker.clone()]);
    assert!(state.selection(Some(id)).is_none());
    assert!(state.offers.is_empty());
    assert!(client.current_file(&offer));
    assert!(state.selection(None).is_none());
    assert!(!client.current_file(&offer));
    Ok(())
}

#[tokio::test]
async fn kde_cut_flag_wins_over_uri_and_text_fallback() -> Result<()> {
    use std::io::Write as _;
    let mut state = test_state(Sampling::Monitor);
    let (sender, mut reads) = mpsc::channel(1);
    state.reads.sender = sender;
    for (flag, copy) in [
        (b"1".as_slice(), false),
        (b"1\0", false),
        (&[b'0'; 17], false),
        (b"0", true),
    ] {
        let id = ObjectId::null();
        state.offers.insert(
            id.clone(),
            vec![TEXT[0].into(), uri::LIST.into(), uri::KDE_CUT.into()],
        );
        let pipes = state.selection(Some(id)).context("file offer")?;
        for (name, fd) in pipes {
            let bytes = match name.as_str() {
                uri::KDE_CUT => flag,
                uri::LIST => b"file:///tmp/selection",
                _ => anyhow::bail!("unexpected text fallback"),
            };
            std::fs::File::from(fd).write_all(bytes)?;
        }
        state.reading.take().context("read task")?.await?;
        if copy {
            assert!(
                matches!(reads.try_recv(),Ok(Read::File(path)) if path==std::path::Path::new("/tmp/selection"))
            );
        } else {
            assert!(reads.try_recv().is_err());
        }
    }
    Ok(())
}
