use anyhow::{Context, Result};
use sc_client::{Client, Command, Credentials, Transport, pair};
use sc_core::ContentPolicy;
use sc_server::{Server, run_server};
use std::{path::Path, time::Duration};
use tokio::time::timeout;

async fn server(root: &Path) -> Result<Server> {
    run_server(root.join("server"), "127.0.0.1:0".parse()?).await
}

async fn device(server: &Server) -> Result<Credentials> {
    pair(
        &server.pairing_uri(&server.address.to_string()).await?,
        "test",
    )
    .await
}

async fn wait(client: &mut Client, check: impl Fn(&sc_client::Status) -> bool) -> Result<()> {
    let status = client.status.clone();
    let _ = timeout(Duration::from_secs(6), client.status.wait_for(check))
        .await
        .with_context(|| format!("timed out: {:?}", status.borrow()))??;
    Ok(())
}

async fn received(client: &mut Client, text: &str) -> Result<()> {
    let write = timeout(
        Duration::from_secs(5),
        client
            .writes
            .wait_for(|w| w.as_ref().is_some_and(|w| w.text == text)),
    )
    .await
    .with_context(|| format!("missing write: {:?}", client.status.borrow()))??
    .clone()
    .context("write")?;
    client
        .request(Command::Capture {
            text: write.text,
            sensitive: false,
            receipt: Some(write.receipt),
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn pinned_pairing_is_single_use_and_rate_limited() -> Result<()> {
    let root = tempfile::tempdir()?;
    let server = server(root.path()).await?;
    let uri = server.pairing_uri(&server.address.to_string()).await?;
    let wrong = uri.replace(&hex::encode(server.spki_sha256), &"00".repeat(32));
    assert!(pair(&wrong, "wrong").await.is_err());
    let mut creds = pair(&uri, "right").await?;
    creds.pin = [0; 32];
    assert!(Transport::new(creds)?.connect().await.is_err());
    for _ in 0..4 {
        assert!(
            pair(&uri, "again")
                .await
                .err()
                .context("reuse")?
                .to_string()
                .contains("401")
        );
    }
    assert!(
        device(&server)
            .await
            .err()
            .context("rate")?
            .to_string()
            .contains("429")
    );
    Ok(())
}

#[tokio::test]
async fn copy_text_and_blob_then_revoke() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let server = server(dir).await?;
    let (a, b) = (device(&server).await?, device(&server).await?);
    let admin = Transport::new(a.clone())?;
    let victim = Transport::new(b.clone())?;
    let mut alice = Client::start(&dir.join("a"), a, ContentPolicy::default())?;
    let mut bob = Client::start(&dir.join("b"), b.clone(), ContentPolicy::default())?;
    wait(&mut alice, |s| s.online).await?;
    wait(&mut bob, |s| s.online).await?;
    let long = "跨端中文同步🧪".repeat(3200);
    for (i, text) in ["A 你好 🌍", "B", "A 你好 🌍", &long]
        .into_iter()
        .enumerate()
    {
        alice
            .request(Command::Capture {
                text: text.into(),
                sensitive: false,
                receipt: None,
            })
            .await?;
        received(&mut bob, text).await?;
        if text == long {
            let page = bob.query(Default::default()).await?;
            assert_eq!(bob.status.borrow().history_revision, page.revision);
            assert!(
                page.rows
                    .iter()
                    .any(|r| r.preview.starts_with("跨端中文同步"))
            );
        }
        wait(&mut alice, |s| {
            s.pending == 0 && s.cursor.get() == i as i64 + 1
        })
        .await?;
        assert_eq!(bob.request(Command::Pull).await?, text);
        assert_eq!(bob.status.borrow().pending, 0);
    }
    let id = sc_model::BlobId::digest(long.as_bytes());
    assert!(admin.has(id).await?);
    for folder in ["server/cas", "a/client/cas", "b/client/cas"] {
        let path = sc_storage::Cas::new(dir.join(folder))?.path(id);
        assert_eq!(std::fs::read_to_string(path)?, long);
    }
    let db = rusqlite::Connection::open(dir.join("server/server.db"))?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM server_events", [], |r| r
            .get::<_, i64>(0))?,
        4
    );
    let item: Vec<u8> = db.query_row(
        "SELECT item_cbor FROM server_items ORDER BY record_rev DESC LIMIT 1",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(
        sc_core::text_blob(&sc_protocol::decode_item(&item)?),
        Some((id, long.len() as u64))
    );
    admin.revoke(b.device).await?;
    timeout(Duration::from_secs(2), wait(&mut bob, |s| !s.online)).await??;
    assert!(victim.connect().await.is_err());
    assert!(victim.has(id).await.is_err());
    Ok(())
}

#[tokio::test]
async fn reconnect_and_replay_multiple_pages() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let server = server(dir).await?;
    let (a, b) = (device(&server).await?, device(&server).await?);
    let mut alice = Client::start(&dir.join("a"), a, ContentPolicy::default())?;
    let mut bob = Client::start(&dir.join("b"), b.clone(), ContentPolicy::default())?;
    wait(&mut bob, |s| s.online).await?;
    alice.request(Command::Push("first".into())).await?;
    received(&mut bob, "first").await?;
    drop(bob);
    for n in 0..15 {
        alice
            .request(Command::Push(format!("{n} {}", "k".repeat(16000))))
            .await?;
    }
    wait(&mut alice, |s| s.cursor.get() == 16 && s.pending == 0).await?;
    let mut bob = Client::start(&dir.join("b"), b, ContentPolicy::default())?;
    wait(&mut bob, |s| s.online && s.cursor.get() == 16).await?;
    received(&mut bob, &format!("14 {}", "k".repeat(16000))).await?;
    assert_eq!(bob.request(Command::History).await?.lines().count(), 16);
    Ok(())
}

