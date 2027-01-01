use super::*;
use sc_server::{Server, run_server};

async fn device(server: &Server) -> Result<Credentials> {
    crate::pair(
        &server.pairing_uri(&server.address.to_string()).await?,
        "test",
    )
    .await
}

async fn wait(client: &mut Client, check: impl Fn(&Status) -> bool) -> Result<()> {
    let status = client.status.clone();
    let _ = timeout(Duration::from_secs(6), client.status.wait_for(check))
        .await
        .with_context(|| format!("timed out: {:?}", status.borrow()))??;
    Ok(())
}

#[tokio::test]
async fn offline_history_and_pending_fence_survive_real_outage() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path();
    let server = run_server(dir.join("server"), "127.0.0.1:0".parse()?).await?;
    let addr = server.address;
    let (a, b) = (device(&server).await?, device(&server).await?);
    let mut alice = Client::start(&dir.join("a"), a.clone(), ContentPolicy::default())?;
    let mut bob = Client::start(&dir.join("b"), b.clone(), ContentPolicy::default())?;
    wait(&mut alice, |s| s.online).await?;
    wait(&mut bob, |s| s.online).await?;
    alice.request(Command::Push("old".into())).await?;
    let write = timeout(
        Duration::from_secs(5),
        bob.writes
            .wait_for(|w| w.as_ref().is_some_and(|w| w.text == "old")),
    )
    .await??
    .clone()
    .context("old clipboard write")?;
    bob.request(Command::Capture {
        text: write.text,
        sensitive: false,
        receipt: Some(write.receipt),
    })
    .await?;
    wait(&mut alice, |s| s.pending == 0 && s.cursor.get() == 1).await?;
    server.shutdown().await?;
    wait(&mut alice, |s| !s.online).await?;
    wait(&mut bob, |s| !s.online).await?;
    drop(bob);
    // Inject the capture time just beyond the offline live window. Keep the
    // real outage, actor queue, durable outbox and reconnect on the wire.
    alice
        .request_at(Command::Push("offline".into()), now() + 15_001)
        .await?;
    wait(&mut alice, |s| s.pending == 1).await?;
    // Keep A stopped while B publishes the new head, then restore the durable fence.
    let creds = rusqlite::Connection::open(dir.join("a/client.db"))?;
    assert!(
        !creds.query_row("SELECT is_live FROM pending_ops", [], |r| r
            .get::<_, bool>(0))?
    );
    drop(alice);
    let _server = run_server(dir.join("server"), addr).await?;
    let mut bob = Client::start(&dir.join("b"), b, ContentPolicy::default())?;
    let online = "在线".repeat(12000);
    bob.request(Command::Push(online.clone())).await?;
    wait(&mut bob, |s| {
        s.online && s.pending == 0 && s.head_rev.0 == 2
    })
    .await?;
    let mut alice = Client::start(&dir.join("a"), a, ContentPolicy::default())?;
    wait(&mut alice, |s| {
        s.online && s.cursor.get() == 3 && s.pending == 0
    })
    .await?;
    wait(&mut bob, |s| s.cursor.get() == 3).await?;
    assert_eq!(alice.status.borrow().notice, Some(Notice::HistoryOnly));
    assert_eq!(bob.request(Command::Pull).await?, online);
    assert_eq!(alice.request(Command::Pull).await?, online);
    assert_eq!(bob.status.borrow().head_rev.0, 2);
    assert!(bob.request(Command::History).await?.contains("offline"));
    assert!(alice.writes.borrow().is_none());
    Ok(())
}

