//! Backends own their OS event source. No subprocess or polling fallback.
use crate::worker::Worker;
use anyhow::Result;
use sc_client::{Client, Command};
use sc_core::{Image, Write};
use sc_ipc::Task;
use sc_model::{IMAGE_LIMIT, Mime, image_size};
use tokio::sync::{mpsc, watch};

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod macos;
#[cfg(target_os = "linux")]
mod uri;
#[cfg(target_os = "linux")]
mod wayland;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;
#[cfg(target_os = "linux")]
mod x11;
#[cfg(target_os = "linux")]
static AUTO_PASTE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(target_os = "linux")]
pub fn set_auto_paste(enabled: bool) {
    AUTO_PASTE.store(enabled, std::sync::atomic::Ordering::Release);
}

#[cfg(any(windows, test))]
mod windows_write;

pub enum Read {
    #[cfg(windows)]
    Menu(i32),
    Show,
    #[cfg(target_os = "macos")]
    Wake,
    #[cfg(target_os = "macos")]
    Tiff(Vec<u8>),
    File(std::path::PathBuf),
    Text(String),
    Rich(String, Vec<u8>),
    Image(Image),
    #[cfg(windows)]
    Dib(Vec<u8>),
    Echo(Write),
}

impl Read {
    fn external(mime: Mime, bytes: Vec<u8>) -> Option<Self> {
        if mime.compressed_media() {
            if bytes.len() > IMAGE_LIMIT {
                return None;
            }
            image_size(mime, &bytes)?;
            Some(Self::Image(Image {
                mime,
                bytes: bytes.into(),
            }))
        } else {
            Some(Self::Text(String::from_utf8(bytes).ok()?))
        }
    }
}

#[cfg(target_os = "linux")]
struct Data {
    sensitive: bool,
    mime: Mime,
    bytes: std::sync::Arc<[u8]>,
    html: Option<std::sync::Arc<[u8]>>,
}

#[cfg(target_os = "linux")]
impl From<Write> for Data {
    fn from(write: Write) -> Self {
        if let Some(file) = write.file {
            Self {
                sensitive: false,
                mime: Mime::File,
                bytes: uri::encode(&file.path).into(),
                html: None,
            }
        } else if let Some(image) = write.image {
            Self {
                sensitive: false,
                mime: image.mime,
                bytes: image.bytes,
                html: None,
            }
        } else {
            Self {
                mime: Mime::Text,
                sensitive: sc_core::is_invitation(&write.text),
                bytes: write.text.into_bytes().into(),
                html: write.html.map(|s| s.into_bytes().into()),
            }
        }
    }
}

async fn sanitize(worker: &Worker, html: &[u8]) -> Option<String> {
    let bytes = worker.convert(Task::SanitizeHtml, html).await.ok()?;
    String::from_utf8(bytes).ok().filter(|s| !s.is_empty())
}

impl Read {
    async fn command(self, worker: &Worker) -> Option<Command> {
        if matches!(&self,Self::Text(t)|Self::Rich(t,_) if sc_core::is_invitation(t)) {
            return None;
        }
        let (text, receipt) = match self {
            #[cfg(windows)]
            Self::Menu(_) => return None,
            Self::Show => return None,
            #[cfg(target_os = "macos")]
            Self::Wake => return Some(Command::Wake),
            #[cfg(target_os = "macos")]
            Self::Tiff(data) => {
                let bytes = worker
                    .convert(Task::TranscodeImage(sc_ipc::ImageSource::Tiff), &data)
                    .await
                    .ok()?;
                return Some(Command::Image(Image {
                    mime: Mime::Png,
                    bytes: bytes.into(),
                }));
            }
            Self::File(path) => return Some(Command::CapturePath(path)),
            Self::Text(text) => (text, None),
            Self::Rich(text, html) => {
                if let Some(html) = sanitize(worker, &html).await {
                    return Some(Command::Rich { text, html });
                }
                (text, None)
            }
            Self::Image(image) => return Some(Command::Image(image)),
            Self::Echo(write) if write.image.is_some() || write.file.is_some() => return None,
            Self::Echo(write) => (write.text, Some(write.receipt)),
            #[cfg(windows)]
            Self::Dib(data) => {
                let bytes = worker
                    .convert(Task::TranscodeImage(sc_ipc::ImageSource::Dib), &data)
                    .await
                    .ok()?;
                return Some(Command::Image(Image {
                    mime: Mime::Png,
                    bytes: bytes.into(),
                }));
            }
        };
        Some(Command::Capture {
            text,
            sensitive: false,
            receipt,
        })
    }
}

pub struct ClipboardPort {
    #[cfg(windows)]
    native_windows: bool,
    pub reads: mpsc::Receiver<Read>,
    pub writes: mpsc::Sender<Write>,
    pub capability: watch::Receiver<String>,
}

