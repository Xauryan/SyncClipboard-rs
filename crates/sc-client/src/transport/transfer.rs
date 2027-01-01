use super::*;
use futures_util::{StreamExt, stream};
use sc_model::{CHUNK_SIZE, ChunkManifest, SINGLE_BLOB_LIMIT};
use sc_protocol::{CHUNK_MANIFEST_LIMIT, MAX_FILE_SIZE, UploadPlan, UploadRequest};
use std::io::Read;
use std::sync::{
    Weak,
    atomic::{AtomicU64, Ordering},
};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::time::{Instant, timeout_at};

// Consumers share one Flight. A path outlives a cancelled Flight until
// all of its I/O (including blocking open/commit) has released the writer.
// Concurrent retries can therefore share a fresh Flight immediately.
static DOWNLOADS: Mutex<BTreeMap<PathBuf, Weak<DownloadPath>>> = Mutex::new(BTreeMap::new());

struct DownloadPath {
    path: PathBuf,
    current: Mutex<Weak<Flight>>,
    writer: Arc<tokio::sync::Mutex<()>>,
}

impl DownloadPath {
    fn get(path: PathBuf) -> Arc<Self> {
        let mut registry = DOWNLOADS.lock().expect("downloads");
        if let Some(slot) = registry.get(&path).and_then(Weak::upgrade) {
            return slot;
        }
        let slot = Arc::new(Self {
            path,
            current: Mutex::default(),
            writer: Default::default(),
        });
        registry.insert(slot.path.clone(), Arc::downgrade(&slot));
        slot
    }
}

impl Drop for DownloadPath {
    fn drop(&mut self) {
        let mut registry = DOWNLOADS.lock().expect("downloads");
        if registry
            .get(&self.path)
            .is_some_and(|w| std::ptr::eq(w.as_ptr(), self))
        {
            registry.remove(&self.path);
        }
    }
}

struct Flight {
    size: u64,
    bytes: Arc<AtomicU64>,
    result: watch::Receiver<Option<Result<(), Arc<anyhow::Error>>>>,
    task: tokio::task::AbortHandle,
}

impl Drop for Flight {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub struct Download(Arc<Flight>);

impl Download {
    pub fn progress(&self) -> Arc<AtomicU64> {
        self.0.bytes.clone()
    }

    pub async fn wait(self) -> Result<()> {
        let mut result = self.0.result.clone();
        let done = result
            .wait_for(Option::is_some)
            .await
            .context("download task stopped")?;
        done.as_ref()
            .context("missing download result")?
            .as_ref()
            .map(|_| ())
            .map_err(|e| anyhow::anyhow!("{e:#}"))
    }
}

// Cancellation drops the future at any await, including the first blocking
// open. Only the holder of the OS lock may discard its own part. Transient
// transport failures explicitly disarm this guard to allow a later If-Range.
struct CancelPart(Option<PathBuf>);
impl Drop for CancelPart {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

// Rust drops fields in declaration order. Unlink while the file is
// locked, close the handle, then let the next writer open this path.
struct Part {
    cancel: CancelPart,
    file: tokio::fs::File,
    writer: tokio::sync::OwnedMutexGuard<()>,
    slot: Arc<DownloadPath>,
}

fn scan(cas: &Cas, id: BlobId) -> Result<UploadRequest> {
    let mut file = cas.open(id)?;
    let size = file.metadata()?.len();
    ensure!(size <= MAX_FILE_SIZE, "file too large");
    let mut chunks = Vec::new();
    let mut buf = [0; STREAM_BUFFER];
    let mut remaining = size;
    while remaining > 0 {
        let mut chunk = blake3::Hasher::new();
        let mut len = remaining.min(CHUNK_SIZE) as usize;
        remaining -= len as u64;
        while len > 0 {
            let bytes = &mut buf[..len.min(STREAM_BUFFER)];
            file.read_exact(bytes)?;
            chunk.update(bytes);
            len -= bytes.len();
        }
        chunks.push(BlobId(chunk.finalize().into()));
    }
    Ok(UploadRequest {
        blob_id: id,
        manifest: ChunkManifest::new(size, chunks)?,
    })
}

async fn plan(res: Response<Incoming>) -> Result<UploadPlan> {
    ensure!(
        res.status() == StatusCode::OK,
        "upload plan: HTTP {}",
        res.status()
    );
    let bytes = timeout(
        Duration::from_secs(8),
        Limited::new(res.into_body(), CHUNK_MANIFEST_LIMIT).collect(),
    )
    .await?
    .map_err(io::Error::other)?
    .to_bytes();
    Ok(UploadPlan::decode(&bytes)?)
}

// Tokio may have returned from write_all before its blocking write finished.
// Always observe the final write result and reclaim the actual OS handle.
async fn finish_io(mut file: tokio::fs::File, result: Result<()>) -> Result<fs::File> {
    let flushed = file.flush().await;
    let file = file.into_std().await;
    flushed?;
    result?;
    Ok(file)
}

impl Transport {
    async fn start_upload(&self, cas: &Cas, id: BlobId) -> Result<UploadPlan> {
        let cas = cas.clone();
        let req = tokio::task::spawn_blocking(move || {
            scan(&cas, id)?.encode().map_err(anyhow::Error::from)
        })
        .await??;
        plan(self.request(Method::POST, "uploads", body(req)).await?).await
    }

