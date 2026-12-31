use sc_model::*;
use sc_protocol::{compression::*, *};

fn item(data: Vec<u8>) -> ClipItem {
    ClipItem {
        representations: vec![
            Representation {
                mime: Mime::Text,
                payload: Payload::Inline(data),
            },
            Representation {
                mime: Mime::Png,
                payload: Payload::BlobRef {
                    id: BlobId([4; 32]),
                    size: 123,
                },
            },
        ],
        title: Some("示例".into()),
        tags: vec!["test".into()],
    }
}

#[test]
fn round_trip_every_message() -> Result<()> {
    let event_seq = EventSeq::try_from(56_i64)?;
    let state = SpaceState {
        mode: SpaceMode::Encrypted,
        space_epoch: SpaceEpoch(2),
        event_seq,
        head_rev: HeadRev(13),
        key_epoch: KeyEpoch(5),
        membership_rev: MembershipRev(4),
    };
    let op_id = OpId([9; 16]);
    let clip = item(b"hello".to_vec());
    let item_id = clip.item_id();
    let messages = [
        WireMessage::Hello {
            space_id: SpaceId([1; 16]),
            device_id: DeviceId([2; 16]),
            state,
        },
        WireMessage::Welcome {
            state,
            server_ts_ms: -1,
            head_item_id: Some(item_id),
        },
        WireMessage::AppendClip {
            op_id,
            item: clip.clone(),
            client_ts_ms: 42,
            is_live: false,
        },
        WireMessage::AppendAck {
            op_id,
            event_seq,
            head_rev: state.head_rev,
            became_head: false,
            head_item_id: Some(ItemId([3; 32])),
        },
        WireMessage::SetHead {
            item_id,
            expected_head_rev: state.head_rev,
        },
        WireMessage::PatchRecord {
            starred: None,
            pinned: None,
            deleted: None,
            item_id,
            expected_record_rev: event_seq,
            title: None,
            tags: Some(vec!["a".into()]),
        },
        WireMessage::SyncSince {
            space_epoch: state.space_epoch,
            event_seq,
        },
        WireMessage::Changes {
            events: vec![
                Change {
                    encrypted: None,
                    meta: Default::default(),
                    event_seq,
                    item_id,
                    item: Some(clip),
                    op_id: Some(op_id),
                },
                Change {
                    encrypted: None,
                    meta: Default::default(),
                    event_seq: EventSeq::try_from(57_i64)?,
                    item_id,
                    item: None,
                    op_id: None,
                },
            ],
            head_rev: state.head_rev,
            head_item_id: None,
            has_more: true,
            mutation_ack: false,
        },
        WireMessage::SnapshotRequired {
            space_epoch: state.space_epoch,
            cut_seq: event_seq,
        },
        WireMessage::HaveBlobs {
            ids: ObjectIds::Plain(vec![BlobId([2; 32])]),
        },
        WireMessage::BlobPlan {
            missing: ObjectIds::Ciphertext(vec![CiphertextObjectId([3; 32])]),
        },
        WireMessage::RotateSpaceEpoch {
            expected_key_epoch: state.key_epoch,
            membership_rev: state.membership_rev,
            envelope_version: EnvelopeVersion(1),
        },
        WireMessage::Error {
            current: None,
            code: 409,
            message: "conflict".into(),
        },
    ];
    for message in messages {
        let bytes = message.encode()?;
        assert_eq!(bytes[0] >> 5, 5);
        assert_eq!(WireMessage::decode(&bytes)?, message);
        assert!(WireMessage::decode(&bytes[..bytes.len() - 1]).is_err());
    }
    Ok(())
}

#[test]
fn manifests() -> Result<()> {
    let blob = BlobId([9; 32]);
    let tree = TreeManifest {
        entries: vec![
            TreeEntry::new(
                vec!["dir".into(), "file".into()],
                TreeContent::File { blob, size: 5 },
            )?,
            TreeEntry::new(vec!["tree".into()], TreeContent::Subtree(SubtreeRef(blob)))?,
            TreeEntry::new(
                vec!["large".into()],
                TreeContent::Chunked { manifest: blob },
            )?,
        ],
    };
    let mut encoded = encode_tree(&tree)?;
    assert_eq!(decode_tree(&encoded)?, tree);
    let pos = encoded
        .windows(3)
        .position(|s| s == b"dir")
        .expect("directory in CBOR");
    encoded[pos] = b'/';
    assert!(decode_tree(&encoded).is_err());
    let chunks = ChunkManifest::new(CHUNK_SIZE * 3, vec![blob; 3])?;
    assert_eq!(decode_chunks(&encode_chunks(&chunks)?)?, chunks);
    let big = ChunkManifest::new(CHUNK_SIZE * 32768, vec![blob; 32768])?;
    assert!(matches!(encode_chunks(&big), Err(Error::Limit)));
    assert!(matches!(
        decode_chunks(&vec![0; CHUNK_MANIFEST_LIMIT + 1]),
        Err(Error::Limit)
    ));
    assert!(matches!(
        decode_tree(&vec![0; TREE_LIMIT + 1]),
        Err(Error::Limit)
    ));
    Ok(())
}

