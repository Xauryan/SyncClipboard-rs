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
mod wayland;
#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;
#[cfg(target_os = "linux")]
mod x11;

#[cfg(any(windows, test))]
mod windows_write;

pub enum Read {
    Show,
    #[cfg(target_os = "macos")]
    Wake,
    #[cfg(target_os = "macos")]
    Tiff(Vec<u8>),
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
    mime: Mime,
    bytes: std::sync::Arc<[u8]>,
    html: Option<std::sync::Arc<[u8]>>,
}

#[cfg(target_os = "linux")]
impl From<Write> for Data {
    fn from(write: Write) -> Self {
        if let Some(image) = write.image {
            Self {
                mime: image.mime,
                bytes: image.bytes,
                html: None,
            }
        } else {
            Self {
                mime: Mime::Text,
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
        let (text, receipt) = match self {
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
            Self::Text(text) => (text, None),
            Self::Rich(text, html) => {
                if let Some(html) = sanitize(worker, &html).await {
                    return Some(Command::Rich { text, html });
                }
                (text, None)
            }
            Self::Image(image) => return Some(Command::Image(image)),
            Self::Echo(write) if write.image.is_some() => return None,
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

type Reads = mpsc::Sender<Read>;
type Writes = mpsc::Receiver<Write>;

pub struct MockClipboard;

impl MockClipboard {
    async fn run(reads: Reads, mut writes: Writes) -> Result<()> {
        while let Some(write) = writes.recv().await {
            reads.send(Read::Echo(write)).await?;
        }
        Ok(())
    }
}

impl ClipboardPort {
    pub fn open(mock: bool) -> Self {
        let (tx, reads) = mpsc::channel(16);
        let (writes, rx) = mpsc::channel(8);
        let (state, capability) = watch::channel("starting".to_owned());
        tokio::spawn(async move {
            let result = if mock {
                state.send_replace("mock".into());
                MockClipboard::run(tx, rx).await
            } else {
                native(tx, rx, &state).await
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

    pub async fn attach_with_worker(mut self, mut client: Client, worker: &Worker) -> Result<()> {
        loop {
            tokio::select! {
                biased;
                Some(read) = self.reads.recv() => {
                    if matches!(read,Read::Show){crate::desktop::show(&client);continue;}
                    // Legacy conversion workers exchange filesystem paths. Never hand
                    // vault content to them, even for temporary HTML cleanup.
                    let read=if client.encrypted(){
                        match read {
                            Read::Rich(text,_)=>Read::Text(text),
                            #[cfg(target_os="macos")]
                            Read::Tiff(_)=>continue,
                            #[cfg(windows)]
                            Read::Dib(_)=>continue,
                            read=>read,
                        }
                    }else{read};
                    if let Some(command) = read.command(worker).await
                        && let Err(error) = client.request(command).await {
                        eprintln!("capture: {error}");
                    }
                }
                changed = client.writes.changed() => {
                    changed?;
                    let write = client.writes.borrow_and_update().clone();
                    if let Some(mut write) = write && !self.writes.is_closed() {
                        if client.encrypted(){write.html=None;}
                        if let Some(html) = write.html.take() {
                            write.html = sanitize(worker, html.as_bytes()).await;
                            if client.writes.has_changed()? { continue; }
                        }
                        #[cfg(windows)]
                        if self.native_windows {
                            if let Err(error) = windows_write::prepare(&mut write, client.encrypted(), worker).await {
                                eprintln!("clipboard: {error:#}");
                                continue;
                            }
                            if client.writes.has_changed()? {continue;}
                        }
                        self.writes.send(write).await?;
                    }
                }
            }
        }
    }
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
