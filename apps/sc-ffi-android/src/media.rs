use super::*;
use sc_core::SyncCoordinator;
use sc_model::{IMAGE_LIMIT, ItemId, Representation};
use zeroize::Zeroizing;

pub(super) fn owner(engine: &Running, item: &str) -> Result<ItemId> {
    if item.is_empty() {
        return engine.client.status.borrow().head.context("no head");
    }
    let mut raw = [0; 32];
    hex::decode_to_slice(item, &mut raw)?;
    Ok(ItemId(raw))
}

fn representation(engine: &Running, owner: ItemId) -> Result<Representation> {
    engine
        .runtime
        .block_on(engine.client.describe(owner))?
        .representations
        .into_iter()
        .find(|r| r.mime != Mime::Html && r.mime != Mime::Tree)
        .context("no exportable representation")
}

fn read_content(
    engine: &Running,
    owner: ItemId,
    payload: Payload,
    out: &mut impl Write,
) -> Result<()> {
    match payload {
        Payload::Inline(bytes) => Ok(out.write_all(&Zeroizing::new(bytes))?),
        Payload::BlobRef { id, .. } => engine
            .runtime
            .block_on(engine.client.open_media(owner, id))?
            .copy_to(out),
    }
}

pub(super) fn image_bytes(item: &str) -> Result<Zeroizing<Vec<u8>>> {
    let engine = active()?;
    let id = owner(&engine, item)?;
    let rep = representation(&engine, id)?;
    let size = match &rep.payload {
        Payload::BlobRef { size, .. } => *size,
        Payload::Inline(bytes) => bytes.len() as u64,
    };
    ensure!(
        rep.mime.compressed_media() && size <= IMAGE_LIMIT as u64,
        "invalid image"
    );
    let mut data = Zeroizing::new(Vec::with_capacity(size as usize));
    read_content(&engine, id, rep.payload, &mut *data)?;
    ensure!(
        sc_model::image_size(rep.mime, &data).is_some(),
        "invalid image"
    );
    ensure!(!*engine.stopped.borrow(), "engine stopped");
    Ok(data)
}

// Pin a changing Head before handing an image to a FileProvider pipe.
// The receiving app gets a short-lived opaque URI, never a CAS path.
pub(super) fn image_share(item: &str) -> Result<String> {
    let engine = active()?;

    let id = owner(&engine, item)?;
    let rep = representation(&engine, id)?;
    ensure!(
        rep.mime.compressed_media() || matches!(rep.mime, Mime::File | Mime::Text),
        "expected media"
    );
    let digest =
        (!engine.client.encrypted() && rep.mime.compressed_media()).then(|| match &rep.payload {
            Payload::Inline(bytes) => hex::encode(BlobId::digest(bytes).0),
            Payload::BlobRef { id, .. } => hex::encode(id.0),
        });
    let size = match rep.payload {
        Payload::BlobRef { size, .. } => size,
        Payload::Inline(bytes) => bytes.len() as u64,
    };
    Ok(
        serde_json::json!({"item":hex::encode(id.0),"mime":rep.mime.as_str(),"size":size,"encrypted":engine.client.encrypted(),"blake3_hex":digest})
            .to_string(),
    )
}

// Standard spaces also allow a local blob ID. Encrypted exports always
// require the history item's authenticated metadata and the active vault.
pub(super) fn export_blob_to_path(item: String, path: String) -> Result<()> {
    let engine = active()?;
    let id = owner(&engine, &item)?;
    let dest = Path::new(&path);
    ensure!(!dest.try_exists()?, "destination already exists");
    let parent = dest.parent().context("expected destination")?;
    let mut out = tempfile::NamedTempFile::new_in(parent)?;
    if engine.client.encrypted() {
        let rep = representation(&engine, id)?;
        ensure!(!rep.mime.compressed_media(), "use an in-memory image pipe");
        read_content(&engine, id, rep.payload, &mut out)?;
    } else {
        let cas = sc_storage::Cas::new(SyncCoordinator::cas_dir(&engine.home))?;
        let local = BlobId(id.0);
        if !item.is_empty()
            && let Ok(file) = cas.open(local)
        {
            copy_blob(&cas, local, file.metadata()?.len(), &mut out)?;
        } else {
            match representation(&engine, id)?.payload {
                Payload::Inline(data) => out.write_all(&data)?,
                Payload::BlobRef { id, size } => {
                    ensure!(size <= sc_protocol::MAX_FILE_SIZE, "file too large");
                    if cas.path(id).is_file() {
                        copy_blob(&cas, id, size, &mut out)?;
                    } else {
                        engine.runtime.block_on(engine.client.transport.export(
                            out.reopen()?,
                            id,
                            size,
                        ))?;
                    }
                }
            }
        }
    }
    ensure!(!*engine.stopped.borrow(), "engine stopped");
    out.as_file().sync_all()?;
    out.persist_noclobber(dest)?;
    Ok(())
}

fn copy_blob(cas: &sc_storage::Cas, id: BlobId, size: u64, out: &mut impl Write) -> Result<()> {
    ensure!(
        std::io::copy(&mut cas.open(id)?, out)? == size,
        "wrong blob length"
    );
    Ok(())
}

struct LiveWriter<'a> {
    engine: &'a Running,
    file: File,
}
impl Write for LiveWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if *self.engine.stopped.borrow() {
            return Err(std::io::ErrorKind::BrokenPipe.into());
        }
        self.file
            .write(&buf[..buf.len().min(sc_protocol::STREAM_BUFFER)])
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

pub(super) fn export_blob_to_fd(file: File, item: &str) -> Result<()> {
    let engine = active()?;
    let id = owner(&engine, item)?;
    let rep = representation(&engine, id)?;
    ensure!(
        rep.mime.compressed_media() || matches!(rep.mime, Mime::File | Mime::Text),
        "expected media"
    );
    let mut out = LiveWriter {
        engine: &engine,
        file,
    };
    read_content(&engine, id, rep.payload, &mut out)?;
    out.flush()?;
    ensure!(!*engine.stopped.borrow(), "retired export");
    Ok(())
}
