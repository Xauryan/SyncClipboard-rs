use super::*;
use crate::{Client, Command, EncryptedSession};
use futures_util::{SinkExt, StreamExt};
use sc_core::{
    ContentPolicy,
    vault::{DeviceKeys, LocalVaultKey, Recovery, VaultKeyStore},
};
use sc_model::*;
use sc_protocol::{
    WireMessage as Msg,
    encrypted::{Envelope, RECOVERY},
};
use tokio_tungstenite::tungstenite::Message;
use zeroize::Zeroizing;

struct TestStore(u8);
impl VaultKeyStore for TestStore {
    fn unlock(&self, salt: &[u8; 16]) -> Result<LocalVaultKey> {
        Ok(LocalVaultKey::from_bytes(Zeroizing::new(
            *blake3::keyed_hash(&[self.0; 32], salt).as_bytes(),
        )))
    }
}

async fn wait(c: &mut Client, seq: i64) -> Result<()> {
    let status = c.status.clone();
    let _ = timeout(
        Duration::from_secs(20),
        c.status
            .wait_for(|s| s.online && s.pending == 0 && s.cursor.get() >= seq),
    )
    .await
    .with_context(|| format!("sync: {:?}", status.borrow()))??;
    Ok(())
}

async fn exchange(socket: &mut Socket, msg: Msg) -> Result<Msg> {
    socket.send(Message::Binary(msg.encode()?.into())).await?;
    let data = timeout(Duration::from_secs(3), socket.next())
        .await?
        .context("socket closed")??;
    Ok(Msg::decode(&data.into_data())?)
}

const SECRET: &str = "绝密中文-海棠不眠-7c4ff9ef";
const TITLE: &str = "机密文件名-596b38";
const TAG: &str = "私密标签-61233f";

fn read_audit_bytes(path: &Path) -> Result<Vec<u8>> {
    // Active OS lock sentinels (e.g. server.lock, .gc.lock) are 0-byte files
    // held under mandatory byte-range locks on Windows; metadata proves zero
    // payload bytes without calling ReadFile on the locked range.
    if fs::metadata(path)?.len() == 0 {
        return Ok(Vec::new());
    }
    #[cfg(windows)]
    if path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.ends_with("-shm"))
    {
        use std::io::{Read, Seek, SeekFrom};
        // SQLite WAL on Windows places mandatory byte-range locks on
        // WIN_SHM_BASE..=WIN_SHM_DMS (offsets 120..129) of the -shm index.
        let mut file = fs::File::open(path)?;
        let mut bytes = Vec::new();
        (&file).take(120).read_to_end(&mut bytes)?;
        if file.metadata()?.len() > 129 {
            file.seek(SeekFrom::Start(129))?;
            file.read_to_end(&mut bytes)?;
        }
        return Ok(bytes);
    }
    Ok(fs::read(path)?)
}

fn audit(path: &Path) -> Result<usize> {
    let mut count = 0;
    for entry in fs::read_dir(path)? {
        let p = entry?.path();
        if p.is_dir() {
            count += audit(&p)?;
            continue;
        }
        let bytes = read_audit_bytes(&p).with_context(|| format!("audit {}", p.display()))?;
        for needle in [SECRET, TITLE, TAG] {
            assert!(
                !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
                "plaintext in {}",
                p.display()
            );
        }
        count += 1;
    }
    Ok(count)
}