#[tokio::test]
async fn slow_file_capture_cannot_reclaim_head_after_clock_clamp() -> Result<()> {
    use std::io::Write as _;
    let dir = tempfile::tempdir()?;
    let server = run_server(dir.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let mut client = Client::start(
        &dir.path().join("client"),
        device(&server).await?,
        Default::default(),
    )?;
    wait(&mut client, |s| s.online).await?;
    let (input, mut output) = std::io::pipe()?;
    #[cfg(unix)]
    let input = std::os::fd::OwnedFd::from(input);
    #[cfg(windows)]
    let input = std::os::windows::io::OwnedHandle::from(input);
    let source = client.clone();
    let file = Command::SubmitFile(
        input.into(),
        "application/octet-stream".into(),
        "slow.bin".into(),
    );
    // Both timestamps fall outside the server's 5s lower bound. A live
    // append arriving second would win on the server's sequence tie-break.
    let start = now() - 12_000;
    let slow = source.request_at(file, start);
    tokio::pin!(slow);
    assert!(futures_util::poll!(&mut slow).is_pending());
    client
        .request_at(Command::Push("newer".into()), start + 1000)
        .await?;
    wait(&mut client, |s| s.cursor.get() == 1 && s.pending == 0).await?;
    let head = client.status.borrow().head;
    tokio::task::spawn_blocking(move || output.write_all(&vec![42; BLOB_LIMIT + 1])).await??;
    slow.await?;
    wait(&mut client, |s| s.cursor.get() == 2 && s.pending == 0).await?;
    assert_eq!(client.status.borrow().head, head);
    assert_eq!(client.status.borrow().head_rev, HeadRev(1));
    assert_eq!(client.status.borrow().notice, Some(Notice::HistoryOnly));
    assert_eq!(client.request(Command::Pull).await?, "newer");
    assert!(
        client
            .query(Default::default())
            .await?
            .rows
            .iter()
            .any(|row| row.kind == sc_model::HistoryKind::File)
    );
    Ok(())
}

#[tokio::test]
async fn historical_image_download_is_rooted_and_missing_sealed_blob_recovers() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let server = run_server(dir.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let mut a = Client::start(
        &dir.path().join("a"),
        device(&server).await?,
        Default::default(),
    )?;
    wait(&mut a, |s| s.online).await?;
    let bytes = include_bytes!("../../../../tests/4k.png");
    let blob = BlobId::digest(bytes);
    a.request(Command::Image(Image {
        mime: Mime::Png,
        bytes: bytes.as_slice().into(),
    }))
    .await?;
    wait(&mut a, |s| s.cursor.get() == 1 && s.pending == 0).await?;
    let image = a.status.borrow().head.context("image head")?;
    a.request(Command::Push("next".into())).await?;
    wait(&mut a, |s| s.cursor.get() == 2 && s.pending == 0).await?;
    let root = dir.path().join("b");
    let mut b = Client::start(&root, device(&server).await?, Default::default())?;
    wait(&mut b, |s| s.online && s.cursor.get() == 2).await?;
    assert!(!b.cas.path(blob).exists());
    let (_, path) = b.image_source(image).await?;
    assert_eq!(std::fs::read(&path)?, bytes);
    let db = rusqlite::Connection::open(root.join("client.db"))?;
    assert!(db.query_row("SELECT EXISTS(SELECT 1 FROM blob_roots JOIN blobs USING(blob_id) WHERE owner=?1 AND blob_id=?2 AND state=1)", rusqlite::params![image.0, blob.0], |r| r.get::<_, bool>(0))?);
    // Move away the read-only file without changing its attributes.
    std::fs::rename(&path, root.join("lost.png"))?;
    let remote = sc_storage::Cas::new(dir.path().join("server/cas"))?.path(blob);
    let saved = dir.path().join("unavailable.png");
    std::fs::rename(&remote, &saved)?;
    b.request(Command::Activate {
        item_id: image,
        expected_head_rev: None,
        plain_text_only: false,
    })
    .await?;
    // A failed repair must not drive a WSS reconnect/GET loop. A wake
    // retries the same durable Head once the server copy is available.
    wait(&mut b, |s| {
        s.error.as_ref().is_some_and(|e| e.contains("404"))
    })
    .await?;
    assert!(
        b.status.borrow().online,
        "missing CAS data tore down the control connection"
    );
    assert!(!path.exists());
    std::fs::rename(saved, remote)?;
    b.request(Command::Wake).await?;
    let _ = timeout(
        Duration::from_secs(4),
        b.writes
            .wait_for(|w| w.as_ref().is_some_and(|w| w.image.is_some())),
    )
    .await??;
    assert_eq!(std::fs::read(path)?, bytes);
    Ok(())
}

#[tokio::test]
async fn bounded_sync_once_replays_and_releases_the_sleeping_connection() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let server = run_server(root.join("server"), "127.0.0.1:0".parse()?).await?;
    let mut host = Client::start(
        &root.join("host"),
        device(&server).await?,
        Default::default(),
    )?;
    let mut sleeper = Client::start_plain(
        &root.join("sleeper"),
        device(&server).await?,
        Default::default(),
        false,
        false,
    )?;
    sleeper.request(Command::Screen(false)).await?;
    for i in 1..=2 {
        host.request(Command::Push(format!("copy {i}"))).await?;
        wait(&mut host, |s| s.cursor.get() == i && s.pending == 0).await?;
        sleeper.sync_once(Duration::from_secs(5)).await?;
        wait(&mut sleeper, |s| !s.online && s.cursor.get() == i).await?;
        assert_eq!(sleeper.request(Command::Pull).await?, format!("copy {i}"));
    }
    assert!(sleeper.sync_once(Duration::ZERO).await.is_err());
    host.sync_once(Duration::from_secs(5)).await?;
    assert!(host.status.borrow().online);
    Ok(())
}