#[tokio::test]
async fn automatic_reconnect_keeps_pin_and_pending_copies() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let server = server(dir).await?;
    let address = server.address;
    let pin = server.spki_sha256;
    let (a, b) = (device(&server).await?, device(&server).await?);
    let mut alice = Client::start(&dir.join("a"), a, ContentPolicy::default())?;
    let mut bob = Client::start(&dir.join("b"), b, ContentPolicy::default())?;
    wait(&mut alice, |s| s.online).await?;
    wait(&mut bob, |s| s.online).await?;
    server.shutdown().await?;
    wait(&mut alice, |s| !s.online).await?;
    wait(&mut bob, |s| !s.online).await?;
    alice.request(Command::Push("queued".into())).await?;
    let server = run_server(dir.join("server"), address).await?;
    assert_eq!(server.spki_sha256, pin);
    // A retries on backoff. B gets an explicit wake/network-change notification.
    bob.request(Command::Wake).await?;
    received(&mut bob, "queued").await?;
    wait(&mut alice, |s| {
        s.online && s.pending == 0 && s.cursor.get() == 1
    })
    .await?;
    alice.request(Command::Wake).await?;
    // A control roundtrip drains the wake Ping/Pong before we cross its deadline.
    alice.request(Command::Push("after wake".into())).await?;
    received(&mut bob, "after wake").await?;
    wait(&mut alice, |s| {
        s.online && s.pending == 0 && s.cursor.get() == 2
    })
    .await?;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(3)).await;
    tokio::time::resume();
    alice.request(Command::History).await?;
    assert!(alice.status.borrow().online);
    Ok(())
}

#[tokio::test]
async fn short_text_passes_an_active_chunk_upload_on_the_same_actor() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let server = server(root).await?;
    let mut alice = Client::start(&root.join("a"), device(&server).await?, Default::default())?;
    let mut bob = Client::start(&root.join("b"), device(&server).await?, Default::default())?;
    wait(&mut alice, |s| s.online).await?;
    wait(&mut bob, |s| s.online).await?;
    let file = root.join("large");
    std::fs::File::create(&file)?.set_len(11 * 524288)?;
    let completing = server.complete_upload().arm();
    alice.request(Command::PushFile(file)).await?;
    let resume = timeout(Duration::from_secs(6), completing).await??;
    let db = rusqlite::Connection::open(root.join("server/server.db"))?;
    assert!(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM uploads WHERE completed=0)",
        [],
        |r| r.get::<_, bool>(0)
    )?);
    alice.request(Command::Push("urgent".into())).await?;
    received(&mut bob, "urgent").await?;
    drop(resume);
    wait(&mut alice, |s| s.pending == 0 && s.cursor.get() == 2).await?;
    wait(&mut bob, |s| s.cursor.get() == 2).await?;
    assert_eq!(bob.request(Command::Pull).await?, "urgent");
    assert_eq!(bob.status.borrow().head_rev.0, 1);
    let event: Vec<u8> = db.query_row(
        "SELECT event_cbor FROM server_events WHERE event_seq=1",
        [],
        |r| r.get(0),
    )?;
    let sc_protocol::WireMessage::Changes { events, .. } =
        sc_protocol::WireMessage::decode(&event)?
    else {
        anyhow::bail!("missing first event")
    };
    assert_eq!(
        events[0]
            .item
            .as_ref()
            .context("first event")?
            .representations[0]
            .mime,
        sc_model::Mime::Text
    );
    Ok(())
}

