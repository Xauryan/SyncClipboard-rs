use super::*;
use sc_model::{CHUNK_SIZE, ChunkManifest};
use sc_protocol::{UploadPlan, UploadRequest};

async fn range(api: &Transport, id: BlobId, range: &str, etag: &str) -> Result<Response<Incoming>> {
    let request = Request::get(format!(
        "https://{}/v1/blobs/{}",
        api.credentials.endpoint,
        hex::encode(id.0)
    ))
    .header(header::AUTHORIZATION, api.bearer())
    .header(header::RANGE, range)
    .header(header::IF_RANGE, etag)
    .body(body(vec![]))?;
    Ok(api.https.request(request).await?)
}

#[tokio::test]
async fn restart_resumes_only_missing_chunks_and_cross_chunk_ranges() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("server");
    let server = run_server(&dir, "127.0.0.1:0".parse()?).await?;
    let address = server.address;
    let creds = pair(&server.pairing_uri(&address.to_string()).await?, "alice").await?;
    let api = Transport::new(creds.clone())?;
    let second =
        Transport::new(pair(&server.pairing_uri(&address.to_string()).await?, "bob").await?)?;
    let mut bytes = vec![0; 11 * 524288];
    let step = CHUNK_SIZE as usize;
    for (i, part) in bytes.chunks_mut(step).enumerate() {
        part.fill((i + 1) as u8)
    }
    let size = bytes.len() as u64;
    let id = BlobId::digest(&bytes);
    let chunks: Vec<_> = bytes.chunks(step).map(BlobId::digest).collect();
    let cas = Cas::new(root.path().join("source"))?;
    cas.put(id, bytes.as_slice())?;
    let first = api.upload_plan(&cas, id).await?;
    assert_eq!(first.missing_chunks, [0, 1, 2]);
    let path = format!("uploads/{}", hex::encode(first.upload_id));
    assert_eq!(
        second
            .request(Method::GET, &path, body(vec![]))
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        api.request(
            Method::PUT,
            &format!("{path}/chunks/0"),
            body(vec![42; step])
        )
        .await?
        .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        api.request(
            Method::PUT,
            &format!("{path}/chunks/0"),
            body(bytes[..step].to_vec())
        )
        .await?
        .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        api.request(Method::POST, &format!("{path}/complete"), body(vec![]))
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    assert!(!api.has(id).await?);
    server.shutdown().await?;
    drop(api);
    // Reopen an M2 database that predates the completed column.
    rusqlite::Connection::open(dir.join("server.db"))?
        .execute("ALTER TABLE uploads DROP COLUMN completed", [])?;
    let server = run_server(&dir, address).await?;
    let api = Transport::new(creds)?;
    let plan = api.upload_plan(&cas, id).await?;
    assert_eq!(plan.upload_id, first.upload_id);
    assert_eq!(plan.missing_chunks, [1, 2]);
    let db = rusqlite::Connection::open(dir.join("server.db"))?;
    // INSERT (including an UPSERT) would expose an accidental re-declaration
    // or a duplicate PUT of the already sealed first chunk.
    db.execute_batch(&format!(
        "CREATE TRIGGER fail_recreate BEFORE INSERT ON uploads
        BEGIN SELECT raise(ABORT,'unexpected POST'); END;
        CREATE TRIGGER fail_repeat BEFORE INSERT ON blobs WHEN NEW.blob_id=X'{}'
        BEGIN SELECT raise(ABORT,'duplicate PUT'); END;",
        hex::encode(chunks[0].0)
    ))?;
    api.put(&cas, id).await?;
    db.execute_batch("DROP TRIGGER fail_recreate; DROP TRIGGER fail_repeat")?;
    assert!(api.has(id).await?);
    assert!(!cas.path(id).with_extension("upload").exists());
    assert!(db.query_row(
        "SELECT completed FROM uploads WHERE upload_id=?",
        [first.upload_id],
        |r| r.get::<_, bool>(0)
    )?);
    let complete_url = format!("{path}/complete");
    // Neither an interrupted completion reply nor another device finding a
    // sealed parent should require another pass over the bytes.
    let server_cas = Cas::new(dir.join("cas"))?;
    let original = server_cas.path(chunks[0]);
    let hidden = original.with_extension("test");
    fs::rename(&original, &hidden)?;
    let other =
        Transport::new(pair(&server.pairing_uri(&address.to_string()).await?, "other").await?)?;
    assert_eq!(
        other
            .request(Method::POST, &complete_url, body(vec![]))
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        api.request(Method::POST, &complete_url, body(vec![]))
            .await?
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        api.request(Method::PUT, &format!("{path}/chunks/0"), body(vec![]))
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    let another = other.upload_plan(&cas, id).await?;
    assert!(another.missing_chunks.is_empty());
    let url = format!("uploads/{}/complete", hex::encode(another.upload_id));
    assert_eq!(
        other
            .request(Method::POST, &url, body(vec![]))
            .await?
            .status(),
        StatusCode::NO_CONTENT
    );
    fs::rename(hidden, original)?;
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM blob_edges WHERE parent_id=?",
            [id.0],
            |r| r.get::<_, i64>(0)
        )?,
        3
    );
    let etag = format!("\"{}\"", hex::encode(id.0));
    let res = range(&api, id, "bytes=2097150-2097154", &etag).await?;
    assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        res.headers()[header::CONTENT_RANGE],
        "bytes 2097150-2097154/5767168"
    );
    assert_eq!(res.headers()[header::ACCEPT_RANGES], "bytes");
    assert_eq!(res.headers()[header::ETAG], etag);
    assert_eq!(
        &res.into_body().collect().await?.to_bytes()[..],
        &bytes[step - 2..step + 3]
    );
    let res = range(&api, id, "bytes=5767168-", &etag).await?;
    assert_eq!(res.status(), StatusCode::RANGE_NOT_SATISFIABLE);
    let res = range(&api, id, "bytes=30-", "\"stale\"").await?;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(&res.into_body().collect().await?.to_bytes()[..], bytes);
    let res = range(
        &api,
        chunks[0],
        "bytes=2097150-",
        &format!("\"{}\"", hex::encode(chunks[0].0)),
    )
    .await?;
    assert_eq!(res.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(&res.into_body().collect().await?.to_bytes()[..], &[1, 1]);
    let dest = Cas::new(root.path().join("dest"))?;
    let path = dest.path(id);
    fs::create_dir_all(path.parent().context("shard")?)?;
    let part = path.with_extension("part");
    fs::write(&part, b"bad prefix")?;
    assert!(api.get(dest.clone(), id, size).await.is_err());
    assert!(!part.exists() && !path.exists());
    fs::write(&part, &bytes[..step + 37])?;
    api.get(dest, id, size).await?;
    assert!(path.metadata()?.permissions().readonly());
    assert_eq!(BlobId::digest(&fs::read(&path)?), id);
    // A digest of concatenated chunk IDs is explicitly not a valid file ID.
    let fake = BlobId::digest(&chunks.iter().flat_map(|c| c.0).collect::<Vec<_>>());
    let req = UploadRequest {
        blob_id: fake,
        manifest: ChunkManifest::new(size, chunks.clone())?,
    };
    let reply = api
        .request(Method::POST, "uploads", body(req.encode()?))
        .await?;
    let plan = UploadPlan::decode(&reply.into_body().collect().await?.to_bytes())?;
    assert!(plan.missing_chunks.is_empty());
    let complete = format!("uploads/{}/complete", hex::encode(plan.upload_id));
    assert_eq!(
        api.request(Method::POST, &complete, body(vec![]))
            .await?
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert!(!api.has(fake).await?);

    // Expire the fake session and all leases. The root still pins all chunks.
    db.execute("UPDATE uploads SET expires_at=0 WHERE completed=0", [])?;
    db.execute("UPDATE blobs SET lease_expires_at=0", [])?;
    sc_storage::add_root(&db, b"owner", id)?;
    assert_eq!(server.collect_garbage().await?, (0, 0));
    assert!(api.has(chunks[2]).await?);
    let orphan = cas.import(&b"orphan"[..])?;
    api.put(&cas, orphan).await?;
    db.execute("DELETE FROM blob_roots", [])?;
    db.execute("UPDATE blobs SET lease_expires_at=0", [])?;
    assert_eq!(server.collect_garbage().await?, (5, 5));
    db.execute("UPDATE uploads SET expires_at=0", [])?;
    assert_eq!(server.collect_garbage().await?, (0, 0));
    assert_eq!(
        db.query_row("SELECT count(*) FROM uploads", [], |r| r.get::<_, i64>(0))?,
        0
    );
    for blob in chunks.into_iter().chain([id, orphan]) {
        assert!(!api.has(blob).await? && !server_cas.path(blob).exists());
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM chunk_manifests", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    Ok(())
}

#[tokio::test]
async fn slow_put_renews_session_and_gc_pins_earlier_chunks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("server");
    let server = run_server(&dir, "127.0.0.1:0".parse()?).await?;
    let uri = server.pairing_uri(&server.address.to_string()).await?;
    let api = Transport::new(pair(&uri, "slow").await?)?;
    let first = vec![1; CHUNK_SIZE as usize];
    let second = vec![2; CHUNK_SIZE as usize];
    let early = BlobId::digest(&first);
    let request = UploadRequest {
        blob_id: BlobId([42; 32]),
        manifest: ChunkManifest::new(
            2 * CHUNK_SIZE + 1,
            vec![early, BlobId::digest(&second), BlobId::digest(&[3])],
        )?,
    };
    let reply = api
        .request(Method::POST, "uploads", body(request.encode()?))
        .await?;
    let plan = UploadPlan::decode(&reply.into_body().collect().await?.to_bytes())?;
    let url = format!("uploads/{}/chunks", hex::encode(plan.upload_id));
    let db = rusqlite::Connection::open(dir.join("server.db"))?;
    let expiry = || db.query_row("SELECT expires_at FROM uploads", [], |r| r.get::<_, i64>(0));
    let advance = |seconds: i64| -> Result<()> {
        db.execute("UPDATE uploads SET expires_at=expires_at-?", [seconds])?;
        db.execute(
            "UPDATE blobs SET lease_expires_at=lease_expires_at-?",
            [seconds],
        )?;
        Ok(())
    };
    assert_eq!(
        api.request(Method::PUT, &format!("{url}/0"), body(first))
            .await?
            .status(),
        StatusCode::NO_CONTENT
    );
    let initial = expiry()?;
    advance(29 * 60)?;
    assert_eq!(
        api.request(Method::PUT, &format!("{url}/1"), body(second))
            .await?
            .status(),
        StatusCode::NO_CONTENT
    );
    assert!(expiry()? >= initial);
    // The first chunk's own lease has now expired. No GET intervenes.
    advance(120)?;
    let lease = || {
        db.query_row(
            "SELECT lease_expires_at FROM blobs WHERE blob_id=?",
            [early.0],
            |r| r.get::<_, i64>(0),
        )
    };
    assert!(lease()? < expiry()?);
    assert_eq!(server.collect_garbage().await?, (0, 0));
    assert!(api.has(early).await?);
    assert_eq!(lease()?, expiry()?);
    advance(30 * 60)?;
    assert_eq!(
        api.request(Method::PUT, &format!("{url}/2"), body(vec![3]))
            .await?
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(server.collect_garbage().await?, (2, 2));
    assert!(!api.has(early).await?);
    Ok(())
}
