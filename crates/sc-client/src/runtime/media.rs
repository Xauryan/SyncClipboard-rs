use super::*;
use std::{collections::VecDeque, sync::Mutex};
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug)]
pub struct MediaPolicy {
    pub max_auto_download_bytes: u64,
}
impl Default for MediaPolicy {
    fn default() -> Self {
        Self {
            max_auto_download_bytes: 5 * 1024 * 1024,
        }
    }
}

/// Only encoded image digests live here. A reservation belongs to a single
/// import, so an old failure cannot erase a newer copy or a MediaStore ignore.
#[derive(Default)]
pub(super) struct RecentImageDeduper {
    entries: VecDeque<(Zeroizing<[u8; 32]>, Instant, u64)>,
    serial: u64,
}

pub(super) struct Reservation {
    state: Arc<Mutex<RecentImageDeduper>>,
    token: u64,
}

impl RecentImageDeduper {
    pub(super) fn reserve(
        state: &Arc<Mutex<Self>>,
        hash: [u8; 32],
        ignore: bool,
    ) -> Option<Reservation> {
        let mut s = state.lock().expect("recent images");
        let now = Instant::now();
        s.entries.retain(|(h, time, _)| {
            now.duration_since(*time) < Duration::from_secs(30) && !(ignore && **h == hash)
        });
        if s.entries.iter().any(|(h, _, _)| **h == hash) {
            return None;
        }
        if s.entries.len() == 16 {
            s.entries.pop_front();
        }
        s.serial += 1;
        let token = s.serial;
        s.entries.push_back((Zeroizing::new(hash), now, token));
        Some(Reservation {
            state: state.clone(),
            token,
        })
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }
}

impl Reservation {
    pub(super) fn commit(mut self) {
        self.token = 0;
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        if self.token != 0 {
            self.state
                .lock()
                .expect("recent images")
                .entries
                .retain(|(_, _, t)| *t != self.token);
        }
    }
}

#[derive(Clone)]
pub struct RemoteWrite {
    pub item_id: ItemId,
    pub mime: Mime,
    pub size: u64,
    pub name: Option<String>,
    pub text: Option<String>,
    pub generation: u64,
}

/// The actor opens the selected CAS inode and retrieves its authenticated
/// stream key. Blocking pipe writes never hold the actor or a database lock.
pub struct MediaSource {
    file: std::fs::File,
    key: Option<StreamKey>,
    size: u64,
    _lease: sc_storage::BlobLease,
}

impl MediaSource {
    pub(super) fn open(core: &SyncCoordinator, owner: ItemId, blob: BlobId) -> Result<Self> {
        let item = core.item(owner)?;
        let Payload::BlobRef { id, size } = primary(&item)?.payload else {
            anyhow::bail!("missing blob")
        };
        ensure!(id == blob, "changed media selection");
        let lease = core.cas.read_lease(id);
        let file = core.cas.open(id)?;
        let key = core.stream_key(owner)?;
        ensure!(
            file.metadata()?.len() == if key.is_some() { wire_len(size) } else { size },
            "wrong blob length"
        );
        Ok(Self {
            file,
            key,
            size,
            _lease: lease,
        })
    }

    pub fn copy_to(mut self, mut out: impl std::io::Write) -> Result<()> {
        use std::io::Read;
        if let Some(key) = self.key {
            return key.decrypt(self.file, out, self.size);
        }
        let mut buffer = vec![0; sc_protocol::STREAM_BUFFER];
        let mut remaining = self.size;
        while remaining != 0 {
            let n = remaining.min(buffer.len() as u64) as usize;
            self.file.read_exact(&mut buffer[..n])?;
            out.write_all(&buffer[..n])?;
            remaining -= n as u64;
        }
        Ok(())
    }
}

pub struct MediaFetch {
    pub progress: Arc<AtomicU64>,
    pub total: u64,
    download: Option<(crate::Download, BlobId, sc_storage::BlobLease)>,
    client: Client,
    item: ItemId,
}

impl MediaFetch {
    pub async fn wait(self) -> Result<()> {
        if let Some((download, id, _lease)) = self.download {
            let mut status = self.client.status.clone();
            tokio::select! {
                _ = status.wait_for(|_|false) => anyhow::bail!("engine stopped"),
                result = download.wait() => result?,
            }
            self.client
                .request(Command::Downloaded(self.item, id))
                .await?;
        }
        Ok(())
    }
}

impl Client {
    pub fn ignore_saved_image(&self, hash: [u8; 32]) {
        if let Some(entry) = RecentImageDeduper::reserve(&self.recent, hash, true) {
            entry.commit();
        }
    }

    pub fn clear_recent_images(&self) {
        self.recent.lock().expect("recent images").clear();
    }

    pub fn clipboard_generation(&self) -> u64 {
        self.clipboard.generation.load(Ordering::Acquire)
    }

    pub fn cached(&self, rep: &Representation) -> bool {
        match rep.payload {
            Payload::Inline(_) => true,
            Payload::BlobRef { id, size } => self.cas.path(id).metadata().is_ok_and(|m| {
                m.is_file()
                    && m.len()
                        == if self.encrypted() {
                            wire_len(size)
                        } else {
                            size
                        }
            }),
        }
    }

