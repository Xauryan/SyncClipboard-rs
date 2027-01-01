use anyhow::Result;
use sc_core::{Capture, ContentPolicy, Notice, SyncCoordinator};
use sc_model::*;
use sc_protocol::{Change, WireMessage as Msg};

fn event(n: i64, text: &str) -> Result<Msg> {
    let item = ClipItem {
        representations: vec![Representation {
            mime: Mime::Text,
            payload: Payload::Inline(text.as_bytes().to_vec()),
        }],
        title: None,
        tags: vec![],
    };
    let id = item.item_id();
    Ok(Msg::Changes {
        events: vec![Change {
            encrypted: None,
            meta: Default::default(),
            event_seq: EventSeq::try_from(n)?,
            item_id: id,
            item: Some(item),
            op_id: None,
        }],
        head_rev: HeadRev(n as u64),
        head_item_id: Some(id),
        has_more: false,
        mutation_ack: false,
    })
}

#[test]
fn one_shot_echo_and_policy_do_not_suppress_real_copies() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut c = SyncCoordinator::open(
        &dir.path().join("client"),
        SpaceId([1; 16]),
        ContentPolicy { max_bytes: 8 },
        0,
    )?;
    for (text, sensitive) in [
        ("", false),
        ("sensitive", true),
        ("secret", true),
        ("123456789", false),
    ] {
        assert_eq!(c.capture(text, sensitive, None, 0)?, Capture::Ignored);
    }
    let receipt = Some(c.write("A".into()).receipt);
    assert_eq!(c.capture("A", false, receipt, 1)?, Capture::Echo);
    for (text, token) in [("A", receipt), ("B", None), ("A", None)] {
        assert!(matches!(
            c.capture(text, false, token, 2)?,
            Capture::Queued(_)
        ));
    }
    assert_eq!(c.pending_count()?, 3);
    Ok(())
}

#[test]
fn latest_fence_survives_older_ack_and_lost_head() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut c = SyncCoordinator::open(
        &dir.path().join("client"),
        SpaceId([1; 16]),
        ContentPolicy::default(),
        0,
    )?;
    let Capture::Queued(first) = c.capture("one", false, None, 1)? else {
        panic!("queued")
    };
    let Capture::Queued(second) = c.capture("two", false, None, 2)? else {
        panic!("queued")
    };
    let remote = event(1, "remote")?;
    c.changes(&remote)?;
    assert!(c.wanted()?.is_none());
    let ack = Msg::AppendAck {
        op_id: first,
        event_seq: EventSeq::try_from(2i64)?,
        head_rev: HeadRev(1),
        became_head: false,
        head_item_id: c.head()?,
    };
    assert_eq!(c.acknowledge(&ack)?, Some(Notice::LostHead));
    c.changes(&event(2, "newer")?)?;
    assert!(c.wanted()?.is_none());
    let ack = Msg::AppendAck {
        op_id: second,
        event_seq: EventSeq::try_from(3i64)?,
        head_rev: HeadRev(2),
        became_head: false,
        head_item_id: c.head()?,
    };
    assert_eq!(c.acknowledge(&ack)?, Some(Notice::LostHead));
    c.changes(&event(2, "newer")?)?;
    assert!(c.history()?.contains(&"remote".to_owned()));
    assert!(c.wanted()?.is_none());
    c.changes(&event(3, "after")?)?;
    let id = c.wanted()?.expect("later head");
    c.capture("raced a download", false, None, 3)?;
    assert!(c.take_write(id)?.is_none());
    Ok(())
}