    pub(super) async fn upload_plan(&self, cas: &Cas, id: BlobId) -> Result<UploadPlan> {
        let path = cas.path(id).with_extension("upload");
        if let Ok(bytes) = tokio::fs::read(&path).await
            && let Ok(saved) = <[u8; 16]>::try_from(bytes)
        {
            let res = self
                .request(
                    Method::GET,
                    &format!("uploads/{}", hex::encode(saved)),
                    body(vec![]),
                )
                .await?;
            if res.status() != StatusCode::NOT_FOUND {
                let reply = plan(res).await?;
                ensure!(reply.upload_id == saved, "wrong upload session");
                return Ok(reply);
            }
        }
        let reply = self.start_upload(cas, id).await?;
        tokio::fs::write(&path, reply.upload_id).await?;
        Ok(reply)
    }

    async fn put_part(
        &self,
        cas: &Cas,
        id: BlobId,
        path: &str,
        start: u64,
        len: u64,
    ) -> Result<()> {
        let mut file = tokio::fs::File::open(cas.path(id)).await?;
        if start != 0 {
            file.seek(io::SeekFrom::Start(start)).await?;
        }
        let stream = ReaderStream::with_capacity(file.take(len), STREAM_BUFFER).map_ok(Frame::data);
        let res = self
            .request(Method::PUT, path, StreamBody::new(stream).boxed_unsync())
            .await?;
        ensure!(res.status().is_success(), "PUT: HTTP {}", res.status());
        Ok(())
    }

    pub async fn put(&self, cas: &Cas, id: BlobId) -> Result<()> {
        let size = tokio::fs::metadata(cas.path(id)).await?.len();
        if size <= SINGLE_BLOB_LIMIT {
            if self.local_peer {
                let req = Request::put(format!(
                    "https://{}/v1/blobs/{}",
                    self.endpoint(),
                    hex::encode(id.0)
                ))
                .header(header::AUTHORIZATION, self.bearer())
                .header("X-Local-Peer-Hint", "1")
                .body(body(vec![]))?;
                let res = timeout(Duration::from_secs(30), self.https.request(req)).await??;
                if res.status() == StatusCode::NO_CONTENT {
                    return Ok(());
                }
                ensure!(
                    res.status() == StatusCode::PRECONDITION_FAILED,
                    "local peer: HTTP {}",
                    res.status()
                );
            }
            return self
                .put_part(cas, id, &format!("blobs/{}", hex::encode(id.0)), 0, size)
                .await;
        }
        let plan = self.upload_plan(cas, id).await?;
        let path = format!("uploads/{}", hex::encode(plan.upload_id));
        stream::iter(plan.missing_chunks)
            .map(Ok)
            .try_for_each_concurrent(2, |i| {
                let part = format!("{path}/chunks/{i}");
                async move {
                    ensure!(
                        (i as u64) < size.div_ceil(CHUNK_SIZE),
                        "invalid chunk index"
                    );
                    let start = i as u64 * CHUNK_SIZE;
                    self.put_part(cas, id, &part, start, (size - start).min(CHUNK_SIZE))
                        .await
                }
            })
            .await?;
        let res = self
            .request(Method::POST, &format!("{path}/complete"), body(vec![]))
            .await?;
        ensure!(
            res.status() == StatusCode::NO_CONTENT,
            "complete: HTTP {}",
            res.status()
        );
        let _ = tokio::fs::remove_file(cas.path(id).with_extension("upload")).await;
        Ok(())
    }