    /// Compatibility export for the plain-space API that also accepts a
    /// local blob ID. Use the engine CAS and pin it before opening.
    pub fn cached_plain_media(
        &self,
        id: BlobId,
        expected: Option<u64>,
    ) -> Result<Option<MediaSource>> {
        ensure!(!self.encrypted(), "plaintext source unavailable");
        let lease = self.cas.read_lease(id);
        let file = match self.cas.open(id) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let size = file.metadata()?.len();
        ensure!(expected.is_none_or(|n| n == size), "wrong blob length");
        Ok(Some(MediaSource {
            file,
            key: None,
            size,
            _lease: lease,
        }))
    }

    pub async fn open_media(&self, owner: ItemId, blob: BlobId) -> Result<MediaSource> {
        // Keep the cache entry pinned across the two actor requests.
        let _lease = self.cas.read_lease(blob);
        if !self.cas.path(blob).is_file() {
            self.start_media_fetch(owner).await?.wait().await?;
        }
        let (tx, rx) = oneshot::channel();
        self.request(Command::OpenMedia(owner, blob, tx)).await?;
        rx.await?
    }

    pub async fn start_media_fetch(&self, item: ItemId) -> Result<MediaFetch> {
        let clip = self.describe(item).await?;
        let rep = primary(&clip)?;
        ensure!(rep.mime != Mime::Tree, "directory fetch unavailable");
        let (download, progress, total) = match &rep.payload {
            Payload::Inline(bytes) => (
                None,
                Arc::new(AtomicU64::new(bytes.len() as u64)),
                bytes.len() as u64,
            ),
            Payload::BlobRef { id, size } => {
                let total = if self.encrypted() {
                    wire_len(*size)
                } else {
                    *size
                };
                let lease = self.cas.read_lease(*id);
                self.request(Command::BeginDownload(*id)).await?;
                let download = self.transport.download(self.cas.clone(), *id, total)?;
                let progress = download.progress();
                (Some((download, *id, lease)), progress, total)
            }
        };
        Ok(MediaFetch {
            progress,
            total,
            download,
            client: self.clone(),
            item,
        })
    }

    pub async fn read_item_text(&self, id: ItemId) -> Result<String> {
        let item = self.describe(id).await?;
        if let Some((_, size)) = sc_core::text_blob(&item) {
            ensure!(
                size <= self.policy.max_bytes.min(BLOB_LIMIT) as u64,
                "text too large"
            );
            if !self.cached(primary(&item)?) {
                self.start_media_fetch(id).await?.wait().await?;
            }
        }
        self.request(Command::ReadText(id)).await
    }

    pub async fn set_cas_max_bytes(&self, bytes: u64) -> Result<()> {
        self.request(Command::CacheLimit(bytes)).await?;
        Ok(())
    }

    pub async fn cache_stats(&self) -> Result<sc_core::CacheStats> {
        let (send, receive) = oneshot::channel();
        self.request(Command::Cache(None, send)).await?;
        receive.await?
    }

    pub async fn trim_cache(&self, target_bytes: u64) -> Result<sc_core::CacheStats> {
        let (send, receive) = oneshot::channel();
        self.request(Command::Cache(Some(target_bytes), send))
            .await?;
        receive.await?
    }

    pub async fn set_media_policy(&self, policy: MediaPolicy) -> Result<()> {
        self.request(Command::MediaPolicy(policy)).await?;
        Ok(())
    }
}

pub(super) fn length(rep: &Representation) -> u64 {
    match &rep.payload {
        Payload::Inline(bytes) => bytes.len() as u64,
        Payload::BlobRef { size, .. } => *size,
    }
}

pub(super) fn validate_image(
    cas: &sc_storage::Cas,
    id: BlobId,
    size: u64,
    mime: Mime,
    key: Option<StreamKey>,
) -> Result<()> {
    use std::io::{Read, Write};
    struct Header(Zeroizing<Vec<u8>>, usize);
    impl Write for Header {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let n = bytes.len().min(self.1 - self.0.len());
            self.0.extend_from_slice(&bytes[..n]);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let limit = if mime == Mime::Jpeg {
        sc_model::JPEG_HEADER_LIMIT
    } else {
        32
    };
    let mut header = Header(Default::default(), limit);
    if let Some(key) = key {
        key.decrypt(cas.open(id)?, &mut header, size)?;
    } else {
        std::io::copy(&mut cas.open(id)?.take(limit as u64), &mut header)?;
    }
    ensure!(image_size(mime, &header.0).is_some(), "invalid image");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn reservations_expire_release_and_never_displace_a_newer_ignore() {
        let cache = Arc::new(Mutex::new(RecentImageDeduper::default()));
        let reserve = |n| RecentImageDeduper::reserve(&cache, [n; 32], false);
        let failed = reserve(0).expect("first");
        assert!(reserve(0).is_none());
        drop(failed);
        let old = reserve(0).expect("retry");
        RecentImageDeduper::reserve(&cache, [0; 32], true)
            .expect("ignore")
            .commit();
        drop(old);
        tokio::time::advance(Duration::from_secs(29)).await;
        assert!(reserve(0).is_none());
        tokio::time::advance(Duration::from_secs(1)).await;
        for i in 0..=16 {
            reserve(i).expect("free").commit();
        }
        assert_eq!(cache.lock().expect("cache").entries.len(), 16);
        assert!(reserve(0).is_some());
    }
}
