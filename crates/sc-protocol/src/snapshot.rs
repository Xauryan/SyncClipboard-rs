use crate::{
    CHANGES_LIMIT, CONTROL_LIMIT, Change, Error, Result, cbor::*, decode::read_change,
    item::InlineBudget, message::write_change,
};
use minicbor::bytes::ByteArray;
use sc_model::{EventSeq, HeadRev, ItemId, SpaceEpoch};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub snapshot_id: [u8; 16],
    pub space_epoch: SpaceEpoch,
    pub cut_seq: EventSeq,
}

impl Snapshot {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut e = writer(CONTROL_LIMIT);
        e.map(3)?
            .u8(0)?
            .bytes(&self.snapshot_id)?
            .u8(1)?
            .u64(self.space_epoch.0)?
            .u8(2)?
            .i64(self.cut_seq.get())?;
        Ok(e.into_writer().bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, CONTROL_LIMIT, |d| {
            let mut keys = Keys::new(d, 0)?;
            let (mut lease, mut epoch, mut cut) = (None, None, None);
            while let Some(key) = keys.next(d)? {
                match key {
                    0 => lease = Some(id(d)?),
                    1 => epoch = Some(SpaceEpoch(d.u64()?)),
                    2 => cut = Some(EventSeq::try_from(d.u64()?)?),
                    _ => check_unknown(d, 1)?,
                }
            }
            Ok(Self {
                snapshot_id: required(lease)?,
                space_epoch: required(epoch)?,
                cut_seq: required(cut)?,
            })
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct SnapshotPage {
    pub rows: Vec<Change>,
    pub snapshot_end_seq: Option<EventSeq>,
    pub head_rev: HeadRev,
    pub head_item_id: Option<ItemId>,
}

impl SnapshotPage {
    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.rows.len() > 500 {
            return Err(Error::Limit);
        }
        let mut e = writer(CHANGES_LIMIT);
        let mut budget = InlineBudget::default();
        e.map(4)?.u8(0)?.array(self.rows.len() as u64)?;
        for change in &self.rows {
            write_change(&mut e, &mut budget, change)?;
        }
        e.u8(1)?
            .encode(self.snapshot_end_seq.map(EventSeq::get))?
            .u8(2)?
            .u64(self.head_rev.0)?
            .u8(3)?
            .encode(self.head_item_id.map(|id| ByteArray::from(id.0)))?;
        Ok(e.into_writer().bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, CHANGES_LIMIT, |d| {
            let mut keys = Keys::new(d, 0)?;
            let (mut rows, mut end, mut rev, mut head) = (None, None, None, None);
            let mut budget = InlineBudget::default();
            while let Some(key) = keys.next(d)? {
                match key {
                    0 => {
                        let n = d.array()?.ok_or(Error::Invalid("indefinite rows"))?;
                        if n > 500 {
                            return Err(Error::Limit);
                        }
                        let mut page = Vec::new();
                        for _ in 0..n {
                            page.push(read_change(d, 2, &mut budget)?);
                        }
                        rows = Some(page);
                    }
                    1 => {
                        end = Some(if null(d)? {
                            None
                        } else {
                            Some(EventSeq::try_from(d.u64()?)?)
                        })
                    }
                    2 => rev = Some(HeadRev(d.u64()?)),
                    3 => head = Some(if null(d)? { None } else { Some(ItemId(id(d)?)) }),
                    _ => check_unknown(d, 1)?,
                }
            }
            Ok(Self {
                rows: required(rows)?,
                snapshot_end_seq: required(end)?,
                head_rev: required(rev)?,
                head_item_id: required(head)?,
            })
        })
    }
}
