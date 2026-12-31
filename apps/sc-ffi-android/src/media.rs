use super::*;
use sc_core::{SyncCoordinator, vault::wire_len};
use sc_model::{IMAGE_LIMIT, ItemId, Representation};
use std::io::Seek;
use zeroize::Zeroizing;

fn owner(engine: &Running, item: &str) -> Result<ItemId> {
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
    let (id, size) = match payload {
        Payload::Inline(bytes) => return Ok(out.write_all(&Zeroizing::new(bytes))?),
        Payload::BlobRef { id, size } => (id, size),
    };
    let transport = &engine.client.transport;
    if let Some(unlocked) = &engine.unlocked {
        // The shared client exposes describe(), but not its actor's stream
        // key. Open the sealed record under this lease, never a plaintext DB.
        let vault = unlocked.session(&engine.home)?.vault;
        let reader = SyncCoordinator::open_vault(&engine.home, vault, Default::default(), 0)?;
        let key = reader.stream_key(owner)?.context("missing stream key")?;
        let cached = reader.cas.open(id);
        drop(reader);
        let ciphertext = match cached {
            Ok(file) => file,
            Err(_) => {
                // Keep remote exports out of the client CAS. This unnamed
                // file contains only ciphertext and is closed on every error.
                let mut temp = tempfile::tempfile_in(&engine.home)?;
                engine
                    .runtime
                    .block_on(transport.export(temp.try_clone()?, id, wire_len(size)))?;
                temp.rewind()?;
                temp
            }
        };
        key.decrypt(ciphertext, out, size)?;
    } else {
        let cas = sc_storage::Cas::new(SyncCoordinator::cas_dir(&engine.home))?;
        engine
            .runtime
            .block_on(transport.get(cas.clone(), id, size))?;
        copy_blob(&cas, id, size, out)?;
    }
    Ok(())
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
    ensure!(engine.client.encrypted(), "standard export");
    let id = owner(&engine, item)?;
    let rep = representation(&engine, id)?;
    ensure!(rep.mime.compressed_media(), "not an image");
    let size = match rep.payload {
        Payload::BlobRef { size, .. } => size,
        Payload::Inline(bytes) => bytes.len() as u64,
    };
    Ok(
        serde_json::json!({"item":hex::encode(id.0),"mime":rep.mime.as_str(),"size":size})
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
