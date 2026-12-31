use anyhow::{Context, Result, ensure};
use futures_util::{SinkExt, StreamExt};
use sc_client::{Socket, Transport, pair};
use sc_model::*;
use sc_protocol::{CHANGES_LIMIT, ObjectIds, WireMessage as Msg};
use sc_server::run_server;
use std::time::Duration;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

async fn exchange(socket: &mut Socket, request: &Msg) -> Result<Msg> {
    socket
        .send(Message::Binary(request.encode()?.into()))
        .await?;
    let packet = timeout(Duration::from_secs(3), socket.next())
        .await?
        .context("closed")??;
    ensure!(
        packet.is_binary() && packet.len() <= CHANGES_LIMIT,
        "expected bounded binary frame"
    );
    Ok(Msg::decode(&packet.into_data())?)
}

fn hello(t: &Transport, epoch: u64) -> Msg {
    Msg::Hello {
        space_id: t.credentials.space,
        device_id: t.credentials.device,
        state: SpaceState {
            mode: SpaceMode::Plain,
            space_epoch: SpaceEpoch(epoch),
            event_seq: EventSeq::ZERO,
            head_rev: HeadRev(0),
            key_epoch: KeyEpoch(0),
            membership_rev: MembershipRev(0),
        },
    }
}

fn append(n: u8, payload: Payload, ts: i64) -> Msg {
    Msg::AppendClip {
        op_id: OpId([n; 16]),
        client_ts_ms: ts,
        is_live: true,
        item: ClipItem {
            representations: vec![Representation {
                mime: Mime::Text,
                payload,
            }],
            title: None,
            tags: vec![],
        },
    }
}

