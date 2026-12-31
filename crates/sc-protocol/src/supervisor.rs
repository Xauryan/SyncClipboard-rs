//! Private, length-prefixed CBOR messages. The pipe never carries a printable URI.
use crate::{Error, Result, cbor::*};
use sc_model::{SpaceId, SpaceMode};

pub const LIMIT: usize = 2048;
pub enum Message {
    Ready {
        address: String,
        spki_pin: [u8; 32],
        space_id: SpaceId,
        mode: SpaceMode,
    },
    BootstrapLocalDevice,
    IssueInvitation {
        endpoint: String,
        ttl_secs: u32,
    },
    LocalInvitation {
        invitation_id: [u8; 16],
        token: [u8; 32],
        expires_at_ms: i64,
        admin: Option<[u8; 32]>,
    },
    Rejected {
        code: u16,
    },
}
impl Message {
    pub fn frame(&self) -> Result<Vec<u8>> {
        let mut e = writer(LIMIT);
        match self {
            Self::Ready {
                address,
                spki_pin,
                space_id,
                mode,
            } => {
                e.array(5)?
                    .u8(0)?
                    .str(address)?
                    .bytes(spki_pin)?
                    .bytes(&space_id.0)?
                    .bool(*mode == SpaceMode::Encrypted)?;
            }
            Self::BootstrapLocalDevice => {
                e.array(1)?.u8(1)?;
            }
            Self::IssueInvitation { endpoint, ttl_secs } => {
                e.array(3)?.u8(2)?.str(endpoint)?.u32(*ttl_secs)?;
            }
            Self::LocalInvitation {
                invitation_id,
                token,
                expires_at_ms,
                admin,
            } => {
                e.array(5)?
                    .u8(3)?
                    .bytes(invitation_id)?
                    .bytes(token)?
                    .i64(*expires_at_ms)?;
                if let Some(key) = admin {
                    e.bytes(key)?;
                } else {
                    e.null()?;
                }
            }
            Self::Rejected { code } => {
                e.array(2)?.u8(4)?.u16(*code)?;
            }
        };
        let bytes = e.into_writer().bytes;
        let mut framed = (bytes.len() as u32).to_le_bytes().to_vec();
        framed.extend(bytes);
        Ok(framed)
    }
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        root(bytes, LIMIT, |d| {
            Ok(match (d.array()?, d.u8()?) {
                (Some(5), 0) => Self::Ready {
                    address: d.str()?.into(),
                    spki_pin: id(d)?,
                    space_id: SpaceId(id(d)?),
                    mode: if d.bool()? {
                        SpaceMode::Encrypted
                    } else {
                        SpaceMode::Plain
                    },
                },
                (Some(1), 1) => Self::BootstrapLocalDevice,
                (Some(3), 2) => Self::IssueInvitation {
                    endpoint: d.str()?.into(),
                    ttl_secs: d.u32()?,
                },
                (Some(5), 3) => Self::LocalInvitation {
                    invitation_id: id(d)?,
                    token: id(d)?,
                    expires_at_ms: d.i64()?,
                    admin: if null(d)? { None } else { Some(id(d)?) },
                },
                (Some(2), 4) => Self::Rejected { code: d.u16()? },
                _ => return Err(Error::Invalid("supervisor message")),
            })
        })
    }
}
