use crate::{Result, cbor::*};
use sc_model::{DeviceId, SpaceId};

pub const PAIR_LIMIT: usize = 1024;

pub struct PairRequest {
    pub space_id: SpaceId,
    pub code: [u8; 32],
    pub name: String,
    pub identity: Option<crate::encrypted::Identity>,
    pub recovery: Option<[u8; 32]>,
}

impl PairRequest {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut e = writer(PAIR_LIMIT);
        e.map(3 + u64::from(self.identity.is_some()) + u64::from(self.recovery.is_some()))?
            .u8(0)?
            .bytes(&self.space_id.0)?
            .u8(1)?
            .bytes(&self.code)?
            .u8(2)?
            .str(&self.name)?;
        if let Some(i) = self.identity {
            e.u8(3)?.array(2)?.bytes(&i.signing)?.bytes(&i.exchange)?;
        }
        if let Some(pk) = self.recovery {
            e.u8(4)?.bytes(&pk)?;
        }
        Ok(e.into_writer().bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, PAIR_LIMIT, |d| {
            let mut keys = Keys::new(d, 0)?;
            let (mut identity, mut recovery) = (None, None);
            let (mut space, mut code, mut name) = (None, None, None);
            while let Some(key) = keys.next(d)? {
                match key {
                    0 => space = Some(SpaceId(id(d)?)),
                    1 => code = Some(id(d)?),
                    2 => name = Some(d.str()?.to_owned()),
                    3 => {
                        if d.array()? != Some(2) {
                            return Err(crate::Error::Invalid("identity"));
                        }
                        identity = Some(crate::encrypted::Identity {
                            signing: id(d)?,
                            exchange: id(d)?,
                        });
                    }
                    4 => recovery = Some(id(d)?),
                    _ => check_unknown(d, 1)?,
                }
            }
            Ok(Self {
                space_id: required(space)?,
                code: required(code)?,
                name: required(name)?,
                identity,
                recovery,
            })
        })
    }
}

pub struct PairResponse {
    pub device_id: DeviceId,
    pub token: [u8; 32],
}

impl PairResponse {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut e = writer(PAIR_LIMIT);
        e.map(2)?
            .u8(0)?
            .bytes(&self.device_id.0)?
            .u8(1)?
            .bytes(&self.token)?;
        Ok(e.into_writer().bytes)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, PAIR_LIMIT, |d| {
            let mut keys = Keys::new(d, 0)?;
            let (mut device, mut token) = (None, None);
            while let Some(key) = keys.next(d)? {
                match key {
                    0 => device = Some(DeviceId(id(d)?)),
                    1 => token = Some(id(d)?),
                    _ => check_unknown(d, 1)?,
                }
            }
            Ok(Self {
                device_id: required(device)?,
                token: required(token)?,
            })
        })
    }
}