// A SyncSince with a new field before all the known fields, in non-canonical order.
fn extended(value: &[u8]) -> Vec<u8> {
    [&[0xa4, 0x18, 99][..], value, &[2, 3, 1, 4, 0, 6]].concat()
}

#[test]
fn unknown_fields_are_bounded_and_fully_checked() -> Result<()> {
    let expected = WireMessage::SyncSince {
        space_epoch: SpaceEpoch(4),
        event_seq: EventSeq::try_from(3_i64)?,
    };
    assert_eq!(
        WireMessage::decode(&extended(&[0xa1, 0, 0x82, 1, 2]))?,
        expected
    );
    let mut nested = vec![0x81; 15];
    nested.push(0);
    assert_eq!(WireMessage::decode(&extended(&nested))?, expected);
    nested.insert(0, 0x81);
    for value in [
        &nested[..],
        &[0x9f, 1, 0xff],
        &[0xbf, 0xff],
        &[0x5f, 0xff],
        &[0x7f, 0xff],
        &[0xff],
        &[0xa2, 0x01, 2, 0x18, 0x01, 3],
        &[0xa1, 0x61, b'x', 0],
        &[0x9b, 255, 255, 255, 255, 255, 255, 255, 255],
        &[0x5b, 255, 255, 255, 255, 255, 255, 255, 255],
    ] {
        assert!(WireMessage::decode(&extended(value)).is_err());
    }
    for bytes in [
        &[0xbf, 0, 6, 1, 4, 2, 3, 0xff][..],
        &[0xa4, 0, 6, 1, 4, 2, 3, 2, 5],
        &[0xa3, 0, 6, 1, 4, 2, 3, 0],
        &[0xa3, 0, 6, 1, 4, 2, 0x20],
        &[0xa3, 0, 6, 1, 4, 2, 0x1b, 128, 0, 0, 0, 0, 0, 0, 0],
    ] {
        assert!(WireMessage::decode(bytes).is_err());
    }
    Ok(())
}

fn raw_changes(
    count: u8,
    size: usize,
) -> std::result::Result<Vec<u8>, minicbor::encode::Error<std::convert::Infallible>> {
    let mut e = minicbor::Encoder::new(Vec::new());
    e.map(5)?.u8(0)?.u8(7)?.u8(1)?.array(count.into())?;
    for _ in 0..count {
        e.map(3)?.u8(0)?.u8(1)?.u8(1)?.bytes(&[0; 32])?.u8(2)?;
        e.map(3)?.u8(0)?.array(1)?;
        e.map(3)?.u8(0)?.str(Mime::Text.as_str())?;
        e.u8(1)?.u8(0)?.u8(2)?.bytes(&vec![b'a'; size])?;
        e.u8(1)?.null()?.u8(2)?.array(0)?;
    }
    e.u8(2)?.u8(0)?.u8(3)?.null()?.u8(4)?.bool(false)?;
    Ok(e.into_writer())
}

#[test]
fn inline_budget_covers_whole_batch_and_both_directions()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    WireMessage::decode(&raw_changes(4, INLINE_LIMIT)?)?;
    for (count, size) in [(1, INLINE_LIMIT + 1), (5, INLINE_LIMIT)] {
        assert!(matches!(
            WireMessage::decode(&raw_changes(count, size)?),
            Err(Error::Limit)
        ));
        let clip = item(vec![b'a'; size]);
        let event = Change {
            encrypted: None,
            meta: Default::default(),
            event_seq: EventSeq::ZERO,
            item_id: clip.item_id(),
            item: Some(clip),
            op_id: None,
        };
        let batch = WireMessage::Changes {
            events: vec![event; count as usize],
            head_rev: HeadRev(0),
            head_item_id: None,
            has_more: false,
            mutation_ack: false,
        };
        assert!(matches!(batch.encode(), Err(Error::Limit)));
    }
    Ok(())
}

