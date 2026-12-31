//! The record and log tables are test fixtures, deliberately outside sc-storage's schema.
use rusqlite::{Connection, TransactionBehavior, params};
use sc_model::EventSeq;
use sc_storage::{Result, SnapshotLease, open};
use std::{fs, sync::mpsc, thread, time::Instant};

const ROWS: i64 = 50_000;
const TABLE: &str = "CREATE TABLE items (
    item_id BLOB PRIMARY KEY, record_rev INTEGER NOT NULL, value INTEGER
) WITHOUT ROWID";
const APPLY: &str = "INSERT INTO items_staging VALUES (?1,?2,?3)
    ON CONFLICT(item_id) DO UPDATE SET record_rev=excluded.record_rev, value=excluded.value
    WHERE excluded.record_rev > items_staging.record_rev";

type Record = ([u8; 32], i64, Option<i64>);

fn key(n: i64) -> [u8; 32] {
    let mut id = [0; 32];
    id[..8].copy_from_slice(&n.to_be_bytes());
    id
}

fn record(row: &rusqlite::Row<'_>) -> rusqlite::Result<Record> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
}

fn seed(db: &mut Connection) -> Result<()> {
    let tx = db.transaction()?;
    tx.execute_batch(TABLE)?;
    tx.execute_batch(
        "CREATE TABLE events (
        event_seq INTEGER PRIMARY KEY, item_id BLOB NOT NULL, value INTEGER
    )",
    )?;
    {
        let mut insert = tx.prepare("INSERT INTO items VALUES (?1,?2,?2)")?;
        for i in 1..=ROWS {
            insert.execute(params![key(i * 2), i])?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn mutate(mut db: Connection, first: mpsc::SyncSender<()>) -> Result<()> {
    let mut seq = ROWS;
    for batch in 0..100 {
        let tx = db.transaction()?;
        // Change keys on both sides of the cursor, including two edits to one
        // record. Odd IDs are inserts; None is a physical delete on the source.
        for base in [8 * batch, 90_000 + 8 * batch] {
            for (offset, value) in [(1, Some(1)), (2, None), (4, Some(2)), (4, Some(3))] {
                let id = key(base + offset);
                seq += 1;
                tx.execute(
                    "INSERT INTO events VALUES (?1,?2,?3)",
                    params![seq, id, value],
                )?;
                if let Some(v) = value {
                    tx.execute(
                        "INSERT OR REPLACE INTO items VALUES (?1,?2,?3)",
                        params![id, seq, v],
                    )?;
                } else {
                    assert_eq!(tx.execute("DELETE FROM items WHERE item_id=?1", [id])?, 1);
                }
            }
        }
        tx.commit()?;
        if batch == 0 {
            first.send(()).expect("snapshot reader");
        }
    }
    Ok(())
}

fn checkpoint(db: &Connection) -> Result<()> {
    let status: (i64, i64, i64) = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
        Ok((r.get(0)?, r.get(1)?, r.get(2)?))
    })?;
    assert_eq!(status, (0, 0, 0));
    Ok(())
}

fn apply(db: &mut Connection, records: &[Record]) -> Result<usize> {
    let tx = db.transaction()?;
    let mut affected = 0;
    {
        let mut upsert = tx.prepare_cached(APPLY)?;
        for (id, rev, value) in records {
            affected += upsert.execute(params![id, rev, value])?;
        }
    }
    tx.commit()?;
    Ok(affected)
}

#[test]
fn fuzzy_snapshot_50k_replay_and_truncate() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("source.db");
    let mut source = open(&path)?;
    let mut target = open(tmp.path().join("target.db"))?;
    seed(&mut source)?;
    target.execute_batch(TABLE)?;
    target.execute_batch(&TABLE.replace("items", "items_staging"))?;

    let tx = source.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let cut: i64 = tx.query_row("SELECT max(record_rev) FROM items", [], |r| r.get(0))?;
    let lease = SnapshotLease::acquire(&tx, EventSeq::try_from(cut).expect("valid cut"), 3600)?;
    tx.commit()?;

    let mut cursor = key(0);
    let mut timings = Vec::new();
    let mut scanned = 0;
    let writer_db = open(path)?;
    let (start_tx, start_rx) = mpsc::sync_channel(0);
    let (first_tx, first_rx) = mpsc::sync_channel(0);
    let writer = thread::spawn(move || {
        start_rx.recv().expect("first page read");
        mutate(writer_db, first_tx)
    });
    loop {
        let start = Instant::now();
        let page = source.prepare_cached(
            "SELECT item_id,record_rev,value FROM items WHERE item_id>?1 ORDER BY item_id LIMIT 500")?
            .query_map([cursor],record)?.collect::<rusqlite::Result<Vec<_>>>()?;
        let elapsed = start.elapsed();
        let Some(last) = page.last() else { break };
        cursor = last.0;
        scanned += page.len();
        timings.push(elapsed);
        if timings.len() == 1 {
            start_tx.send(()).expect("start writer");
            first_rx.recv().expect("writer committed after cut");
        }
        apply(&mut target, &page)?;
        if timings.len() == 50 {
            checkpoint(&source)?;
        }
    }
    writer.join().expect("writer thread")?;
    assert_eq!(scanned, ROWS as usize);
    assert_eq!(timings.len(), 100);
    assert_eq!(
        SnapshotLease::oldest_cut(&source, 120)?,
        Some(lease.cut_seq)
    );
    let end: i64 = source.query_row("SELECT max(event_seq) FROM events", [], |r| r.get(0))?;
    let events = source
        .prepare(
            "SELECT item_id,event_seq,value FROM events
         WHERE event_seq>?1 AND event_seq<=?2 ORDER BY event_seq",
        )?
        .query_map(params![cut, end], record)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    assert_eq!(events.len(), 800);
    let applied = apply(&mut target, &events)?;
    assert!(applied > 0 && applied < events.len());
    // A second replay must not resurrect deletes or roll back a later update.
    assert_eq!(apply(&mut target, &events)?, 0);

    let tx = target.transaction()?;
    tx.execute_batch(
        "DELETE FROM items_staging WHERE value IS NULL;
                      DROP TABLE items;
                      ALTER TABLE items_staging RENAME TO items;",
    )?;
    tx.commit()?;
    let all = |db: &Connection| -> rusqlite::Result<Vec<Record>> {
        db.prepare("SELECT * FROM items ORDER BY item_id")?
            .query_map([], record)?
            .collect()
    };
    let actual = all(&target)?;
    let expected = all(&source)?;
    assert_eq!(actual.len(), ROWS as usize);
    for (a, b) in actual.iter().zip(&expected) {
        assert_eq!(a, b);
    }
    assert_eq!(actual.len(), expected.len());
    lease.release(&source)?;
    checkpoint(&source)?;
    checkpoint(&target)?;
    for name in ["source.db-wal", "target.db-wal"] {
        assert_eq!(fs::metadata(tmp.path().join(name))?.len(), 0);
    }
    timings.sort();
    eprintln!(
        "rows={scanned} pages={} p50={:?} p95={:?} max={:?} cut={cut} end={end} applied={applied} skipped={} replay=0 WAL=0",
        timings.len(),
        timings[49],
        timings[94],
        timings[99],
        events.len() - applied
    );
    Ok(())
}