    /// Write an export to the caller's fresh temporary file. Never publish
    /// the file until the entire stream matches both its size and digest.
    pub async fn export(&self, file: fs::File, id: BlobId, size: u64) -> Result<()> {
        ensure!(size <= MAX_FILE_SIZE, "file too large");
        let path = format!("blobs/{}", hex::encode(id.0));
        let res = self.request(Method::GET, &path, body(vec![])).await?;
        ensure!(res.status() == StatusCode::OK, "GET: HTTP {}", res.status());
        let mut file = tokio::fs::File::from_std(file);
        let mut hash = blake3::Hasher::new();
        let result = receive(res, &mut file, 0, size, Some(&mut hash), None).await;
        drop(finish_io(file, result).await?);
        ensure!(hash.finalize().as_bytes() == &id.0, "invalid export digest");
        Ok(())
    }

    pub async fn get(&self, cas: Cas, id: BlobId, size: u64) -> Result<()> {
        self.download(cas, id, size)?.wait().await
    }

    pub fn download(&self, cas: Cas, id: BlobId, size: u64) -> Result<Download> {
        ensure!(size <= MAX_FILE_SIZE, "file too large");
        let slot = DownloadPath::get(cas.path(id));
        let mut current = slot.current.lock().expect("download consumers");
        if let Some(flight) = current.upgrade() {
            ensure!(flight.size == size, "conflicting blob sizes");
            return Ok(Download(flight));
        }
        let (send, result) = watch::channel(None);
        let bytes = Arc::new(AtomicU64::new(0));
        let progress = bytes.clone();
        let transport = self.clone();
        let owner = slot.clone();
        let task = tokio::spawn(async move {
            let outcome = transport
                .get_once(owner, cas, id, size, &progress)
                .await
                .map_err(Arc::new);
            if outcome.is_ok() {
                progress.store(size, Ordering::Release);
            }
            send.send_replace(Some(outcome));
        })
        .abort_handle();
        let flight = Arc::new(Flight {
            size,
            bytes,
            result,
            task,
        });
        *current = Arc::downgrade(&flight);
        Ok(Download(flight))
    }