#[tokio::test]
async fn receipt_head_order_optimistic_locks_and_snapshots() -> Result<()> {
    let root = tempfile::tempdir()?;
    let server = run_server(root.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let uri = server.pairing_uri(&server.address.to_string()).await?;
    let transport = Transport::new(pair(&uri, "device").await?)?;
    let mut ws = transport.connect().await?;
    assert_eq!(
        ws.get_ref().get_ref().1.protocol_version(),
        Some(rustls::ProtocolVersion::TLSv1_3)
    );
    assert!(matches!(
        exchange(&mut ws, &hello(&transport, 9)).await?,
        Msg::SnapshotRequired { .. }
    ));
    let Msg::Welcome {
        server_ts_ms: now, ..
    } = exchange(&mut ws, &hello(&transport, 1)).await?
    else {
        anyhow::bail!("expected welcome")
    };
    let blob = BlobId::digest(b"absent");
    let missing = ObjectIds::Plain(vec![blob]);
    assert_eq!(
        exchange(
            &mut ws,
            &Msg::HaveBlobs {
                ids: missing.clone()
            }
        )
        .await?,
        Msg::BlobPlan { missing }
    );
    assert!(matches!(
        exchange(
            &mut ws,
            &append(1, Payload::BlobRef { id: blob, size: 6 }, now)
        )
        .await?,
        Msg::Error { code: 422, .. }
    ));
    let copy = append(1, Payload::Inline(b"one".to_vec()), now);
    let first = exchange(&mut ws, &copy).await?;
    let Msg::AppendAck {
        head_item_id: Some(id),
        head_rev: HeadRev(1),
        event_seq: seq,
        became_head: true,
        ..
    } = first
    else {
        anyhow::bail!("missing head")
    };
    assert_eq!(seq.get(), 1);
    for (n, ts, won) in [(2, now, true), (3, i64::MIN, false), (4, i64::MAX, true)] {
        let Msg::AppendAck {
            became_head,
            event_seq,
            ..
        } = exchange(&mut ws, &append(n, Payload::Inline(vec![n]), ts)).await?
        else {
            anyhow::bail!("missing ack")
        };
        assert_eq!((became_head, event_seq.get()), (won, i64::from(n)));
    }
    assert_eq!(exchange(&mut ws, &copy).await?, first);
    let set = Msg::SetHead {
        item_id: id,
        expected_head_rev: HeadRev(3),
    };
    assert!(matches!(
        exchange(&mut ws, &set).await?,
        Msg::Changes {
            head_rev: HeadRev(4),
            ..
        }
    ));
    assert!(matches!(
        exchange(&mut ws, &set).await?,
        Msg::Error { code: 409, .. }
    ));
    let patch = Msg::PatchRecord {
        starred: None,
        pinned: None,
        deleted: None,
        item_id: id,
        expected_record_rev: EventSeq::try_from(5i64)?,
        title: Some("title".into()),
        tags: Some(vec!["tag".into()]),
    };
    assert!(matches!(
        exchange(&mut ws, &patch).await?,
        Msg::Changes {
            head_rev: HeadRev(4),
            ..
        }
    ));
    let Msg::Error {
        code: 409,
        current: Some(latest),
        ..
    } = exchange(&mut ws, &patch).await?
    else {
        anyhow::bail!("missing current record in conflict")
    };
    assert_eq!(latest.item_id, id);
    assert_eq!(latest.event_seq.get(), 6);
    let latest = latest.item.context("conflict item")?;
    assert_eq!(latest.title.as_deref(), Some("title"));
    assert_eq!(latest.tags, ["tag"]);
    let sync = Msg::SyncSince {
        space_epoch: SpaceEpoch(1),
        event_seq: EventSeq::ZERO,
    };
    let Msg::Changes {
        events,
        has_more: false,
        mutation_ack: false,
        ..
    } = exchange(&mut ws, &sync).await?
    else {
        anyhow::bail!("missing replay")
    };
    assert_eq!(events.len(), 6);
    assert_eq!(
        events[5]
            .item
            .as_ref()
            .context("patched item")?
            .title
            .as_deref(),
        Some("title")
    );
    let db = rusqlite::Connection::open(root.path().join("server/server.db"))?;
    db.execute("DELETE FROM server_events WHERE event_seq=1", [])?;
    assert!(matches!(
        exchange(&mut ws, &sync).await?,
        Msg::SnapshotRequired { .. }
    ));
    Ok(())
}

#[tokio::test]
async fn live_local_copy_survives_remote_broadcast_and_lost_ack() -> Result<()> {
    use sc_client::{Client, Command};
    use sc_core::{ContentPolicy, Notice};
    let root = tempfile::tempdir()?;
    let server = run_server(root.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let endpoint = server.address.to_string();
    let remote = Transport::new(pair(&server.pairing_uri(&endpoint).await?, "remote").await?)?;
    let mut ws = remote.connect().await?;
    exchange(&mut ws, &hello(&remote, 1)).await?;
    let creds = pair(&server.pairing_uri(&endpoint).await?, "local").await?;
    let mut local = Client::start(&root.path().join("client"), creds, ContentPolicy::default())?;
    let _ = timeout(Duration::from_secs(4), local.status.wait_for(|s| s.online)).await??;

    // Hold the server writer until the local capture is durable. The remote
    // append is in flight, and the local Blob must still go through HEAD/PUT.
    let db = rusqlite::Connection::open(root.path().join("server/server.db"))?;
    db.execute_batch("BEGIN IMMEDIATE")?;
    let request = append(1, Payload::Inline(b"remote".to_vec()), i64::MAX);
    ws.send(Message::Binary(request.encode()?.into())).await?;
    let text = "刚复制的文本".repeat(10000);
    local.request(Command::Push(text.clone())).await?;
    assert_eq!(local.status.borrow().pending, 1);
    db.execute_batch("COMMIT")?;
    let _ = timeout(
        Duration::from_secs(6),
        local
            .status
            .wait_for(|s| s.cursor.get() == 2 && s.pending == 0),
    )
    .await??;
    assert_eq!(local.status.borrow().notice, Some(Notice::LostHead));
    assert_eq!(local.request(Command::Pull).await?, "remote");
    assert!(local.request(Command::History).await?.contains("remote"));
    let write = local.writes.borrow();
    assert_eq!(write.as_ref().context("clipboard")?.receipt, 1);
    assert_eq!(write.as_ref().context("clipboard")?.text, text);
    Ok(())
}

#[tokio::test]
async fn compacted_client_recovers_fuzzy_pages_while_other_device_edits() -> Result<()> {
    use rusqlite::Connection;
    use sc_client::Client;
    use sc_core::ContentPolicy;
    let root = tempfile::tempdir()?;
    let server = run_server(root.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let endpoint = server.address.to_string();
    let writer = Transport::new(pair(&server.pairing_uri(&endpoint).await?, "writer").await?)?;
    let creds = pair(&server.pairing_uri(&endpoint).await?, "reader").await?;
    let reader = Transport::new(creds.clone())?;
    let mut ws = writer.connect().await?;
    exchange(&mut ws, &hello(&writer, 1)).await?;
    let source = Connection::open(root.path().join("server/server.db"))?;
    let mut records = Vec::new();
    let count = 1500i64;
    for n in 1..=count {
        let mut message = append(
            0,
            Payload::Inline(format!("记录 {n} {}", "x".repeat(1000)).into_bytes()),
            i64::MAX,
        );
        let Msg::AppendClip { op_id, item, .. } = &mut message else {
            unreachable!()
        };
        op_id.0[..8].copy_from_slice(&n.to_be_bytes());
        records.push((item.item_id(), n));
        ensure!(
            matches!(exchange(&mut ws, &message).await?, Msg::AppendAck { .. }),
            "append failed"
        );
    }
    records.sort();
    assert_eq!(
        server.compact_events(EventSeq::try_from(count)?).await?,
        count as usize
    );
    let mut stale = reader.connect().await?;
    assert!(matches!(
        exchange(&mut stale, &hello(&reader, 1)).await?,
        Msg::SnapshotRequired { .. }
    ));
    let lease = reader.snapshot().await?;
    assert_eq!(lease.cut_seq.get(), count);
    assert!(
        writer
            .snapshot_page(lease.snapshot_id, None, 500)
            .await
            .is_err()
    );
    assert!(writer.release_snapshot(lease.snapshot_id).await.is_err());
    assert!(
        reader
            .snapshot_page(lease.snapshot_id, None, 501)
            .await
            .is_err()
    );
    reader.release_snapshot(lease.snapshot_id).await?;
    assert!(
        reader
            .snapshot_page(lease.snapshot_id, None, 1)
            .await
            .is_err()
    );
    let page = server.next_page().arm();
    let local = root.path().join("reader");
    let mut client = Client::start(&local, creds, ContentPolicy::default())?;
    let dest = Connection::open(local.join("client.db"))?;
    let resume = timeout(Duration::from_secs(6), page).await??;
    assert!(
        dest.query_row("SELECT count(*) FROM items_staging", [], |r| r
            .get::<_, i64>(0))?
            > 0
    );
    assert!(client.query(HistoryQuery::default()).await?.rows.is_empty());
    for (index, deleted) in [(0, false), (1, true), (1499, false), (1498, true)] {
        let (item_id, rev) = records[index];
        let request = Msg::PatchRecord {
            item_id,
            expected_record_rev: EventSeq::try_from(rev)?,
            title: Some(format!("新标题 {index}")),
            tags: Some(vec!["重要".into()]),
            starred: Some(true),
            pinned: Some(true),
            deleted: Some(deleted),
        };
        ensure!(
            matches!(exchange(&mut ws, &request).await?, Msg::Changes { .. }),
            "edit failed"
        );
    }
    let mut new = append(0, Payload::Inline(b"new after cut".to_vec()), i64::MAX);
    let Msg::AppendClip { op_id, .. } = &mut new else {
        unreachable!()
    };
    *op_id = OpId([0xfe; 16]);
    let Msg::AppendAck {
        event_seq: end,
        head_item_id,
        ..
    } = exchange(&mut ws, &new).await?
    else {
        anyhow::bail!("append")
    };
    assert_eq!(server.compact_events(end).await?, 0);
    let _ = server.collect_garbage().await?;
    assert_eq!(
        source.query_row("SELECT count(*) FROM snapshot_leases", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    drop(resume);
    let status = client.status.clone();
    let _ = timeout(
        Duration::from_secs(15),
        client.status.wait_for(|s| s.online && s.cursor == end),
    )
    .await
    .with_context(|| format!("snapshot error: {:?}", status.borrow()))??;
    assert_eq!(client.status.borrow().head, head_item_id);
    assert_eq!(
        source.query_row("SELECT count(*) FROM snapshot_leases", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    let compare = |db: &Connection,
                   table: &str|
     -> rusqlite::Result<Vec<Vec<rusqlite::types::Value>>> {
        db.prepare(&format!("SELECT item_id,record_rev,item_cbor,starred,pinned,deleted,accessed_at_ms,file_name FROM {table} ORDER BY item_id"))?
            .query_map([],|r|(0..8).map(|i|r.get(i)).collect())?.collect()
    };
    let expected = compare(&source, "server_items")?;
    let actual = compare(&dest, "client_items")?;
    assert_eq!(expected.len(), actual.len());
    for (a, b) in expected.iter().zip(&actual) {
        assert_eq!(a, b);
    }
    for deleted in [true, false] {
        let page = client
            .query(HistoryQuery {
                text: "新标题".into(),
                filter: HistoryFilter {
                    deleted,
                    tag: Some("重要".into()),
                    ..Default::default()
                },
                ..Default::default()
            })
            .await?;
        assert_eq!(page.rows.len(), 2);
    }
    assert_eq!(server.compact_events(end).await?, 5);
    for db in [&source, &dest] {
        let status: (i64, i64, i64) = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        assert_eq!(status, (0, 0, 0));
        assert_eq!(
            std::fs::metadata(format!("{}-wal", db.path().context("file db")?))?.len(),
            0
        );
    }
    Ok(())
}

#[tokio::test]
async fn snapshot_retry_advances_cut_and_limits_active_devices() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("server");
    let server = run_server(&dir, "127.0.0.1:0".parse()?).await?;
    let mut devices = Vec::new();
    for i in 0..9 {
        if i == 5 {
            // Move past the per-address pairing window without delaying the test.
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(61)).await;
            tokio::time::resume();
        }
        let uri = server.pairing_uri(&server.address.to_string()).await?;
        devices.push(Transport::new(pair(&uri, &format!("device-{i}")).await?)?);
    }
    let first = &devices[0];
    let old = first.snapshot().await?;
    let mut ws = first.connect().await?;
    exchange(&mut ws, &hello(first, 1)).await?;
    let Msg::AppendAck { event_seq, .. } =
        exchange(&mut ws, &append(1, Payload::Inline(b"new".to_vec()), 0)).await?
    else {
        anyhow::bail!("missing append ack");
    };
    assert_eq!(server.compact_events(event_seq).await?, 0);
    for device in &devices[1..8] {
        device.snapshot().await?;
    }
    // At capacity a retry must replace its own lease before checking the limit.
    let current = first.snapshot().await?;
    assert_eq!(current.cut_seq, event_seq);
    assert!(first.snapshot_page(old.snapshot_id, None, 1).await.is_err());
    assert_eq!(server.compact_events(event_seq).await?, 1);
    let error = devices[8].snapshot().await.expect_err("ninth device");
    assert!(error.to_string().contains("HTTP 429"), "{error:#}");
    let db = rusqlite::Connection::open(dir.join("server.db"))?;
    db.execute(
        "UPDATE snapshot_leases SET expires_at=0 WHERE lease_id=?",
        [current.snapshot_id],
    )?;
    devices[8].snapshot().await?;
    for table in ["snapshots", "snapshot_leases"] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))?,
            8
        );
    }
    Ok(())
}

#[tokio::test]
async fn failed_page_discards_staging_and_failed_release_preserves_commit() -> Result<()> {
    use sc_client::Client;
    use sc_core::ContentPolicy;
    let root = tempfile::tempdir()?;
    let dir = root.path().join("server");
    let server = run_server(&dir, "127.0.0.1:0".parse()?).await?;
    let uri = server.pairing_uri(&server.address.to_string()).await?;
    let creds = pair(&uri, "test").await?;
    let data = Transport::new(creds.clone())?;
    let mut ws = data.connect().await?;
    exchange(&mut ws, &hello(&data, 1)).await?;
    for i in 1..=6 {
        let item = append(
            i,
            Payload::Inline(vec![b'a' + i; sc_protocol::INLINE_LIMIT]),
            i64::MAX,
        );
        assert!(matches!(
            exchange(&mut ws, &item).await?,
            Msg::AppendAck { .. }
        ));
    }
    let end = EventSeq::try_from(6_i64)?;
    assert_eq!(server.compact_events(end).await?, 6);
    let source = rusqlite::Connection::open(dir.join("server.db"))?;
    let (last, bytes) = source.query_row(
        "SELECT item_id,item_cbor FROM server_items ORDER BY item_id DESC LIMIT 1",
        [],
        |r| Ok((r.get::<_, [u8; 32]>(0)?, r.get::<_, Vec<u8>>(1)?)),
    )?;
    // The inline budget forces a second page. Fail only its CBOR decode.
    source.execute(
        "UPDATE server_items SET item_cbor=zeroblob(length(item_cbor)) WHERE item_id=?",
        [last],
    )?;
    let lease = data.snapshot().await?;
    let page = data.snapshot_page(lease.snapshot_id, None, 500).await?;
    assert!(!page.rows.is_empty() && page.snapshot_end_seq.is_none());
    data.release_snapshot(lease.snapshot_id).await?;
    let local = root.path().join("client");
    let mut client = Client::start(&local, creds.clone(), ContentPolicy::default())?;
    let failed = timeout(
        Duration::from_secs(5),
        client.status.wait_for(|s| s.error.is_some()),
    )
    .await??
    .clone();
    assert!(
        failed
            .error
            .as_deref()
            .is_some_and(|e| e.contains("HTTP 500")),
        "{failed:?}"
    );
    assert_eq!(failed.cursor, EventSeq::ZERO);
    drop(client);
    let dest = rusqlite::Connection::open(local.join("client.db"))?;
    assert_eq!(
        dest.query_row(
            "SELECT count(*) FROM sqlite_schema WHERE name GLOB '*_staging*'",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );
    assert_eq!(
        source.query_row("SELECT count(*) FROM snapshot_leases", [], |r| r
            .get::<_, i64>(0))?,
        0
    );

    source.execute(
        "UPDATE server_items SET item_cbor=? WHERE item_id=?",
        rusqlite::params![bytes, last],
    )?;
    source.execute_batch(
        "CREATE TRIGGER fail_release BEFORE DELETE ON snapshot_leases
        BEGIN SELECT RAISE(ABORT,'test release failure'); END;",
    )?;
    let mut client = Client::start(&local, creds, ContentPolicy::default())?;
    let status = timeout(
        Duration::from_secs(5),
        client.status.wait_for(|s| s.online || s.error.is_some()),
    )
    .await??
    .clone();
    assert!(status.online && status.error.is_none(), "{status:?}");
    assert_eq!(status.cursor, end);
    assert_eq!(client.query(HistoryQuery::default()).await?.rows.len(), 6);
    assert_eq!(
        source.query_row("SELECT count(*) FROM snapshot_leases", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    Ok(())
}

#[tokio::test]
async fn purge_broadcast_replay_receipt_and_both_collectors() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let server = run_server(dir.join("server"), "127.0.0.1:0".parse()?).await?;
    let ep = server.address.to_string();
    let a = Transport::new(pair(&server.pairing_uri(&ep).await?, "a").await?)?;
    let b = Transport::new(pair(&server.pairing_uri(&ep).await?, "b").await?)?;
    let mut writer = a.connect().await?;
    let mut reader = b.connect().await?;
    let Msg::Welcome {
        server_ts_ms: now, ..
    } = exchange(&mut writer, &hello(&a, 1)).await?
    else {
        anyhow::bail!("welcome")
    };
    exchange(&mut reader, &hello(&b, 1)).await?;
    let client = dir.join("client");
    let mut core =
        sc_core::SyncCoordinator::open(&client, b.credentials.space, Default::default(), now)?;
    let data = b"secret to forget";
    let blob = core.cas.import(&data[..])?;
    a.put(&core.cas, blob).await?;
    let mut copy = append(
        1,
        Payload::BlobRef {
            id: blob,
            size: data.len() as u64,
        },
        now,
    );
    if let Msg::AppendClip { item, .. } = &mut copy {
        item.tags.push("secret".to_owned());
    }
    let ack = exchange(&mut writer, &copy).await?;
    let Msg::AppendAck {
        head_item_id: Some(id),
        ..
    } = ack
    else {
        anyhow::bail!("append")
    };
    async fn next(ws: &mut Socket) -> Result<Msg> {
        let frame = timeout(Duration::from_secs(3), ws.next())
            .await?
            .context("closed")??;
        Ok(Msg::decode(&frame.into_data())?)
    }
    core.changes(&next(&mut reader).await?)?;
    core.begin_download(blob, now)?;
    core.downloaded(id, blob)?;
    assert_eq!(core.text(id)?.as_deref(), Some("secret to forget"));
    let inline = append(2, Payload::Inline(b"inline secret".to_vec()), now);
    let Msg::AppendAck {
        head_item_id: Some(second),
        ..
    } = exchange(&mut writer, &inline).await?
    else {
        anyhow::bail!("inline")
    };
    core.changes(&next(&mut reader).await?)?;
    let purge = Msg::PurgeItems {
        item_ids: vec![id, second, id],
    };
    assert!(matches!(
        exchange(&mut writer, &purge).await?,
        Msg::PurgeAck { purged: 2, .. }
    ));
    let frame = next(&mut reader).await?;
    assert!(
        matches!(&frame,Msg::Changes{events,head_item_id:None,..} if events.len()==2 && events.iter().all(|e|e.item.is_none()))
    );
    core.changes(&frame)?;
    assert_eq!(core.head()?, None);
    assert_eq!(core.state()?.head_rev.0, 3);
    let db = rusqlite::Connection::open(client.join("client.db"))?;
    for table in ["client_items", "history_fts", "client_tags"] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))?,
            0
        );
    }
    let source = rusqlite::Connection::open(dir.join("server/server.db"))?;
    for c in [&db, &source] {
        assert_eq!(
            c.query_row("SELECT removed_seq FROM blob_roots", [], |r| r
                .get::<_, i64>(0))?,
            3
        );
    }
    assert!(matches!(
        exchange(
            &mut writer,
            &Msg::SyncSince {
                event_seq: EventSeq::ZERO,
                space_epoch: SpaceEpoch(1)
            }
        )
        .await?,
        Msg::SnapshotRequired { .. }
    ));
    assert_eq!(exchange(&mut writer, &copy).await?, ack);
    assert_eq!(
        source.query_row("SELECT count(*) FROM server_items", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    let future = now + 3_600_000;
    assert_eq!(server.maintain_at(future).await?, (1, 1));
    sc_core::collect(&client.join("client.db"), &core.cas, future)?;
    assert!(!core.cas.path(blob).exists());
    assert!(
        !sc_storage::Cas::new(dir.join("server/cas"))?
            .path(blob)
            .exists()
    );
    assert!(
        Msg::PurgeItems {
            item_ids: vec![id; 101]
        }
        .encode()
        .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn retention_is_opt_in_on_upgrade_and_protects_head_and_favorites() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("server");
    let bind = "127.0.0.1:0".parse()?;
    let server = run_server(&dir, bind).await?;
    let db = rusqlite::Connection::open(dir.join("server.db"))?;
    assert_eq!(
        db.query_row("SELECT enabled FROM space_policies", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    server.shutdown().await?;
    db.execute("DELETE FROM space_policies", [])?;
    let server = run_server(&dir, bind).await?;
    let t =
        Transport::new(pair(&server.pairing_uri(&server.address.to_string()).await?, "a").await?)?;
    let mut policy = t.policy().await?;
    assert!(!policy.enabled);
    let now = 100 * 86_400_000_i64;
    for n in 1..=8_u8 {
        let ts = if n <= 4 || n == 8 {
            0
        } else {
            now - 10 + i64::from(n)
        };
        db.execute("INSERT INTO server_items(space_id,item_id,record_rev,deleted,item_cbor,updated_at_ms,accessed_at_ms,pinned,starred)
            VALUES(?,?,?,?,x'',?,?,?,?)",rusqlite::params![t.credentials.space.0,[n;32],n,n==1 || n==7,ts,ts,n==3,n==4])?;
    }
    db.execute("UPDATE spaces SET event_seq=8,head_item_id=?", [[8_u8; 32]])?;
    let items = || {
        db.prepare("SELECT item_id FROM server_items ORDER BY item_id")?
            .query_map([], |r| Ok(r.get::<_, [u8; 32]>(0)?[0]))?
            .collect::<rusqlite::Result<Vec<_>>>()
    };
    server.maintain_at(now).await?;
    assert_eq!(items()?.len(), 8);
    policy.enabled = true;
    policy.max_items = 5;
    assert_eq!(
        t.set_policy(policy).await?.policy_rev,
        policy.policy_rev + 1
    );
    assert!(t.set_policy(policy).await.is_err());
    server.maintain_at(now).await?;
    assert_eq!(items()?, [3, 4, 5, 6, 7, 8]);
    let mut policy = t.policy().await?;
    policy.max_items = 4;
    t.set_policy(policy).await?;
    server.maintain_at(now).await?;
    assert_eq!(items()?, [3, 4, 6, 7, 8]);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM server_events WHERE device_id IS NULL",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        3
    );
    Ok(())
}

#[tokio::test]
async fn retention_age_is_bounded_even_when_below_the_item_limit() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("server");
    let server = run_server(&dir, "127.0.0.1:0".parse()?).await?;
    let db = rusqlite::Connection::open(dir.join("server.db"))?;
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<101)
        INSERT INTO server_items(space_id,item_id,record_rev,updated_at_ms,accessed_at_ms,item_cbor)
        SELECT space_id,CAST(printf('%032d',i) AS BLOB),i,0,0,x'' FROM n,spaces;
        UPDATE spaces SET event_seq=101;",
    )?;
    let count = || {
        db.query_row("SELECT count(*) FROM server_items", [], |r| {
            r.get::<_, i64>(0)
        })
    };
    let cutoff = 90_i64 * 86_400_000;
    server.maintain_at(cutoff - 1).await?;
    assert_eq!(count()?, 101);
    server.maintain_at(cutoff).await?;
    assert_eq!(count()?, 1);
    server.maintain_at(cutoff).await?;
    assert_eq!(count()?, 0);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM server_events WHERE device_id IS NULL",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        101
    );
    Ok(())
}