// Native backends must be able to service tray events and paste requests
// while paused without fetching the contents of new clipboard offers.
struct Reads {
    sender: mpsc::Sender<Read>,
    session: Option<watch::Receiver<Option<Client>>>,
}
impl Reads {
    #[cfg(target_os = "linux")]
    async fn session_changed(&mut self) -> Result<()> {
        match &mut self.session {
            Some(s) => Ok(s.changed().await?),
            None => std::future::pending().await,
        }
    }

    #[cfg(target_os = "linux")]
    fn encrypted(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.borrow().as_ref().is_some_and(Client::encrypted))
    }

    fn changed(&self) {
        if let Some(session) = &self.session
            && let Some(c) = session.borrow().as_ref()
        {
            c.clipboard_changed();
        }
    }
    fn valid(&self, write: &Write) -> bool {
        if write.receipt == 0 && write.file.is_none() {
            return true;
        }
        self.session.as_ref().is_none_or(|session| {
            session
                .borrow()
                .as_ref()
                .is_some_and(|c| write.file.as_ref().is_none_or(|file| c.current_file(file)))
        })
    }
    fn enabled(&self) -> bool {
        self.session.as_ref().is_none_or(|session| {
            session
                .borrow()
                .as_ref()
                .is_some_and(|c| c.key_epoch() != Some(0) && c.status.borrow().approved)
        })
    }
}

type Writes = mpsc::Receiver<Write>;

pub struct MockClipboard;

impl MockClipboard {
    async fn run(reads: mpsc::Sender<Read>, mut writes: Writes) -> Result<()> {
        while let Some(write) = writes.recv().await {
            reads.send(Read::Echo(write)).await?;
        }
        Ok(())
    }
}

impl ClipboardPort {
    pub fn open(mock: bool) -> Self {
        Self::open_for_session(mock, None)
    }

    pub fn open_for_session(mock: bool, session: Option<watch::Receiver<Option<Client>>>) -> Self {
        let (tx, reads) = mpsc::channel(16);
        let (writes, rx) = mpsc::channel(8);
        let (state, capability) = watch::channel("starting".to_owned());
        tokio::spawn(async move {
            let result = if mock {
                state.send_replace("mock".into());
                MockClipboard::run(tx, rx).await
            } else {
                native(
                    Reads {
                        sender: tx,
                        session,
                    },
                    rx,
                    &state,
                )
                .await
            };
            if let Err(e) = result {
                state.send_replace(format!("limited ({e:#})"));
            }
        });
        Self {
            #[cfg(windows)]
            native_windows: !mock,
            reads,
            writes,
            capability,
        }
    }

    pub async fn attach(self, client: Client) -> Result<()> {
        self.attach_with_worker(client, &Worker::lazy()).await
    }

    pub async fn attach_with_worker(self, client: Client, worker: &Worker) -> Result<()> {
        let (_tx, rx) = watch::channel(Some(client));
        self.drive(rx, worker).await
    }

    /// One native listener for the daemon lifetime, including unpaired and
    /// paused intervals. Never replay captured data across a session change.
    pub async fn drive(
        mut self,
        mut sessions: watch::Receiver<Option<Client>>,
        worker: &Worker,
    ) -> Result<()> {
        let mut current = sessions.borrow_and_update().clone();
        let mut transfers = tokio::task::JoinSet::<Option<(Write, tempfile::TempDir)>>::new();
        // Retain only the active and immediately preceding paste targets.
        let mut cache = std::collections::VecDeque::new();
        loop {
            tokio::select! {
                biased;
                changed=sessions.changed()=>{
                    changed?;
                    transfers = tokio::task::JoinSet::new();
                    cache.clear();
                    current=sessions.borrow_and_update().clone();
                }
                Some(done)=transfers.join_next(), if !transfers.is_empty()=>{
                    if let Ok(Some((write, dir))) = done
                        && let Some(client) = &current && write.file.as_ref().is_some_and(|file| client.current_file(file))
                        && !sessions.has_changed()? && !client.writes.has_changed()? {
                        self.writes.send(write).await?;
                        cache.push_back(dir);
                        if cache.len() > 2 { cache.pop_front(); }
                    }
                }
                read=self.reads.recv()=>{
                    let Some(read)=read else {return Ok(())};
                    #[cfg(windows)]
                    if let Read::Menu(id)=read {crate::desktop::dispatch(id);continue;}
                    if matches!(read,Read::Show){
                        if let Some(client)=&current{crate::desktop::show(client);}else{crate::desktop::dispatch(crate::desktop::HISTORY);}
                        continue;
                    }
                    let Some(client)=&current else {continue};
                    if !matches!(read,Read::Echo(_)) {
                        client.clipboard_changed();
                        transfers = tokio::task::JoinSet::new();
                    }
                    if let Some(command)=prepare(read,worker,client.encrypted()).await
                        && !sessions.has_changed()? && let Err(error)=client.request(command).await{
                        eprintln!("capture: {error}");
                    }
                }
                result=async{match &mut current{
                    Some(client)=>client.writes.changed().await,
                    None=>std::future::pending().await,
                }}=>{
                    if result.is_err() { current=None; continue; }
                    transfers = tokio::task::JoinSet::new();
                    let Some(client)=&mut current else{continue};
                    let next=client.writes.borrow_and_update().clone();
                    if let Some(mut write)=next {
                        if write.file.is_some() {
                            let client = client.clone();
                            transfers.spawn(async move {
                                let cache = client.receive_file(write.file.as_mut()?).await.ok()?;
                                Some((write,cache))
                            });
                            continue;
                        }
                        if client.encrypted(){write.html=None;}
                        if let Some(html)=write.html.take(){write.html=sanitize(worker,html.as_bytes()).await;}
                        #[cfg(windows)]
                        if self.native_windows && let Err(e)=windows_write::prepare(&mut write,client.encrypted(),worker).await{
                            eprintln!("clipboard: {e:#}");continue;
                        }
                        if !client.writes.has_changed()? && !sessions.has_changed()? {self.writes.send(write).await?;}
                    }
                }
            }
        }
    }
}

