use sc_model::*;

#[test]
fn content_identity_ignores_metadata_transport_and_order() {
    let blob = BlobId::digest(b"hi");
    assert_eq!(blob.0, *blake3::hash(b"hi").as_bytes());
    let mut item = ClipItem {
        representations: vec![
            Representation {
                mime: Mime::Text,
                payload: Payload::Inline(b"hi".to_vec()),
            },
            Representation {
                mime: Mime::Html,
                payload: Payload::Inline(b"<b>hi</b>".to_vec()),
            },
        ],
        title: None,
        tags: vec![],
    };
    let first = item.item_id();
    assert_ne!(first.0, blob.0);
    item.representations[0].payload = Payload::BlobRef { id: blob, size: 2 };
    item.title = Some("new title".into());
    item.tags.push("work".into());
    item.representations.reverse();
    assert_eq!(item.item_id(), first);
    item.representations[0].mime = Mime::File;
    assert_ne!(item.item_id(), first);
    assert_eq!(OpId::from_entropy([1; 16]), OpId([1; 16]));
}

#[test]
fn paths_sequences_chunks_and_mime() -> Result<(), Invalid> {
    let blob = BlobId::digest(&[]);
    let entry = |path| TreeEntry::new(path, TreeContent::Subtree(SubtreeRef(blob)));
    for bad in ["", ".", "..", "a/b", "a\\b", "a\0b", &"é".repeat(128)] {
        assert_eq!(entry(vec![bad.into()]), Err(Invalid::Path));
    }
    assert!(entry(vec![]).is_err());
    assert!(entry(vec!["a".into(); 65]).is_err());
    entry(vec!["a".repeat(255); 64])?;
    assert_eq!(EventSeq::try_from(i64::MAX as u64)?.get(), i64::MAX);
    assert!(EventSeq::try_from(1_u64 << 63).is_err());
    assert_eq!(EventSeq::try_from(-1_i64), Err(Invalid::EventSeq));
    assert_eq!(EventSeq::try_from(0_i64)?, EventSeq::ZERO);
    assert_eq!(EventSeq::try_from(i64::MAX)?.get(), i64::MAX);
    assert_eq!("text/plain;charset=utf-8".parse::<Mime>()?, Mime::Text);
    assert!("text/plain".parse::<Mime>().is_err());
    assert!("image/svg+xml".parse::<Mime>().is_err());
    let file = |size| TreeEntry::new(vec!["file".into()], TreeContent::File { blob, size });
    file(SINGLE_BLOB_LIMIT)?;
    assert_eq!(file(SINGLE_BLOB_LIMIT + 1), Err(Invalid::FileLayout));
    assert_eq!(
        ChunkManifest::new(SINGLE_BLOB_LIMIT, vec![blob; 2]),
        Err(Invalid::FileLayout)
    );
    ChunkManifest::new(SINGLE_BLOB_LIMIT + 1, vec![blob; 3])?;
    assert_eq!(
        ChunkManifest::new(3 * CHUNK_SIZE, vec![blob; 2]),
        Err(Invalid::ChunkCount)
    );
    assert!(ChunkManifest::new(u64::MAX, vec![]).is_err());
    Ok(())
}

#[test]
fn image_sniffing_is_bounded_and_mime_specific() {
    assert_eq!(
        image_size(Mime::Gif, b"GIF89a\x40\x01\xb4\0"),
        Some((320, 180))
    );
    assert_eq!(image_size(Mime::Gif, b"GIF89a\0\0\0\0"), None);
    let jpeg = [
        255, 216, 255, 224, 0, 4, 1, 2, 255, 192, 0, 11, 8, 0, 180, 1, 64, 1, 1, 17, 0,
    ];
    assert_eq!(image_size(Mime::Jpeg, &jpeg), Some((320, 180)));
    assert_eq!(image_size(Mime::Png, &jpeg), None);
    let mut delayed = vec![255, 216, 255, 224, 16, 0];
    delayed.resize(4100, 0);
    delayed.extend_from_slice(&jpeg[8..]);
    assert_eq!(image_size(Mime::Jpeg, &delayed), Some((320, 180)));

    let mut many = vec![255, 216];
    many.extend([255, 224, 0, 2].repeat(127));
    many.extend_from_slice(&jpeg[8..]);
    assert_eq!(image_size(Mime::Jpeg, &many), Some((320, 180)));
    many.splice(2..2, [255, 224, 0, 2]);
    assert_eq!(image_size(Mime::Jpeg, &many), None);
    let mut oversized = vec![255, 216];
    for _ in 0..8 {
        oversized.extend([255, 225, 255, 254]);
        oversized.resize(oversized.len() + 65532, 0);
    }
    oversized.extend_from_slice(&jpeg[8..]);
    assert_eq!(image_size(Mime::Jpeg, &oversized), None);
    assert_eq!(image_size(Mime::Jpeg, &jpeg[..15]), None);
    let mut webp = [0; 30];
    webp[..4].copy_from_slice(b"RIFF");
    webp[8..16].copy_from_slice(b"WEBPVP8X");
    webp[24..].copy_from_slice(&[63, 1, 0, 179, 0, 0]);
    assert_eq!(image_size(Mime::Webp, &webp), Some((320, 180)));
    for end in 0..webp.len() {
        assert!(image_size(Mime::Webp, &webp[..end]).is_none());
    }
}
