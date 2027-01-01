use super::*;
use sc_core::vault::LocalVaultKey;
use serde_json::{Value, json};
use zeroize::Zeroizing;

fn request(value: Value) -> Result<Value> {
    Ok(serde_json::from_str(&ui::control(&value.to_string())?)?)
}
fn invite(ep: &str) -> Result<String> {
    let response = request(json!({"IssueInvitation": {"endpoint":ep}}))?;
    Ok(response["Invitation"]["uri"]
        .as_str()
        .context("missing invite")?
        .to_owned())
}

struct Hardware(u8);
impl OsKeystore for Hardware {
    fn store(&self, key: &[u8; 32]) -> Result<Vec<u8>> {
        LocalVaultKey::from_bytes(Zeroizing::new([self.0; 32])).seal(b"test device", key)
    }
    fn load(&self, handle: &[u8]) -> Result<LocalVaultKey> {
        let bytes =
            LocalVaultKey::from_bytes(Zeroizing::new([self.0; 32])).open(b"test device", handle)?;
        Ok(LocalVaultKey::from_bytes(Zeroizing::new(
            bytes.as_slice().try_into()?,
        )))
    }
}

fn assert_fd_export(item: &str, expected: &[u8]) -> Result<()> {
    use std::io::Read;
    let (read, write) = rustix::pipe::pipe()?;
    let mut reader = File::from(read);
    let mut result = vec![0; expected.len()];
    let id = std::ffi::CString::new(item)?;
    let writer =
        std::thread::spawn(move || sc_android_export_blob_to_fd(id.as_ptr(), write.into_raw_fd()));
    reader.read_exact(&mut result)?;
    assert_eq!(reader.read(&mut [0])?, 0);
    assert!(writer.join().expect("fd writer"));
    assert_eq!(result, expected);
    Ok(())
}

