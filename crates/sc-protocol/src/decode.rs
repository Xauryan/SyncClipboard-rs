//! Each map consumes its known fields in place, in any order.
use crate::{
    CONTROL_LIMIT, Change, Error, ObjectIds, Result, WireMessage, cbor::*, item::InlineBudget,
};
use minicbor::Decoder;
use sc_model::*;

fn head(d: &mut Decoder<'_>) -> Result<Option<ItemId>> {
    if null(d)? {
        Ok(None)
    } else {
        Ok(Some(ItemId(id(d)?)))
    }
}

pub(crate) fn message(d: &mut Decoder<'_>, len: usize) -> Result<WireMessage> {
    let mut keys = Keys::new(d, 0)?;
    let kind = keys.message_kind(d)?;
    if kind != 7 && len > CONTROL_LIMIT {
        return Err(Error::Limit);
    }
    let mut budget = InlineBudget::default();
    Ok(match kind {
        0 => {
            let (mut space, mut device, mut state) = (None, None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    1 => space = Some(SpaceId(id(d)?)),
                    2 => device = Some(DeviceId(id(d)?)),
                    3 => state = Some(read_state(d)?),
                    _ => check_unknown(d, 1)?,
                }
            }
            WireMessage::Hello {
                space_id: required(space)?,
                device_id: required(device)?,
                state: required(state)?,
            }
        }
        1 => {
            let (mut state, mut ts, mut head_item_id) = (None, None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    1 => state = Some(read_state(d)?),
                    2 => ts = Some(d.i64()?),
                    3 => head_item_id = head(d)?,
                    _ => check_unknown(d, 1)?,
                }
            }
            WireMessage::Welcome {
                state: required(state)?,
                server_ts_ms: required(ts)?,
                head_item_id,
            }
        }
        2 => {
            let (mut op, mut item, mut ts, mut live) = (None, None, None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    1 => op = Some(OpId(id(d)?)),
                    2 => item = Some(budget.read(d, 1)?),
                    3 => ts = Some(d.i64()?),
                    4 => live = Some(d.bool()?),
                    _ => check_unknown(d, 1)?,
                }
            }
            WireMessage::AppendClip {
                op_id: required(op)?,
                item: required(item)?,
                client_ts_ms: required(ts)?,
                is_live: required(live)?,
            }
        }
        3 => {
            let (mut op, mut seq, mut rev, mut won, mut head_item_id) =
                (None, None, None, None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    1 => op = Some(OpId(id(d)?)),
                    2 => seq = Some(EventSeq::try_from(d.u64()?)?),
                    3 => rev = Some(HeadRev(d.u64()?)),
                    4 => won = Some(d.bool()?),
                    5 => head_item_id = head(d)?,
                    _ => check_unknown(d, 1)?,
                }
            }
            WireMessage::AppendAck {
                op_id: required(op)?,
                event_seq: required(seq)?,
                head_rev: required(rev)?,
                became_head: required(won)?,
                head_item_id,
            }
        }
        4 => {
            let (mut item, mut rev) = (None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    1 => item = Some(ItemId(id(d)?)),
                    2 => rev = Some(HeadRev(d.u64()?)),
                    _ => check_unknown(d, 1)?,
                }
            }
            WireMessage::SetHead {
                item_id: required(item)?,
                expected_head_rev: required(rev)?,
            }
        }
        5 => {
            let (mut starred, mut pinned, mut deleted) = (None, None, None);
            let (mut item, mut rev, mut title, mut tags) = (None, None, None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    1 => item = Some(ItemId(id(d)?)),
                    2 => rev = Some(EventSeq::try_from(d.u64()?)?),
                    3 => title = Some(d.decode()?),
                    4 => tags = Some(if null(d)? { None } else { Some(strings(d, 1)?) }),
                    5 => starred = d.decode()?,
                    6 => pinned = d.decode()?,
                    7 => deleted = d.decode()?,
                    _ => check_unknown(d, 1)?,
                }
            }
            WireMessage::PatchRecord {
                item_id: required(item)?,
                expected_record_rev: required(rev)?,
                title: required(title)?,
                tags: required(tags)?,
                starred,
                pinned,
                deleted,
            }
        }
        6 | 8 => {
            let (mut epoch, mut seq) = (None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    1 => epoch = Some(SpaceEpoch(d.u64()?)),
                    2 => seq = Some(EventSeq::try_from(d.u64()?)?),
                    _ => check_unknown(d, 1)?,
                }
            }
            let space_epoch = required(epoch)?;
            if kind == 6 {
                WireMessage::SyncSince {
                    space_epoch,
                    event_seq: required(seq)?,
                }
            } else {
                WireMessage::SnapshotRequired {
                    space_epoch,
                    cut_seq: required(seq)?,
                }
            }
        }
        7 => {
            let mut mutation_ack = false;
            let (mut events, mut rev, mut head_item_id, mut more) = (None, None, None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    1 => events = Some(list(d, 1, |d, n| read_change(d, n, &mut budget))?),
                    2 => rev = Some(HeadRev(d.u64()?)),
                    3 => head_item_id = head(d)?,
                    4 => more = Some(d.bool()?),
                    5 => mutation_ack = d.bool()?,
                    _ => check_unknown(d, 1)?,
                }
            }
            WireMessage::Changes {
                events: required(events)?,
                head_rev: required(rev)?,
                head_item_id,
                has_more: required(more)?,
                mutation_ack,
            }
        }
        9 | 10 => {
            let (mut visibility, mut ids) = (None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    1 => visibility = Some(d.u8()?),
                    2 => ids = Some(list(d, 1, |d, _| id::<32>(d))?),
                    _ => check_unknown(d, 1)?,
                }
            }
            let raw = required(ids)?.into_iter();
            let ids = match required(visibility)? {
                0 => ObjectIds::Plain(raw.map(BlobId).collect()),
                1 => ObjectIds::Ciphertext(raw.map(CiphertextObjectId).collect()),
                _ => return Err(Error::Invalid("object visibility")),
            };
            if kind == 9 {
                WireMessage::HaveBlobs { ids }
            } else {
                WireMessage::BlobPlan { missing: ids }
            }
        }
        11 => {
            let (mut epoch, mut rev, mut version) = (None, None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    1 => epoch = Some(KeyEpoch(d.u32()?)),
                    2 => rev = Some(MembershipRev(d.u64()?)),
                    3 => version = Some(EnvelopeVersion(d.u16()?)),
                    _ => check_unknown(d, 1)?,
                }
            }
            WireMessage::RotateSpaceEpoch {
                expected_key_epoch: required(epoch)?,
                membership_rev: required(rev)?,
                envelope_version: required(version)?,
            }
        }
        12 => {
            let mut current = None;
            let (mut code, mut text) = (None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    1 => code = Some(d.u16()?),
                    2 => text = Some(d.str()?.to_owned()),
                    3 => current = Some(Box::new(read_change(d, 1, &mut budget)?)),
                    _ => check_unknown(d, 1)?,
                }
            }
            WireMessage::Error {
                code: required(code)?,
                message: required(text)?,
                current,
            }
        }
        13 => {
            let (mut envelope, mut ts, mut live) = (None, None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    1 => envelope = Some(crate::encrypted::Envelope::decode(d.bytes()?)?),
                    2 => ts = Some(d.i64()?),
                    3 => live = Some(d.bool()?),
                    _ => check_unknown(d, 1)?,
                }
            }
            WireMessage::AppendEncrypted {
                envelope: required(envelope)?,
                client_ts_ms: required(ts)?,
                is_live: required(live)?,
            }
        }
        14 => {
            let mut items = None;
            while let Some(k) = keys.next(d)? {
                if k == 1 {
                    let len = d.array()?.ok_or(Error::Limit)?;
                    if !(1..=crate::PURGE_LIMIT as u64).contains(&len) {
                        return Err(Error::Limit);
                    }
                    let mut ids = Vec::with_capacity(len as usize);
                    for _ in 0..len {
                        ids.push(ItemId(id(d)?));
                    }
                    items = Some(ids);
                } else {
                    check_unknown(d, 1)?;
                }
            }
            WireMessage::PurgeItems {
                item_ids: required(items)?,
            }
        }
        15 => {
            let (mut seq, mut count) = (None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    1 => seq = Some(EventSeq::try_from(d.u64()?)?),
                    2 => count = Some(d.u8()?),
                    _ => check_unknown(d, 1)?,
                }
            }
            WireMessage::PurgeAck {
                event_seq: required(seq)?,
                purged: required(count)?,
            }
        }
        _ => return Err(Error::Invalid("message kind")),
    })
}