    async fn get_once(
        &self,
        slot: Arc<DownloadPath>,
        cas: Cas,
        id: BlobId,
        size: u64,
        progress: &AtomicU64,
    ) -> Result<()> {
        let writer = slot.writer.clone().lock_owned().await;
        let store = cas.clone();
        let part = tokio::task::spawn_blocking(move || {
            // Re-check after any preceding writer has finished publishing.
            match slot.path.metadata() {
                Ok(m) if m.is_file() && m.len() == size => Ok(None),
                Ok(_) => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "wrong local blob size",
                )),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    let file = store.download_part(id)?;
                    Ok(Some(Part {
                        cancel: CancelPart(Some(slot.path.with_extension("part"))),
                        file: tokio::fs::File::from_std(file),
                        writer,
                        slot,
                    }))
                }
                Err(e) => Err(e),
            }
        })
        .await??;
        let Some(mut part) = part else { return Ok(()) };
        let mut discard = false;
        let result = self
            .download_into(&mut part.file, id, size, &mut discard, progress)
            .await;
        let flushed = part.file.flush().await;
        if let Err(error) = flushed.map_err(anyhow::Error::from).and(result) {
            if !discard {
                part.cancel.0 = None;
            }
            return Err(error);
        }
        let file = part.file.into_std().await;
        part.cancel.0 = None;
        tokio::task::spawn_blocking(move || {
            let _access = (part.writer, part.slot);
            cas.finish_download(id, file, size)
        })
        .await??;
        Ok(())
    }

    async fn download_into(
        &self,
        file: &mut tokio::fs::File,
        id: BlobId,
        size: u64,
        discard: &mut bool,
        progress: &AtomicU64,
    ) -> Result<()> {
        let mut offset = file.metadata().await?.len();
        if offset > size {
            file.set_len(0).await?;
            offset = 0;
        }
        if offset < size || size == 0 {
            let hex = hex::encode(id.0);
            let etag = format!("\"{hex}\"");
            let mut req = Request::get(format!(
                "https://{}/v1/{}blobs/{hex}",
                self.endpoint(),
                if self.visibility() == ObjectVisibility::Ciphertext {
                    "cipher/"
                } else {
                    ""
                }
            ))
            .header(header::AUTHORIZATION, self.bearer());
            if offset > 0 {
                req = req
                    .header(header::RANGE, format!("bytes={offset}-"))
                    .header(header::IF_RANGE, &etag);
            }
            #[cfg(test)]
            self.get_count.fetch_add(1, Ordering::Relaxed);
            let res = timeout(
                Duration::from_secs(30),
                self.https.request(req.body(body(vec![]))?),
            )
            .await??;
            match res.status() {
                StatusCode::OK => {
                    file.set_len(0).await?;
                    offset = 0;
                }
                StatusCode::PARTIAL_CONTENT => {
                    let valid = offset > 0
                        && res.headers().get(header::ETAG).is_some_and(|v| v == &etag)
                        && res
                            .headers()
                            .get(header::CONTENT_RANGE)
                            .is_some_and(|v| v == &format!("bytes {offset}-{}/{size}", size - 1));
                    if !valid {
                        *discard = true;
                        anyhow::bail!("invalid resumed range");
                    }
                    file.seek(io::SeekFrom::Start(offset)).await?;
                }
                status => {
                    if matches!(
                        status,
                        StatusCode::FORBIDDEN
                            | StatusCode::NOT_FOUND
                            | StatusCode::GONE
                            | StatusCode::RANGE_NOT_SATISFIABLE
                    ) {
                        *discard = true;
                    }
                    anyhow::bail!("GET: HTTP {status}");
                }
            }
            progress.store(offset, Ordering::Release);
            if let Err(error) = receive(res, file, offset, size, None, Some(progress)).await {
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::FileTooLarge)
                {
                    *discard = true;
                }
                return Err(error);
            }
        }
        Ok(())
    }
}

// Exports hash in flight. A resumed CAS download verifies the whole file,
// including its existing prefix, in finish_download instead.
async fn receive(
    res: Response<Incoming>,
    file: &mut tokio::fs::File,
    mut offset: u64,
    size: u64,
    mut hash: Option<&mut blake3::Hasher>,
    progress: Option<&AtomicU64>,
) -> Result<()> {
    let mut chunks = res.into_body().into_data_stream();
    // Bound slow trickles without imposing a single deadline on a large file.
    let mut deadline = Instant::now() + Duration::from_secs(30);
    let mut checkpoint = offset;
    while let Some(next) = timeout_at(deadline, chunks.try_next()).await?? {
        if next.len() as u64 > size - offset {
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, "oversized body").into());
        }
        for buf in next.chunks(STREAM_BUFFER) {
            if let Some(hasher) = hash.as_deref_mut() {
                hasher.update(buf);
            }
            file.write_all(buf).await?;
            offset += buf.len() as u64;
            if let Some(progress) = progress {
                progress.store(offset, Ordering::Release);
            }
        }
        if offset - checkpoint >= SINGLE_BLOB_LIMIT {
            deadline = Instant::now() + Duration::from_secs(30);
            checkpoint = offset;
        }
    }
    ensure!(offset == size, "truncated body");
    Ok(())
}