#[test]
fn encrypted_pair_slots_media_approval_rotation_and_recovery() -> Result<()> {
    let _serial = ENGINE_TEST.lock().expect("engine");
    let tmp = tempfile::tempdir()?;
    let rt = runtime()?;
    let server = rt.block_on(sc_server::run_encrypted(
        tmp.path().join("server"),
        "127.0.0.1:0".parse()?,
    ))?;
    let ep = server.address.to_string();
    let (owner, member) = (tmp.path().join("owner"), tmp.path().join("member"));
    let admin = || init(owner.display().to_string(), String::new());
    let joiner = || init(member.display().to_string(), String::new());
    let os = Hardware(3);
    admin()?;
    let uri = rt.block_on(server.pairing_uri(&ep))?;
    assert!(vault::pair(&uri, true, "", &[], Some(&os)).is_err());
    vault::pair(&uri, true, "", b"first", Some(&os))?;
    wait(|| active().is_ok_and(|e| e.client.status.borrow().online))?;
    let summary = active()?.summary()?;
    assert!(summary.sole_admin && summary.has_os_slot && summary.has_passphrase_slot);
    let recovery = active()?.recovery_code()?;
    assert!(recovery.starts_with("scvault1"));
    let uri = invite(&ep)?;
    assert!(sc_protocol::PairingUri::parse(&uri)?.admin.is_some());
    let image = &[
        b"GIF89a\x02\x00\x02\x00".as_slice(),
        &b"private image body".repeat(60_000),
    ]
    .concat()[..];
    let mut file = tempfile::tempfile()?;
    use std::io::Seek;
    file.write_all(image)?;
    file.rewind()?;
    submit_fd(file, "image/gif".into(), "secret.gif".into())?;
    wait(|| active().is_ok_and(|e| e.client.status.borrow().cursor.get() == 1))?;
    let id = active()?.client.status.borrow().head.context("image")?;
    assert_eq!(&**image_bytes(&hex::encode(id.0))?, image);
    assert_fd_export("", image)?;
    let mut duplicate = tempfile::tempfile()?;
    duplicate.write_all(image)?;
    duplicate.rewind()?;
    submit_provider(
        duplicate,
        "image/gif".into(),
        "duplicate.gif".into(),
        sc_core::CaptureOrigin::Clipboard,
    )?;
    assert_eq!(
        request(json!({"RecentItems":10}))?["RecentItems"]
            .as_array()
            .expect("recent")
            .len(),
        1
    );
    assert_eq!(active()?.client.status.borrow().pending, 0);
    request(json!({"SetEndpoint":ep}))?;
    let share: Value = serde_json::from_str(&media::image_share("")?)?;
    assert!(share["blake3_hex"].is_null());
    assert_eq!(share["mime"], "image/gif");
    // A quick-entry download publishes the URI and releases its final lease.
    // The provider can reacquire with hardware unlock while the URI is valid.
    let shared_id = share["item"].as_str().context("pinned image id")?;
    stop()?;
    assert!(image_bytes(shared_id).is_err());
    start_with(Some(&os))?;
    assert_eq!(&**image_bytes(shared_id)?, image);
    let reject = tmp.path().join("plain.gif");
    assert!(export_blob_to_path(String::new(), reject.display().to_string()).is_err());
    assert!(!reject.exists());
    let bytes = b"private file contents".repeat(17000);
    let mut file = tempfile::tempfile()?;
    file.write_all(&bytes)?;
    file.rewind()?;
    submit_fd(file, "application/octet-stream".into(), "doc.bin".into())?;
    wait(|| active().is_ok_and(|e| e.client.status.borrow().cursor.get() == 2))?;
    let profile = std::fs::read(owner.join("vault"))?;
    assert!(active()?.change_pass(b"wrong", b"new").is_err());
    active()?.change_pass(b"first", b"second")?;
    assert_eq!(std::fs::read(owner.join("vault"))?, profile);
    assert!(!owner.join("device").exists() && !owner.join("client.db").exists());
    vault::lock()?;
    assert!(start_with(Some(&os)).is_err());
    assert!(image_bytes(shared_id).is_err());
    assert!(sync::once(1000, Some(&os)).is_err());
    assert!(vault::unlock(b"first", &os).is_err());
    vault::unlock(b"second", &Hardware(5))?;
    assert!(active()?.hardware(false, b"bad", &os).is_err());
    active()?.hardware(false, b"second", &os)?;
    stop()?;
    assert!(start_with(Some(&os)).is_err());
    vault::unlock(b"second", &os)?;
    active()?.hardware(true, b"second", &os)?;
    stop()?;
    assert!(start_with(Some(&Hardware(5))).is_err());
    sync::once(5000, Some(&os))?;
    assert!(active().is_err());

    joiner()?;
    assert!(vault::pair(&uri, false, &"a".repeat(64), &[], Some(&os)).is_err());
    vault::pair(&uri, false, "", &[], Some(&os))?;
    let member_id = hex::encode(active()?.client.transport.credentials.device.0);
    assert!(!active()?.summary()?.has_passphrase_slot);
    assert!(active()?.hardware(false, b"", &os).is_err());
    assert!(active()?.recovery_code().is_err());
    assert!(
        active()?
            .vault_edit(vault::Edit::Recover(b"invalid"))
            .is_err()
    );
    assert_eq!(active()?.client.key_epoch(), Some(0));
    ui_send_action(r#""WindowShown""#.into())?;
    request(json!({"Pause":i64::MAX}))?;
    let pending = active()?;
    pending.vault_edit(vault::Edit::Recover(recovery.as_bytes()))?;
    // A pending member has no historical grant. A reconnect alone cannot
    // reload the epochs installed with the recovery seed.
    assert_eq!(active()?.client.key_epoch(), Some(1));
    assert_eq!(active()?.summary()?.key_epoch, 1);
    assert_eq!(active()?.pause_until(), i64::MAX);
    assert!(*pending.stopped.borrow());
    drop(pending);
    ui_send_action(r#""WindowShown""#.into())?;
    assert!(!ui_poll_patch(2000)?.is_empty());
    request(json!("Resume"))?;
    active()?.change_pass(&[], b"member")?;
    stop()?;
    admin()?;
    start_with(Some(&os))?;
    let pending = request(json!("VaultInfo"))?;
    assert_eq!(
        pending["Vault"]["pending_devices"][0]["device_id"],
        member_id
    );
    request(json!({"VaultApprove":member_id}))?;
    assert!(active()?.roster()?.pending_devices.is_empty());
    request(json!("VaultRotate"))?;
    wait(|| active().is_ok_and(|e| e.client.key_epoch() == Some(2)))?;
    stop()?;

    joiner()?;
    start_with(Some(&os))?;
    wait(|| active().is_ok_and(|e| e.client.status.borrow().cursor.get() == 2))?;
    let query = request(json!({"Query":{"filter":{"kind":"Image"},"limit":10,"text":""}}))?;
    assert_eq!(query["Page"]["rows"][0]["item_id"], json!(id));
    assert_eq!(&**image_bytes(&hex::encode(id.0))?, image);
    assert_fd_export("", &bytes)?;
    assert_fd_export(&hex::encode(id.0), image)?;
    let dest = tmp.path().join("share.bin");
    export_blob_to_path(String::new(), dest.display().to_string())?;
    assert_eq!(std::fs::read(dest)?, bytes);
    stop()?;
    fn check(path: &Path, needle: &[u8]) -> Result<()> {
        for file in std::fs::read_dir(path)? {
            let path = file?.path();
            if path.is_dir() {
                check(&path, needle)?;
            } else {
                assert!(
                    !std::fs::read(path)?
                        .windows(needle.len())
                        .any(|v| v == needle)
                );
            }
        }
        Ok(())
    }
    for root in [&owner, &member] {
        check(root, b"private image body")?;
        check(root, b"secret.gif")?;
        check(root, &BlobId::digest(image).0)?;
        check(root, hex::encode(BlobId::digest(image).0).as_bytes())?;
        check(root, b"private file contents")?;
    }
    admin()?;
    start_with(Some(&os))?;
    request(json!({"RevokeDevice":member_id}))?;
    wait(|| active().is_ok_and(|e| e.client.key_epoch() == Some(3)))?;
    stop()?;
    rt.block_on(server.shutdown())
}

#[test]
fn recovered_actor_keeps_foreground_reader_until_manual_lock() -> Result<()> {
    use sc_core::vault::{DeviceKeys, VaultKeyStore};
    struct OwnerKey;
    impl VaultKeyStore for OwnerKey {
        fn unlock(&self, _: &[u8; 16]) -> Result<LocalVaultKey> {
            Ok(LocalVaultKey::from_bytes(Zeroizing::new([11; 32])))
        }
    }

    let _serial = ENGINE_TEST.lock().expect("engine");
    let tmp = tempfile::tempdir()?;
    let rt = runtime()?;
    let server = rt.block_on(sc_server::run_encrypted(
        tmp.path().join("server"),
        "127.0.0.1:0".parse()?,
    ))?;
    let ep = server.address.to_string();
    let owner = tmp.path().join("owner");
    let mut signer = rt.block_on(sc_client::EncryptedSession::register(
        &owner,
        &rt.block_on(server.pairing_uri(&ep))?,
        DeviceKeys::owner()?,
        &OwnerKey,
    ))?;
    rt.block_on(signer.rotate(None))?;
    let code = signer.vault.device.recovery_code()?;
    let admin = hex::encode(signer.vault.device.admin_key());
    init(
        tmp.path().join("member").display().to_string(),
        String::new(),
    )?;
    let os = Hardware(9);
    vault::pair(
        &rt.block_on(server.pairing_uri(&ep))?,
        false,
        &admin,
        &[],
        Some(&os),
    )?;
    command(Command::Network(false))?;
    let old = active()?;
    let id = old.client.transport.credentials.device;
    old.vault_edit(vault::Edit::Recover(code.as_bytes()))?;
    assert_eq!(active()?.client.key_epoch(), Some(1));
    assert!(sync::once(500, None).is_err(), "network gate was lost");

    rt.block_on(signer.admit(id))?;
    let desktop = {
        let _guard = rt.enter();
        Client::start_encrypted(&owner, signer, Default::default())?
    };
    command(Command::Network(true))?;
    wait(|| {
        desktop.status.borrow().online && active().is_ok_and(|e| e.client.status.borrow().online)
    })?;
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || tx.send(wait_text_on(old)));
    rt.block_on(desktop.request(Command::Push("after recovery".into())))?;
    assert_eq!(rx.recv_timeout(Duration::from_secs(5))??, "after recovery");
    reader.join().expect("reader").expect("send");

    let unlocked = active()?;
    vault::lock()?;
    vault::unlock(&[], &os)?;
    assert!(
        wait_text_on(unlocked).is_err(),
        "reader crossed manual lock"
    );
    stop()?;
    rt.block_on(server.shutdown())
}

#[test]
fn controls_batch_pause_and_one_shot() -> Result<()> {
    let _serial = ENGINE_TEST.lock().expect("engine");
    let tmp = tempfile::tempdir()?;
    let rt = runtime()?;
    let server = rt.block_on(sc_server::run_server(
        tmp.path().join("server"),
        "127.0.0.1:0".parse()?,
    ))?;
    let ep = server.address.to_string();
    let root = tmp.path().join("profile");
    let uri = rt.block_on(server.pairing_uri(&ep))?;
    let original = sc_protocol::PairingUri::parse(&uri)?;
    let changed: Value = serde_json::from_str(&ui::invitation(&uri, "192.0.2.1:8765")?)?;
    let selected = sc_protocol::PairingUri::parse(changed["uri"].as_str().context("no URI")?)?;
    assert_eq!(selected.pin, original.pin);
    assert_eq!(selected.token, original.token);
    assert!(ui::invitation("syncclip://pair?v=1", "192.0.2.1:8765").is_err());
    init(root.display().to_string(), uri)?;
    start()?;
    sync::once(5000, None)?;
    assert!(active()?.client.status.borrow().online);
    assert_eq!(
        request(json!("Capabilities"))?["Capabilities"]["can_manage"],
        true
    );
    let policy = request(json!("GetPolicy"))?["Policy"].clone();
    request(json!({"SetPolicy":policy}))?;
    assert!(request(json!({"SetPolicy":policy})).is_err());
    let other = rt.block_on(sc_client::pair(&invite(&ep)?, "other"))?;
    assert_eq!(
        request(json!("Devices"))?["Devices"]
            .as_array()
            .context("devices")?
            .len(),
        2
    );
    request(json!({"Pause":i64::MAX}))?;
    assert!(submit_text("paused".into()).is_err());
    command(Command::Network(true))?;
    stop()?;
    assert!(sync::once(5000, None).is_err());
    start()?;
    assert_eq!(active()?.pause_until(), i64::MAX);
    request(json!("Resume"))?;
    sync::once(5000, None)?;
    for (i, text) in ["https://example.com", "a second item"].iter().enumerate() {
        submit_text(text.to_string())?;
        wait(|| active().is_ok_and(|e| e.client.status.borrow().cursor.get() > i as i64))?;
    }
    assert_eq!(request(json!("PullAndApply"))?["Text"], "a second item");
    let query = |filter| request(json!({"Query":{"filter":filter,"limit":100,"text":""}}));
    let rows = |filter| -> Result<Vec<Value>> {
        Ok(query(filter)?["Page"]["rows"]
            .as_array()
            .context("rows")?
            .clone())
    };
    assert_eq!(rows(json!({"link_only":true}))?.len(), 1);
    let page =
        |after: Value| request(json!({"Query":{"filter":{},"text":"","limit":1,"after":after}}));
    let first = page(Value::Null)?;
    let second = page(first["Page"]["next"].clone())?;
    let ids = [
        first["Page"]["rows"][0]["item_id"].clone(),
        second["Page"]["rows"][0]["item_id"].clone(),
    ];
    assert_ne!(ids[0], ids[1]);
    assert_eq!(
        request(json!({"BatchPatch":{"item_ids":ids,"patch":{"starred":true}}}))?["BatchUpdated"],
        2
    );
    let starred = rows(json!({"starred":true}))?;
    let revs: Vec<_> = ids
        .iter()
        .map(|id| {
            starred
                .iter()
                .find(|row| row["item_id"] == *id)
                .expect("starred")["record_rev"]
                .clone()
        })
        .collect();
    // A revision conflict on the second page reports exactly one committed
    // row. Retrying with the old selection must never overwrite a newer row.
    let partial = request(
        json!({"BatchPatch":{"item_ids":ids,"record_revs":[revs[0],1_000_000],"patch":{"pinned":true}}}),
    )?;
    assert_eq!(partial["BatchUpdated"], 1);
    assert!(
        request(json!({"BatchPatch":{"item_ids":ids,"record_revs":revs,"patch":{"deleted":true}}}))
            .is_err()
    );
    sync::once(5000, None)?;
    submit_text("surviving row".into())?;
    await_pending()?;
    sync::once(5000, None)?;
    let engine = active()?;
    let stale = engine
        .runtime
        .block_on(engine.client.query(Default::default()))?;
    assert_eq!(stale.rows.len(), 3);
    request(json!({"BatchPatch":{"item_ids":ids,"patch":{"deleted":true}}}))?;
    assert_eq!(rows(json!({"deleted":true}))?.len(), 2);
    request(json!({"PurgeItems":ids}))?;
    let recent = engine
        .runtime
        .block_on(ui::recent_snapshot(&engine, stale))?;
    assert_eq!(
        recent["RecentItems"]
            .as_array()
            .expect("surviving row")
            .len(),
        1
    );
    assert_eq!(recent["RecentItems"][0]["preview"], "surviving row");
    drop(engine);
    assert!(rows(json!({"deleted":true}))?.is_empty());
    command(Command::Network(false))?;
    submit_text("durable".into())?;
    command(Command::Screen(false))?;
    stop()?;
    assert!(!ENGINE.lock().expect("engine").environment.screen_on);
    assert!(
        sync::once(500, None).is_err(),
        "legacy network signal must survive stop"
    );
    sync::environment(sync::EnvState {
        screen_on: false,
        ..Default::default()
    })?;
    sync::once(5000, None)?;
    assert!(active().is_err());
    let transport = sc_client::Transport::new(other)?;
    assert!(!rt.block_on(transport.devices())?.is_empty());
    start()?;
    sync::once(5000, None)?;
    assert_eq!(pull_text()?, "durable");
    stop()?;
    rt.block_on(server.shutdown())?;
    let start = Instant::now();
    assert!(sync::once(100, None).is_err());
    assert!(start.elapsed() < Duration::from_secs(2) && active().is_err());
    Ok(())
}

// Use a real pairing pin and the same TLS identity on a dedicated HTTP
// listener. No Firebase credentials or external network are involved.
#[test]
fn push_registration_and_removal_over_pinned_tls() -> Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio_rustls::{
        TlsAcceptor,
        rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
    };
    let _serial = ENGINE_TEST.lock().expect("engine");
    let tmp = tempfile::tempdir()?;
    let rt = runtime()?;
    let host = tmp.path().join("server");
    let server = rt.block_on(sc_server::run_server(&host, "127.0.0.1:0".parse()?))?;
    let uri = rt.block_on(server.pairing_uri(&server.address.to_string()))?;
    let mut creds = rt.block_on(sc_client::pair(&uri, "push-test"))?;
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
    creds.set_endpoint(&listener.local_addr()?.to_string())?;
    let home = tmp.path().join("profile");
    creds.save(&home)?;
    atomic_write(&home, "pause", i64::MAX.to_string().as_bytes())?;
    let key = PrivatePkcs8KeyDer::from(std::fs::read(host.join("key.der"))?);
    #[expect(deprecated, reason = "match sc-server ring TLS provider")]
    let tls = TlsAcceptor::from(Arc::new(
        ServerConfig::builder_with_provider(
            tokio_rustls::rustls::crypto::ring::default_provider().into(),
        )
        .with_protocol_versions(&[&tokio_rustls::rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(
            vec![std::fs::read(host.join("cert.der"))?.into()],
            key.into(),
        )?,
    ));
    let fixture = rt.spawn(async move {
        for method in ["PUT", "DELETE"] {
            let mut io = BufReader::new(tls.accept(listener.accept().await?.0).await?);
            let mut line = String::new();
            io.read_line(&mut line).await?;
            assert_eq!(
                line,
                format!("{method} /v1/devices/push-token HTTP/1.1\r\n")
            );
            let mut size = 0;
            let mut authenticated = false;
            loop {
                line.clear();
                ensure!(io.read_line(&mut line).await? != 0, "missing HTTP headers");
                if line == "\r\n" {
                    break;
                }
                let header = line.to_ascii_lowercase();
                if let Some(len) = header.strip_prefix("content-length:") {
                    size = len.trim().parse()?;
                }
                authenticated |= header.starts_with("authorization: bearer ");
            }
            assert!(authenticated);
            let mut bytes = vec![0; size];
            io.read_exact(&mut bytes).await?;
            if method == "PUT" {
                assert_eq!(
                    serde_json::from_slice::<Value>(&bytes)?,
                    json!({"token":"test-token","fid":"test-fid"})
                );
            } else {
                assert!(bytes.is_empty())
            }
            io.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                .await?;
            io.shutdown().await?;
        }
        Ok::<_, anyhow::Error>(())
    });
    init(home.display().to_string(), String::new())?;
    start()?;
    sync::push(Some(sc_model::PushRegistration {
        token: "test-token".into(),
        fid: Some("test-fid".into()),
    }))?;
    sync::push(None)?;
    rt.block_on(fixture)??;
    stop()?;
    rt.block_on(server.shutdown())
}

#[test]
fn quick_sheet_gates_fd_and_polling_are_independent_of_main_ui() -> Result<()> {
    use std::io::Seek;
    let _serial = ENGINE_TEST.lock().expect("engine");
    let tmp = tempfile::tempdir()?;
    let rt = runtime()?;
    let dir = tmp.path();
    let server = rt.block_on(sc_server::run_server(
        dir.join("server"),
        "127.0.0.1:0".parse()?,
    ))?;
    let pair = || rt.block_on(server.pairing_uri(&server.address.to_string()));
    let home = dir.join("profile");
    init(home.display().to_string(), pair()?)?;
    let policy = json!({"screen_off_disconnect_secs":0,"pause_on_metered":true,"auto_download_max_bytes":16});
    request(json!({"UpdateMobilePolicy":policy}))?;
    start()?;
    let engine = active()?;
    let credentials = rt.block_on(sc_client::pair(&pair()?, "sender"))?;
    let sender = {
        let _guard = rt.enter();
        Client::start(&dir.join("sender"), credentials, Default::default())?
    };
    let status = || -> Result<Value> { Ok(serde_json::from_str(&ui::status()?)?) };
    wait(|| engine.client.status.borrow().online && sender.status.borrow().online)?;
    let source = |bytes: &[u8]| -> Result<File> {
        let mut f = tempfile::tempfile()?;
        f.write_all(bytes)?;
        f.rewind()?;
        Ok(f)
    };
    for bad in [b"".as_slice(), b"not an image", b"GIF89a\0\0\0\0"] {
        assert!(!sc_android_submit_clipboard_fd(
            source(bad)?.into_raw_fd(),
            c"image/gif".as_ptr(),
            c"test.gif".as_ptr()
        ));
    }
    assert!(submit_fd(File::open(dir)?, "image/gif".into(), "test.gif".into()).is_err());
    assert_eq!(request(json!({"RecentItems":5}))?["RecentItems"], json!([]));
    assert_eq!(engine.client.status.borrow().pending, 0);
    assert_eq!(
        request(json!("CacheStats"))?["CacheStats"]["cas_max_bytes"],
        sc_core::ANDROID_CAS_MAX_BYTES
    );
    assert!(engine.ui.lock().expect("ui").is_none());
    assert!(sc_android_notify_clipboard_changed());
    assert_eq!(status()?["local_clipboard_generation"], 1);
    let env =
        |metered, saver, screen| sc_android_on_environment_changed(true, metered, screen, saver);
    assert!(env(false, false, false));
    wait(|| !engine.client.status.borrow().online)?;
    assert_eq!(status()?["pause_reason"], "screen_off");
    assert!(env(true, false, false));
    assert_eq!(status()?["pause_reason"], "metered");
    assert!(!sc_android_sync_once(500));
    assert!(env(true, true, false));
    assert_eq!(status()?["pause_reason"], "battery_saver");
    assert!(!sc_android_sync_once(500));
    request(json!({"Pause":i64::MAX}))?;
    assert_eq!(status()?["pause_reason"], "manual");
    assert!(env(false, false, false));
    assert!(!sc_android_sync_once(500));
    request(json!("Resume"))?;
    rt.block_on(sender.request(Command::Push("remote text".into())))?;
    wait(|| sender.status.borrow().cursor.get() == 1)?;
    assert!(sc_android_sync_once(3000));
    wait(|| {
        !engine.client.status.borrow().online && engine.client.status.borrow().cursor.get() == 1
    })?;
    let event: Value = serde_json::from_str(&wait_remote_write()?)?;
    assert_eq!(event["kind"], "text");
    assert_eq!(event["generation"], 1);
    assert_eq!(
        request(json!({"ReadItemText":event["item_id"]}))?["Text"],
        "remote text"
    );
    let revision = sc_android_wait_revision(0, 100);
    assert!(revision > 0);
    assert_eq!(sc_android_wait_revision(revision, 1), -1);
    assert!(env(false, false, true));
    wait(|| engine.client.status.borrow().online)?;
    let bytes = [b"GIF89a\x02\0\x02\0".as_slice(), &[42; 1024]].concat();
    rt.block_on(sender.request(Command::Image(sc_core::Image {
        mime: Mime::Gif,
        bytes: bytes.clone().into(),
    })))?;
    wait(|| engine.client.status.borrow().cursor.get() == 2)?;
    let page = request(json!({"RecentItems":{"limit":2}}))?;
    let row = &page["RecentItems"][0];
    assert_eq!(row["kind"], "image");
    assert_eq!(row["cached"], false);
    assert_eq!(request(json!("CacheStats"))?["CacheStats"]["bytes"], 0);
    let item = std::ffi::CString::new(row["item_id"].as_str().context("item")?)?;
    let job = sc_android_start_media_fetch(item.as_ptr());
    assert!(job > 0);
    let progress: Value = serde_json::from_str(&fetch::wait(job, 3000)?)?;
    assert_eq!(progress["state"], "complete");
    assert_eq!(progress["received_bytes"], bytes.len());
    assert_eq!(progress["total_bytes"], bytes.len());
    assert_fd_export(item.to_str()?, &bytes)?;
    assert_eq!(
        request(json!({"TrimCache":0}))?["CacheStats"]["bytes"],
        bytes.len()
    );
    assert!(sc_android_wait_revision(revision, 100) > revision);
    assert_eq!(
        request(json!({"RecentItems":1}))?["RecentItems"][0]["cached"],
        true
    );
    let digest = hex::encode(BlobId::digest(&bytes).0);
    request(json!({"IgnoreSavedImage":digest}))?;
    submit_provider(
        source(&bytes)?,
        "image/gif".into(),
        "ignored.gif".into(),
        sc_core::CaptureOrigin::Clipboard,
    )?;
    assert_eq!(engine.client.status.borrow().pending, 0);
    request(json!({"UpdateMobilePolicy":{"auto_download_max_bytes":10000}}))?;
    let bytes = b"GIF89a\x02\0\x02\0another body";
    rt.block_on(sender.request(Command::Image(sc_core::Image {
        mime: Mime::Gif,
        bytes: bytes.as_slice().into(),
    })))?;
    wait(|| engine.client.status.borrow().cursor.get() == 3)?;
    let image: Value = serde_json::from_str(&wait_remote_write()?)?;
    assert_eq!(image["kind"], "image");
    assert_eq!(image["mime"], "image/gif");
    assert!(image["text"].is_null());
    let file = dir.join("offered.bin");
    std::fs::write(&file, b"file bytes")?;
    rt.block_on(sender.request(Command::PushFile(file)))?;
    wait(|| engine.client.status.borrow().cursor.get() == 4)?;
    let event: Value = serde_json::from_str(&wait_remote_write()?)?;
    assert_eq!(event["kind"], "file");
    assert_eq!(event["name"], "offered.bin");
    assert_fd_export("", b"file bytes")?;
    assert!(engine.ui.lock().expect("ui").is_none());
    assert!(request(json!({"SetEndpoint":"bad endpoint"})).is_err());
    request(json!({"SetEndpoint":server.address.to_string()}))?;
    assert_eq!(
        Credentials::load(&home)?.endpoint(),
        server.address.to_string()
    );
    stop()?;
    rt.block_on(server.shutdown())
}

#[test]
fn cancelled_fetch_jobs_release_only_the_last_http_consumer() -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio_rustls::{
        TlsAcceptor,
        rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer},
    };
    let _serial = ENGINE_TEST.lock().expect("engine");
    let tmp = tempfile::tempdir()?;
    let host = tmp.path().join("server");
    let home = tmp.path().join("client");
    let rt = runtime()?;
    let server = rt.block_on(sc_server::run_server(&host, "127.0.0.1:0".parse()?))?;
    let pair = || rt.block_on(server.pairing_uri(&server.address.to_string()));
    init(home.display().to_string(), pair()?)?;
    request(
        json!({"UpdateMobilePolicy":{"auto_download_max_bytes":0,"screen_off_disconnect_secs":0}}),
    )?;
    start()?;
    let engine = active()?;
    let creds = rt.block_on(sc_client::pair(&pair()?, "sender"))?;
    let sender = {
        let _guard = rt.enter();
        Client::start(&tmp.path().join("sender"), creds, Default::default())?
    };
    let source = tmp.path().join("file");
    std::fs::write(&source, b"abcd")?;
    rt.block_on(sender.request(Command::PushFile(source)))?;
    wait(|| engine.client.status.borrow().cursor.get() == 1)?;
    assert!(sc_android_on_environment_changed(true, false, false, false));
    wait(|| !engine.client.status.borrow().online)?;
    let part = sc_storage::Cas::new(sc_core::SyncCoordinator::cas_dir(&home))?
        .path(BlobId::digest(b"abcd"))
        .with_extension("part");
    assert!(!part.exists());
    let listener = rt.block_on(tokio::net::TcpListener::bind("127.0.0.1:0"))?;
    request(json!({"SetEndpoint":listener.local_addr()?.to_string()}))?;
    #[expect(deprecated, reason = "match sc-server ring TLS provider")]
    let tls = TlsAcceptor::from(Arc::new(
        ServerConfig::builder_with_provider(
            tokio_rustls::rustls::crypto::ring::default_provider().into(),
        )
        .with_protocol_versions(&[&tokio_rustls::rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(
            vec![std::fs::read(host.join("cert.der"))?.into()],
            PrivatePkcs8KeyDer::from(std::fs::read(host.join("key.der"))?).into(),
        )?,
    ));
    let first = sc_android_start_media_fetch(c"".as_ptr());
    let second = sc_android_start_media_fetch(c"".as_ptr());
    assert!(first > 0 && second > first);
    let mut socket = rt.block_on(async {
        tokio::time::timeout(Duration::from_secs(3), async {
            let mut socket = tls.accept(listener.accept().await?.0).await?;
            let mut req = Vec::new();
            while !req.ends_with(b"\r\n\r\n") {
                req.push(socket.read_u8().await?);
            }
            assert!(req.starts_with(b"GET /v1/blobs/"));
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\na")
                .await?;
            Ok::<_, anyhow::Error>(socket)
        })
        .await
    })??;
    let observed = |id, n| -> bool {
        fetch::wait(id, 1)
            .ok()
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .is_some_and(|v| {
                v["state"] == "running" && v["received_bytes"] == n && v["total_bytes"] == 4
            })
    };
    wait(|| observed(first, 1) && observed(second, 1))?;
    assert!(sc_android_cancel_media_fetch(first));
    rt.block_on(socket.write_all(b"bc"))?;
    wait(|| observed(second, 3))?;
    assert!(part.exists());
    assert!(sc_android_cancel_media_fetch(second));
    wait(|| !part.exists())?;
    rt.block_on(async {
        assert!(
            tokio::time::timeout(Duration::from_secs(3), socket.read_u8())
                .await?
                .is_err()
        );
        Ok::<_, anyhow::Error>(())
    })?;
    assert!(!sc_android_cancel_media_fetch(second));
    stop()?;
    rt.block_on(server.shutdown())
}

#[test]
fn user_media_actions_bypass_environment_gates_but_not_manual_pause() -> Result<()> {
    use std::io::Seek;
    let _serial = ENGINE_TEST.lock().expect("engine");
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let rt = runtime()?;
    let server = rt.block_on(sc_server::run_server(
        dir.join("server"),
        "127.0.0.1:0".parse()?,
    ))?;
    let pair = || rt.block_on(server.pairing_uri(&server.address.to_string()));
    init(dir.join("android").display().to_string(), pair()?)?;
    request(json!({"UpdateMobilePolicy":{"auto_download_max_bytes":0,"pause_on_metered":true}}))?;
    start()?;
    let engine = active()?;
    let credentials = rt.block_on(sc_client::pair(&pair()?, "sender"))?;
    let sender = {
        let _guard = rt.enter();
        Client::start(&dir.join("sender"), credentials, Default::default())?
    };
    wait(|| engine.client.status.borrow().online && sender.status.borrow().online)?;
    let share = |bytes: &[u8]| -> Result<()> {
        let mut f = tempfile::tempfile()?;
        f.write_all(bytes)?;
        f.rewind()?;
        submit_fd(f, "image/heic".into(), "shared.heic".into())
    };
    for (metered, saver) in [(false, true), (true, false)] {
        let before = engine.client.status.borrow().cursor.get();
        let bytes = if saver {
            b"GIF89a\x02\0\x02\0battery".as_slice()
        } else {
            b"GIF89a\x02\0\x02\0metered"
        };
        rt.block_on(sender.request(Command::Image(sc_core::Image {
            mime: Mime::Gif,
            bytes: bytes.into(),
        })))?;
        wait(|| engine.client.status.borrow().cursor.get() == before + 1)?;
        let row = request(json!({"RecentItems":1}))?["RecentItems"][0].clone();
        assert_eq!(row["cached"], false);
        let id = row["item_id"].as_str().context("image id")?;
        rt.block_on(sender.request(Command::Push("foreground read".into())))?;
        wait(|| engine.client.status.borrow().cursor.get() == before + 2)?;
        let text_id = hex::encode(engine.client.status.borrow().head.context("text")?.0);
        assert!(sc_android_on_environment_changed(
            true, metered, true, saver
        ));
        wait(|| !engine.client.status.borrow().online)?;
        assert!(sync::once(500, None).is_err());
        assert!(submit_otp("012345".into()).is_err());
        assert_eq!(
            request(json!({"ReadItemText":text_id}))?["Text"],
            "foreground read"
        );
        assert_eq!(request(json!("PullAndApply"))?["Text"], "foreground read");
        let job = fetch::start(id)?;
        let done: Value = serde_json::from_str(&fetch::wait(job, 3000)?)?;
        assert_eq!(done["state"], "complete");
        assert_eq!(&**image_bytes(id)?, bytes);
        assert_fd_export(id, bytes)?;
        assert!(!engine.client.status.borrow().online);
        request(json!({"Pause":i64::MAX}))?;
        assert!(fetch::start(id).is_err());
        assert!(image_bytes(id).is_err());
        assert!(media::image_share(id).is_err());
        assert!(media::export_blob_to_fd(tempfile::tempfile()?, id).is_err());
        assert!(export_blob_to_path(id.into(), dir.join("paused").display().to_string()).is_err());
        assert!(request(json!({"ReadItemText":text_id})).is_err());
        assert!(request(json!("PullAndApply")).is_err());
        assert!(pull_text().is_err());
        assert!(share(bytes).is_err());
        assert_eq!(engine.client.status.borrow().pending, 0);
        request(json!("Resume"))?;
        share(bytes)?;
        wait(|| sender.status.borrow().cursor.get() == before + 3)?;
        wait(|| {
            engine.client.status.borrow().pending == 0 && !engine.client.status.borrow().online
        })?;
        assert!(sync::once(500, None).is_err());
        assert!(sc_android_on_environment_changed(true, false, true, false));
        wait(|| {
            engine.client.status.borrow().online
                && engine.client.status.borrow().cursor.get() == before + 3
        })?;
    }
    stop()?;
    rt.block_on(server.shutdown())
}

#[test]
fn cold_wake_has_no_persistent_socket_or_screen_timer() -> Result<()> {
    let _serial = ENGINE_TEST.lock().expect("engine");
    let tmp = tempfile::tempdir()?;
    let rt = runtime()?;
    let server = rt.block_on(sc_server::run_server(
        tmp.path().join("server"),
        "127.0.0.1:0".parse()?,
    ))?;
    let home = tmp.path().join("profile");
    init(
        home.display().to_string(),
        rt.block_on(server.pairing_uri(&server.address.to_string()))?,
    )?;
    sync::environment(sync::EnvState {
        screen_on: false,
        metered: true,
        ..Default::default()
    })?;
    request(json!({"UpdateMobilePolicy":{"cas_max_bytes":1000,"screen_off_disconnect_secs":30}}))?;
    let borrowed = Running::load(None, Startup::Borrowed)?;
    assert!(borrowed.timer.lock().expect("timer").is_none());
    assert_eq!(
        borrowed
            .runtime
            .block_on(borrowed.client.cache_stats())?
            .cas_max_bytes,
        1000
    );
    assert!(!borrowed.client.status.borrow().online);
    borrowed
        .runtime
        .block_on(borrowed.client.sync_once(Duration::from_secs(3)))?;
    let mut status = borrowed.client.status.clone();
    borrowed.runtime.block_on(async {
        drop(tokio::time::timeout(Duration::from_secs(2), status.wait_for(|s| !s.online)).await??);
        Ok::<_, anyhow::Error>(())
    })?;
    assert!(borrowed.timer.lock().expect("timer").is_none());
    borrowed.retire();
    assert!(*borrowed.stopped.borrow());
    assert!(status.has_changed().is_err());
    drop(borrowed);
    sync::once(3000, None)?;
    assert!(active().is_err());
    rt.block_on(server.shutdown())
}
