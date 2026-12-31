use crate::{CHANGES_LIMIT, CONTROL_LIMIT, Result, cbor::*, item::InlineBudget};
use minicbor::bytes::ByteArray;
use sc_model::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub encrypted: Option<crate::encrypted::Envelope>,
    pub meta: RecordMeta,
    pub event_seq: EventSeq,
    pub item_id: ItemId,
    /// Soft deletes carry the entire record. None is a tombstone.
    pub item: Option<ClipItem>,
    /// Identifies the originating copy, including repeated copies of the same item.
    pub op_id: Option<OpId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObjectIds {
    Plain(Vec<BlobId>),
    Ciphertext(Vec<CiphertextObjectId>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WireMessage {
    Hello {
        space_id: SpaceId,
        device_id: DeviceId,
        state: SpaceState,
    },
    Welcome {
        state: SpaceState,
        server_ts_ms: i64,
        head_item_id: Option<ItemId>,
    },
    AppendClip {
        op_id: OpId,
        item: ClipItem,
        client_ts_ms: i64,
        is_live: bool,
    },
    AppendEncrypted {
        envelope: crate::encrypted::Envelope,
        client_ts_ms: i64,
        is_live: bool,
    },
    AppendAck {
        op_id: OpId,
        event_seq: EventSeq,
        head_rev: HeadRev,
        became_head: bool,
        head_item_id: Option<ItemId>,
    },
    PurgeItems {
        item_ids: Vec<ItemId>,
    },
    PurgeAck {
        event_seq: EventSeq,
        purged: u8,
    },
    SetHead {
        item_id: ItemId,
        expected_head_rev: HeadRev,
    },
    PatchRecord {
        item_id: ItemId,
        expected_record_rev: EventSeq,
        title: Option<String>,
        tags: Option<Vec<String>>,
        starred: Option<bool>,
        pinned: Option<bool>,
        deleted: Option<bool>,
    },
    SyncSince {
        space_epoch: SpaceEpoch,
        event_seq: EventSeq,
    },
    Changes {
        events: Vec<Change>,
        head_rev: HeadRev,
        head_item_id: Option<ItemId>,
        has_more: bool,
        /// Only set on a direct SetHead/PatchRecord response, never on a push or replay.
        mutation_ack: bool,
    },
    SnapshotRequired {
        space_epoch: SpaceEpoch,
        cut_seq: EventSeq,
    },
    HaveBlobs {
        ids: ObjectIds,
    },
    BlobPlan {
        missing: ObjectIds,
    },
    RotateSpaceEpoch {
        expected_key_epoch: KeyEpoch,
        membership_rev: MembershipRev,
        envelope_version: EnvelopeVersion,
    },
    Error {
        code: u16,
        message: String,
        current: Option<Box<Change>>,
    },
}

impl WireMessage {
    /// Key 0 is the stable message discriminator. Keys 1.. follow the field
    /// order above. Only Changes is allowed the larger batch envelope.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut e = writer(if matches!(self, Self::Changes { .. }) {
            CHANGES_LIMIT
        } else {
            CONTROL_LIMIT
        });
        let mut budget = InlineBudget::default();
        match self {
            Self::Hello {
                space_id,
                device_id,
                state,
            } => {
                e.map(4)?
                    .u8(0)?
                    .u8(0)?
                    .u8(1)?
                    .bytes(&space_id.0)?
                    .u8(2)?
                    .bytes(&device_id.0)?
                    .u8(3)?;
                write_state(&mut e, state)?;
            }
            Self::Welcome {
                state,
                server_ts_ms,
                head_item_id,
            } => {
                e.map(4)?.u8(0)?.u8(1)?.u8(1)?;
                write_state(&mut e, state)?;
                e.u8(2)?.i64(*server_ts_ms)?;
                e.u8(3)?
                    .encode(head_item_id.map(|id| ByteArray::from(id.0)))?;
            }
            Self::AppendClip {
                op_id,
                item,
                client_ts_ms,
                is_live,
            } => {
                e.map(5)?.u8(0)?.u8(2)?.u8(1)?.bytes(&op_id.0)?.u8(2)?;
                budget.write(&mut e, item, ObjectVisibility::Plain)?;
                e.u8(3)?.i64(*client_ts_ms)?.u8(4)?.bool(*is_live)?;
            }
            Self::AppendEncrypted {
                envelope,
                client_ts_ms,
                is_live,
            } => {
                e.map(4)?
                    .u8(0)?
                    .u8(13)?
                    .u8(1)?
                    .bytes(&envelope.encode()?)?
                    .u8(2)?
                    .i64(*client_ts_ms)?
                    .u8(3)?
                    .bool(*is_live)?;
            }
            Self::AppendAck {
                op_id,
                event_seq,
                head_rev,
                became_head,
                head_item_id,
            } => {
                e.map(6)?.u8(0)?.u8(3)?.u8(1)?.bytes(&op_id.0)?;
                e.u8(2)?.i64(event_seq.get())?.u8(3)?.u64(head_rev.0)?;
                e.u8(4)?.bool(*became_head)?;
                e.u8(5)?
                    .encode(head_item_id.map(|id| ByteArray::from(id.0)))?;
            }
            Self::PurgeItems { item_ids } => {
                if !(1..=crate::PURGE_LIMIT).contains(&item_ids.len()) {
                    return Err(crate::Error::Limit);
                }
                e.map(2)?
                    .u8(0)?
                    .u8(14)?
                    .u8(1)?
                    .array(item_ids.len() as u64)?;
                for id in item_ids {
                    e.bytes(&id.0)?;
                }
            }
            Self::PurgeAck { event_seq, purged } => {
                e.map(3)?
                    .u8(0)?
                    .u8(15)?
                    .u8(1)?
                    .i64(event_seq.get())?
                    .u8(2)?
                    .u8(*purged)?;
            }
            Self::SetHead {
                item_id,
                expected_head_rev,
            } => {
                e.map(3)?
                    .u8(0)?
                    .u8(4)?
                    .u8(1)?
                    .bytes(&item_id.0)?
                    .u8(2)?
                    .u64(expected_head_rev.0)?;
            }
            Self::PatchRecord {
                item_id,
                expected_record_rev,
                title,
                tags,
                starred,
                pinned,
                deleted,
            } => {
                e.map(8)?
                    .u8(0)?
                    .u8(5)?
                    .u8(1)?
                    .bytes(&item_id.0)?
                    .u8(2)?
                    .i64(expected_record_rev.get())?;
                e.u8(3)?.encode(title)?.u8(4)?.encode(tags)?;
                e.u8(5)?
                    .encode(starred)?
                    .u8(6)?
                    .encode(pinned)?
                    .u8(7)?
                    .encode(deleted)?;
            }
            Self::SyncSince {
                space_epoch,
                event_seq,
            } => {
                e.map(3)?
                    .u8(0)?
                    .u8(6)?
                    .u8(1)?
                    .u64(space_epoch.0)?
                    .u8(2)?
                    .i64(event_seq.get())?;
            }
            Self::Changes {
                events,
                head_rev,
                head_item_id,
                has_more,
                mutation_ack,
            } => {
                e.map(6)?.u8(0)?.u8(7)?.u8(1)?.array(events.len() as u64)?;
                for change in events {
                    write_change(&mut e, &mut budget, change)?;
                }
                e.u8(2)?.u64(head_rev.0)?;
                e.u8(3)?
                    .encode(head_item_id.map(|id| ByteArray::from(id.0)))?;
                e.u8(4)?.bool(*has_more)?.u8(5)?.bool(*mutation_ack)?;
            }
            Self::SnapshotRequired {
                space_epoch,
                cut_seq,
            } => {
                e.map(3)?
                    .u8(0)?
                    .u8(8)?
                    .u8(1)?
                    .u64(space_epoch.0)?
                    .u8(2)?
                    .i64(cut_seq.get())?;
            }
            Self::HaveBlobs { ids } | Self::BlobPlan { missing: ids } => {
                let tag = if matches!(self, Self::HaveBlobs { .. }) {
                    9
                } else {
                    10
                };
                e.map(3)?.u8(0)?.u8(tag)?.u8(1)?;
                match ids {
                    ObjectIds::Plain(ids) => {
                        e.u8(0)?.u8(2)?.array(ids.len() as u64)?;
                        for id in ids {
                            e.bytes(&id.0)?;
                        }
                    }
                    ObjectIds::Ciphertext(ids) => {
                        e.u8(1)?.u8(2)?.array(ids.len() as u64)?;
                        for id in ids {
                            e.bytes(&id.0)?;
                        }
                    }
                }
            }
            Self::RotateSpaceEpoch {
                expected_key_epoch,
                membership_rev,
                envelope_version,
            } => {
                e.map(4)?.u8(0)?.u8(11)?.u8(1)?.u32(expected_key_epoch.0)?;
                e.u8(2)?
                    .u64(membership_rev.0)?
                    .u8(3)?
                    .u16(envelope_version.0)?;
            }
            Self::Error {
                code,
                message,
                current,
            } => {
                e.map(3 + u64::from(current.is_some()))?
                    .u8(0)?
                    .u8(12)?
                    .u8(1)?
                    .u16(*code)?
                    .u8(2)?
                    .str(message)?;
                if let Some(change) = current {
                    e.u8(3)?;
                    write_change(&mut e, &mut budget, change)?;
                }
            }
        }
        Ok(e.into_writer().bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, CHANGES_LIMIT, |d| {
            crate::decode::message(d, bytes.len())
        })
    }
}

