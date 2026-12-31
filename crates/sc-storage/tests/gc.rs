use rusqlite::Connection;
use sc_model::{BlobId, EventSeq};
use sc_storage::*;

fn state(db: &Connection, id: BlobId) -> Result<i64> {
    Ok(
        db.query_row("SELECT state FROM blobs WHERE blob_id=?1", [id.0], |r| {
            r.get(0)
        })?,
    )
}

#[test]
fn wal_configuration_and_schema() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let db = open(tmp.path().join("storage.db"))?;
    assert_eq!(
        db.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))?,
        "wal"
    );
    for (name, value) in [
        ("foreign_keys", 1),
        ("busy_timeout", 5000),
        ("mmap_size", 0),
        ("cache_size", -4096),
    ] {
        assert_eq!(
            db.query_row(&format!("PRAGMA {name}"), [], |r| r.get::<_, i64>(0))?,
            value
        );
    }
    for bad in [
        "zeroblob(31),0,0",
        "'01234567890123456789012345678901',1,0",
        "zeroblob(32),3,0",
    ] {
        assert!(
            db.execute(&format!("INSERT INTO blobs VALUES({bad})"), [])
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn sealing_roots_snapshots_and_restartable_sweep() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("storage.db");
    let mut db = open(&path)?;
    let cas = Cas::new(tmp.path())?;
    let [leaf, branch, root, orphan, other] = [1, 2, 3, 4, 5].map(|n| BlobId::digest(&[n]));
    for (i, id) in [leaf, branch, root, orphan, other].into_iter().enumerate() {
        assert_eq!(begin_upload(&db, id, 0)?, Upload::Pending);
        cas.put(id, [(i + 1) as u8].as_slice())?;
    }
    seal(&mut db, leaf, &[])?;
    assert!(matches!(
        seal(&mut db, root, &[leaf, branch]),
        Err(Error::State)
    ));
    assert_eq!(state(&db, root)?, 0);
    assert_eq!(
        db.query_row("SELECT count(*) FROM blob_edges", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    assert!(seal(&mut db, branch, &[branch]).is_err());
    assert!(add_root(&db, b"item", root).is_err());
    seal(&mut db, branch, &[leaf, leaf])?;
    seal(&mut db, root, &[branch])?;
    seal(&mut db, orphan, &[leaf])?;
    seal(&mut db, other, &[])?;
    add_root(&db, b"item", root)?;
    add_root(&db, b"other", other)?;
    assert_eq!(mark(&mut db, UPLOAD_TTL_SECS - 1)?, 0);
    assert_eq!(mark(&mut db, UPLOAD_TTL_SECS)?, 1);
    assert_eq!(state(&db, orphan)?, 2);
    assert!(cas.path(orphan).exists());
    assert!(add_root(&db, b"race", orphan).is_err());
    assert!(matches!(
        begin_upload(&db, orphan, 1900),
        Err(Error::Deleting)
    ));
    assert!(matches!(seal(&mut db, orphan, &[]), Err(Error::Deleting)));
    // Simulate a process exit between unlink and metadata deletion.
    #[cfg(unix)]
    std::fs::remove_file(cas.path(orphan))?;
    drop(db);
    let mut db = open(path)?;
    assert_eq!(sweep(&mut db, &cas)?, 1);
    assert_eq!(sweep(&mut db, &cas)?, 0);
    assert_eq!(state(&db, leaf)?, 1);
    let seq = |n: i64| EventSeq::try_from(n).expect("valid sequence");
    let first = SnapshotLease::acquire(&db, seq(10), 2100)?;
    let second = SnapshotLease::acquire(&db, seq(12), 2300)?;
    first.renew(&db, 2000, 2200)?;
    remove_root(&db, b"item", root, seq(11))?;
    remove_root(&db, b"other", other, seq(13))?;
    assert_eq!(SnapshotLease::oldest_cut(&db, 2150)?, Some(seq(10)));
    assert_eq!(mark(&mut db, 2150)?, 0);
    first.release(&db)?;
    assert_eq!(mark(&mut db, 2151)?, 3);
    assert_eq!(sweep(&mut db, &cas)?, 3);
    for id in [leaf, branch, root] {
        assert!(!cas.path(id).exists());
    }
    assert!(cas.path(other).exists());
    assert!(second.renew(&db, 2300, 2400).is_err());
    assert_eq!(mark(&mut db, 2300)?, 1);
    assert_eq!(sweep(&mut db, &cas)?, 1);
    assert_eq!(SnapshotLease::oldest_cut(&db, 2300)?, None);
    Ok(())
}

#[test]
fn renewed_upload_protects_sealed_descendants_until_expiry() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut db = open(tmp.path().join("storage.db"))?;
    let cas = Cas::new(tmp.path())?;
    let [pending, child, parent] = [1, 2, 3].map(|b| BlobId([b; 32]));
    for id in [pending, child, parent] {
        begin_upload(&db, id, 0)?;
    }
    seal(&mut db, child, &[])?;
    seal(&mut db, parent, &[child])?;
    assert_eq!(begin_upload(&db, parent, 1700)?, Upload::Sealed);
    assert_eq!(begin_upload(&db, pending, 1200)?, Upload::Pending);
    assert_eq!(mark(&mut db, 2999)?, 0);
    assert_eq!(mark(&mut db, 3000)?, 1);
    assert_eq!(state(&db, pending)?, 2);
    assert_eq!(state(&db, child)?, 1);
    assert_eq!(mark(&mut db, 3500)?, 2);
    assert_eq!(sweep(&mut db, &cas)?, 3);
    Ok(())
}

#[test]
fn mark_and_sweep_50k_nodes_in_bounded_batches() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut db = open(tmp.path().join("storage.db"))?;
    let cas = Cas::new(tmp.path())?;
    let blob = |n: u32| BlobId::digest(&n.to_le_bytes());
    let tx = db.transaction()?;
    {
        // Two disjoint trees interleaved in the same index. Retain only root 0.
        let mut insert = tx.prepare("INSERT INTO blobs VALUES (?1,1,0)")?;
        let mut edge = tx.prepare("INSERT INTO blob_edges VALUES (?1,?2)")?;
        for i in 0..50_000 {
            let id = blob(i);
            insert.execute([id.0])?;
            if i >= 2 {
                let parent = ((i / 2 - 1) / 16) * 2 + i % 2;
                edge.execute([blob(parent).0, id.0])?;
            }
        }
    }
    add_root(&tx, b"kept", blob(0))?;
    tx.commit()?;
    // A file sample among the metadata-only nodes exercises both unlink
    // and restart after a previous unlink.
    for i in [0u32, 1, 49_998, 49_999] {
        cas.put(blob(i), i.to_le_bytes().as_slice())?;
    }
    let start = std::time::Instant::now();
    assert_eq!(mark(&mut db, 1)?, 25_000);
    let marked = start.elapsed();
    assert_eq!(sweep(&mut db, &cas)?, 25_000);
    eprintln!(
        "nodes=50000 marked=25000 mark={marked:?} total={:?}",
        start.elapsed()
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM blobs WHERE state=1", [], |r| r
            .get::<_, i64>(0))?,
        25_000
    );
    for i in [0u32, 1, 49_998, 49_999] {
        assert_eq!(cas.path(blob(i)).exists(), i % 2 == 0);
    }
    Ok(())
}

#[test]
fn concurrent_seal_and_retry_preserve_the_original_edges() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("storage.db");
    let mut db = open(&path)?;
    let mut other = open(path)?;
    let [child, parent, missing] = [1, 2, 3].map(|n| BlobId([n; 32]));
    assert!(matches!(seal(&mut db, missing, &[]), Err(Error::State)));
    begin_upload(&db, child, 0)?;
    seal(&mut db, child, &[])?;
    begin_upload(&db, parent, 0)?;

    let ready = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| {
            ready.wait();
            seal(&mut other, parent, &[child])
        });
        ready.wait();
        seal(&mut db, parent, &[child])?;
        worker.join().expect("concurrent seal")
    })?;
    // The first successful seal fixes the edges even if a retry supplies different children.
    seal(&mut db, parent, &[missing])?;
    let edges = db
        .prepare("SELECT child_id FROM blob_edges WHERE parent_id=?1")?
        .query_map([parent.0], |row| row.get::<_, [u8; 32]>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(edges, [child.0]);
    Ok(())
}