async fn prepare(read: Read, worker: &Worker, encrypted: bool) -> Option<Command> {
    // Conversion workers accept plaintext paths only.
    let read = if encrypted {
        match read {
            Read::Rich(text, _) => Read::Text(text),
            #[cfg(target_os = "macos")]
            Read::Tiff(_) => return None,
            #[cfg(windows)]
            Read::Dib(_) => return None,
            read => read,
        }
    } else {
        read
    };
    read.command(worker).await
}

pub async fn upload_current(capability: &str, worker: &Worker, client: &Client) -> Result<()> {
    use anyhow::Context;
    let read = if capability == "mock" {
        let write = client
            .writes
            .borrow()
            .clone()
            .context("empty mock clipboard")?;
        write.image.map_or(Read::Text(write.text), Read::Image)
    } else {
        #[cfg(target_os = "linux")]
        {
            tokio::time::timeout(std::time::Duration::from_secs(6), async {
                if capability == "x11" {
                    x11::current().await
                } else {
                    wayland::current(capability).await
                }
            })
            .await??
        }
        #[cfg(windows)]
        {
            tokio::task::spawn_blocking(windows::current).await??
        }
        #[cfg(target_os = "macos")]
        {
            anyhow::bail!("manual upload is managed by the macOS app")
        }
    };
    if let Read::Text(s) | Read::Rich(s, _) = &read {
        anyhow::ensure!(
            sc_core::ContentPolicy::default().allows(s, false),
            "sensitive or unsupported clipboard"
        );
    }
    let command = prepare(read, worker, client.encrypted())
        .await
        .context("unsupported clipboard")?;
    client.request(command).await?;
    Ok(())
}

