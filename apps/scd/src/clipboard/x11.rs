use super::*;
use sc_core::ContentPolicy;
use std::{
    collections::HashMap,
    os::fd::AsFd,
    sync::Arc,
    time::{Duration, Instant},
};
use x11rb::{
    CURRENT_TIME, NONE,
    connection::Connection,
    protocol::{
        Event,
        xfixes::{ConnectionExt as _, SelectionEventMask},
        xproto::*,
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

x11rb::atom_manager! {
    Atoms: Cookies {
        CLIPBOARD, TARGETS, UTF8_STRING, INCR, SYNC_CLIP_DATA,
        TEXT: b"text/plain;charset=utf-8",
        PNG: b"image/png", JPEG: b"image/jpeg", GIF: b"image/gif", WEBP: b"image/webp", HTML: b"text/html",
        SENSITIVE: b"x-kde-passwordManagerHint",
    }
}

const CHUNK: usize = 64 * 1024;
struct Outgoing {
    data: Arc<[u8]>,
    target: Atom,
    offset: usize,
    started: Instant,
}

// Monitoring ignores rejected selections. A manual read must terminate on
// rejection and wait only for an outstanding conversion or INCR transfer.
enum Reply {
    Pending,
    Rejected(&'static str),
    Data(Read),
}

struct Selection {
    conn: RustConnection,
    window: Window,
    atoms: Atoms,
    data: Option<Data>,
    incoming: Option<(Atom, Vec<u8>)>,
    outgoing: HashMap<(Window, Atom), Outgoing>,
}

pub(super) async fn run(
    reads: Reads,
    mut writes: Writes,
    state: &watch::Sender<String>,
) -> Result<()> {
    let (mut selection, root) = Selection::open()?;
    let conn = &selection.conn;
    let window = selection.window;
    let atoms = selection.atoms;
    conn.xfixes_query_version(5, 0)?.reply()?;
    conn.xfixes_select_selection_input(
        window,
        atoms.CLIPBOARD,
        SelectionEventMask::SET_SELECTION_OWNER
            | SelectionEventMask::SELECTION_CLIENT_CLOSE
            | SelectionEventMask::SELECTION_WINDOW_DESTROY,
    )?
    .check()?;
    if let Err(e) = hotkey(conn, root) {
        eprintln!("X11 hotkey: {e}");
    }
    let fd = monitor(conn.stream().as_fd())?;
    state.send_replace("x11".into());
    loop {
        while let Some(event) = selection.conn.poll_for_event()? {
            if matches!(event, Event::KeyPress(_)) {
                reads.sender.send(Read::Show).await?;
                continue;
            }
            if !reads.enabled() {
                selection.incoming = None;
                if matches!(
                    event,
                    Event::XfixesSelectionNotify(_) | Event::SelectionNotify(_)
                ) {
                    continue;
                }
            }
            if let Reply::Data(read) = selection.process(event)? {
                reads.sender.send(read).await?;
            }
        }
        selection.conn.flush()?;
        tokio::select! {
            ready = fd.readable() => ready?.clear_ready(),
            write = writes.recv() => {
                let Some(write) = write else { return Ok(()) };
                selection.incoming = None;
                selection.data = Some(write.into());
                selection.conn.set_selection_owner(window, atoms.CLIPBOARD, CURRENT_TIME)?.check()?;
            }
        }
    }
}

pub(super) async fn current() -> Result<Read> {
    let (mut selection, _) = Selection::open()?;
    let fd = monitor(selection.conn.stream().as_fd())?;
    selection.convert(selection.atoms.TARGETS)?;
    loop {
        while let Some(event) = selection.conn.poll_for_event()? {
            match selection.process(event)? {
                Reply::Pending => {}
                Reply::Rejected(reason) => anyhow::bail!(reason),
                Reply::Data(read) => return Ok(read),
            }
        }
        selection.conn.flush()?;
        fd.readable().await?.clear_ready();
    }
}

impl Selection {
    fn open() -> Result<(Self, Window)> {
        let (conn, screen) = x11rb::connect(None)?;
        let root = conn.setup().roots[screen].root;
        let window = conn.generate_id()?;
        let atoms = Atoms::new(&conn)?.reply()?;
        conn.create_window(
            0,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?
        .check()?;
        Ok((
            Self {
                conn,
                window,
                atoms,
                data: None,
                incoming: None,
                outgoing: HashMap::new(),
            },
            root,
        ))
    }

    fn formats(&self) -> [(Atom, Mime); 6] {
        let a = self.atoms;
        [
            (a.PNG, Mime::Png),
            (a.JPEG, Mime::Jpeg),
            (a.GIF, Mime::Gif),
            (a.WEBP, Mime::Webp),
            (a.UTF8_STRING, Mime::Text),
            (a.TEXT, Mime::Text),
        ]
    }

    fn offered(&self, atom: Atom) -> Option<Arc<[u8]>> {
        let data = self.data.as_ref()?;
        if atom == self.atoms.SENSITIVE && data.sensitive {
            return Some(Arc::from(b"secret".as_slice()));
        }
        if atom == self.atoms.HTML {
            return data.html.clone();
        }
        self.formats()
            .contains(&(atom, data.mime))
            .then(|| data.bytes.clone())
    }

    fn convert(&self, target: Atom) -> Result<()> {
        self.conn.convert_selection(
            self.window,
            self.atoms.CLIPBOARD,
            target,
            self.atoms.SYNC_CLIP_DATA,
            CURRENT_TIME,
        )?;
        Ok(())
    }

    fn property(&self) -> Result<GetPropertyReply> {
        Ok(self
            .conn
            .get_property(
                true,
                self.window,
                self.atoms.SYNC_CLIP_DATA,
                AtomEnum::ANY,
                0,
                (IMAGE_LIMIT / 4) as u32,
            )?
            .reply()?)
    }

    fn decode(&self, target: Atom, data: Vec<u8>) -> Reply {
        self.formats()
            .into_iter()
            .find(|(atom, _)| *atom == target)
            .and_then(|(_, mime)| Read::external(mime, data))
            .map_or(Reply::Rejected("unsupported clipboard"), Reply::Data)
    }

    fn process(&mut self, event: Event) -> Result<Reply> {
        let a = self.atoms;
        match event {
            Event::XfixesSelectionNotify(e) if e.selection == a.CLIPBOARD => {
                self.incoming = None;
                if e.owner != self.window && e.owner != NONE {
                    self.convert(a.TARGETS)?;
                }
            }
            Event::SelectionNotify(e) if e.selection == a.CLIPBOARD => {
                if e.property == NONE {
                    if e.target == a.TARGETS {
                        self.convert(a.UTF8_STRING)?;
                    } else if e.target == a.UTF8_STRING {
                        self.convert(a.TEXT)?;
                    } else {
                        return Ok(Reply::Rejected("empty or unsupported clipboard"));
                    }
                    return Ok(Reply::Pending);
                }
                let p = self.property()?;
                if p.bytes_after != 0 {
                    self.conn.delete_property(self.window, a.SYNC_CLIP_DATA)?;
                    return Ok(Reply::Rejected("clipboard too large"));
                }
                if e.target == a.TARGETS {
                    let targets = p.value32().into_iter().flatten().collect::<Vec<_>>();
                    if targets.contains(&a.SENSITIVE) {
                        return Ok(Reply::Rejected("sensitive clipboard"));
                    }
                    if let Some((target, _)) = self
                        .formats()
                        .into_iter()
                        .find(|(t, _)| targets.contains(t))
                    {
                        self.convert(target)?;
                    } else {
                        return Ok(Reply::Rejected("unsupported clipboard"));
                    }
                } else if p.type_ == a.INCR {
                    self.incoming = Some((e.target, Vec::new()));
                } else if p.format == 8 && e.target == p.type_ {
                    return Ok(self.decode(e.target, p.value));
                } else {
                    return Ok(Reply::Rejected("invalid clipboard property"));
                }
            }
            Event::PropertyNotify(e)
                if e.window == self.window
                    && e.atom == a.SYNC_CLIP_DATA
                    && e.state == Property::NEW_VALUE
                    && self.incoming.is_some() =>
            {
                let p = self.property()?;
                let (target, data) = self.incoming.as_mut().expect("active INCR");
                let limit = if [a.TEXT, a.UTF8_STRING].contains(target) {
                    ContentPolicy::default().max_bytes
                } else {
                    IMAGE_LIMIT
                };
                if p.bytes_after != 0
                    || p.format != 8
                    || *target != p.type_
                    || p.value.len() + data.len() > limit
                {
                    self.incoming = None;
                    self.conn.delete_property(self.window, e.atom)?;
                    return Ok(Reply::Rejected("invalid clipboard transfer"));
                } else if p.value.is_empty() {
                    let (target, bytes) = self.incoming.take().expect("active INCR");
                    return Ok(self.decode(target, bytes));
                } else {
                    data.extend_from_slice(&p.value);
                }
            }
            Event::SelectionClear(e) if e.selection == a.CLIPBOARD => self.data = None,
            Event::SelectionRequest(e) => self.serve(e)?,
            Event::PropertyNotify(e) if e.state == Property::DELETE => {
                let key = (e.window, e.atom);
                if let Some(send) = self.outgoing.get_mut(&key) {
                    let end = (send.offset + CHUNK).min(send.data.len());
                    self.conn.change_property8(
                        PropMode::REPLACE,
                        e.window,
                        e.atom,
                        send.target,
                        &send.data[send.offset..end],
                    )?;
                    // The last property is zero-length, after the final data deletion.
                    if end == send.offset {
                        self.finish_transfer(key)?;
                    } else {
                        send.offset = end;
                    }
                }
            }
            Event::DestroyNotify(e) => self.outgoing.retain(|(window, _), _| *window != e.window),
            _ => {}
        }
        Ok(Reply::Pending)
    }

    fn finish_transfer(&mut self, key: (Window, Atom)) -> Result<()> {
        self.outgoing.remove(&key);
        let window = key.0;
        if window != self.window && !self.outgoing.keys().any(|&(w, _)| w == window) {
            self.conn.change_window_attributes(
                window,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
            )?;
        }
        Ok(())
    }

    fn serve(&mut self, e: SelectionRequestEvent) -> Result<()> {
        let a = self.atoms;
        let mut property = if e.property == NONE {
            e.target
        } else {
            e.property
        };
        if e.selection != a.CLIPBOARD {
            property = NONE;
        } else if e.target == a.TARGETS {
            let mut targets = vec![a.TARGETS];
            for target in self
                .formats()
                .map(|(atom, _)| atom)
                .into_iter()
                .chain([a.HTML, a.SENSITIVE])
            {
                if self.offered(target).is_some() {
                    targets.push(target);
                }
            }
            self.conn.change_property32(
                PropMode::REPLACE,
                e.requestor,
                property,
                AtomEnum::ATOM,
                &targets,
            )?;
        } else if let Some(bytes) = self.offered(e.target) {
            if bytes.len() <= CHUNK {
                self.conn.change_property8(
                    PropMode::REPLACE,
                    e.requestor,
                    property,
                    e.target,
                    &bytes,
                )?;
            } else {
                let expired: Vec<_> = self
                    .outgoing
                    .iter()
                    .filter(|(_, s)| s.started.elapsed() >= Duration::from_secs(60))
                    .map(|(&key, _)| key)
                    .collect();
                for key in expired {
                    self.finish_transfer(key)?;
                }
                self.conn.change_window_attributes(
                    e.requestor,
                    &ChangeWindowAttributesAux::new()
                        .event_mask(EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY),
                )?;
                self.conn.change_property32(
                    PropMode::REPLACE,
                    e.requestor,
                    property,
                    a.INCR,
                    &[bytes.len() as u32],
                )?;
                self.outgoing.insert(
                    (e.requestor, property),
                    Outgoing {
                        data: bytes,
                        target: e.target,
                        offset: 0,
                        started: Instant::now(),
                    },
                );
            }
        } else {
            property = NONE;
        }
        self.conn.send_event(
            false,
            e.requestor,
            EventMask::NO_EVENT,
            SelectionNotifyEvent {
                response_type: SELECTION_NOTIFY_EVENT,
                sequence: 0,
                time: e.time,
                requestor: e.requestor,
                selection: e.selection,
                target: e.target,
                property,
            },
        )?;
        Ok(())
    }
}

fn hotkey(conn: &RustConnection, root: Window) -> Result<()> {
    let setup = conn.setup();
    let min = setup.min_keycode;
    let keys = conn
        .get_keyboard_mapping(min, setup.max_keycode - min + 1)?
        .reply()?;
    let code = keys
        .keysyms
        .chunks(keys.keysyms_per_keycode as usize)
        .position(|row| row.contains(&u32::from(b'v')))
        .ok_or_else(|| anyhow::anyhow!("no V key"))? as u8
        + min;
    for lock in [
        ModMask::default(),
        ModMask::LOCK,
        ModMask::M2,
        ModMask::LOCK | ModMask::M2,
    ] {
        conn.grab_key(
            false,
            root,
            ModMask::CONTROL | ModMask::M1 | lock,
            code,
            GrabMode::ASYNC,
            GrabMode::ASYNC,
        )?
        .check()?;
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires a dedicated Xvfb display"]
async fn current_rejects_unusable_selections_promptly() -> Result<()> {
    let (mut owner, _) = Selection::open()?;
    let fd = monitor(owner.conn.stream().as_fd())?;
    for (data, reason) in [
        (None, "empty"),
        (Some((Mime::Text, true)), "sensitive"),
        (Some((Mime::Html, false)), "unsupported"),
    ] {
        owner.data = data.map(|(mime, sensitive)| Data {
            sensitive,
            mime,
            bytes: Arc::from(b"text".as_slice()),
            html: Some(Arc::from(b"<p>text</p>".as_slice())),
        });
        owner
            .conn
            .set_selection_owner(
                if owner.data.is_some() {
                    owner.window
                } else {
                    NONE
                },
                owner.atoms.CLIPBOARD,
                CURRENT_TIME,
            )?
            .check()?;
        let read = tokio::time::timeout(Duration::from_secs(2), current());
        tokio::pin!(read);
        let result = loop {
            while let Some(event) = owner.conn.poll_for_event()? {
                owner.process(event)?;
            }
            owner.conn.flush()?;
            tokio::select! {
                result = &mut read => break result?,
                ready = fd.readable() => ready?.clear_ready(),
            }
        };
        assert!(
            result.is_err_and(|err| err.to_string().contains(reason)),
            "{reason}"
        );
    }
    Ok(())
}