fn write_state(e: &mut Writer, state: &SpaceState) -> Result<()> {
    e.map(6)?.u8(0)?.bool(state.mode == SpaceMode::Encrypted)?;
    e.u8(1)?
        .u64(state.space_epoch.0)?
        .u8(2)?
        .i64(state.event_seq.get())?;
    e.u8(3)?
        .u64(state.head_rev.0)?
        .u8(4)?
        .u32(state.key_epoch.0)?
        .u8(5)?
        .u64(state.membership_rev.0)?;
    Ok(())
}

pub(crate) fn write_change(
    e: &mut Writer,
    budget: &mut InlineBudget,
    change: &Change,
) -> Result<()> {
    e.map(9 + u64::from(change.encrypted.is_some()))?
        .u8(0)?
        .i64(change.event_seq.get())?
        .u8(1)?
        .bytes(&change.item_id.0)?
        .u8(2)?;
    if let Some(item) = &change.item {
        budget.write(e, item, ObjectVisibility::Plain)?;
    } else {
        e.null()?;
    }
    e.u8(3)?
        .encode(change.op_id.map(|id| ByteArray::from(id.0)))?;
    let meta = &change.meta;
    e.u8(4)?
        .bool(meta.starred)?
        .u8(5)?
        .bool(meta.pinned)?
        .u8(6)?
        .bool(meta.deleted)?
        .u8(7)?
        .i64(meta.accessed_at_ms)?
        .u8(8)?
        .encode(&meta.file_name)?;
    if let Some(envelope) = &change.encrypted {
        e.u8(9)?.bytes(&envelope.encode()?)?;
    }
    Ok(())
}