#[tokio::test]
async fn clipboard_paths_require_opt_in_and_a_current_head_and_generation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let server = run_server(root.join("server"), "127.0.0.1:0".parse()?).await?;
    let mut sender = Client::start(
        &root.join("sender"),
        device(&server).await?,
        Default::default(),
    )?;
    let mut receiver = Client::start(
        &root.join("receiver"),
        device(&server).await?,
        Default::default(),
    )?;
    wait(&mut sender, |s| s.online).await?;
    wait(&mut receiver, |s| s.online).await?;
    let dir = root.join("source");
    std::fs::create_dir(&dir)?;
    let path = dir.join("hello.txt");
    std::fs::write(&path, b"hello")?;
    let copy_file = || Command::CapturePath(path.clone());
    let copy_dir = || Command::CapturePath(dir.clone());
    sender.request(copy_file()).await?;
    let mut limits = Limits {
        max_file_bytes: 4,
        max_depth: 0,
        ..Default::default()
    };
    sender.configure_files(Some(limits));
    sender.request(copy_file()).await?;
    limits.max_file_bytes = 5;
    sender.configure_files(Some(limits));
    sender.request(copy_dir()).await?;
    assert_eq!(sender.status.borrow().pending, 0);
    assert_eq!(sender.status.borrow().cursor, EventSeq::ZERO);
    assert!(!sender.cas.path(BlobId::digest(b"hello")).exists());
    receiver.configure_files(Some(limits));
    sender.request(copy_file()).await?;
    wait(&mut sender, |s| s.pending == 0 && s.cursor.get() == 1).await?;
    assert!(
        sender.writes.borrow().is_none(),
        "local copy must not be rewritten"
    );
    let mut offer = timeout(
        Duration::from_secs(5),
        receiver.writes.wait_for(|v| v.is_some()),
    )
    .await??
    .as_ref()
    .and_then(|w| w.file.clone())
    .context("file write")?;
    let _lease = receiver.receive_file(&mut offer).await?;
    assert_eq!(std::fs::read(&offer.path)?, b"hello");
    assert!(receiver.current_file(&offer));
    receiver.clipboard_changed();
    assert!(
        !receiver.current_file(&offer),
        "late publication after local copy"
    );
    let before = receiver.status.borrow().cursor;
    receiver
        .request(Command::CapturePath(offer.path.clone()))
        .await?;
    assert_eq!(receiver.status.borrow().pending, 0);
    assert_eq!(receiver.status.borrow().cursor, before);
    limits.max_depth = 1;
    limits.max_entries = 1;
    limits.max_total_bytes = 5;
    sender.configure_files(Some(limits));
    receiver.configure_files(Some(Limits {
        max_total_bytes: 4,
        ..limits
    }));
    sender.request(copy_dir()).await?;
    timeout(Duration::from_secs(5), receiver.writes.changed()).await??;
    let mut over = receiver
        .writes
        .borrow_and_update()
        .as_ref()
        .and_then(|w| w.file.clone())
        .context("oversized directory")?;
    assert!(over.directory);
    assert!(receiver.receive_file(&mut over).await.is_err());
    receiver.configure_files(Some(limits));
    std::fs::write(&path, b"world")?;
    sender.request(copy_dir()).await?;
    timeout(Duration::from_secs(5), receiver.writes.changed()).await??;
    let mut folder = receiver
        .writes
        .borrow_and_update()
        .as_ref()
        .and_then(|w| w.file.clone())
        .context("directory")?;
    let _folder = receiver.receive_file(&mut folder).await?;
    assert_eq!(std::fs::read(folder.path.join("hello.txt"))?, b"world");
    assert!(receiver.current_file(&folder));
    sender.request(Command::Push("new head".into())).await?;
    wait(&mut receiver, |s| s.cursor.get() == 4).await?;
    assert!(
        !receiver.current_file(&folder),
        "late publication after remote change"
    );
    assert_eq!(std::fs::read(path)?, b"world");
    Ok(())
}

