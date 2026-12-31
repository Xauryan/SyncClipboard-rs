//! Public routing data only. All key material in this module is already wrapped.
use crate::{CONTROL_LIMIT, Error, Result, cbor::*};
use sc_model::{CiphertextObjectId, DeviceId, ItemId, OpId, SpaceId};

pub const RECOVERY: DeviceId = DeviceId([0; 16]);
pub const MAX_MEMBERS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Envelope {
    pub op: OpId,
    pub epoch: u32,
    pub object: Option<(CiphertextObjectId, u64)>,
    pub ciphertext: Vec<u8>,
}

impl Envelope {
    pub fn item_id(&self) -> ItemId {
        Self::id_for(self.op)
    }
    pub fn id_for(op: OpId) -> ItemId {
        // Stable across retry/re-encryption. No plaintext digest on the wire.
        ItemId(blake3::derive_key("SyncClip encrypted copy v1", &op.0))
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut e = writer(CONTROL_LIMIT - 256);
        e.map(5)?
            .u8(0)?
            .u8(1)?
            .u8(1)?
            .bytes(&self.op.0)?
            .u8(2)?
            .u32(self.epoch)?
            .u8(3)?;
        if let Some((id, len)) = self.object {
            e.array(2)?.bytes(&id.0)?.u64(len)?;
        } else {
            e.null()?;
        }
        e.u8(4)?.bytes(&self.ciphertext)?;
        Ok(e.into_writer().bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, CONTROL_LIMIT - 256, |d| {
            let mut keys = Keys::new(d, 0)?;
            let (mut op, mut epoch, mut object, mut ciphertext, mut version) =
                (None, None, None, None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    0 => version = Some(d.u8()?),
                    1 => op = Some(OpId(id(d)?)),
                    2 => epoch = Some(d.u32()?),
                    3 => {
                        object = Some(if null(d)? {
                            None
                        } else {
                            if d.array()? != Some(2) {
                                return Err(Error::Invalid("ciphertext object"));
                            }
                            Some((CiphertextObjectId(id(d)?), d.u64()?))
                        })
                    }
                    4 => ciphertext = Some(d.bytes()?.to_vec()),
                    _ => check_unknown(d, 1)?,
                }
            }
            let ciphertext = required(ciphertext)?;
            if version != Some(1) || epoch == Some(0) || ciphertext.len() < 112 {
                return Err(Error::Invalid("encrypted envelope"));
            }
            Ok(Self {
                op: required(op)?,
                epoch: required(epoch)?,
                object: required(object)?,
                ciphertext,
            })
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Identity {
    pub signing: [u8; 32],
    pub exchange: [u8; 32],
}

impl Identity {
    pub fn device_id(&self) -> DeviceId {
        let mut h = blake3::Hasher::new_derive_key("SyncClip device v1");
        h.update(&self.signing).update(&self.exchange);
        DeviceId(h.finalize().as_bytes()[..16].try_into().expect("16 bytes"))
    }
}

pub struct Roster {
    pub epoch: u32,
    pub revision: u64,
    pub members: Vec<(Identity, bool)>,
}

impl Roster {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut e = writer(CONTROL_LIMIT);
        e.map(3)?
            .u8(0)?
            .u32(self.epoch)?
            .u8(1)?
            .u64(self.revision)?
            .u8(2)?
            .array(self.members.len() as u64)?;
        for (key, active) in &self.members {
            e.array(3)?
                .bytes(&key.signing)?
                .bytes(&key.exchange)?
                .bool(*active)?;
        }
        Ok(e.into_writer().bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, CONTROL_LIMIT, |d| {
            let mut keys = Keys::new(d, 0)?;
            let (mut epoch, mut revision, mut members) = (None, None, None);
            while let Some(k) = keys.next(d)? {
                match k {
                    0 => epoch = Some(d.u32()?),
                    1 => revision = Some(d.u64()?),
                    2 => {
                        members = Some(list(d, 1, |d, _| {
                            if d.array()? != Some(3) {
                                return Err(Error::Invalid("device"));
                            }
                            Ok((
                                Identity {
                                    signing: id(d)?,
                                    exchange: id(d)?,
                                },
                                d.bool()?,
                            ))
                        })?)
                    }
                    _ => check_unknown(d, 1)?,
                }
            }
            let members = required(members)?;
            if members.len() > MAX_MEMBERS {
                return Err(Error::Limit);
            }
            Ok(Self {
                epoch: required(epoch)?,
                revision: required(revision)?,
                members,
            })
        })
    }
}

/// A grant is a signed supplement for a newly approved device. It points at
/// the immutable transition for that epoch and never changes its chain hash.
pub struct EpochTransition {
    pub space: SpaceId,
    pub expected_key_epoch: u32,
    pub membership_rev: u64,
    pub previous: [u8; 32],
    pub revoke: Option<DeviceId>,
    pub grant: bool,
    pub boxes: Vec<(DeviceId, [u8; 80])>,
    pub signature: [u8; 64],
}

impl EpochTransition {
    pub fn unsigned(&self) -> Result<Vec<u8>> {
        let mut e = writer(CONTROL_LIMIT);
        e.map(8)?
            .u8(0)?
            .u8(1)?
            .u8(1)?
            .bytes(&self.space.0)?
            .u8(2)?
            .u32(self.expected_key_epoch)?
            .u8(3)?
            .u64(self.membership_rev)?
            .u8(4)?
            .bytes(&self.previous)?
            .u8(5)?;
        if let Some(id) = self.revoke {
            e.bytes(&id.0)?;
        } else {
            e.null()?;
        }
        e.u8(6)?
            .bool(self.grant)?
            .u8(7)?
            .array(self.boxes.len() as u64)?;
        for (device, key) in &self.boxes {
            e.array(2)?.bytes(&device.0)?.bytes(key)?;
        }
        Ok(e.into_writer().bytes)
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut e = writer(CONTROL_LIMIT);
        e.map(2)?
            .u8(0)?
            .bytes(&self.unsigned()?)?
            .u8(1)?
            .bytes(&self.signature)?;
        Ok(e.into_writer().bytes)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, CONTROL_LIMIT, |d| {
            if d.map()? != Some(2) || d.u8()? != 0 {
                return Err(Error::Invalid("signed transition"));
            }
            let signed = d.bytes()?;
            if d.u8()? != 1 {
                return Err(Error::Invalid("signature key"));
            }
            let signature = id(d)?;
            // One canonical encoding is required for both signatures and chaining.
            let transition = root(signed, CONTROL_LIMIT, |d| {
                if d.map()? != Some(8) || d.u8()? != 0 || d.u8()? != 1 {
                    return Err(Error::Invalid("epoch version"));
                }
                let key = |d: &mut minicbor::Decoder<'_>, n| -> Result<()> {
                    if d.u8()? != n {
                        return Err(Error::Invalid("transition field"));
                    }
                    Ok(())
                };
                key(d, 1)?;
                let space = SpaceId(id(d)?);
                key(d, 2)?;
                let expected_key_epoch = d.u32()?;
                key(d, 3)?;
                let membership_rev = d.u64()?;
                key(d, 4)?;
                let previous = id(d)?;
                key(d, 5)?;
                let revoke = if null(d)? {
                    None
                } else {
                    Some(DeviceId(id(d)?))
                };
                key(d, 6)?;
                let grant = d.bool()?;
                key(d, 7)?;
                let boxes = list(d, 1, |d, _| {
                    if d.array()? != Some(2) {
                        return Err(Error::Invalid("key box"));
                    }
                    Ok((DeviceId(id(d)?), id(d)?))
                })?;
                if boxes.is_empty()
                    || boxes.len() > MAX_MEMBERS + 1
                    || boxes.windows(2).any(|pair| pair[0].0.0 >= pair[1].0.0)
                {
                    return Err(Error::Invalid("recipient list"));
                }
                Ok(Self {
                    space,
                    expected_key_epoch,
                    membership_rev,
                    previous,
                    revoke,
                    grant,
                    boxes,
                    signature,
                })
            })?;
            if transition.encode()? != bytes {
                return Err(Error::Invalid("noncanonical transition"));
            }
            Ok(transition)
        })
    }
}