#[test]
fn trigram_literal_search_and_bounded_short_cursor() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut c = SyncCoordinator::open(
        &dir.path().join("client"),
        SpaceId([1; 16]),
        ContentPolicy::default(),
        0,
    )?;
    for n in 1..=540i64 {
        let text = if n == 1 {
            "中文剪贴板 Test \"AND\" 日本語 한국어".to_owned()
        } else {
            format!("row {n}")
        };
        let mut msg = event(n, &text)?;
        let Msg::Changes { events, .. } = &mut msg else {
            unreachable!()
        };
        let row = &mut events[0];
        row.meta.accessed_at_ms = n / 2;
        if n == 2 {
            row.meta.pinned = true;
            row.meta.starred = true;
            let item = row.item.as_mut().expect("event");
            item.title = Some("收藏夹".into());
            item.tags = vec!["本地标签".into()];
        }
        c.changes(&msg)?;
    }
    let mut q = HistoryQuery::default();
    for word in [
        "中文剪贴板",
        "tEsT",
        "日本語",
        "한국어",
        "\"AND\"",
        "中",
        "剪贴",
    ] {
        q.text = word.into();
        q.after = None;
        let mut ids = Vec::new();
        loop {
            let page = c.query(&q)?;
            ids.extend(page.rows.iter().map(|r| r.record_rev));
            q.after = page.next;
            if q.after.is_none() {
                break;
            }
        }
        assert_eq!(ids, [1]);
    }
    for word in ["收藏夹", "本地标签"] {
        let q = HistoryQuery {
            text: word.into(),
            filter: HistoryFilter {
                link_only: false,
                kind: Some(HistoryKind::Text),
                tag: Some("本地标签".into()),
                starred: Some(true),
                pinned: Some(true),
                deleted: false,
            },
            ..Default::default()
        };
        assert_eq!(c.query(&q)?.rows[0].record_rev, 2);
    }
    let mut q = HistoryQuery {
        limit: 17,
        ..Default::default()
    };
    let mut ordered = vec![];
    loop {
        let page = c.query(&q)?;
        ordered.extend(
            page.rows
                .into_iter()
                .map(|r| (r.pinned, r.accessed_at_ms, r.item_id)),
        );
        q.after = page.next;
        if q.after.is_none() {
            break;
        }
    }
    assert_eq!(ordered.len(), 540);
    assert!(ordered[0].0 && ordered.windows(2).all(|pair| pair[0] > pair[1]));
    Ok(())
}

#[test]
fn snapshot_rollback_and_replay_never_replace_the_outbox() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut c = SyncCoordinator::open(
        &dir.path().join("client"),
        SpaceId([1; 16]),
        ContentPolicy::default(),
        0,
    )?;
    c.capture("pending", false, None, 1)?;
    let pending = c.next_append()?;
    c.changes(&event(1, "old")?)?;
    c.begin_snapshot()?;
    let Msg::Changes {
        mut events,
        head_item_id,
        ..
    } = event(3, "fresh")?
    else {
        unreachable!()
    };
    assert_eq!(c.stage(&events)?, 1);
    assert_eq!(c.stage(&events)?, 0);
    events[0].event_seq = EventSeq::try_from(2i64)?;
    events[0].meta.deleted = true;
    assert_eq!(c.stage(&events)?, 0);
    let install = |c: &mut SyncCoordinator, head| {
        c.install_snapshot(SpaceEpoch(1), EventSeq::try_from(3i64)?, HeadRev(3), head)
    };
    assert!(install(&mut c, Some(ItemId([0; 32]))).is_err());
    assert_eq!(c.state()?.event_seq.get(), 1);
    assert!(c.history()?.contains(&"old".to_owned()));
    install(&mut c, head_item_id)?;
    assert_eq!(c.next_append()?, pending);
    assert!(c.wanted()?.is_none());
    assert_eq!(c.history()?, ["pending", "fresh"]);
    Ok(())
}