#[test]
fn control_and_batch_have_separate_caps() -> Result<()> {
    let mut extra = vec![0x5a];
    extra.extend_from_slice(&(CONTROL_LIMIT as u32).to_be_bytes());
    extra.resize(extra.len() + CONTROL_LIMIT, 0);
    let mut batch = vec![0xa6, 0, 7, 1, 0x80, 2, 1, 3, 0xf6, 4, 0xf4, 9];
    batch.extend_from_slice(&extra);
    WireMessage::decode(&batch)?;
    assert!(matches!(
        WireMessage::decode(&extended(&extra)),
        Err(Error::Limit)
    ));
    assert!(matches!(
        WireMessage::decode(&vec![0; CHANGES_LIMIT + 1]),
        Err(Error::Limit)
    ));
    assert!(matches!(
        WireMessage::Error {
            current: None,
            code: 1,
            message: "a".repeat(CONTROL_LIMIT)
        }
        .encode(),
        Err(Error::Limit)
    ));
    Ok(())
}

#[test]
fn conditional_compression_and_bounded_inflation() -> Result<()> {
    let data: Vec<u8> = (0..4096u32).flat_map(u32::to_le_bytes).collect();
    let (encoding, compressed) = pack(&data, ObjectVisibility::Plain, false)?;
    assert_eq!(encoding, Encoding::Zstd);
    assert_eq!(unpack(&compressed, encoding, data.len())?, data);
    assert!(unpack(&compressed, encoding, data.len() - 1).is_err());
    assert!(
        unpack(
            &[&compressed[..], &compressed[..]].concat(),
            encoding,
            data.len() * 2
        )
        .is_err()
    );
    for (bytes, visibility, media) in [
        (&data[..8191], ObjectVisibility::Plain, false),
        (&data[..], ObjectVisibility::Ciphertext, false),
        (&data[..], ObjectVisibility::Plain, true),
    ] {
        assert_eq!(pack(bytes, visibility, media)?.0, Encoding::Raw);
    }
    let bomb = vec![0; 256 * 1024];
    let packed = zstd::bulk::compress(&bomb, 1)?;
    assert!(bomb.len() > packed.len() * 32);
    assert!(matches!(
        unpack(&packed, Encoding::Zstd, bomb.len()),
        Err(Error::Limit)
    ));
    assert_eq!(
        pack(&bomb, ObjectVisibility::Plain, false)?.0,
        Encoding::Raw
    );
    let noisy: Vec<_> = (0..4096u32)
        .flat_map(|i| i.wrapping_mul(0x9e3779b9).to_be_bytes())
        .collect();
    assert!(zstd::bulk::compress(&noisy, 1)?.len() > noisy.len() - 64);
    assert_eq!(
        pack(&noisy, ObjectVisibility::Plain, false)?.0,
        Encoding::Raw
    );
    use std::io::Write;
    let mut encoder = zstd::Encoder::new(Vec::new(), 1)?;
    encoder.include_contentsize(false)?;
    encoder.write_all(&data)?;
    let unknown = encoder.finish()?;
    assert_eq!(
        zstd::zstd_safe::get_frame_content_size(&unknown).ok(),
        Some(None)
    );
    assert!(unpack(&unknown, Encoding::Zstd, data.len()).is_err());
    let msg = WireMessage::AppendClip {
        op_id: OpId([0; 16]),
        item: item(data.repeat(2)),
        client_ts_ms: 0,
        is_live: true,
    };
    assert_eq!(WireMessage::decode(&msg.encode()?)?, msg);
    Ok(())
}

#[test]
fn repeated_content_echoes_and_end_of_catchup() -> Result<()> {
    let (a, b) = (item(b"A".to_vec()), item(b"B".to_vec()));
    let change = |seq: u8, clip: &ClipItem| Change {
        encrypted: None,
        meta: Default::default(),
        event_seq: EventSeq::try_from(i64::from(seq)).expect("small sequence"),
        item_id: clip.item_id(),
        item: Some(clip.clone()),
        op_id: Some(OpId([seq; 16])),
    };
    for msg in [
        WireMessage::AppendAck {
            op_id: OpId([3; 16]),
            event_seq: EventSeq::try_from(3_i64)?,
            head_rev: HeadRev(3),
            became_head: true,
            head_item_id: Some(a.item_id()),
        },
        WireMessage::Changes {
            events: vec![change(1, &a), change(2, &b), change(3, &a)],
            head_rev: HeadRev(3),
            head_item_id: Some(a.item_id()),
            has_more: false,
            mutation_ack: false,
        },
    ] {
        assert_eq!(WireMessage::decode(&msg.encode()?)?, msg);
    }
    // Missing has_more must not be interpreted as a completed catch-up.
    assert!(WireMessage::decode(&[0xa4, 0, 7, 1, 0x80, 2, 3, 3, 0xf6]).is_err());
    Ok(())
}

