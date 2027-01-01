use anyhow::{Context, Result, ensure};
use sc_model::{BlobId, ClipItem, IMAGE_LIMIT, Mime, Payload, Representation, image_size};
use sc_protocol::MAX_FILE_SIZE;
use sc_storage::Cas;
use std::{
    fs::{File, Metadata},
    io::{self, Read},
    path::{Path, PathBuf},
};

pub fn check_name(name: &str) -> Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let numbered = stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"));
    ensure!(
        !name.is_empty()
            && name.len() <= 255
            && !name.ends_with([' ', '.'])
            && !name.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
            && !name.chars().any(char::is_control)
            && !matches!(
                stem.as_str(),
                "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
            )
            && !numbered.is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n)),
        "invalid single file name"
    );
    Ok(())
}

pub fn blob_item(mime: Mime, id: BlobId, size: u64, title: Option<String>) -> ClipItem {
    ClipItem {
        representations: vec![Representation {
            mime,
            payload: Payload::BlobRef { id, size },
        }],
        title,
        tags: vec![],
    }
}

pub fn store_bytes(cas: &Cas, mime: Mime, bytes: &[u8]) -> Result<ClipItem> {
    if mime.compressed_media() {
        ensure!(
            bytes.len() <= IMAGE_LIMIT && image_size(mime, bytes).is_some(),
            "invalid image header or dimensions"
        );
    }
    Ok(blob_item(
        mime,
        cas.import(bytes)?,
        bytes.len() as u64,
        None,
    ))
}

pub(crate) fn unchanged(a: &Metadata, b: &Metadata) -> io::Result<bool> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (a.dev(), a.ino(), a.ctime(), a.ctime_nsec())
            != (b.dev(), b.ino(), b.ctime(), b.ctime_nsec())
        {
            return Ok(false);
        }
    }
    Ok(a.len() == b.len() && a.modified()? == b.modified()?)
}

pub fn snapshot(cas: &Cas, path: &Path) -> Result<ClipItem> {
    let (input, name, size) = open_snapshot(path)?;
    Ok(blob_item(Mime::File, cas.import(input)?, size, Some(name)))
}

pub fn open_snapshot(path: &Path) -> Result<(impl Read + use<>, String, u64)> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("expected UTF-8 file name")?;
    check_name(name)?;
    let meta = path.symlink_metadata()?;
    ensure!(meta.is_file(), "expected regular file");
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            crate::tree::preflight::windows_skip(meta.file_attributes()).is_none(),
            "cloud placeholder or reparse point"
        );
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt;
        ensure!(meta.st_flags() & 0x4000_0000 == 0, "cloud placeholder");
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1); // No concurrent writers or replacements during the scan.
    }
    let file = options.open(path)?;
    let before = file.metadata()?;
    ensure!(
        before.is_file() && before.len() <= MAX_FILE_SIZE,
        "invalid file or size"
    );
    let size = before.len();
    let input = Snapshot {
        source: file,
        before,
        remaining: size,
    };
    Ok((input, name.to_owned(), size))
}

// CAS publication happens only after this reader returns a verified EOF.
struct Snapshot {
    source: File,
    before: Metadata,
    remaining: u64,
}
impl Read for Snapshot {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = (&mut self.source).take(self.remaining).read(buf)?;
        if n == 0 && (self.remaining != 0 || !unchanged(&self.before, &self.source.metadata()?)?) {
            return Err(io::Error::other("file changed during scan"));
        }
        self.remaining -= n as u64;
        Ok(n)
    }
}

pub fn descriptor(item: &ClipItem) -> Result<(BlobId, u64)> {
    let name = item.title.as_deref().context("missing file name")?;
    check_name(name)?;
    let [
        Representation {
            mime: Mime::File,
            payload: Payload::BlobRef { id, size },
        },
    ] = item.representations.as_slice()
    else {
        anyhow::bail!("expected single file")
    };
    ensure!(*size <= MAX_FILE_SIZE, "file too large");
    Ok((*id, *size))
}

pub fn materialize(cas: &Cas, item: &ClipItem, dir: &Path) -> Result<PathBuf> {
    let (id, size) = descriptor(item)?;
    save_file(item, dir, |out| {
        let copied = io::copy(&mut cas.open(id)?, out)?;
        ensure!(copied == size, "wrong file size");
        Ok(())
    })
}
pub fn save_file(
    item: &ClipItem,
    dir: &Path,
    write: impl FnOnce(&mut File) -> Result<()>,
) -> Result<PathBuf> {
    descriptor(item)?;
    let name = item.title.as_deref().context("missing file name")?;
    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "expected destination directory"
    );
    let dest = dir.join(name);
    // Also reject dangling symlinks. persist_noclobber still closes the race.
    ensure!(
        dest.symlink_metadata().is_err(),
        "destination already exists"
    );
    let mut part = tempfile::NamedTempFile::new_in(dir)?;
    write(part.as_file_mut())?;
    part.as_file().sync_all()?;
    part.persist_noclobber(&dest)?;
    Ok(dest)
}

/// Import a detached provider stream, including pipes without a known length.
pub fn import_stream(cas: &Cas, file: File, mime: &str, name: &str) -> Result<ClipItem> {
    Ok(import_provider(
        cas,
        file,
        mime,
        name,
        None,
        crate::CaptureOrigin::Share,
        |_| true,
    )?
    .context("provider rejected")?
    .0)
}

