use super::*;
use sc_core::tree;
use sc_protocol::{HaveBlobs, TreeRequest};

#[tokio::test]
async fn trees_require_a_plain_space_and_its_own_sealed_closure() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("server");
    let server = run_server(&dir, "127.0.0.1:0".parse()?).await?;
    let endpoint = server.address.to_string();
    let invite = || server.pairing_uri(&endpoint);
    let first = Transport::new(pair(&invite().await?, "one").await?)?;
    let other = Transport::new(pair(&invite().await?, "two").await?)?;
    let db = sc_storage::open(dir.join("server.db"))?;
    let sid = [2u8; 16];
    db.execute("INSERT INTO spaces(space_id) VALUES (?)", [sid])?;
    db.execute(
        "UPDATE devices SET space_id=? WHERE device_id=?",
        rusqlite::params![sid, other.credentials.device.0],
    )?;

    let cas = Cas::new(tmp.path().join("cas"))?;
    let src = tmp.path().join("src");
    fs::create_dir_all(src.join("branch"))?;
    fs::write(
        src.join("branch/large"),
        vec![7; 3 * sc_model::CHUNK_SIZE as usize],
    )?;
    let root = tree::descriptor(&tree::scan(&cas, &src)?.item)?.0;
    first.put_tree(&cas, root).await?;
    let graph = tree::Graph::load(&cas, root)?;
    let chunks = *graph.chunks.keys().next().context("chunked file")?;
    let leaf = *graph.leaves.keys().next().context("chunk")?;
    let probe = HaveBlobs {
        blobs: vec![leaf, root],
        chunks: vec![chunks],
        trees: graph.order.clone(),
    };
    let have = || {
        other.request(
            Method::POST,
            "blobs/have",
            body(probe.encode().expect("probe")),
        )
    };
    let plan_path = format!("trees/{}/plan", hex::encode(root.0));
    let plan = || {
        other.request(
            Method::POST,
            &plan_path,
            body(TreeRequest::default().encode().expect("plan")),
        )
    };
    let response = have().await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        HaveBlobs::decode(&response.into_body().collect().await?.to_bytes())?,
        probe
    );
    assert_eq!(plan().await?.status(), StatusCode::NOT_FOUND);
    assert!(!other.has(root).await? && !other.has(leaf).await?);
    let seal = |id: BlobId, is_chunks: bool| {
        let api = &other;
        let cas = &cas;
        async move {
            let suffix = if is_chunks { "/chunks" } else { "" };
            let path = format!("trees/{}{suffix}", hex::encode(id.0));
            Ok::<_, anyhow::Error>(
                api.request(Method::PUT, &path, body(fs::read(cas.path(id))?))
                    .await?
                    .status(),
            )
        }
    };
    // Cross-space raw chunks, typed chunk lists, and subtree IDs all fail.
    assert_eq!(seal(chunks, true).await?, StatusCode::CONFLICT);
    for &id in &graph.order {
        assert_eq!(seal(id, false).await?, StatusCode::CONFLICT);
    }
    assert_eq!(plan().await?.status(), StatusCode::NOT_FOUND);

    // Identical bytes can be uploaded independently in a second space.
    other.put_tree(&cas, root).await?;
    assert_eq!(plan().await?.status(), StatusCode::OK);
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM tree_nodes WHERE blob_id=?",
            [root.0],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );
    db.execute("UPDATE spaces SET space_mode=1 WHERE space_id=?", [sid])?;
    assert_eq!(have().await?.status(), StatusCode::FORBIDDEN);
    assert_eq!(plan().await?.status(), StatusCode::FORBIDDEN);
    assert_eq!(seal(chunks, true).await?, StatusCode::FORBIDDEN);
    assert_eq!(seal(root, false).await?, StatusCode::FORBIDDEN);
    assert_eq!(
        first
            .tree_plan(root, &TreeRequest::default())
            .await?
            .trees
            .len(),
        2
    );
    db.execute("UPDATE blobs SET lease_expires_at=0", [])?;
    assert_eq!(server.collect_garbage().await?, (4, 4));
    for table in ["blob_spaces", "tree_nodes"] {
        assert_eq!(
            db.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r
                .get::<_, i64>(0))?,
            0
        );
    }
    Ok(())
}

#[tokio::test]
async fn unscoped_v1_tree_migrates_once_and_remains_downloadable() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path().join("server");
    let server = run_server(&dir, "127.0.0.1:0".parse()?).await?;
    let uri = server.pairing_uri(&server.address.to_string()).await?;
    let creds = pair(&uri, "old").await?;
    let api = Transport::new(creds.clone())?;
    let cas = Cas::new(tmp.path().join("source"))?;
    let src = tmp.path().join("src");
    fs::create_dir_all(src.join("folder"))?;
    fs::write(src.join("folder/doc"), b"legacy")?;
    let root = tree::descriptor(&tree::scan(&cas, &src)?.item)?.0;
    api.put_tree(&cas, root).await?;
    server.shutdown().await?;
    drop(api);
    let db = sc_storage::open(dir.join("server.db"))?;
    db.execute_batch(
        "ALTER TABLE tree_nodes RENAME TO scoped;
        CREATE TABLE tree_nodes(
            blob_id BLOB PRIMARY KEY REFERENCES blobs ON DELETE CASCADE,
            directory INTEGER NOT NULL, logical_bytes INTEGER NOT NULL,
            entries INTEGER NOT NULL, depth INTEGER NOT NULL
        ) WITHOUT ROWID;
        INSERT INTO tree_nodes SELECT blob_id,directory,logical_bytes,entries,depth FROM scoped;
        DROP TABLE scoped;
        DROP TABLE blob_spaces;",
    )?;
    for n in 0..2 {
        let server = run_server(&dir, "127.0.0.1:0".parse()?).await?;
        let mut credentials = creds.clone();
        credentials.set_endpoint(&server.address.to_string())?;
        let api = Transport::new(credentials)?;
        let received = Cas::new(tmp.path().join(format!("recv-{n}")))?;
        let graph = api.get_tree(&received, root).await?;
        assert_eq!(graph.trees.len(), 2);
        assert_eq!(
            fs::read(received.path(BlobId::digest(b"legacy")))?,
            b"legacy"
        );
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM tree_nodes WHERE space_id=?",
                [creds.space.0],
                |r| r.get::<_, i64>(0)
            )?,
            2
        );
        server.shutdown().await?;
    }
    Ok(())
}
