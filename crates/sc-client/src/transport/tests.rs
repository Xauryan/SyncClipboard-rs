use super::*;
use sc_protocol::BLOB_LIMIT;
use sc_server::run_server;

#[tokio::test]
async fn http2_origin_pair_expiry_and_blob_states() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("server");
    let server = run_server(&dir, "127.0.0.1:0".parse()?).await?;
    let ep = server.address.to_string();
    let uri = server.pairing_uri(&ep).await?;
    let db = rusqlite::Connection::open(dir.join("server.db"))?;
    db.execute("UPDATE pairing_codes SET expires_at_ms=0", [])?;
    assert!(pair(&uri, "expired").await.is_err());
    let uri = server.pairing_uri(&ep).await?;
    let api = Transport::new(pair(&uri, "test").await?)?;
    let req = Request::post(format!("https://{ep}/v1/devices/pair"))
        .header(header::ORIGIN, "https://example.org")
        .body(body(vec![]))?;
    let res = api.https.request(req).await?;
    assert_eq!(res.version(), hyper::Version::HTTP_2);
    assert_eq!(res.status(), StatusCode::FORBIDDEN);

    let id = BlobId::digest(b"data");
    let path = format!("blobs/{}", hex::encode(id.0));
    assert!(!api.has(id).await?);
    let res = api
        .request(Method::PUT, &path, body(b"wrong".to_vec()))
        .await?;
    assert_eq!(res.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert!(!api.has(id).await?);
    assert_eq!(
        api.request(Method::GET, &path, body(vec![]))
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    let stream = futures_util::stream::iter(
        (0..=BLOB_LIMIT / STREAM_BUFFER)
            .map(|_| Ok::<_, io::Error>(Frame::data(Bytes::from(vec![1; STREAM_BUFFER])))),
    );
    let res = api
        .request(Method::PUT, &path, StreamBody::new(stream).boxed_unsync())
        .await?;
    assert_eq!(res.status(), StatusCode::PAYLOAD_TOO_LARGE);
    db.execute("UPDATE blobs SET state=2", [])?;
    assert_eq!(
        api.request(Method::PUT, &path, body(b"data".to_vec()))
            .await?
            .status(),
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert!(!api.has(id).await?);
    Ok(())
}

// Keep the paired TLS identity while controlling the exact order of replies.
async fn peer(
    root: &Path,
) -> Result<(
    Credentials,
    tokio::net::TcpListener,
    tokio_rustls::TlsAcceptor,
)> {
    let server = run_server(root, "127.0.0.1:0".parse()?).await?;
    let uri = server.pairing_uri(&server.address.to_string()).await?;
    let mut creds = pair(&uri, "test").await?;
    server.shutdown().await?;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    creds.set_endpoint(&listener.local_addr()?.to_string())?;
    let config = rustls::ServerConfig::builder_with_provider(
        tls::config(creds.pin)?.crypto_provider().clone(),
    )
    .with_protocol_versions(&[&rustls::version::TLS13])?
    .with_no_client_auth()
    .with_single_cert(
        vec![fs::read(root.join("cert.der"))?.into()],
        rustls::pki_types::PrivatePkcs8KeyDer::from(fs::read(root.join("key.der"))?).into(),
    )?;
    Ok((
        creds,
        listener,
        tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(config)),
    ))
}

#[tokio::test]
async fn download_deadline_preserves_partial_bytes_for_if_range() -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir()?;
    let (creds, listener, tls) = peer(&dir.path().join("server")).await?;
    let data = Transport::new(creds)?;
    let cas = Cas::new(dir.path().join("client"))?;
    let id = BlobId::digest(b"data");
    let path = cas.path(id);
    let download = || {
        let data = data.clone();
        let cas = cas.clone();
        tokio::spawn(async move { data.get(cas, id, 4).await })
    };
    let task = download();
    let mut socket = tls.accept(listener.accept().await?.0).await?;
    socket.read_exact(&mut [0; 3]).await?;
    socket
        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nd")
        .await?;
    let part = path.with_extension("part");
    timeout(Duration::from_secs(2), async {
        while !fs::metadata(&part).is_ok_and(|p| p.len() == 1) {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(31)).await;
    tokio::time::resume();
    assert!(timeout(Duration::from_secs(2), task).await??.is_err());
    assert!(!path.exists());
    assert_eq!(fs::read(&part)?, b"d");
    drop(socket);
    let task = download();
    let mut socket = tls.accept(listener.accept().await?.0).await?;
    let mut req = Vec::new();
    while !req.ends_with(b"\r\n\r\n") {
        req.push(socket.read_u8().await?);
    }
    let req = String::from_utf8(req)?.to_ascii_lowercase();
    let etag = format!("\"{}\"", hex::encode(id.0));
    assert!(req.contains("range: bytes=1-\r\n"));
    assert!(req.contains(&format!("if-range: {etag}")));
    socket.write_all(format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 1-3/4\r\nETag: {etag}\r\nContent-Length: 3\r\n\r\nata").as_bytes()).await?;
    task.await??;
    assert!(!part.exists());
    assert!(path.metadata()?.permissions().readonly());
    assert_eq!(fs::read(path)?, b"data");
    Ok(())
}

#[tokio::test]
async fn interleaved_ack_and_broadcast_replay_on_one_socket() -> Result<()> {
    use crate::{Client, Command};
    use futures_util::{SinkExt, StreamExt};
    use sc_core::ContentPolicy;
    use sc_model::{ClipItem, EventSeq, HeadRev, Mime, Payload, Representation};
    use sc_protocol::{Change, WireMessage as Msg};
    use tokio_tungstenite::tungstenite::Message;
    let dir = tempfile::tempdir()?;
    let (creds, listener, tls) = peer(&dir.path().join("server")).await?;
    let mut client = Client::start(&dir.path().join("client"), creds, ContentPolicy::default())?;
    let stream = tls.accept(listener.accept().await?.0).await?;
    let mut ws = tokio_tungstenite::accept_async(stream).await?;
    let seq = |n: i64| EventSeq::try_from(n).expect("sequence");
    let frame = |msg: Msg| Message::Binary(msg.encode().expect("frame").into());
    let changes = |range: std::ops::RangeInclusive<i64>| {
        let events: Vec<_> = range
            .map(|n| {
                let item = ClipItem {
                    representations: vec![Representation {
                        mime: Mime::Text,
                        payload: Payload::Inline(n.to_string().into_bytes()),
                    }],
                    title: None,
                    tags: vec![],
                };
                Change {
                    encrypted: None,
                    meta: Default::default(),
                    event_seq: seq(n),
                    item_id: item.item_id(),
                    item: Some(item),
                    op_id: None,
                }
            })
            .collect();
        let last = events.last().expect("non-empty");
        frame(Msg::Changes {
            head_rev: HeadRev(last.event_seq.get() as u64),
            head_item_id: Some(last.item_id),
            events,
            has_more: false,
            mutation_ack: false,
        })
    };
    let next = async |ws: &mut tokio_tungstenite::WebSocketStream<_>| {
        let packet = timeout(Duration::from_secs(2), ws.next())
            .await?
            .context("disconnected")??;
        Ok::<_, anyhow::Error>(Msg::decode(&packet.into_data())?)
    };
    let Msg::Hello { mut state, .. } = next(&mut ws).await? else {
        anyhow::bail!("missing hello")
    };
    state.event_seq = seq(10);
    ws.send(frame(Msg::Welcome {
        state,
        server_ts_ms: 0,
        head_item_id: None,
    }))
    .await?;
    let since = |n| Msg::SyncSince {
        space_epoch: state.space_epoch,
        event_seq: seq(n),
    };
    assert_eq!(next(&mut ws).await?, since(0));
    ws.send(changes(1..=10)).await?;
    client.request(Command::Push("12".into())).await?;
    let Msg::AppendClip { op_id, item, .. } = next(&mut ws).await? else {
        anyhow::bail!("missing append")
    };
    ws.send(frame(Msg::AppendAck {
        op_id,
        event_seq: seq(12),
        head_rev: HeadRev(12),
        became_head: true,
        head_item_id: Some(item.item_id()),
    }))
    .await?;
    assert_eq!(next(&mut ws).await?, since(10));
    ws.send(changes(11..=11)).await?;
    ws.send(changes(13..=13)).await?;
    // The first replay was already assembled when 13 was appended.
    ws.send(changes(11..=12)).await?;
    assert_eq!(next(&mut ws).await?, since(12));
    ws.send(changes(13..=13)).await?;
    let _ = timeout(
        Duration::from_secs(2),
        client.status.wait_for(|s| s.online && s.cursor == seq(13)),
    )
    .await??;
    // A gap also needs repair outside a running replay.
    ws.send(changes(15..=15)).await?;
    assert_eq!(next(&mut ws).await?, since(13));
    ws.send(changes(14..=15)).await?;
    let _ = timeout(
        Duration::from_secs(2),
        client.status.wait_for(|s| s.online && s.cursor == seq(15)),
    )
    .await??;
    assert_eq!(client.request(Command::History).await?.lines().count(), 15);
    Ok(())
}

mod bridge;
mod chunks;
mod trees;

#[tokio::test]
async fn discard_unusable_parts_and_restart_after_416() -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir()?;
    let (creds, listener, tls) = peer(&dir.path().join("server")).await?;
    let api = Transport::new(creds)?;
    let cas = Cas::new(dir.path().join("client"))?;
    let id = BlobId::digest(b"data");
    let path = cas.path(id);
    let part = path.with_extension("part");
    fs::create_dir_all(path.parent().context("shard")?)?;

    let fetch = async |response: &str, resume: bool| -> Result<bool> {
        let data = api.clone();
        let dest = cas.clone();
        let task = tokio::spawn(async move { data.get(dest, id, 4).await });
        let mut socket = tls
            .accept(timeout(Duration::from_secs(3), listener.accept()).await??.0)
            .await?;
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(socket.read_u8().await?);
        }
        let request = String::from_utf8(request)?.to_ascii_lowercase();
        assert_eq!(request.contains("\r\nrange: bytes="), resume);
        let reply = format!("HTTP/1.1 {response}");
        socket.write_all(reply.as_bytes()).await?;
        socket.flush().await?;
        // For an intentionally truncated response, wait until the receiver
        // has persisted the prefix before sending TLS close_notify.
        if response.ends_with("\r\n\r\nd") {
            timeout(Duration::from_secs(3), async {
                while !tokio::fs::metadata(&part).await.is_ok_and(|m| m.len() == 1) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .context("receiver did not write the response prefix")?;
        }
        socket.shutdown().await?;
        Ok(timeout(Duration::from_secs(3), task).await??.is_ok())
    };
    // Truncation and service errors keep a useful prefix.
    assert!(
        !fetch(
            "200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nd",
            false
        )
        .await?
    );
    assert_eq!(fs::read(&part)?, b"d");
    assert!(
        !fetch(
            "503 Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            true
        )
        .await?
    );
    assert_eq!(fs::read(&part)?, b"d");

    for response in [
        "403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        "404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        "410 Gone\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        "206 Partial Content\r\nContent-Range: bytes 2-3/4\r\nContent-Length: 2\r\nConnection: close\r\n\r\nta",
        "200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\ndata!",
        "416 Range Not Satisfiable\r\nContent-Range: bytes */4\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    ] {
        fs::write(&part, b"d")?;
        assert!(!fetch(response, true).await?);
        assert!(!part.exists() && !path.exists(), "{response}");
    }
    assert!(
        fetch(
            "200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndata",
            false
        )
        .await?
    );
    assert_eq!(fs::read(&path)?, b"data");
    assert!(path.metadata()?.permissions().readonly());
    Ok(())
}

#[tokio::test]
async fn nested_directory_delta_plan_and_alias_limit() -> Result<()> {
    use sc_core::tree::{self, Target, TreeMaterializer};
    use sc_model::{CHUNK_SIZE, SubtreeRef, TreeContent, TreeEntry, TreeManifest};
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let server = run_server(root.join("server"), "127.0.0.1:0".parse()?).await?;
    let uri = server.pairing_uri(&server.address.to_string()).await?;
    let api = Transport::new(pair(&uri, "sender").await?)?;
    let uri = server.pairing_uri(&server.address.to_string()).await?;
    let other = Transport::new(pair(&uri, "receiver").await?)?;
    let a = Cas::new(root.join("a"))?;
    let b = Cas::new(root.join("b"))?;
    let src = root.join("src");
    for i in 0..100 {
        let folder = src.join(format!("level/{}", i / 10));
        fs::create_dir_all(&folder)?;
        let bytes = if i == 99 {
            vec![0; CHUNK_SIZE as usize * 3]
        } else {
            format!("file-{i}").into_bytes()
        };
        fs::write(folder.join(i.to_string()), bytes)?;
    }
    let snapshot = || -> Result<_> { Ok(tree::descriptor(&tree::scan(&a, &src)?.item)?.0) };
    let first = snapshot()?;
    let all = api.put_tree(&a, first).await?;
    assert_eq!(
        (all.probe_rounds, all.leaves, all.chunk_manifests, all.trees),
        (1, 100, 1, 12)
    );
    let plan = other.tree_plan(first, &Default::default()).await?;
    assert_eq!(
        (plan.leaves.len(), plan.trees.len(), plan.chunks.len()),
        (100, 12, 1)
    );
    let old = other.get_tree(&b, first).await?;
    fs::write(src.join("level/4/42"), b"changed")?;
    let second = snapshot()?;
    let delta = api.put_tree(&a, second).await?;
    assert_eq!(
        (
            delta.probe_rounds,
            delta.leaves,
            delta.leaf_bytes,
            delta.chunk_manifests,
            delta.trees
        ),
        (1, 1, 7, 0, 3)
    );
    let plan = other
        .tree_plan(
            second,
            &sc_protocol::TreeRequest {
                known_subtrees: old.order,
                known_blobs: old.leaves.into_keys().collect(),
            },
        )
        .await?;
    assert_eq!(plan.leaves, [BlobId::digest(b"changed")]);
    assert_eq!((plan.trees.len(), plan.chunks.len()), (3, 0));
    other.get_tree(&b, second).await?;
    let out = root.join("out");
    TreeMaterializer {
        cas: &b,
        target: Target::Unix,
    }
    .materialize(second, &out)?;
    assert_eq!(tree::descriptor(&tree::scan(&b, &out)?.item)?.0, second);
    for i in 0..100 {
        let path = format!("level/{}/{i}", i / 10);
        assert_eq!(fs::read(out.join(&path))?, fs::read(src.join(path))?);
    }
    let zero = BlobId::digest(&vec![0; CHUNK_SIZE as usize]);
    let repeated = |n, content| -> Result<_> {
        let entries = (0..n)
            .map(|i| TreeEntry::new(vec![format!("{i:05}")], content))
            .collect::<Result<_, _>>()?;
        Ok(a.import(sc_protocol::encode_tree(&TreeManifest { entries })?.as_slice())?)
    };
    let subtree = repeated(
        1024,
        TreeContent::File {
            blob: zero,
            size: CHUNK_SIZE,
        },
    )?;
    api.seal_manifest(&a, subtree, false).await?;
    let bomb = repeated(6, TreeContent::Subtree(SubtreeRef(subtree)))?;
    assert!(
        api.seal_manifest(&a, bomb, false)
            .await
            .expect_err("12 GiB")
            .to_string()
            .contains("413")
    );
    assert!(!api.has(bomb).await?);
    let dest = root.join("bomb");
    assert!(
        TreeMaterializer {
            cas: &a,
            target: Target::Unix
        }
        .materialize(bomb, &dest)
        .is_err()
    );
    assert!(!dest.exists());
    let empty = a.import(&b""[..])?;
    api.put(&a, empty).await?;
    let many = repeated(
        1000,
        TreeContent::File {
            blob: empty,
            size: 0,
        },
    )?;
    api.seal_manifest(&a, many, false).await?;
    let entries = repeated(100, TreeContent::Subtree(SubtreeRef(many)))?;
    assert!(
        api.seal_manifest(&a, entries, false)
            .await
            .expect_err("100100 entries")
            .to_string()
            .contains("413")
    );
    assert!(tree::Graph::load(&a, entries).is_err());
    let missing = repeated(1, TreeContent::Subtree(SubtreeRef(empty)))?;
    assert!(
        api.seal_manifest(&a, missing, false)
            .await
            .expect_err("untyped")
            .to_string()
            .contains("409")
    );
    let db = sc_storage::open(root.join("server/server.db"))?;
    let edges: i64 = db.query_row(
        "SELECT count(*) FROM blob_edges WHERE parent_id=?",
        [subtree.0],
        |r| r.get(0),
    )?;
    assert_eq!(edges, 1);
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn peer_hint_verified_and_lifetime_is_independent() -> Result<()> {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("server");
    let peer = tmp.path().join("client/cas");
    let source = Cas::new(&peer)?;
    let server = sc_server::run_with_peer(&dir, "127.0.0.1:0".parse()?, Some(&peer)).await?;
    let ep = server.address.to_string();
    let api =
        Transport::new(pair(&server.pairing_uri(&ep).await?, "local").await?)?.local_peer(true);
    let payload = b"immutable payload";
    let id = source.import(payload.as_slice())?;
    let hint = |id: BlobId, value: &str| -> Result<_> {
        Ok(
            Request::put(format!("https://{ep}/v1/blobs/{}", hex::encode(id.0)))
                .header(header::AUTHORIZATION, api.bearer())
                .header("X-Local-Peer-Hint", value)
                .body(body(vec![]))?,
        )
    };
    assert_eq!(
        api.https.request(hint(id, "../path")?).await?.status(),
        StatusCode::BAD_REQUEST
    );
    let wrong = BlobId::digest(b"wrong");
    let path = source.path(wrong);
    fs::create_dir_all(path.parent().expect("shard"))?;
    symlink(source.path(id), &path)?;
    assert_eq!(
        api.https.request(hint(wrong, "1")?).await?.status(),
        StatusCode::PRECONDITION_FAILED
    );
    fs::remove_file(&path)?;
    fs::hard_link(source.path(id), &path)?;
    assert_eq!(
        api.https.request(hint(wrong, "1")?).await?.status(),
        StatusCode::PRECONDITION_FAILED
    );
    assert!(!api.has(wrong).await?);
    assert_eq!(
        api.https.request(hint(id, "1")?).await?.status(),
        StatusCode::NO_CONTENT
    );
    let remote = Cas::new(dir.join("cas"))?;
    assert_eq!(fs::read(remote.path(id))?, payload);
    let mut db = sc_storage::open(dir.join("server.db"))?;
    sc_storage::mark(&mut db, i64::MAX)?;
    sc_storage::sweep(&mut db, &remote)?;
    assert!(!remote.path(id).exists());
    assert_eq!(fs::read(source.path(id))?, payload);
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn paged_have_blobs_prunes_a_whole_unchanged_branch() -> Result<()> {
    use sc_core::tree;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let src = dir.join("src");
    fs::create_dir_all(src.join("branch"))?;
    for i in 0..4096u32 {
        fs::write(src.join("branch").join(i.to_string()), i.to_le_bytes())?;
    }
    let server = run_server(dir.join("server"), "127.0.0.1:0".parse()?).await?;
    let uri = server.pairing_uri(&server.address.to_string()).await?;
    let api = Transport::new(pair(&uri, "paged").await?)?;
    let cas = Cas::new(dir.join("cas"))?;
    let snapshot = || -> Result<_> { Ok(tree::descriptor(&tree::scan(&cas, &src)?.item)?.0) };
    fs::write(src.join("one"), b"first")?;
    let first = snapshot()?;
    let transfer = api.put_tree(&cas, first).await?;
    assert_eq!(
        (transfer.probe_rounds, transfer.leaves, transfer.trees),
        (2, 4097, 2)
    );
    fs::write(src.join("one"), b"second")?;
    let second = snapshot()?;
    let delta = api.put_tree(&cas, second).await?;
    assert_eq!(
        (
            delta.probe_rounds,
            delta.leaves,
            delta.leaf_bytes,
            delta.trees
        ),
        (2, 1, 6, 1)
    );
    let hit = api.put_tree(&cas, second).await?;
    assert_eq!((hit.probe_rounds, hit.leaves, hit.trees), (1, 0, 0));
    Ok(())
}
mod encrypted;

#[test]
fn concurrent_downloads_share_only_one_blob_and_root() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(4)
        .build()?
        .block_on(concurrent_downloads())
}

async fn concurrent_downloads() -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir()?;
    let (creds, listener, tls) = peer(&dir.path().join("server")).await?;
    let api = Transport::new(creds.clone())?;
    let second = Transport::new(creds)?;
    let cas = Cas::new(dir.path().join("a"))?;
    let other = Cas::new(dir.path().join("b"))?;
    let accept = async |id: BlobId| -> Result<_> {
        let mut socket = tls
            .accept(timeout(Duration::from_secs(3), listener.accept()).await??.0)
            .await?;
        let mut req = Vec::new();
        while !req.ends_with(b"\r\n\r\n") {
            req.push(socket.read_u8().await?);
        }
        assert!(
            String::from_utf8(req)?.starts_with(&format!("GET /v1/blobs/{} ", hex::encode(id.0)))
        );
        Ok(socket)
    };
    let start = |api: &Transport, dest: &Cas, id| {
        let (api, dest) = (api.clone(), dest.clone());
        tokio::spawn(async move { api.get(dest, id, 4).await })
    };
    for (i, cancel) in [None, Some(0), Some(2)].into_iter().enumerate() {
        let data = format!("abc{i}");
        let id = BlobId::digest(data.as_bytes());
        let mut calls = vec![start(&api, &cas, id)];
        let mut socket = accept(id).await?;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\na")
            .await?;
        let part = cas.path(id).with_extension("part");
        timeout(Duration::from_secs(3), async {
            while !tokio::fs::metadata(&part).await.is_ok_and(|m| m.len() == 1) {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        for transport in [&api, &api, &second] {
            calls.push(start(transport, &cas, id));
        }
        // These requests must complete before the first response is released.
        let mut different = data.clone();
        different.replace_range(..1, "x");
        for (dest, body) in [(&cas, &different), (&other, &data)] {
            let key = BlobId::digest(body.as_bytes());
            let task = start(&api, dest, key);
            let mut independent = accept(key).await?;
            independent
                .write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\n{body}"
                    )
                    .as_bytes(),
                )
                .await?;
            timeout(Duration::from_secs(3), task).await???;
            assert_eq!(fs::read(dest.path(key))?, body.as_bytes());
        }
        if let Some(index) = cancel {
            let cancelled = calls.remove(index);
            cancelled.abort();
            assert!(
                cancelled
                    .await
                    .expect_err("cancelled caller")
                    .is_cancelled()
            );
        }
        socket.write_all(&data.as_bytes()[1..]).await?;
        for task in calls {
            timeout(Duration::from_secs(3), task).await???;
        }
        assert_eq!(fs::read(cas.path(id))?, data.as_bytes());
        assert!(!part.exists());
        // A cache hit and all four callers consume exactly the single GET above.
        timeout(Duration::from_secs(2), api.get(cas.clone(), id, 4)).await??;
        assert!(futures_util::poll!(Box::pin(listener.accept())).is_pending());
    }
    Ok(())
}

#[tokio::test]
async fn invitations_are_one_use_revocable_and_scoped() -> Result<()> {
    let root = tempfile::tempdir()?;
    let server = run_server(root.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let ep = server.address.to_string();
    let legacy = server.pairing_uri(&ep).await?;
    assert!(legacy.starts_with("syncclip://pair?v=1&"));
    let admin = Transport::new(pair(&legacy, "owner").await?)?;
    assert!(admin.capabilities().await?.can_manage);
    let issue = sc_model::IssueInvitation {
        endpoint: ep,
        ttl_secs: 300,
        alt: vec![],
    };
    let code = admin.invite(&issue).await?;
    assert!(code.uri.starts_with("syncclip://pair?v=2&"));
    let status = admin.invitation(&code.invitation_id).await?;
    assert_eq!(
        status.issued_by,
        Some(hex::encode(admin.credentials.device.0))
    );
    admin.revoke_invitation(&code.invitation_id).await?;
    assert!(
        admin
            .invitation(&code.invitation_id)
            .await?
            .revoked_at_ms
            .is_some()
    );
    assert!(pair(&code.uri, "revoked").await.is_err());
    let code = admin.invite(&issue).await?;
    let (a, b) = tokio::join!(pair(&code.uri, "alice"), pair(&code.uri, "bob"));
    assert_ne!(a.is_ok(), b.is_ok());
    let member = Transport::new(a.or(b)?)?;
    assert!(
        admin
            .invitation(&code.invitation_id)
            .await?
            .consumed_at_ms
            .is_some()
    );
    assert_eq!(admin.devices().await?.len(), 2);
    admin
        .remove_device(&hex::encode(member.credentials.device.0))
        .await?;
    assert!(member.capabilities().await.is_err());
    for _ in 0..10 {
        admin.invite(&issue).await?;
    }
    assert!(admin.invite(&issue).await.is_err());
    Ok(())
}

#[tokio::test]
async fn verified_resume_progress_and_consumer_cancellation() -> Result<()> {
    use std::sync::atomic::Ordering;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let dir = tempfile::tempdir()?;
    let (creds, listener, tls) = peer(&dir.path().join("server")).await?;
    let api = Transport::new(creds)?;
    let cas = Cas::new(dir.path().join("client"))?;
    let id = BlobId::digest(b"abcdef");
    let path = cas.path(id);
    let part = path.with_extension("part");
    fs::create_dir_all(path.parent().context("shard")?)?;
    fs::write(&part, b"ab")?;
    let a = api.download(cas.clone(), id, 6)?;
    let b = api.download(cas.clone(), id, 6)?;
    let progress = a.progress();
    assert!(Arc::ptr_eq(&progress, &b.progress()));
    let mut socket = tls.accept(listener.accept().await?.0).await?;
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(socket.read_u8().await?);
    }
    assert!(
        String::from_utf8(request)?
            .to_lowercase()
            .contains("range: bytes=2-")
    );
    assert_eq!(progress.load(Ordering::Acquire), 0);
    socket.write_all(format!("HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 2-5/6\r\nETag: \"{}\"\r\nContent-Length: 4\r\n\r\n",hex::encode(id.0)).as_bytes()).await?;
    let wait = async |n| {
        timeout(Duration::from_secs(2), async {
            while progress.load(Ordering::Acquire) != n {
                tokio::task::yield_now().await;
            }
        })
        .await
    };
    wait(2).await?;
    drop(a);
    socket.write_all(b"cd").await?;
    wait(4).await?;
    assert!(part.exists());
    drop(b);
    timeout(Duration::from_secs(2), async {
        while part.exists() {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert!(!path.exists());
    assert!(
        timeout(Duration::from_secs(2), socket.read_u8())
            .await?
            .is_err()
    );
    Ok(())
}

#[test]
fn immediate_retry_waits_for_cancelled_writer_across_runtimes() -> Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .max_blocking_threads(1)
            .build()
    };
    let old = runtime()?;
    let retry = runtime()?;
    let dir = tempfile::tempdir()?;
    let cas = Cas::new(dir.path().join("client"))?;
    let bytes = b"replacement";
    let id = BlobId::digest(bytes);
    let size = bytes.len() as u64;
    let path = cas.path(id);
    let part = path.with_extension("part");
    let (first, mut socket) = old.block_on(async {
        let (creds, listener, tls) = peer(&dir.path().join("peer")).await?;
        let download = Transport::new(creds)?.download(cas.clone(), id, size)?;
        let mut socket = tls.accept(listener.accept().await?.0).await?;
        let mut req = Vec::new();
        while !req.ends_with(b"\r\n\r\n") {
            req.push(socket.read_u8().await?);
        }
        socket
            .write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\n\r\nx").as_bytes())
            .await?;
        timeout(Duration::from_secs(3), async {
            while !part.metadata().is_ok_and(|m| m.len() == 1) {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        Ok::<_, anyhow::Error>((download, socket))
    })?;
    let (api, server) = retry.block_on(async {
        let server = run_server(dir.path().join("server"), "127.0.0.1:0".parse()?).await?;
        let creds = pair(
            &server.pairing_uri(&server.address.to_string()).await?,
            "client",
        )
        .await?;
        let api = Transport::new(creds)?;
        let src = Cas::new(dir.path().join("source"))?;
        src.put(id, bytes.as_slice())?;
        api.put(&src, id).await?;
        Ok::<_, anyhow::Error>((api, server))
    })?;
    // Stop driving the first executor. Its abort is queued but cannot yet
    // unlock or unlink the stale prefix. Drain the retry's blocking pool.
    drop(first);
    let second = retry.block_on(async {
        let download = api.download(cas.clone(), id, size)?;
        tokio::task::yield_now().await;
        tokio::task::spawn_blocking(|| {}).await?;
        tokio::task::yield_now().await;
        Ok::<_, anyhow::Error>(download)
    })?;
    // Windows forbids reading the locked prefix through a second handle.
    #[cfg(not(windows))]
    assert_eq!(fs::read(&part)?, b"x");
    // Let the async worker cancel the request with its only blocking thread
    // occupied. Unlink must stay queued until that thread is available.
    let (release, resume) = std::sync::mpsc::channel();
    let blocked = old.spawn_blocking(move || resume.recv_timeout(Duration::from_secs(5)));
    old.block_on(async {
        assert!(
            timeout(Duration::from_secs(3), socket.read_u8())
                .await?
                .is_err()
        );
        assert_eq!(part.metadata()?.len(), 1);
        release.send(())?;
        blocked.await??;
        timeout(Duration::from_secs(3), async {
            while part.exists() {
                tokio::task::yield_now().await;
            }
        })
        .await?;
        Ok::<_, anyhow::Error>(())
    })?;
    retry.block_on(async {
        timeout(Duration::from_secs(5), second.wait()).await??;
        server.shutdown().await
    })?;
    assert_eq!(fs::read(path)?, bytes);
    assert!(!part.exists());
    Ok(())
}