#[test]
fn link_filter_survives_migration_and_invitations_never_enter_history() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("client");
    let open = || SyncCoordinator::open(&path, SpaceId([1; 16]), Default::default(), 0);
    let mut core = open()?;
    assert_eq!(
        core.capture(" syncclip://pair?v=2&tok=secret", false, None, 0)?,
        Capture::Ignored
    );
    for (n, text) in [
        "https://example.com/a?b=c",
        "HTTP://[::1]:123",
        "https://bad\nline",
        "http://",
        "ftp://example.com",
        "https://a b",
    ]
    .iter()
    .enumerate()
    {
        core.changes(&event(n as i64 + 1, text)?)?;
    }
    drop(core);
    rusqlite::Connection::open(path.join("client.db"))?.execute_batch(
        "ALTER TABLE client_items DROP COLUMN is_link;
         ALTER TABLE client_items DROP COLUMN is_tree;
         ALTER TABLE client_items DROP COLUMN size_bytes;",
    )?;
    for _ in 0..2 {
        let core = open()?;
        let page = core.query(&HistoryQuery {
            filter: HistoryFilter {
                link_only: true,
                ..Default::default()
            },
            ..Default::default()
        })?;
        assert_eq!(page.rows.len(), 2);
        assert!(
            page.rows
                .iter()
                .all(|r| r.is_link && !r.is_tree && r.size_bytes == r.preview.len() as u64)
        );
        assert_eq!(core.pending_count()?, 0);
    }
    Ok(())
}

#[test]
fn retry_receipt_after_purge_snapshot_does_not_resurrect_outbox_copy() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut c = SyncCoordinator::open(
        &tmp.path().join("client"),
        SpaceId([1; 16]),
        Default::default(),
        0,
    )?;
    let Capture::Queued(op_id) = c.capture("forgotten", false, None, 1)? else {
        anyhow::bail!("queue")
    };
    let id = c.query(&Default::default())?.rows[0].item_id;
    c.begin_snapshot()?;
    c.install_snapshot(SpaceEpoch(1), EventSeq::try_from(2_i64)?, HeadRev(2), None)?;
    assert_eq!(c.pending_count()?, 1);
    c.acknowledge(&Msg::AppendAck {
        op_id,
        event_seq: EventSeq::try_from(1_i64)?,
        became_head: true,
        head_item_id: Some(id),
        head_rev: HeadRev(1),
    })?;
    assert_eq!(c.pending_count()?, 0);
    assert!(c.history()?.is_empty());
    assert!(c.head()?.is_none());
    Ok(())
}

#[test]
fn online_only_has_no_local_fence_history_placeholder_or_outbox() -> Result<()> {
    use sc_core::{CaptureOrigin, files};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("profile");
    let open = || SyncCoordinator::open(&root, SpaceId([3; 16]), Default::default(), 0);
    let mut c = open()?;
    let data = b"GIF89a\x01\0\x01\0content";
    let item = files::store_bytes(&c.cas, Mime::Gif, data)?;
    assert!(
        c.online_only(CaptureOrigin::Screenshot, item.clone(), None, 10)
            .is_err()
    );
    c.welcome(c.state()?, 10, 10, 10)?;
    let sent = c.online_only(CaptureOrigin::Screenshot, item.clone(), None, 11)?;
    assert!(c.history()?.is_empty());
    assert_eq!(c.pending_count()?, 0);
    let head = Some(sent.item_id);
    let changes = Msg::Changes {
        events: vec![Change {
            encrypted: None,
            item: Some(item),
            item_id: sent.item_id,
            op_id: Some(sent.op),
            event_seq: EventSeq::try_from(1i64)?,
            meta: Default::default(),
        }],
        head_rev: HeadRev(1),
        head_item_id: head,
        has_more: false,
        mutation_ack: false,
    };
    c.changes_during(&changes, Some(&sent))?;
    assert_eq!(c.wanted()?, None);
    c.acknowledge_online(
        &sent,
        &Msg::AppendAck {
            op_id: sent.op,
            head_rev: HeadRev(1),
            head_item_id: head,
            became_head: true,
            event_seq: EventSeq::try_from(1i64)?,
        },
    )?;
    // Lose the OTP connection before its acknowledgement.
    let Msg::Changes { mut events, .. } = event(2, "012345")? else {
        unreachable!()
    };
    c.online_only(
        CaptureOrigin::Otp,
        events.remove(0).item.expect("text item"),
        None,
        12,
    )?;
    drop(c);
    let mut c = open()?;
    assert_eq!(c.pending_count()?, 0);
    assert_eq!(c.wanted()?, None);
    c.changes(&event(2, "fresh remote")?)?;
    assert_eq!(c.wanted()?, c.head()?);
    assert!(c.wanted()?.is_some());
    Ok(())
}