#[test]
fn integer_key_boundaries_and_nested_extensions() -> Result<()> {
    let mut bytes = vec![
        0xa7, 0, 6, 1, 4, 2, 3, 0x18, 63, 0, 0x18, 64, 0, 0x20, 0, 0x1b,
    ];
    bytes.extend_from_slice(&u64::MAX.to_be_bytes());
    bytes.push(0);
    assert_eq!(
        WireMessage::decode(&bytes)?,
        WireMessage::SyncSince {
            space_epoch: SpaceEpoch(4),
            event_seq: EventSeq::try_from(3_i64)?,
        }
    );
    for duplicate in [
        &[0xa2, 0x18, 63, 0, 0x19, 0, 63, 1][..],
        &[0xa2, 0x18, 64, 0, 0x19, 0, 64, 1],
        &[0xa2, 0x20, 0, 0x38, 0, 1],
    ] {
        assert!(WireMessage::decode(&extended(duplicate)).is_err());
    }
    // A representation whose bytes arrive before the encoding and MIME.
    // Four known container levels leave twelve for this extension.
    let mut frame = vec![0xa5, 0, 2, 1, 0x50];
    frame.extend_from_slice(&[1; 16]);
    frame.extend_from_slice(&[2, 0xa3, 0, 0x81, 0xa4, 2, 0x41, 65, 0x18, 64]);
    let pos = frame.len();
    frame.extend_from_slice(&[0x81; 12]);
    frame.extend_from_slice(&[0, 1, 0, 0, 0x69]);
    frame.extend_from_slice(b"text/html");
    frame.extend_from_slice(&[1, 0xf6, 2, 0x80, 3, 0, 4, 0xf5]);
    let decoded = WireMessage::decode(&frame)?;
    assert_eq!(WireMessage::decode(&decoded.encode()?)?, decoded);
    frame.insert(pos, 0x81);
    assert!(matches!(WireMessage::decode(&frame), Err(Error::Limit)));
    Ok(())
}

#[test]
fn sized_zstd_frame_with_explicit_window() -> Result<()> {
    // RFC 8878: two-byte size field (256), 512 KiB window, one raw final block.
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x40, 9 << 3, 0, 0, 1, 8, 0];
    frame.extend(0..=255);
    assert_eq!(unpack(&frame, Encoding::Zstd, 256)?, &frame[11..]);
    frame[5] = 15 << 3; // 32 MiB window
    assert!(unpack(&frame, Encoding::Zstd, usize::MAX).is_err());
    Ok(())
}

#[test]
fn bounded_upload_maps_and_tail_length() -> Result<()> {
    let req = UploadRequest {
        blob_id: BlobId([1; 32]),
        manifest: ChunkManifest::new(SINGLE_BLOB_LIMIT + 7, vec![BlobId([2; 32]); 3])?,
    };
    let bytes = req.encode()?;
    let decoded = UploadRequest::decode(&bytes)?;
    assert_eq!(decoded.blob_id, req.blob_id);
    assert_eq!(decoded.manifest.chunk_len(0), Some(CHUNK_SIZE));
    assert_eq!(decoded.manifest.chunk_len(2), Some(7));
    assert_eq!(decoded.manifest.chunk_len(3), None);
    let mut wrong = bytes.clone();
    let offset = wrong
        .windows(5)
        .position(|v| v == [0x1a, 0, 32, 0, 0])
        .expect("2 MiB");
    wrong[offset + 2] = 16;
    assert!(UploadRequest::decode(&wrong).is_err());
    let mut duplicate = bytes;
    duplicate[0] = 0xa5;
    duplicate.extend_from_slice(&[0, 1]);
    assert!(UploadRequest::decode(&duplicate).is_err());
    assert!(UploadPlan::decode(&[0xbf, 0xff]).is_err());
    assert!(UploadPlan::decode(&[0xa1, 1, 0x9b, 255, 255, 255, 255, 255, 255, 255, 255]).is_err());
    Ok(())
}