#[tokio::test]
async fn history_mutations_conflicts_and_live_activation() -> Result<()> {
    use sc_model::*;
    let root = tempfile::tempdir()?;
    let server = server(root.path()).await?;
    let mut a = Client::start(
        &root.path().join("a"),
        device(&server).await?,
        ContentPolicy::default(),
    )?;
    let mut b = Client::start(
        &root.path().join("b"),
        device(&server).await?,
        ContentPolicy::default(),
    )?;
    wait(&mut a, |s| s.online).await?;
    wait(&mut b, |s| s.online).await?;
    a.request(Command::Rich {
        text: "中文剪贴板".into(),
        html: "<b>中文剪贴板</b>".into(),
    })
    .await?;
    wait(&mut a, |s| s.cursor.get() == 1).await?;
    let id = a.status.borrow().head.context("head")?;
    a.request(Command::Push("other".into())).await?;
    wait(&mut a, |s| s.cursor.get() == 2).await?;
    let patch = |expected_record_rev, deleted| Command::Patch {
        item_id: id,
        expected_record_rev,
        patch: RecordPatch {
            title: Some("笔记".into()),
            tags: Some(vec![" 标签 ".into(), "标签".into()]),
            starred: Some(true),
            pinned: Some(true),
            deleted: Some(deleted),
        },
    };
    a.request(patch(1, false)).await?;
    wait(&mut b, |s| s.cursor.get() == 3).await?;
    let query = HistoryQuery {
        filter: HistoryFilter {
            starred: Some(true),
            pinned: Some(true),
            tag: Some("标签".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let row = b.query(query.clone()).await?.rows.remove(0);
    assert_eq!(row.title.as_deref(), Some("笔记"));
    assert_eq!(row.tags, ["标签"]);
    let conflict = b
        .request(patch(1, true))
        .await
        .expect_err("409")
        .to_string();
    assert!(conflict.contains("409") && conflict.contains("record_rev=3"));
    a.request(patch(3, true)).await?;
    wait(&mut b, |s| s.cursor.get() == 4).await?;
    assert!(b.query(query.clone()).await?.rows.is_empty());
    a.request(patch(4, false)).await?;
    wait(&mut b, |s| s.cursor.get() == 5).await?;
    assert_eq!(b.query(query).await?.rows[0].record_rev, 5);
    let activate = |rev| Command::Activate {
        item_id: id,
        expected_head_rev: Some(rev),
        plain_text_only: true,
    };
    a.request(activate(2)).await?;
    wait(&mut b, |s| s.cursor.get() == 6 && s.head == Some(id)).await?;
    received(&mut b, "中文剪贴板").await?;
    assert_eq!(b.status.borrow().head_rev.0, 3);
    assert!(
        a.writes
            .borrow()
            .as_ref()
            .context("explicit activation")?
            .activated
    );
    assert!(
        !b.writes
            .borrow()
            .as_ref()
            .context("remote change")?
            .activated
    );
    assert!(
        a.writes
            .borrow()
            .as_ref()
            .context("plain write")?
            .html
            .is_none()
    );
    assert!(
        b.writes
            .borrow()
            .as_ref()
            .context("rich write")?
            .html
            .is_some()
    );
    assert!(
        a.request(activate(2))
            .await
            .expect_err("409")
            .to_string()
            .contains("409")
    );
    Ok(())
}

#[tokio::test]
async fn directory_head_survives_client_restart() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let server = server(root).await?;
    let mut a = Client::start(&root.join("a"), device(&server).await?, Default::default())?;
    let mut b = Client::start(&root.join("b"), device(&server).await?, Default::default())?;
    wait(&mut a, |s| s.online).await?;
    wait(&mut b, |s| s.online).await?;
    let dir = root.join("source");
    std::fs::create_dir_all(dir.join("folder"))?;
    std::fs::write(dir.join("folder/test"), b"hello")?;
    a.request(Command::PushDir(dir)).await?;
    wait(&mut b, |s| s.head.is_some()).await?;
    let dest = root.join("dest");
    b.request(Command::PullDir(dest.clone())).await?;
    assert_eq!(std::fs::read(dest.join("folder/test"))?, b"hello");
    drop(b);
    server.shutdown().await?;
    let mut db = sc_storage::open(root.join("b/client.db"))?;
    assert_eq!(sc_storage::mark(&mut db, i64::MAX)?, 0);
    assert_eq!(
        db.query_row("SELECT count(*) FROM blob_edges", [], |r| r
            .get::<_, i64>(0))?,
        2
    );
    Ok(())
}
