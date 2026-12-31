use super::*;
use std::io;

pub(super) async fn prepare(write: &mut Write, encrypted: bool, worker: &Worker) -> Result<()> {
    let Some(image) = &mut write.image else {
        return Ok(());
    };
    match image.mime {
        Mime::Png | Mime::Gif | Mime::Webp => (),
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

pub(super) fn is_copy(effect: &[u8]) -> bool {
    effect
        .first_chunk::<4>()
        .is_some_and(|bytes| u32::from_le_bytes(*bytes) & 2 == 0)
}

pub(super) fn rich(text: String, html: &[u8]) -> Read {
    match sc_core::cf_html::extract_cf_html_fragment(html) {
        Some(fragment) => Read::Rich(text, fragment.into_bytes()),
        None => Read::Text(text),
    }
}

pub(super) fn commit(
    write: &Write,
    text: u32,
    images: [u32; 3],
    publish: impl FnOnce(u32, &[u8], &[u8]) -> io::Result<()>,
    paste: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    if let Some(file) = &write.file {
        #[cfg(windows)]
        let path = {
            use std::os::windows::ffi::OsStrExt;
            file.path.as_os_str().encode_wide()
        };
        #[cfg(not(windows))]
        let path = file.path.to_str().expect("test path").encode_utf16();
        // DROPFILES: pFiles = sizeof(DROPFILES), POINT, fNC, fWide.
        let mut bytes = vec![0; 20];
        bytes[0] = 20;
        bytes[16] = 1;
        bytes.extend(path.chain([0, 0]).flat_map(u16::to_le_bytes));
        publish(15, &bytes, &[])?;
    } else if let Some(image) = &write.image {
        let format = match image.mime {
            Mime::Png => images[0],
            Mime::Gif => images[1],
            Mime::Webp => images[2],
            _ => 0,
        };
        if format == 0 {
            return Err(io::ErrorKind::Unsupported.into());
        }
        if image.bytes.len() > IMAGE_LIMIT || image_size(image.mime, &image.bytes).is_none() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        publish(format, &image.bytes, &[])?;
    } else {
        let bytes: Vec<_> = write
            .text
            .encode_utf16()
            .chain([0])
            .flat_map(u16::to_le_bytes)
            .collect();
        let html = write
            .html
            .as_deref()
            .map(sc_core::cf_html::encode_cf_html)
            .unwrap_or_default();
        publish(text, &bytes, &html)?;
    }
    if write.activated {
        paste()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn jpeg() -> Write {
        Write {
            file: None,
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
            &write,
            13,
            [42, 43, 44],
            |format, bytes, _| {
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
        let result = commit(
            &jpeg(),
            13,
            [42, 43, 44],
            |_, _, _| panic!("unsupported image"),
            paste,
        );
        assert!(!pasted.get(), "pasted stale clipboard contents");
        assert_eq!(
            result.expect_err("unconverted JPEG").kind(),
            io::ErrorKind::Unsupported
        );
        let mut text = jpeg();
        text.image = None;
        text.text = "test".into();
        let result = commit(
            &text,
            13,
            [42, 43, 44],
            |_, _, _| Err(io::ErrorKind::PermissionDenied.into()),
            paste,
        );
        assert!(result.is_err());
        assert!(!pasted.get());
    }
    #[test]
    fn html_utf8_fallback_and_native_media_are_lossless() -> Result<()> {
        assert!(!is_copy(&2_u32.to_le_bytes()));
        assert!(is_copy(&1_u32.to_le_bytes()));
        let mut write = jpeg();
        write.activated = false;
        write.image = None;
        write.text = "你好".into();
        write.html = Some("<b>你好</b>".into());
        commit(
            &write,
            13,
            [42, 43, 44],
            |format, plain, html| {
                assert_eq!(format, 13);
                assert_eq!(plain.len(), 6);
                assert!(
                    matches!(rich(write.text.clone(),html),Read::Rich(_,fragment) if fragment=="<b>你好</b>".as_bytes())
                );
                assert!(
                    matches!(rich(write.text.clone(),b"invalid"),Read::Text(s) if s==write.text)
                );
                Ok(())
            },
            || panic!("not activated"),
        )?;
        for (mime, bytes, format) in [
            (Mime::Gif, b"GIF89a\x01\0\x01\0".as_slice(), 43),
            (
                Mime::Webp,
                b"RIFF\x16\0\0\0WEBPVP8X\x0a\0\0\0\0\0\0\0\0\0\0\0\0\0".as_slice(),
                44,
            ),
        ] {
            write.image = Some(Image {
                mime,
                bytes: bytes.into(),
            });
            commit(
                &write,
                13,
                [42, 43, 44],
                |f, b, _| {
                    assert_eq!(f, format);
                    assert_eq!(b, bytes);
                    Ok(())
                },
                || panic!("not activated"),
            )?;
        }
        Ok(())
    }
}