#[test]
fn lru_keeps_live_leases_shared_pending_and_head_and_recent_ignores_pins() -> Result<()> {
    use sc_core::files;
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("profile");
    let mut c = SyncCoordinator::open(&root, SpaceId([3; 16]), Default::default(), 0)?;
    let mut ids = Vec::new();
    let mut items = Vec::new();
    for n in 1..=5i64 {
        let bytes = [n as u8; 100];
        let item = files::store_bytes(&c.cas, Mime::File, &bytes)?;
        let id = item.item_id();
        let blob = BlobId::digest(&bytes);
        c.changes(&Msg::Changes {
            events: vec![Change {
                item: Some(item.clone()),
                item_id: id,
                encrypted: None,
                event_seq: EventSeq::try_from(n)?,
                op_id: None,
                meta: RecordMeta {
                    accessed_at_ms: n,
                    pinned: n == 1,
                    ..Default::default()
                },
            }],
            head_rev: HeadRev(n as u64),
            head_item_id: Some(id),
            has_more: false,
            mutation_ack: false,
        })?;
        c.begin_download(blob, n)?;
        c.downloaded(id, blob)?;
        ids.push(blob);
        items.push(item);
    }
    let live = c.cas.read_lease(ids[0]);
    let Capture::Queued(pending) = c.queue(items[1].clone(), 6)? else {
        unreachable!()
    };
    let in_flight = BlobId::digest(b"unfinished");
    assert!(c.begin_download(in_flight, 6)?);
    let mut part = c.cas.download_part(in_flight)?;
    std::io::Write::write_all(&mut part, b"unf")?;
    drop(part);
    assert_eq!(
        c.query(&Default::default())?.rows[0].item_id,
        items[0].item_id()
    );
    let mut q = HistoryQuery {
        recent_first: true,
        limit: 2,
        ..Default::default()
    };
    let mut seen = vec![];
    loop {
        let page = c.query(&q)?;
        seen.extend(page.rows.iter().map(|r| r.accessed_at_ms));
        q.after = page.next;
        if q.after.is_none() {
            break;
        }
    }
    assert_eq!(seen, [5, 4, 3, 2, 1]);
    assert_eq!(c.trim_cache(400, 7)?.bytes, 400);
    assert!(!c.cas.path(ids[2]).exists());
    assert_eq!(c.trim_cache(0, 7)?.bytes, 300);
    for n in [0, 1, 4] {
        assert!(c.cas.path(ids[n]).is_file());
    }
    assert_eq!(c.pending_count()?, 1);
    assert_eq!(c.item(items[2].item_id())?, items[2]);
    assert_eq!(c.history()?.len(), 5);
    assert_eq!(
        std::fs::read(c.cas.path(in_flight).with_extension("part"))?,
        b"unf"
    );
    assert!(c.begin_download(ids[2], 8)?);
    c.cas.put(ids[2], &[3u8; 100][..])?;
    c.downloaded(items[2].item_id(), ids[2])?;
    assert_eq!(c.cache_stats()?.bytes, 400);
    drop(live);
    c.acknowledge(&Msg::AppendAck {
        op_id: pending,
        became_head: false,
        head_item_id: Some(items[4].item_id()),
        head_rev: HeadRev(5),
        event_seq: EventSeq::try_from(6_i64)?,
    })?;
    assert_eq!(c.trim_cache(0, 9)?.bytes, 100);
    assert!(c.cas.path(ids[4]).is_file());
    assert!(!c.cas.path(ids[1]).exists());
    let export = c.cas.read_lease(ids[4]);
    c.changes(&Msg::Changes {
        events: vec![Change {
            event_seq: EventSeq::try_from(6_i64)?,
            item_id: items[4].item_id(),
            item: None,
            encrypted: None,
            op_id: None,
            meta: Default::default(),
        }],
        head_rev: HeadRev(6),
        head_item_id: None,
        has_more: false,
        mutation_ack: false,
    })?;
    sc_core::collect(&root.join("client.db"), &c.cas, 10)?;
    assert_eq!(c.trim_cache(0, 10)?.bytes, 100);
    drop(export);
    assert_eq!(c.trim_cache(0, 11)?.bytes, 0);
    let db = rusqlite::Connection::open(root.join("client.db"))?;
    assert!(db.query_row(
        "SELECT state=0 AND lease_expires_at>0 FROM blobs WHERE blob_id=?",
        [in_flight.0],
        |r| r.get::<_, bool>(0)
    )?);
    Ok(())
}

