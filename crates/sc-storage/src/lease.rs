use crate::{Error, Result};
use rusqlite::{Connection, params};
use sc_model::{EventSeq, SpaceId};

/// Times are Unix seconds. Acquire within the same transaction that reads
/// the cut. No transaction is held while the snapshot pages are transferred.
#[derive(Debug)]
pub struct SnapshotLease {
    id: [u8; 16],
    pub cut_seq: EventSeq,
}

impl SnapshotLease {
    pub fn acquire(db: &Connection, cut_seq: EventSeq, expires_at: i64) -> Result<Self> {
        Self::acquire_in(db, None, cut_seq, expires_at)
    }

    pub fn acquire_in(
        db: &Connection,
        space: Option<SpaceId>,
        cut_seq: EventSeq,
        expires_at: i64,
    ) -> Result<Self> {
        let id = db.query_row(
            "INSERT INTO snapshot_leases(cut_seq,expires_at,space_id) VALUES (?1,?2,?3) RETURNING lease_id",
            params![cut_seq.get(), expires_at, space.map(|s|s.0)],
            |r| r.get(0),
        )?;
        Ok(Self { id, cut_seq })
    }

    pub fn id(&self) -> [u8; 16] {
        self.id
    }

    pub fn load(db: &Connection, id: [u8; 16], now: i64) -> Result<Self> {
        use rusqlite::OptionalExtension;
        let cut: i64 = db
            .query_row(
                "SELECT cut_seq FROM snapshot_leases WHERE lease_id=? AND expires_at>?",
                params![id, now],
                |r| r.get(0),
            )
            .optional()?
            .ok_or(Error::Lease)?;
        Ok(Self {
            id,
            cut_seq: EventSeq::try_from(cut).map_err(|_| Error::State)?,
        })
    }

    pub fn renew(&self, db: &Connection, now: i64, expires_at: i64) -> Result<()> {
        if expires_at <= now
            || db.execute(
                "UPDATE snapshot_leases SET expires_at=max(expires_at,?3)
             WHERE lease_id=?1 AND expires_at>?2",
                params![self.id, now, expires_at],
            )? != 1
        {
            return Err(Error::Lease);
        }
        Ok(())
    }

    pub fn release(self, db: &Connection) -> Result<()> {
        db.execute("DELETE FROM snapshot_leases WHERE lease_id=?1", [self.id])?;
        Ok(())
    }

    /// A log owner must retain events strictly after this cut.
    pub fn oldest_cut(db: &Connection, now: i64) -> Result<Option<EventSeq>> {
        Self::oldest_cut_in(db, None, now)
    }

    pub fn oldest_cut_in(
        db: &Connection,
        space: Option<SpaceId>,
        now: i64,
    ) -> Result<Option<EventSeq>> {
        let cut: Option<i64> = db.query_row(
            "SELECT min(cut_seq) FROM snapshot_leases WHERE expires_at>?1 AND space_id IS ?2",
            params![now, space.map(|s| s.0)],
            |r| r.get(0),
        )?;
        cut.map(EventSeq::try_from)
            .transpose()
            .map_err(|_| Error::State)
    }
}