#[test]
fn startup_removes_only_real_receive_directories_in_private_staging() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let staging = root.join("staging");
    sc_storage::private_dir(&staging)?;
    let abandoned = staging.join("syncclip-receive-abandoned");
    std::fs::create_dir_all(abandoned.join("nested"))?;
    std::fs::write(abandoned.join("nested/file"), b"cache")?;
    let other = staging.join("other");
    std::fs::create_dir(&other)?;
    let regular = staging.join("syncclip-receive-file");
    std::fs::write(&regular, b"keep")?;
    #[cfg(unix)]
    std::os::unix::fs::symlink(&other, staging.join("syncclip-receive-symlink"))?;
    Clipboard::new(root, false)?;
    assert!(!abandoned.exists());
    assert!(other.is_dir());
    assert_eq!(std::fs::read(regular)?, b"keep");
    #[cfg(unix)]
    {
        assert!(staging.join("syncclip-receive-symlink").is_symlink());
        let alias = root.join("alias");
        std::fs::create_dir(&alias)?;
        std::fs::create_dir(&abandoned)?;
        std::os::unix::fs::symlink(&staging, alias.join("staging"))?;
        assert!(Clipboard::new(&alias, false).is_err());
        assert!(abandoned.is_dir());
    }
    Ok(())
}