#[test]
fn provider_checks_once_before_publication_and_hashes_plaintext_even_when_sealed() -> Result<()> {
    use sc_core::files;
    use std::io::{Seek, Write};
    let tmp = tempfile::tempdir()?;
    let cas = sc_storage::Cas::new(tmp.path())?;
    let source = |bytes: &[u8]| -> Result<std::fs::File> {
        let mut f = tempfile::tempfile()?;
        f.write_all(bytes)?;
        f.rewind()?;
        Ok(f)
    };
    for (kind, bytes) in [
        ("image/png", b"".as_slice()),
        ("application/octet-stream", b""),
        ("image/png", b"corrupt"),
        ("image/gif", b"GIF89a\0\0\x01\0invalid"),
        ("image/jpeg", b"\xff\xd8\xff\xc0"),
        ("image/webp", b"RIFF"),
    ] {
        for vault in [None, Some((SpaceId([1; 16]), 1))] {
            assert!(
                files::import_provider(
                    &cas,
                    source(bytes)?,
                    kind,
                    "test",
                    vault,
                    sc_core::CaptureOrigin::Share,
                    |_| panic!("admitted invalid data")
                )
                .is_err()
            );
        }
    }
    assert_eq!(std::fs::read_dir(tmp.path().join("blobs"))?.count(), 0);
    for (kind, header) in [
        (Mime::Png, &include_bytes!("../../../tests/4k.png")[..32]),
        (Mime::Gif, b"GIF89a\x01\0\x02\0"),
        (
            Mime::Jpeg,
            b"\xff\xd8\xff\xc0\0\x0b\x08\0\x01\0\x01\x01\x01\x11\0",
        ),
        (Mime::Webp, b"RIFF\0\0\0\0WEBPVP8L\x05\0\0\0\x2f\0\0\0\0"),
    ] {
        let bytes = [header, &b"never-store-this-plaintext".repeat(11000)].concat();
        let digest = BlobId::digest(&bytes);
        let mut checks = 0;
        let (item, key) = files::import_provider(
            &cas,
            source(&bytes)?,
            kind.as_str(),
            "test",
            Some((SpaceId([1; 16]), 1)),
            sc_core::CaptureOrigin::Share,
            |h| {
                checks += 1;
                assert_eq!(h, digest.0);
                true
            },
        )?
        .expect("valid image");
        assert_eq!(checks, 1);
        assert_eq!(item.representations[0].mime, kind);
        let Payload::BlobRef { id, size } = item.representations[0].payload else {
            panic!("expected blob")
        };
        assert_ne!(id, digest);
        assert!(!cas.path(digest).exists());
        assert!(
            !std::fs::read(cas.path(id))?
                .windows(12)
                .any(|w| w == b"never-store-")
        );
        let mut plain = Vec::new();
        key.expect("key").decrypt(cas.open(id)?, &mut plain, size)?;
        assert_eq!(plain, bytes);
    }
    Ok(())
}