async fn native(reads: Reads, writes: Writes, state: &watch::Sender<String>) -> Result<()> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("WAYLAND_SOCKET").is_some()
    {
        wayland::run(reads, writes, state).await
    } else {
        x11::run(reads, writes, state).await
    }
    #[cfg(windows)]
    {
        windows::run(reads, writes, state).await
    }
    #[cfg(target_os = "macos")]
    {
        macos::run(reads, writes, state).await
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn monitor(
    fd: std::os::fd::BorrowedFd<'_>,
) -> Result<tokio::io::unix::AsyncFd<std::os::fd::OwnedFd>> {
    let owned = fd.try_clone_to_owned()?;
    // SAFETY: AsyncFd exclusively owns this duplicate until deregistration.
    // The backend retains its own descriptor and never replaces the duplicate.
    Ok(unsafe { tokio::io::unix::AsyncFd::register(owned) }?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_model::BlobId;
    use std::time::Duration;
    use tokio::time::timeout;

    #[tokio::test]
    async fn invitations_skip_conversion_and_carry_a_sensitive_hint() {
        let text = "syncclip://pair?v=2&tok=private";
        let worker = Worker::lazy();
        for read in [
            Read::Text(text.into()),
            Read::Rich(text.into(), b"<i>private</i>".to_vec()),
        ] {
            assert!(read.command(&worker).await.is_none());
        }
        #[cfg(target_os = "linux")]
        {
            let data = Data::from(Write {
                file: None,
                receipt: 0,
                activated: false,
                text: text.into(),
                image: None,
                html: None,
            });
            assert!(data.sensitive);
        }
    }

    #[tokio::test]
    async fn a_second_file_publishes_after_cancelling_an_unfinished_download() -> Result<()> {
        use anyhow::Context;
        use std::fs;
        use tokio::sync::oneshot;

        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let server = sc_server::run_server(root.join("server"), "127.0.0.1:0".parse()?).await?;
        let endpoint = server.address.to_string();
        let sender = Client::start(
            &root.join("sender"),
            sc_client::pair(&server.pairing_uri(&endpoint).await?, "sender").await?,
            Default::default(),
        )?;
        let creds = sc_client::pair(&server.pairing_uri(&endpoint).await?, "receiver").await?;
        let home = root.join("receiver");
        let staging = home.join("staging");
        let (input, reads) = mpsc::channel(1);
        let (writes, mut output) = mpsc::channel(2);
        let (ready, started) = oneshot::channel();
        let (release, gate) = oneshot::channel::<()>();
        let limit = Duration::from_secs(5);
        // Hold only the receiver's filesystem operations. Its WSS actor can
        // still accept a second Head while the first CAS read is blocked.
        let task = tokio::task::spawn_blocking(move || -> Result<()> {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .max_blocking_threads(1)
                .build()?
                .block_on(async {
                    let mut client = Client::start(&home, creds, Default::default())?;
                    client.configure_files(Some(Default::default()));
                    let _ = timeout(limit, client.status.wait_for(|s| s.online)).await??;
                    tokio::task::spawn_blocking(move || {
                        let _ = ready.send(());
                        let _ = gate.blocking_recv();
                    });
                    ClipboardPort {
                        #[cfg(windows)]
                        native_windows: false,
                        reads,
                        writes,
                        capability: watch::channel("test".into()).1,
                    }
                    .attach(client)
                    .await
                })
        });
        timeout(limit, started).await??;
        let mut previous = None;
        for name in ["first", "second"] {
            let path = root.join(name);
            fs::write(&path, name)?;
            sender.request(Command::PushFile(path)).await?;
            // Each transfer creates its private directory before awaiting I/O.
            let next = timeout(limit, async {
                loop {
                    for entry in staging.read_dir()? {
                        let path = entry?.path();
                        if Some(&path) != previous.as_ref() {
                            return Ok::<_, std::io::Error>(path);
                        }
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await??;
            previous = Some(next);
        }
        drop(release);
        let write = timeout(limit, output.recv())
            .await?
            .context("clipboard stopped")?;
        let file = write.file.context("file publication")?;
        assert_eq!(fs::read(&file.path)?, b"second");
        drop(input);
        timeout(limit, task).await???;
        assert!(output.try_recv().is_err());
        assert!(!file.path.exists());
        Ok(())
    }

    #[tokio::test]
    async fn native_png_and_jpeg_with_large_exif_take_no_worker_path() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let server = sc_server::run_server(root.join("server"), "127.0.0.1:0".parse()?).await?;
        let mut ports = Vec::new();
        for name in ["a", "b"] {
            let uri = server.pairing_uri(&server.address.to_string()).await?;
            let creds = sc_client::pair(&uri, name).await?;
            let mut client = Client::start(&root.join(name), creds, Default::default())?;
            let _ = timeout(Duration::from_secs(5), client.status.wait_for(|s| s.online)).await??;
            let (tx, reads) = mpsc::channel(1);
            let (writes, rx) = mpsc::channel(1);
            let port = ClipboardPort {
                #[cfg(windows)]
                native_windows: false,
                reads,
                writes,
                capability: watch::channel("test".into()).1,
            };
            tokio::spawn(port.attach(client));
            ports.push((tx, rx));
        }
        for (mime, bytes, size) in [
            (
                Mime::Png,
                include_bytes!("../../../../tests/4k.png").as_slice(),
                (3840, 2160),
            ),
            (
                Mime::Jpeg,
                include_bytes!("../../../../tests/exif-p3.jpg").as_slice(),
                (320, 180),
            ),
        ] {
            assert_eq!(image_size(mime, bytes), Some(size));
            ports[0]
                .0
                .send(Read::Image(Image {
                    mime,
                    bytes: bytes.into(),
                }))
                .await?;
            let write = timeout(Duration::from_secs(5), ports[1].1.recv())
                .await?
                .expect("image");
            let image = write.image.expect("image");
            assert_eq!(image.mime, mime);
            assert_eq!(image.bytes.as_ref(), bytes);
            for folder in ["a/client/cas", "b/client/cas", "server/cas"] {
                let cas = sc_storage::Cas::new(root.join(folder))?;
                assert_eq!(std::fs::read(cas.path(BlobId::digest(bytes)))?, bytes);
            }
        }
        assert_eq!(
            crate::worker::LAUNCHES.load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        Ok(())
    }
}