#[tokio::test]
async fn encrypted_space_full_lifecycle() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let server = sc_server::run_encrypted(dir.join("server"), "127.0.0.1:0".parse()?).await?;
    let ep = server.address.to_string();
    let invite = || server.pairing_uri(&ep);
    let (a, b, c, d) = (dir.join("a"), dir.join("b"), dir.join("c"), dir.join("d"));
    let mut owner =
        EncryptedSession::register(&a, &invite().await?, DeviceKeys::owner()?, &TestStore(1))
            .await?;
    let pk = owner.vault.device.public().signing;
    let recovery = owner.vault.device.recovery_code()?;
    owner.rotate(None).await?;
    let mut bob =
        EncryptedSession::register(&b, &invite().await?, DeviceKeys::new(pk)?, &TestStore(2))
            .await?;
    let mut carol =
        EncryptedSession::register(&c, &invite().await?, DeviceKeys::new(pk)?, &TestStore(3))
            .await?;
    assert!(bob.transport.connect().await.is_err());
    let victim = bob.transport.credentials.device;
    owner.admit(victim).await?;
    owner.admit(carol.transport.credentials.device).await?;
    assert!(owner.transport.capabilities().await?.can_manage);
    assert!(!bob.transport.capabilities().await?.can_manage);
    assert!(bob.transport.devices().await.is_err());
    let request = sc_model::IssueInvitation {
        endpoint: ep.clone(),
        ttl_secs: 300,
        alt: vec![],
    };
    assert!(bob.transport.invite(&request).await.is_err());
    let issued = owner.transport.invite(&request).await?;
    assert_eq!(sc_protocol::PairingUri::parse(&issued.uri)?.admin, Some(pk));
    bob.sync(None).await?;
    carol.sync(None).await?;
    let api = owner.transport.clone();
    assert!(EncryptedSession::unlock(&b, &TestStore(1)).is_err());
    let start = |root: &Path, n| {
        Client::start_encrypted(
            root,
            EncryptedSession::unlock(root, &TestStore(n))?,
            ContentPolicy::default(),
        )
    };
    let (mut alice, mut b_client, mut c_client) = (start(&a, 1)?, start(&b, 2)?, start(&c, 3)?);
    wait(&mut alice, 0).await?;
    wait(&mut b_client, 0).await?;
    wait(&mut c_client, 0).await?;
    let item = ClipItem {
        representations: vec![Representation {
            mime: Mime::Text,
            payload: Payload::Inline(SECRET.as_bytes().to_vec()),
        }],
        title: Some(TITLE.into()),
        tags: vec![TAG.into()],
    };
    alice.request(Command::Snapshot(item.clone())).await?;
    wait(&mut c_client, 1).await?;
    wait(&mut b_client, 1).await?;
    assert_eq!(b_client.request(Command::Pull).await?, SECRET);
    let first = c_client.status.borrow().head.context("head")?;
    let file = dir.join(format!("{TITLE}.bin"));
    let bytes = SECRET.repeat(165_000);
    ensure!(bytes.len() > 4 * 1024 * 1024, "large file");
    fs::write(&file, &bytes)?;
    alice.request(Command::PushFile(file.clone())).await?;
    wait(&mut c_client, 2).await?;
    let out = dir.join("export");
    fs::create_dir(&out)?;
    let output = c_client.request(Command::PullFile(out)).await?;
    assert_eq!(fs::read(output)?, bytes.as_bytes());
    let long = SECRET.repeat(2800);
    alice.request(Command::Push(long.clone())).await?;
    wait(&mut c_client, 3).await?;
    assert_eq!(c_client.request(Command::Pull).await?, long);
    wait(&mut alice, 3).await?;
    c_client.request(Command::Network(false)).await?;
    timeout(
        Duration::from_secs(3),
        c_client.status.wait_for(|s| !s.online),
    )
    .await??;
    let sid = api.credentials.space;
    let old = owner.vault.encrypt(OpId([11; 16]), &item, None)?;
    let roster = owner.sync(None).await?;
    let mut incomplete = api.roster().await?;
    incomplete
        .members
        .retain(|(key, _)| key.device_id() != carol.transport.credentials.device);
    let missing = owner.vault.rotate(&incomplete, Some(victim))?;
    assert!(
        api.submit_transition(&missing)
            .await
            .expect_err("missing offline recipient")
            .to_string()
            .contains("409")
    );
    assert!(bob.transport.connect().await.is_ok());
    let t1 = owner.vault.rotate(&roster, Some(victim))?;
    let mut t2 = owner.vault.rotate(&roster, Some(victim))?;
    t2.signature[0] ^= 1;
    assert!(
        api.submit_transition(&t2)
            .await
            .expect_err("reject invalid signature")
            .to_string()
            .contains("403")
    );
    assert!(carol.vault.install(&t2, None, None).is_err());
    t2.signature[0] ^= 1;
    let (r, s) = tokio::join!(api.submit_transition(&t1), api.submit_transition(&t2));
    assert_ne!(r.is_ok(), s.is_ok());
    assert!(
        r.err()
            .or(s.err())
            .context("no conflict")?
            .to_string()
            .contains("409")
    );
    timeout(
        Duration::from_secs(2),
        b_client.status.wait_for(|s| !s.online),
    )
    .await??;
    assert!(bob.transport.connect().await.is_err());
    let next = api.transition(2).await?;
    assert!(!next.boxes.iter().any(|(id, _)| *id == victim));
    assert!(next.boxes.iter().any(|(id, _)| *id == RECOVERY));
    assert!(bob.vault.install(&next, None, None).is_err());
    let after = owner.sync(None).await?;
    assert_eq!((after.epoch, after.revision), (2, roster.revision + 1));
    for (method, path) in [
        (Method::POST, "/v1/devices/bridge-token"),
        (Method::GET, "/bridge/v1/current"),
        (Method::POST, "/bridge/v1/clipboard"),
        (Method::GET, "/bridge/v1/attachments/aa"),
        (Method::POST, "/v1/trees/aa/plan"),
        (Method::PUT, "/v1/blobs/aa"),
    ] {
        let req = Request::builder()
            .method(method)
            .uri(format!("https://{ep}{path}"))
            .header(header::AUTHORIZATION, api.bearer())
            .body(body(vec![]))?;
        assert_eq!(
            api.https.request(req).await?.status(),
            StatusCode::FORBIDDEN
        );
    }
    let stale = Transport::new(api.credentials.clone())?;
    stale.set_epoch(1);
    let path = format!("blobs/{}", hex::encode(BlobId::digest(b"old ciphertext").0));
    assert_eq!(
        stale
            .request(Method::PUT, &path, body(b"old ciphertext".to_vec()))
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    let mut socket = api.connect().await?;
    let state = SpaceState {
        mode: SpaceMode::Encrypted,
        space_epoch: SpaceEpoch(1),
        event_seq: EventSeq::ZERO,
        head_rev: HeadRev(0),
        key_epoch: KeyEpoch(1),
        membership_rev: MembershipRev(0),
    };
    assert!(matches!(
        exchange(
            &mut socket,
            Msg::Hello {
                space_id: sid,
                device_id: api.credentials.device,
                state
            }
        )
        .await?,
        Msg::Welcome { .. }
    ));
    assert!(matches!(
        exchange(
            &mut socket,
            Msg::AppendClip {
                op_id: old.op,
                item: item.clone(),
                client_ts_ms: 0,
                is_live: true
            }
        )
        .await?,
        Msg::Error { code: 403, .. }
    ));
    assert!(matches!(
        exchange(
            &mut socket,
            Msg::AppendEncrypted {
                envelope: old,
                client_ts_ms: 0,
                is_live: true
            }
        )
        .await?,
        Msg::Error { code: 409, .. }
    ));
    let ids = sc_protocol::ObjectIds::Ciphertext(vec![CiphertextObjectId([89; 32])]);
    assert_eq!(
        exchange(&mut socket, Msg::HaveBlobs { ids: ids.clone() }).await?,
        Msg::BlobPlan { missing: ids }
    );
    assert!(matches!(
        exchange(
            &mut socket,
            Msg::HaveBlobs {
                ids: sc_protocol::ObjectIds::Plain(vec![])
            }
        )
        .await?,
        Msg::Error { code: 403, .. }
    ));
    drop(socket);
    let fresh = format!("{SECRET}-第二代");
    alice.request(Command::Push(fresh.clone())).await?;
    wait(&mut alice, 4).await?;
    let ciphertext = {
        let db = rusqlite::Connection::open(dir.join("server/server.db"))?;
        Envelope::decode(&db.query_row(
            "SELECT item_cbor FROM server_items WHERE record_rev=4",
            [],
            |r| r.get::<_, Vec<u8>>(0),
        )?)?
    };
    assert_eq!(ciphertext.epoch, 2);
    assert!(bob.vault.decrypt(&ciphertext).is_err());
    let mut changed = ciphertext.clone();
    changed.op.0[0] ^= 1;
    assert!(owner.vault.decrypt(&changed).is_err());
    let mut changed = ciphertext.clone();
    changed.ciphertext[80] ^= 1;
    assert!(owner.vault.decrypt(&changed).is_err());
    let mut forged = ciphertext.clone();
    forged.epoch = 1;
    assert!(bob.vault.decrypt(&forged).is_err());
    c_client.request(Command::Network(true)).await?;
    wait(&mut c_client, 4).await?;
    assert_eq!(c_client.request(Command::Pull).await?, fresh);
    assert_eq!(c_client.describe(first).await?, item);
    let query = HistoryQuery {
        text: "海棠".into(),
        filter: HistoryFilter {
            tag: Some(TAG.into()),
            ..Default::default()
        },
        ..Default::default()
    };
    assert_eq!(
        c_client.query(query).await?.rows[0].title.as_deref(),
        Some(TITLE)
    );
    let mut recovered =
        EncryptedSession::register(&d, &invite().await?, DeviceKeys::new(pk)?, &TestStore(4))
            .await?;
    let wrong = DeviceKeys::owner()?.recovery_code()?;
    assert!(
        recovered
            .sync(Some(&Recovery::parse(&wrong)?))
            .await
            .is_err()
    );
    assert_eq!(recovered.vault.epoch(), 0);
    recovered.sync(Some(&Recovery::parse(&recovery)?)).await?;
    assert_eq!(
        recovered.vault.decrypt(&ciphertext)?.0.representations[0].payload,
        Payload::Inline(fresh.as_bytes().to_vec())
    );
    owner.admit(recovered.transport.credentials.device).await?;
    server.compact_events(EventSeq::try_from(4_i64)?).await?;
    let mut restored = start(&d, 4)?;
    wait(&mut restored, 4).await?;
    assert_eq!(restored.describe(first).await?, item);
    for root in [&a, &b, &c, &d] {
        let db = root.join(format!("e2ee_{}.db", hex::encode(sid.0)));
        assert!(
            !root.join("client.db").exists() && db.exists() && db.with_extension("db-wal").exists()
        );
        assert!(!rusqlite::Connection::open(db)?.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name LIKE '%fts%')",
            [],
            |r| r.get::<_, bool>(0)
        )?);
        assert!(audit(root)? >= 4);
    }
    for suffix in ["", "-wal", "-shm"] {
        assert!(dir.join(format!("server/server.db{suffix}")).is_file());
    }
    assert!(audit(&dir.join("server"))? >= 7);
    assert!(audit(&dir.join("server/cas"))? >= 3);
    assert!(audit(&c.join("client/cas"))? >= 2);
    server.shutdown().await?;
    assert!(
        sc_server::run_server(dir.join("server"), "127.0.0.1:0".parse()?)
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn admin_device_delete_rotates_epoch_in_one_transaction() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let server =
        sc_server::run_encrypted(tmp.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let ep = server.address.to_string();
    let root = tmp.path().join("owner");
    let mut owner = EncryptedSession::register(
        &root,
        &server.pairing_uri(&ep).await?,
        DeviceKeys::owner()?,
        &TestStore(2),
    )
    .await?;
    owner.rotate(None).await?;
    let code = owner
        .transport
        .invite(&IssueInvitation {
            endpoint: ep,
            alt: vec![],
            ttl_secs: 300,
        })
        .await?;
    let guest = EncryptedSession::register(
        &tmp.path().join("guest"),
        &code.uri,
        DeviceKeys::new(owner.vault.device.public().signing)?,
        &TestStore(3),
    )
    .await?;
    let id = guest.transport.credentials.device;
    owner.admit(id).await?;
    let api = owner.transport.clone();
    assert!(api.remove_device(&hex::encode(id.0)).await.is_err());
    assert!(guest.transport.connect().await.is_ok());
    let mut client = Client::start_encrypted(&root, owner, Default::default())?;
    wait(&mut client, 0).await?;
    client.remove_device(&hex::encode(id.0)).await?;
    assert_eq!(client.key_epoch(), Some(2));
    assert_eq!(api.roster().await?.epoch, 2);
    assert!(guest.transport.connect().await.is_err());
    Ok(())
}

#[tokio::test]
async fn encrypted_file_capture_requires_explicit_export_even_with_auto_sync_enabled() -> Result<()>
{
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let server = sc_server::run_encrypted(dir.join("server"), "127.0.0.1:0".parse()?).await?;
    let endpoint = server.address.to_string();
    let (a, b) = (dir.join("owner"), dir.join("member"));
    let mut owner = EncryptedSession::register(
        &a,
        &server.pairing_uri(&endpoint).await?,
        DeviceKeys::owner()?,
        &TestStore(1),
    )
    .await?;
    owner.rotate(None).await?;
    let member = EncryptedSession::register(
        &b,
        &server.pairing_uri(&endpoint).await?,
        DeviceKeys::new(owner.vault.device.public().signing)?,
        &TestStore(2),
    )
    .await?;
    owner.admit(member.transport.credentials.device).await?;
    let mut sender = Client::start_encrypted(&a, owner, ContentPolicy::default())?;
    let mut receiver = Client::start_encrypted(&b, member, ContentPolicy::default())?;
    for client in [&mut sender, &mut receiver] {
        client.configure_files(Some(Default::default()));
        wait(client, 0).await?;
    }
    let path = dir.join(TITLE);
    fs::write(&path, SECRET)?;
    sender.request(Command::CapturePath(path)).await?;
    wait(&mut receiver, 1).await?;
    let (id, head_rev) = {
        let s = receiver.status.borrow();
        (s.head.context("encrypted file head")?, s.head_rev)
    };
    let item = receiver.describe(id).await?;
    assert_eq!(item.title.as_deref(), Some(TITLE));
    assert!(!receiver.writes.has_changed()?);
    assert!(receiver.writes.borrow().is_none());
    let mut offer = sc_core::ClipboardFile {
        owner: id,
        head_rev,
        generation: 1,
        directory: false,
        path: TITLE.into(),
    };
    let err = receiver
        .receive_file(&mut offer)
        .await
        .expect_err("automatic export");
    assert!(err.to_string().contains("unavailable in encrypted spaces"));
    assert!(!b.join("staging").exists());
    audit(&b)?;
    let export = dir.join("explicit");
    fs::create_dir(&export)?;
    let output = receiver.request(Command::PullFile(export)).await?;
    assert_eq!(fs::read(output)?, SECRET.as_bytes());
    Ok(())
}
