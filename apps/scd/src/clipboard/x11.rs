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
        xtest::ConnectionExt as _,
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
        URI: b"text/uri-list",
        GNOME: b"x-special/gnome-copied-files",
        KDE_CUT: b"application/x-kde-cutselection",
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
    after_cut_check: Option<Atom>,
    outgoing: HashMap<(Window, Atom), Outgoing>,
}

pub(super) async fn run(
    mut reads: Reads,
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
    let mut private = false;
    let mut target = None;
    let mut owner = conn.get_selection_owner(atoms.CLIPBOARD)?.reply()?.owner;
    let mut timestamp = CURRENT_TIME;
    state.send_replace("x11".into());
    loop {
        while let Some(event) = selection.conn.poll_for_event()? {
            if matches!(event, Event::KeyPress(_)) {
                let focus = selection.conn.get_input_focus()?.reply()?.focus;
                if focus > 1
                    && selection
                        .window_class(focus)
                        .is_ok_and(|class| !is_panel(&class))
                {
                    target = Some(focus);
                }
                reads.sender.send(Read::Show).await?;
                continue;
            }
            if let Event::XfixesSelectionNotify(e) = &event
                && e.selection == atoms.CLIPBOARD
            {
                owner = e.owner;
                timestamp = e.selection_timestamp;
                if owner != window {
                    reads.changed();
                }
            }
            if !reads.enabled() {
                selection.cancel_read();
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
            biased;
            result = reads.session_changed() => {
                result?;
                selection.cancel_read();
                target = None;
                if private {
                    selection.data = None;
                    selection.outgoing.clear();
                    private = false;
                }
            }
            ready = fd.readable() => ready?.clear_ready(),
            write = writes.recv() => {
                let Some(write) = write else { return Ok(()) };
                let saved = if write.activated { target.take() } else { None };
                if !reads.valid(&write) { continue; }
                let time = if write.file.is_some() {
                    if selection.conn.get_selection_owner(atoms.CLIPBOARD)?.reply()?.owner != owner || !reads.valid(&write) {continue;}
                    timestamp
                } else {CURRENT_TIME};
                let paste = write.activated && AUTO_PASTE.load(std::sync::atomic::Ordering::Acquire);
                selection.cancel_read();
                selection.conn.set_selection_owner(window,atoms.CLIPBOARD,time)?.check()?;
                if selection.conn.get_selection_owner(atoms.CLIPBOARD)?.reply()?.owner != window {continue;}
                private = reads.encrypted();
                selection.data = Some(write.into());
                if paste && let Err(e) = selection.paste(saved).await {
                    eprintln!("X11 auto-paste: {e}");
                }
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
                after_cut_check: None,
                outgoing: HashMap::new(),
            },
            root,
        ))
    }

    fn window_class(&self, window: Window) -> Result<Vec<u8>> {
        let mut parent = window;
        for _ in 0..8 {
            let class = self
                .conn
                .get_property(false, parent, AtomEnum::WM_CLASS, AtomEnum::STRING, 0, 256)?
                .reply()?;
            if !class.value.is_empty() {
                return Ok(class.value);
            }
            parent = self.conn.query_tree(parent)?.reply()?.parent;
            if parent == NONE {
                break;
            }
        }
        Ok(Vec::new())
    }

    async fn paste(&self, target: Option<Window>) -> Result<()> {
        let conn = &self.conn;
        let focus = || -> Result<_> { Ok(conn.get_input_focus()?.reply()?.focus) };
        let window = target.unwrap_or(focus()?);
        if window <= 1 {
            return Ok(());
        }
        let class = self.window_class(window)?;
        if is_panel(&class) {
            return Ok(());
        }
        let (min, keys) = keyboard_mapping(conn)?;
        let key = |symbol| {
            keys.keysyms
                .chunks(keys.keysyms_per_keycode as usize)
                .position(|row| row.first() == Some(&symbol))
                .map(|n| n as u8 + min)
        };
        let (Some(ctrl), Some(v)) = (key(0xffe3), key(b'v' as u32)) else {
            return Ok(());
        };
        let mut chord = vec![ctrl];
        if is_terminal(&class) {
            let Some(shift) = key(0xffe1) else {
                return Ok(());
            };
            chord.push(shift);
        }
        chord.push(v);
        let modifiers = conn.get_modifier_mapping()?.reply()?.keycodes;
        for _ in 0..30 {
            let state = conn.query_keymap()?.reply()?.keys;
            if modifiers
                .iter()
                .chain([&v])
                .any(|&c| c != 0 && state[(c / 8) as usize] & (1 << (c % 8)) != 0)
                || focus()? != window
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
                continue;
            }
            if conn
                .get_selection_owner(self.atoms.CLIPBOARD)?
                .reply()?
                .owner
                != self.window
                || focus()? != window
            {
                return Ok(());
            }
            // Queue all releases before checking replies. No copy chord is synthesized.
            let mut requests = Vec::new();
            for (kind, code) in chord
                .iter()
                .map(|c| (KEY_PRESS_EVENT, c))
                .chain(chord.iter().rev().map(|c| (KEY_RELEASE_EVENT, c)))
            {
                requests.push(conn.xtest_fake_input(kind, *code, CURRENT_TIME, NONE, 0, 0, 0)?);
            }
            conn.flush()?;
            for request in requests {
                request.check()?;
            }
            break;
        }
        Ok(())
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
        if data.mime == Mime::File {
            return (atom == self.atoms.URI).then(|| data.bytes.clone());
        }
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

    fn cancel_read(&mut self) {
        self.incoming = None;
        self.after_cut_check = None;
    }

    fn limit(&self, target: Atom) -> usize {
        let a = self.atoms;
        if target == a.KDE_CUT {
            uri::CUT_LIMIT
        } else if [a.URI, a.GNOME].contains(&target) {
            uri::LIST_LIMIT
        } else if [a.TEXT, a.UTF8_STRING].contains(&target) {
            ContentPolicy::default().max_bytes
        } else {
            IMAGE_LIMIT
        }
    }

    fn property(&self, limit: usize) -> Result<GetPropertyReply> {
        Ok(self
            .conn
            .get_property(
                true,
                self.window,
                self.atoms.SYNC_CLIP_DATA,
                AtomEnum::ANY,
                0,
                limit.div_ceil(4) as u32,
            )?
            .reply()?)
    }

    fn decode(&mut self, target: Atom, data: Vec<u8>) -> Result<Reply> {
        if target == self.atoms.KDE_CUT {
            let Some(next) = self.after_cut_check.take() else {
                return Ok(Reply::Rejected("selection changed"));
            };
            if data.starts_with(b"1") {
                return Ok(Reply::Rejected("cut selection"));
            }
            self.convert(next)?;
            return Ok(Reply::Pending);
        }
        if target == self.atoms.URI || target == self.atoms.GNOME {
            return Ok(uri::parse(&data, target == self.atoms.GNOME)
                .map_or(Reply::Rejected("unsupported file selection"), Reply::Data));
        }
        Ok(self
            .formats()
            .into_iter()
            .find(|(atom, _)| *atom == target)
            .and_then(|(_, mime)| Read::external(mime, data))
            .map_or(Reply::Rejected("unsupported clipboard"), Reply::Data))
    }

    fn process(&mut self, event: Event) -> Result<Reply> {
        let a = self.atoms;
        match event {
            Event::XfixesSelectionNotify(e) if e.selection == a.CLIPBOARD => {
                self.cancel_read();
                if e.owner != self.window && e.owner != NONE {
                    self.convert(a.TARGETS)?;
                }
            }
            Event::SelectionNotify(e) if e.selection == a.CLIPBOARD => {
                if e.property == NONE {
                    self.cancel_read();
                    if e.target == a.TARGETS {
                        self.convert(a.UTF8_STRING)?;
                    } else if e.target == a.UTF8_STRING {
                        self.convert(a.TEXT)?;
                    } else {
                        return Ok(Reply::Rejected("empty or unsupported clipboard"));
                    }
                    return Ok(Reply::Pending);
                }
                let limit = self.limit(e.target);
                let p = self.property(limit)?;
                if p.bytes_after != 0 || p.value.len() > limit {
                    self.cancel_read();
                    self.conn.delete_property(self.window, a.SYNC_CLIP_DATA)?;
                    return Ok(Reply::Rejected("clipboard too large"));
                }
                if e.target == a.TARGETS {
                    self.cancel_read();
                    let targets = p.value32().into_iter().flatten().collect::<Vec<_>>();
                    if targets.contains(&a.SENSITIVE) {
                        return Ok(Reply::Rejected("sensitive clipboard"));
                    }
                    let Some(target) = [a.GNOME, a.URI]
                        .into_iter()
                        .chain(self.formats().map(|(atom, _)| atom))
                        .find(|t| targets.contains(t))
                    else {
                        return Ok(Reply::Rejected("unsupported clipboard"));
                    };
                    if targets.contains(&a.KDE_CUT) {
                        self.after_cut_check = Some(target);
                        self.convert(a.KDE_CUT)?;
                    } else {
                        self.convert(target)?;
                    }
                } else if p.type_ == a.INCR {
                    self.incoming = Some((e.target, Vec::new()));
                } else if p.format == 8 && e.target == p.type_ {
                    return self.decode(e.target, p.value);
                } else {
                    self.cancel_read();
                    return Ok(Reply::Rejected("invalid clipboard property"));
                }
            }
            Event::PropertyNotify(e)
                if e.window == self.window
                    && e.atom == a.SYNC_CLIP_DATA
                    && e.state == Property::NEW_VALUE =>
            {
                let Some((target, mut data)) = self.incoming.take() else {
                    return Ok(Reply::Pending);
                };
                let limit = self.limit(target);
                let p = self.property(limit)?;
                if p.bytes_after != 0
                    || p.format != 8
                    || target != p.type_
                    || p.value.len() + data.len() > limit
                {
                    self.cancel_read();
                    self.conn.delete_property(self.window, e.atom)?;
                    return Ok(Reply::Rejected("invalid clipboard transfer"));
                } else if p.value.is_empty() {
                    return self.decode(target, data);
                } else {
                    data.extend_from_slice(&p.value);
                    self.incoming = Some((target, data));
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
            for target in
                self.formats()
                    .map(|(atom, _)| atom)
                    .into_iter()
                    .chain([a.HTML, a.SENSITIVE, a.URI])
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

fn is_panel(wm_class: &[u8]) -> bool {
    wm_class
        .split(|&c| c == 0)
        .any(|s| s.eq_ignore_ascii_case(b"sc-ui-linux") || s.eq_ignore_ascii_case(b"syncclipboard"))
}

fn is_terminal(wm_class: &[u8]) -> bool {
    const TERMINALS: &[&str] = &[
        "alacritty",
        "kitty",
        "foot",
        "footclient",
        "wezterm",
        "org.wezfurlong.wezterm",
        "konsole",
        "gnome-terminal",
        "gnome-terminal-server",
        "gnome-terminal-window",
        "xterm",
        "uxterm",
        "st",
        "st-256color",
        "xfce4-terminal",
        "tilix",
        "org.gnome.console",
        "kgx",
        "urxvt",
        "ghostty",
        "com.mitchellh.ghostty",
    ];
    wm_class.split(|&b| b == 0).any(|field| {
        TERMINALS
            .iter()
            .any(|s| field.eq_ignore_ascii_case(s.as_bytes()))
    })
}

#[test]
fn terminal_matching_uses_complete_class_fields() {
    for name in [
        "Alacritty",
        "kitty",
        "foot",
        "org.wezfurlong.wezterm",
        "Konsole",
        "Gnome-terminal",
        "XTerm",
        "st",
    ] {
        assert!(is_terminal(format!("app\0{name}\0").as_bytes()));
    }
    assert!(!is_terminal(b"test\0firefox\0"));
}

fn keyboard_mapping(conn: &RustConnection) -> Result<(Keycode, GetKeyboardMappingReply)> {
    let setup = conn.setup();
    let min = setup.min_keycode;
    let keys = conn
        .get_keyboard_mapping(min, setup.max_keycode - min + 1)?
        .reply()?;
    anyhow::ensure!(keys.keysyms_per_keycode != 0, "empty X11 keyboard mapping");
    Ok((min, keys))
}

fn hotkey(conn: &RustConnection, root: Window) -> Result<()> {
    let (min, keys) = keyboard_mapping(conn)?;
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

#[tokio::test]
#[ignore = "requires a dedicated Xvfb display with XTEST"]
async fn xtest_pastes_only_to_the_saved_focus_and_selects_the_terminal_chord() -> Result<()> {
    let (selection, root) = Selection::open()?;
    let conn = &selection.conn;
    let target = conn.generate_id()?;
    conn.create_window(
        0,
        target,
        root,
        0,
        0,
        4,
        4,
        0,
        WindowClass::INPUT_ONLY,
        0,
        &CreateWindowAux::new().event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE),
    )?
    .check()?;
    conn.map_window(target)?.check()?;
    conn.set_input_focus(InputFocus::PARENT, target, CURRENT_TIME)?
        .check()?;
    conn.set_selection_owner(selection.window, selection.atoms.CLIPBOARD, CURRENT_TIME)?
        .check()?;
    for (class, expected) in [
        ("SyncClipboard", vec![]),
        ("sc-ui-linux", vec![]),
        ("editor", vec![0xffe3, 0x76]),
        ("Alacritty", vec![0xffe3, 0xffe1, 0x76]),
    ] {
        conn.change_property8(
            PropMode::REPLACE,
            target,
            AtomEnum::WM_CLASS,
            AtomEnum::STRING,
            format!("test\0{class}\0").as_bytes(),
        )?
        .check()?;
        selection.paste(Some(target)).await?;
        let mut presses = Vec::new();
        let mut releases = Vec::new();
        while let Some(event) = conn.poll_for_event()? {
            let (detail, out) = match event {
                Event::KeyPress(e) => (e.detail, &mut presses),
                Event::KeyRelease(e) => (e.detail, &mut releases),
                _ => continue,
            };
            out.push(conn.get_keyboard_mapping(detail, 1)?.reply()?.keysyms[0]);
        }
        assert_eq!(presses, expected);
        releases.reverse();
        assert_eq!(releases, presses);
    }
    conn.set_input_focus(InputFocus::POINTER_ROOT, root, CURRENT_TIME)?
        .check()?;
    selection.paste(Some(target)).await?;
    assert!(conn.poll_for_event()?.is_none());
    Ok(())
}

#[tokio::test]
#[ignore = "requires a dedicated Xvfb display"]
async fn kde_operation_must_precede_uri_and_incr_must_respect_the_target_limit() -> Result<()> {
    let (mut owner, _) = Selection::open()?;
    let a = owner.atoms;
    let window = owner.window;
    owner
        .conn
        .set_selection_owner(window, a.CLIPBOARD, CURRENT_TIME)?
        .check()?;
    let notify = |target| {
        Event::SelectionNotify(SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: CURRENT_TIME,
            requestor: window,
            selection: a.CLIPBOARD,
            target,
            property: a.SYNC_CLIP_DATA,
        })
    };
    let requested = |selection: &Selection| -> Result<Vec<Atom>> {
        // Fence queued conversion requests before draining this client's events.
        selection.conn.get_input_focus()?.reply()?;
        let mut targets = Vec::new();
        while let Some(event) = selection.conn.poll_for_event()? {
            if let Event::SelectionRequest(request) = event {
                targets.push(request.target);
            }
        }
        Ok(targets)
    };
    for (flag, copy) in [
        (b"1\0".as_slice(), false),
        (&[b'0'; 17], false),
        (b"0", true),
    ] {
        owner
            .conn
            .change_property32(
                PropMode::REPLACE,
                window,
                a.SYNC_CLIP_DATA,
                AtomEnum::ATOM,
                &[a.UTF8_STRING, a.KDE_CUT, a.URI],
            )?
            .check()?;
        assert!(matches!(owner.process(notify(a.TARGETS))?, Reply::Pending));
        assert_eq!(requested(&owner)?, [a.KDE_CUT]);
        owner
            .conn
            .change_property8(PropMode::REPLACE, window, a.SYNC_CLIP_DATA, a.KDE_CUT, flag)?
            .check()?;
        let answer = owner.process(notify(a.KDE_CUT))?;
        if copy {
            assert!(matches!(answer, Reply::Pending));
            assert_eq!(requested(&owner)?, [a.URI]);
        } else {
            assert!(matches!(answer, Reply::Rejected(_)));
            assert!(requested(&owner)?.is_empty());
        }
    }
    for (target, limit) in [(a.URI, 65536), (a.GNOME, 65536), (a.KDE_CUT, 16)] {
        owner.incoming = Some((target, vec![0; limit]));
        owner
            .conn
            .change_property8(PropMode::REPLACE, window, a.SYNC_CLIP_DATA, target, b"x")?
            .check()?;
        let event = Event::PropertyNotify(PropertyNotifyEvent {
            response_type: PROPERTY_NOTIFY_EVENT,
            sequence: 0,
            window,
            atom: a.SYNC_CLIP_DATA,
            time: CURRENT_TIME,
            state: Property::NEW_VALUE,
        });
        assert!(matches!(owner.process(event)?, Reply::Rejected(_)));
        assert!(owner.incoming.is_none());
    }
    Ok(())
}