pub(crate) fn read_change(
    d: &mut Decoder<'_>,
    depth: u8,
    budget: &mut InlineBudget,
) -> Result<Change> {
    let mut keys = Keys::new(d, depth)?;
    let mut encrypted = None;
    let mut meta = RecordMeta::default();
    let (mut seq, mut item_id, mut item, mut op_id) = (None, None, None, None);
    while let Some(key) = keys.next(d)? {
        match key {
            0 => seq = Some(EventSeq::try_from(d.u64()?)?),
            1 => item_id = Some(ItemId(id(d)?)),
            2 => {
                item = Some(if null(d)? {
                    None
                } else {
                    Some(budget.read(d, depth + 1)?)
                })
            }
            3 => op_id = if null(d)? { None } else { Some(OpId(id(d)?)) },
            4 => meta.starred = d.bool()?,
            5 => meta.pinned = d.bool()?,
            6 => meta.deleted = d.bool()?,
            7 => meta.accessed_at_ms = d.i64()?,
            8 => meta.file_name = d.decode()?,
            9 => encrypted = Some(crate::encrypted::Envelope::decode(d.bytes()?)?),
            _ => check_unknown(d, depth + 1)?,
        }
    }
    Ok(Change {
        encrypted,
        meta,
        event_seq: required(seq)?,
        item_id: required(item_id)?,
        item: required(item)?,
        op_id,
    })
}

fn read_state(d: &mut Decoder<'_>) -> Result<SpaceState> {
    let mut keys = Keys::new(d, 1)?;
    let (mut mode, mut epoch, mut seq, mut rev, mut key_epoch, mut membership) =
        (None, None, None, None, None, None);
    while let Some(key) = keys.next(d)? {
        match key {
            0 => {
                mode = Some(if d.bool()? {
                    SpaceMode::Encrypted
                } else {
                    SpaceMode::Plain
                })
            }
            1 => epoch = Some(SpaceEpoch(d.u64()?)),
            2 => seq = Some(EventSeq::try_from(d.u64()?)?),
            3 => rev = Some(HeadRev(d.u64()?)),
            4 => key_epoch = Some(KeyEpoch(d.u32()?)),
            5 => membership = Some(MembershipRev(d.u64()?)),
            _ => check_unknown(d, 2)?,
        }
    }
    Ok(SpaceState {
        mode: required(mode)?,
        space_epoch: required(epoch)?,
        event_seq: required(seq)?,
        head_rev: required(rev)?,
        key_epoch: required(key_epoch)?,
        membership_rev: required(membership)?,
    })
}