#[test]
fn losing_online_receipt_leaves_the_remote_head_for_replay() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut c = SyncCoordinator::open(
        &dir.path().join("profile"),
        SpaceId([1; 16]),
        Default::default(),
        0,
    )?;
    c.welcome(c.state()?, 0, 0, 0)?;
    let Msg::Changes { mut events, .. } = event(1, "123456")? else {
        unreachable!()
    };
    let sent = c.online_only(
        sc_core::CaptureOrigin::Otp,
        events.remove(0).item.expect("otp"),
        None,
        1,
    )?;
    let remote = event(1, "remote winner")?;
    let Msg::Changes {
        head_item_id,
        head_rev,
        ..
    } = &remote
    else {
        unreachable!()
    };
    c.acknowledge_online(
        &sent,
        &Msg::AppendAck {
            op_id: sent.op,
            became_head: false,
            head_item_id: *head_item_id,
            head_rev: *head_rev,
            event_seq: EventSeq::try_from(2_i64)?,
        },
    )?;
    assert_eq!(c.state()?.head_rev, HeadRev(0));
    c.changes(&remote)?;
    let id = head_item_id.expect("remote");
    assert_eq!(c.wanted()?, Some(id));
    assert_eq!(c.take_write(id)?.expect("copy").text, "remote winner");
    assert!(c.take_write(id)?.is_none());
    Ok(())
}

#[test]
fn online_echo_on_an_earlier_page_never_writes_the_local_clipboard() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut c = SyncCoordinator::open(
        &dir.path().join("profile"),
        SpaceId([1; 16]),
        Default::default(),
        0,
    )?;
    c.welcome(c.state()?, 0, 0, 0)?;
    let mut first = event(1, "123456")?;
    let Msg::Changes {
        events, has_more, ..
    } = &mut first
    else {
        unreachable!()
    };
    let sent = c.online_only(
        sc_core::CaptureOrigin::Otp,
        events[0].item.clone().expect("otp"),
        None,
        1,
    )?;
    events[0].op_id = Some(sent.op);
    *has_more = true;
    c.changes_during(&first, Some(&sent))?;
    let mut tail = event(2, "history only")?;
    let Msg::Changes {
        head_item_id,
        head_rev,
        ..
    } = &mut tail
    else {
        unreachable!()
    };
    *head_item_id = Some(sent.item_id);
    *head_rev = HeadRev(1);
    c.changes_during(&tail, Some(&sent))?;
    assert_eq!(c.head()?, Some(sent.item_id));
    assert!(c.wanted()?.is_none());
    c.acknowledge_online(
        &sent,
        &Msg::AppendAck {
            op_id: sent.op,
            became_head: true,
            head_item_id: Some(sent.item_id),
            head_rev: HeadRev(1),
            event_seq: EventSeq::try_from(1_i64)?,
        },
    )?;
    assert!(c.wanted()?.is_none());
    c.changes(&event(3, "later remote")?)?;
    assert!(c.wanted()?.is_some());
    Ok(())
}

#[test]
fn provider_mime_aliases_and_opaque_share_fallback_are_origin_aware() -> Result<()> {
    use sc_core::CaptureOrigin::{Clipboard, Screenshot, Share};
    use std::io::{Seek, Write};
    let tmp = tempfile::tempdir()?;
    let cas = sc_storage::Cas::new(tmp.path())?;
    let import = |origin, mime: &str, bytes: &[u8]| -> Result<ClipItem> {
        let mut file = tempfile::tempfile()?;
        file.write_all(bytes)?;
        file.rewind()?;
        Ok(
            sc_core::files::import_provider(&cas, file, mime, "photo", None, origin, |_| true)?
                .expect("admitted")
                .0,
        )
    };
    for mime in [
        "image/heic",
        "image/avif",
        "image/bmp",
        "image/svg+xml",
        "image/tiff",
    ] {
        let item = import(Share, mime, b"opaque bytes")?;
        assert_eq!(item.representations[0].mime, Mime::File);
        assert_eq!(item.title.as_deref(), Some("photo"));
        for origin in [Screenshot, Clipboard] {
            assert!(import(origin, mime, b"opaque bytes").is_err());
        }
    }
    let jpeg = b"\xff\xd8\xff\xc0\0\x0b\x08\0\x01\0\x01\x01\x01\x11\0";
    for origin in [Share, Clipboard, Screenshot] {
        assert_eq!(
            import(origin, " IMAGE/JPG; q=1 ", jpeg)?.representations[0].mime,
            Mime::Jpeg
        );
        assert!(import(origin, "image/jpg", b"not jpeg").is_err());
    }
    Ok(())
}