/// Admission is decided at verified EOF, before CAS publication. A duplicate
/// drops the private part, including when encryption used a fresh random DEK.
pub fn import_provider(
    cas: &Cas,
    file: File,
    mime: &str,
    name: &str,
    vault: Option<(sc_model::SpaceId, u32)>,
    origin: crate::CaptureOrigin,
    mut admit: impl FnMut([u8; 32]) -> bool,
) -> Result<Option<(ClipItem, Option<crate::vault::StreamKey>)>> {
    check_name(name)?;
    let mut input = ProviderStream::new(file, mime, true, &mut admit);
    if matches!(
        origin,
        crate::CaptureOrigin::Clipboard | crate::CaptureOrigin::Screenshot
    ) {
        ensure!(input.mime.compressed_media(), "expected supported image");
    }
    if origin == crate::CaptureOrigin::Screenshot {
        input.limit = 20 * 1024 * 1024;
    }
    let result = match vault {
        Some((space, epoch)) => crate::vault::StreamKey::import(space, epoch, cas, &mut input)
            .map(|(key, id, _)| (id, Some(key))),
        None => cas
            .import(&mut input)
            .map(|id| (id, None))
            .map_err(Into::into),
    };
    if input.duplicate {
        return Ok(None);
    }
    let (id, key) = result?;
    Ok(Some((
        blob_item(input.mime, id, input.size, Some(name.into())),
        key,
    )))
}

struct ProviderStream<'a> {
    file: File,
    mime: Mime,
    size: u64,
    reject_empty: bool,
    limit: u64,
    header: zeroize::Zeroizing<Vec<u8>>,
    digest: blake3::Hasher,
    admit: &'a mut dyn FnMut([u8; 32]) -> bool,
    duplicate: bool,
}

impl<'a> ProviderStream<'a> {
    fn new(
        file: File,
        mime: &str,
        reject_empty: bool,
        admit: &'a mut dyn FnMut([u8; 32]) -> bool,
    ) -> Self {
        let kind = mime
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        // A share can carry an arbitrary attachment. Known images must
        // still pass the same validation, including the common JPG alias.
        let mime = match kind.as_str() {
            "image/jpg" => Mime::Jpeg,
            other => other
                .parse::<Mime>()
                .ok()
                .filter(|m| m.compressed_media())
                .unwrap_or(Mime::File),
        };
        Self {
            file,
            mime,
            size: 0,
            reject_empty,
            limit: if mime.compressed_media() {
                IMAGE_LIMIT as u64
            } else {
                MAX_FILE_SIZE
            },
            header: Default::default(),
            digest: blake3::Hasher::new(),
            admit,
            duplicate: false,
        }
    }
}

impl Read for ProviderStream<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = self.file.read(buf)?;
        self.size += n as u64;
        let media = self.mime.compressed_media();
        if self.size > self.limit {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        if n == 0 && self.reject_empty && self.size == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "empty provider",
            ));
        }
        if media {
            let cap = if self.mime == Mime::Jpeg {
                sc_model::JPEG_HEADER_LIMIT
            } else {
                32
            };
            let remaining = cap - self.header.len();
            self.header.extend_from_slice(&buf[..n.min(remaining)]);
            if (n == 0 || (remaining != 0 && self.header.len() == cap))
                && image_size(self.mime, &self.header).is_none()
            {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid image"));
            }
            self.digest.update(&buf[..n]);
            if n == 0 && !(self.admit)(self.digest.finalize().into()) {
                self.duplicate = true;
                return Err(io::ErrorKind::AlreadyExists.into());
            }
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    #[test]
    fn concurrent_change_before_eof_is_rejected() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("test");
        std::fs::write(&path, [1; 8192])?;
        let source = File::open(&path)?;
        let mut input = Snapshot {
            before: source.metadata()?,
            source,
            remaining: 8192,
        };
        input.read_exact(&mut [0; 1024])?;
        File::options()
            .append(true)
            .open(&path)?
            .write_all(b"new data")?;
        let cas = Cas::new(tmp.path())?;
        let error = cas.import(input).expect_err("torn read");
        assert!(error.to_string().contains("file changed"));
        Ok(())
    }

    #[test]
    fn occupied_name_fails_before_opening_the_source() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let cas = Cas::new(tmp.path())?;
        let dest = tmp.path().join("file");
        std::fs::write(&dest, b"keep")?;
        let item = blob_item(Mime::File, BlobId([0; 32]), 123, Some("file".into()));
        let error = materialize(&cas, &item, tmp.path()).expect_err("already present");
        assert_eq!(error.to_string(), "destination already exists");
        assert_eq!(std::fs::read(dest)?, b"keep");
        Ok(())
    }

    #[test]
    fn reject_paths_and_device_aliases() {
        for name in [
            "",
            "..",
            "../x",
            "x/y",
            "x\\y",
            "C:hey",
            "a:stream",
            "LPT1.jpg",
            "NUL",
            "trailing.",
            "foo\0",
        ] {
            assert!(check_name(name).is_err(), "{name}");
        }
        assert!(check_name("a 文件.dat").is_ok());
    }
}