#[tokio::test]
async fn provider_admission_transient_origins_and_lru_refetch() -> Result<()> {
    use std::io::{Seek, Write};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let server = run_server(root.join("server"), "127.0.0.1:0".parse()?).await?;
    let mut a = Client::start(&root.join("a"), device(&server).await?, Default::default())?;
    let mut b = Client::start_plain(
        &root.join("b"),
        device(&server).await?,
        Default::default(),
        false,
        false,
    )?;
    b.set_media_policy(MediaPolicy {
        max_auto_download_bytes: 10,
    })
    .await?;
    b.request(Command::Network(true)).await?;
    wait(&mut a, |s| s.online).await?;
    wait(&mut b, |s| s.online).await?;
    let submit = |bytes: &[u8], origin| -> Result<Command> {
        let mut f = tempfile::tempfile()?;
        f.write_all(bytes)?;
        f.rewind()?;
        Ok(Command::SubmitProvider(
            f,
            "image/gif".into(),
            "shot.gif".into(),
            origin,
        ))
    };
    for bytes in [b"".as_slice(), b"broken header", b"GIF89a\0\0\x01\0"] {
        assert!(
            a.request(submit(bytes, CaptureOrigin::Clipboard)?)
                .await
                .is_err()
        );
    }
    assert_eq!(a.status.borrow().pending, 0);
    assert!(a.query(Default::default()).await?.rows.is_empty());
    let bytes = b"GIF89a\x02\0\x02\0private body";
    // Force a rollback after successful admission. The following screenshot
    // with the very same digest must still get its own reservation.
    let db = rusqlite::Connection::open(root.join("a/client.db"))?;
    db.execute_batch("CREATE TRIGGER reject_capture BEFORE INSERT ON pending_ops BEGIN SELECT raise(ABORT,'rejected'); END;")?;
    assert!(
        a.request(submit(bytes, CaptureOrigin::Clipboard)?)
            .await
            .is_err()
    );
    db.execute_batch("DROP TRIGGER reject_capture")?;
    assert_eq!(a.status.borrow().pending, 0);
    assert!(a.query(Default::default()).await?.rows.is_empty());
    let blob = BlobId::digest(bytes);
    a.request(submit(bytes, CaptureOrigin::Screenshot)?).await?;
    a.request(submit(bytes, CaptureOrigin::Clipboard)?).await?;
    wait(&mut b, |s| s.cursor.get() == 1).await?;
    wait(&mut a, |s| s.cursor.get() == 1).await?;
    let id = b.status.borrow().head.context("head")?;
    b.request(Command::Wake).await?;
    assert!(!b.cas.path(blob).exists());
    assert_eq!(b.transport.get_count.load(Ordering::Acquire), 0);
    assert!(a.writes.borrow().is_none() && b.writes.borrow().is_none());
    assert_eq!(a.status.borrow().pending, 0);
    let fetch = b.start_media_fetch(id).await?;
    fetch.wait().await?;
    assert_eq!(b.transport.get_count.load(Ordering::Acquire), 1);
    assert_eq!(std::fs::read(b.cas.path(blob))?, bytes);
    a.request(Command::SubmitOtp("017283".into())).await?;
    wait(&mut a, |s| s.cursor.get() == 2).await?;
    wait(&mut b, |s| s.cursor.get() == 2).await?;
    assert!(a.writes.borrow().is_none());
    assert_eq!(b.request(Command::Pull).await?, "017283");
    assert_eq!(a.trim_cache(0).await?.bytes, 0, "acknowledged screenshot");
    // A cancelled cache hit must not renew the old upload grace period.
    drop(b.start_media_fetch(id).await?);
    let one = b.open_media(id, blob).await?;
    let two = b.open_media(id, blob).await?;
    assert_eq!(b.trim_cache(0).await?.bytes, bytes.len() as u64);
    drop(one);
    assert_eq!(b.trim_cache(0).await?.bytes, bytes.len() as u64);
    let mut exported = Vec::new();
    two.copy_to(&mut exported)?;
    assert_eq!(exported, bytes);
    assert_eq!(b.trim_cache(0).await?.bytes, 0);
    assert!(!b.cas.path(blob).exists());
    assert_eq!(b.describe(id).await?.representations[0].mime, Mime::Gif);
    b.start_media_fetch(id).await?.wait().await?;
    assert_eq!(b.transport.get_count.load(Ordering::Acquire), 2);
    assert_eq!(std::fs::read(b.cas.path(blob))?, bytes);
    assert_eq!(
        b.cache_stats().await?.cas_max_bytes,
        sc_core::DESKTOP_CAS_MAX_BYTES
    );
    let revision = b.status.borrow().history_revision;
    b.set_cas_max_bytes(0).await?;
    wait(&mut b, |s| s.history_revision > revision).await?;
    assert!(!b.cas.path(blob).exists());
    a.request(Command::Network(false)).await?;
    wait(&mut a, |s| !s.online).await?;
    assert!(
        a.request(Command::SubmitOtp("111111".into()))
            .await
            .is_err()
    );
    assert!(
        a.request(submit(bytes, CaptureOrigin::Screenshot)?)
            .await
            .is_err()
    );
    assert_eq!(a.status.borrow().pending, 0);
    a.clear_recent_images();
    a.ignore_saved_image(blob.0);
    a.request(submit(bytes, CaptureOrigin::Clipboard)?).await?;
    assert_eq!(a.status.borrow().pending, 0);
    Ok(())
}

#[tokio::test]
async fn desktop_offers_and_delivers_media_above_the_mobile_cap() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let server = run_server(root.join("server"), "127.0.0.1:0".parse()?).await?;
    let mut a = Client::start(
        &root.join("sender"),
        device(&server).await?,
        Default::default(),
    )?;
    let mut b = Client::start(
        &root.join("desktop"),
        device(&server).await?,
        Default::default(),
    )?;
    b.configure_files(Some(Limits {
        max_file_bytes: 16 * 1024 * 1024,
        ..Default::default()
    }));
    wait(&mut a, |s| s.online).await?;
    wait(&mut b, |s| s.online).await?;
    let path = root.join("large.bin");
    let size = 5 * 1024 * 1024 + 1;
    std::fs::File::create(&path)?.set_len(size)?;
    a.request(Command::PushFile(path)).await?;
    wait(&mut b, |s| s.cursor.get() == 1).await?;
    let offer = timeout(Duration::from_secs(3), b.writes.wait_for(|v| v.is_some()))
        .await??
        .as_ref()
        .and_then(|write| write.file.clone())
        .context("desktop offer")?;
    assert_eq!(offer.path, PathBuf::from("large.bin"));
    assert_eq!(b.transport.get_count.load(Ordering::Acquire), 0);
    let mut bytes = include_bytes!("../../../../tests/4k.png").to_vec();
    bytes.resize(size as usize, 42);
    a.request(Command::Image(Image {
        mime: Mime::Png,
        bytes: bytes.clone().into(),
    }))
    .await?;
    let write = timeout(
        Duration::from_secs(6),
        b.writes
            .wait_for(|w| w.as_ref().is_some_and(|w| w.image.is_some())),
    )
    .await??;
    let image = write
        .as_ref()
        .and_then(|w| w.image.as_ref())
        .context("desktop image")?;
    assert_eq!(image.bytes.as_ref(), bytes);
    drop(write);
    assert_eq!(b.transport.get_count.load(Ordering::Acquire), 1);
    b.set_media_policy(MediaPolicy {
        max_auto_download_bytes: 0,
    })
    .await?;
    let path = root.join("still-offered.bin");
    std::fs::File::create(&path)?.set_len(size + 1)?;
    a.request(Command::PushFile(path)).await?;
    let _offer = timeout(
        Duration::from_secs(5),
        b.writes
            .wait_for(|w| w.as_ref().is_some_and(|w| w.file.is_some())),
    )
    .await??;
    Ok(())
}

