use super::*;
use std::io;

pub(super) async fn prepare(write: &mut Write, encrypted: bool, worker: &Worker) -> Result<()> {
    let Some(image) = &mut write.image else {
        return Ok(());
    };
    match image.mime {
        Mime::Png => (),
        Mime::Jpeg if !encrypted => {
            let bytes = worker
                .convert(
                    Task::TranscodeImage(sc_ipc::ImageSource::Jpeg),
                    &image.bytes,
                )
                .await?;
            anyhow::ensure!(
                bytes.len() <= IMAGE_LIMIT && image_size(Mime::Png, &bytes).is_some(),
                "invalid PNG output"
            );
            *image = Image {
                mime: Mime::Png,
                bytes: bytes.into(),
            };
        }
        _ => anyhow::bail!(
            "cannot publish {} to the Windows clipboard",
            image.mime.as_str()
        ),
    }
    Ok(())
}

pub(super) fn commit(
    write: Write,
    text: u32,
    png: u32,
    publish: impl FnOnce(u32, &[u8]) -> io::Result<()>,
    paste: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    let activated = write.activated;
    store(write, text, png, publish)?;
    if activated {
        paste()?;
    }
    Ok(())
}

fn store(
    write: Write,
    text: u32,
    png: u32,
    publish: impl FnOnce(u32, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(image) = write.image {
        if image.mime != Mime::Png || png == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Windows requires a registered PNG format",
            ));
        }
        if image_size(Mime::Png, &image.bytes).is_none() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid PNG"));
        }
        return publish(png, &image.bytes);
    }
    let bytes: Vec<u8> = write
        .text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    publish(text, &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn jpeg() -> Write {
        Write {
            receipt: 1,
            activated: true,
            text: String::new(),
            html: None,
            image: Some(Image {
                mime: Mime::Jpeg,
                bytes: include_bytes!("../../../../tests/exif-p3.jpg")
                    .as_slice()
                    .into(),
            }),
        }
    }

    #[tokio::test]
    async fn plaintext_jpeg_uses_real_worker_then_pastes_png() -> Result<()> {
        let worker = Worker::test_binary()?;
        let mut write = jpeg();
        assert!(prepare(&mut write, true, &worker).await.is_err());
        assert_eq!(write.image.as_ref().expect("original").mime, Mime::Jpeg);
        prepare(&mut write, false, &worker).await?;
        let published = Cell::new(false);
        let pasted = Cell::new(false);
        commit(
            write,
            13,
            42,
            |format, bytes| {
                assert_eq!(format, 42);
                assert_eq!(image_size(Mime::Png, bytes), Some((320, 180)));
                published.set(true);
                Ok(())
            },
            || {
                assert!(published.get());
                pasted.set(true);
                Ok(())
            },
        )?;
        assert!(pasted.get());
        worker.shutdown().await?;
        Ok(())
    }

    #[test]
    fn unsuccessful_publication_never_pastes() {
        let pasted = Cell::new(false);
        let paste = || {
            pasted.set(true);
            Ok(())
        };
        let result = commit(jpeg(), 13, 42, |_, _| panic!("unsupported image"), paste);
        assert!(!pasted.get(), "pasted stale clipboard contents");
        assert_eq!(
            result.expect_err("unconverted JPEG").kind(),
            io::ErrorKind::Unsupported
        );
        let mut text = jpeg();
        text.image = None;
        text.text = "test".into();
        let result = commit(
            text,
            13,
            42,
            |_, _| Err(io::ErrorKind::PermissionDenied.into()),
            paste,
        );
        assert!(result.is_err());
        assert!(!pasted.get());
    }
}