#[tokio::test]
async fn online_upload_serializes_otp_and_drops_the_queue_on_disconnect() -> Result<()> {
    use std::io::{Seek, Write};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let server = run_server(root.join("server"), "127.0.0.1:0".parse()?).await?;
    let mut sender = Client::start(
        &root.join("sender"),
        device(&server).await?,
        Default::default(),
    )?;
    let mut receiver = Client::start(
        &root.join("receiver"),
        device(&server).await?,
        Default::default(),
    )?;
    wait(&mut sender, |s| s.online).await?;
    wait(&mut receiver, |s| s.online).await?;
    for disconnect in [false, true] {
        let mut file = tempfile::tempfile()?;
        file.write_all(b"GIF89a\x01\0\x01\0")?;
        file.write_all(&[u8::from(disconnect)])?;
        file.set_len(6 * 1024 * 1024)?;
        file.rewind()?;
        let completing = server.complete_upload().arm();
        let a = sender.clone();
        let shot = tokio::spawn(async move {
            a.request(Command::SubmitProvider(
                file,
                "image/gif".into(),
                "shot.gif".into(),
                CaptureOrigin::Screenshot,
            ))
            .await
        });
        let resume = timeout(Duration::from_secs(6), completing).await??;
        let b = sender.clone();
        let otp = b.request(Command::SubmitOtp("107321".into()));
        tokio::pin!(otp);
        assert!(futures_util::poll!(&mut otp).is_pending());
        sender.request(Command::History).await?;
        assert!(
            futures_util::poll!(&mut otp).is_pending(),
            "OTP must wait for screenshot"
        );
        assert_eq!(sender.status.borrow().pending, 0);
        if disconnect {
            // One upload and seven OTPs fill the connection-local queue.
            let mut rest = Vec::new();
            for n in 0..6 {
                let mut queued = Box::pin(b.request(Command::SubmitOtp(format!("00345{n}"))));
                assert!(futures_util::poll!(queued.as_mut()).is_pending());
                rest.push(queued);
            }
            assert!(
                timeout(
                    Duration::from_secs(2),
                    b.request(Command::SubmitOtp("000000".into()))
                )
                .await?
                .is_err()
            );
            sender.request(Command::Network(false)).await?;
            assert!(timeout(Duration::from_secs(3), shot).await??.is_err());
            assert!(timeout(Duration::from_secs(3), otp).await?.is_err());
            for queued in rest {
                assert!(timeout(Duration::from_secs(2), queued).await?.is_err());
            }
            drop(resume);
            sender.request(Command::Network(true)).await?;
            wait(&mut sender, |s| s.online).await?;
            sender.sync_once(Duration::from_secs(3)).await?;
            assert_eq!(sender.status.borrow().cursor.get(), 2);
        } else {
            drop(resume);
            timeout(Duration::from_secs(6), shot).await???;
            timeout(Duration::from_secs(6), otp).await??;
            wait(&mut receiver, |s| s.cursor.get() == 2).await?;
            assert_eq!(receiver.request(Command::Pull).await?, "107321");
            wait(&mut sender, |s| s.cursor.get() == 2).await?;
            assert!(sender.writes.borrow().is_none());
        }
    }
    assert_eq!(sender.status.borrow().pending, 0);
    Ok(())
}
