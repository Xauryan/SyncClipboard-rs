use crate::{Error, Result};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sc_model::{SpaceId, SpaceMode};
use std::collections::BTreeMap;

const INVALID: Error = Error::Invalid("invalid pairing URI");

/// Endpoints are unescaped URI authorities, including bracketed IPv6.
pub fn valid_endpoint(ep: &str) -> bool {
    let Some((host, port)) = ep.rsplit_once(':') else {
        return false;
    };
    !host.is_empty()
        && host.len() <= 253
        && port.bytes().all(|c| c.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
        && (host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c))
            || host
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .is_some_and(|s| s.parse::<std::net::Ipv6Addr>().is_ok()))
}

/// Never derive Debug: token and full URI are one-use credentials.
pub struct PairingUri {
    pub space_id: SpaceId,
    pub endpoint: String,
    pub pin: [u8; 32],
    pub token: [u8; 32],
    pub mode: Option<SpaceMode>,
    pub admin: Option<[u8; 32]>,
    pub exp: Option<i64>,
    pub alt: Vec<String>,
}

impl PairingUri {
    pub fn parse(uri: &str) -> Result<Self> {
        if uri.len() > 4096 {
            return Err(Error::Limit);
        }
        let mut fields = BTreeMap::new();
        for part in uri
            .strip_prefix("syncclip://pair?")
            .ok_or(INVALID)?
            .split('&')
        {
            let (key, value) = part.split_once('=').ok_or(INVALID)?;
            if fields.insert(key, value).is_some() {
                return Err(INVALID);
            }
        }
        let field = |k| fields.get(k).copied().ok_or(INVALID);
        let mode = match field("v")? {
            "1" => None,
            "2" => Some(match field("mode")? {
                "plain" => SpaceMode::Plain,
                "encrypted" => SpaceMode::Encrypted,
                _ => return Err(INVALID),
            }),
            _ => return Err(INVALID),
        };
        let decode = |s: &str| -> Result<[u8; 32]> {
            if mode.is_none() {
                return parse_hex(s);
            }
            URL_SAFE_NO_PAD
                .decode(s)
                .map_err(|_| INVALID)?
                .try_into()
                .map_err(|_| INVALID)
        };
        let result = Self {
            space_id: SpaceId(parse_hex(field("sid")?)?),
            endpoint: field("ep")?.into(),
            pin: decode(field("pin")?)?,
            token: decode(field("tok")?)?,
            mode,
            admin: fields.get("admin").map(|s| parse_hex(s)).transpose()?,
            exp: fields
                .get("exp")
                .map(|s| s.parse().map_err(|_| INVALID))
                .transpose()?,
            alt: fields
                .get("alt")
                .map(|s| s.split(',').map(str::to_owned).collect())
                .unwrap_or_default(),
        };
        result.validate()?;
        Ok(result)
    }

    fn validate(&self) -> Result<()> {
        if !valid_endpoint(&self.endpoint)
            || self.alt.len() > 4
            || !self.alt.iter().all(|v| valid_endpoint(v))
            || self.exp.is_some_and(|v| v <= 0)
        {
            return Err(INVALID);
        }
        Ok(())
    }

    pub fn encode(&self) -> Result<String> {
        self.validate()?;
        let sid = hex::encode(self.space_id.0);
        let ep = &self.endpoint;
        let Some(mode) = self.mode else {
            return Ok(format!(
                "syncclip://pair?v=1&sid={sid}&pin={}&tok={}&ep={ep}",
                hex::encode(self.pin),
                hex::encode(self.token)
            ));
        };
        let mode = if mode == SpaceMode::Encrypted {
            "encrypted"
        } else {
            "plain"
        };
        let mut uri = format!(
            "syncclip://pair?v=2&sid={sid}&ep={ep}&pin={}&tok={}&mode={mode}",
            URL_SAFE_NO_PAD.encode(self.pin),
            URL_SAFE_NO_PAD.encode(self.token)
        );
        if let Some(admin) = self.admin {
            uri.push_str(&format!("&admin={}", hex::encode(admin)));
        }
        if let Some(exp) = self.exp {
            uri.push_str(&format!("&exp={exp}"));
        }
        if !self.alt.is_empty() {
            uri.push_str(&format!("&alt={}", self.alt.join(",")));
        }
        Ok(uri)
    }
}
fn parse_hex<const N: usize>(s: &str) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    hex::decode_to_slice(s, &mut bytes).map_err(|_| INVALID)?;
    Ok(bytes)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_and_v2_roundtrip() -> Result<()> {
        for mode in [None, Some(SpaceMode::Plain), Some(SpaceMode::Encrypted)] {
            let pair = PairingUri {
                mode,
                space_id: SpaceId([4; 16]),
                endpoint: "[::1]:8765".into(),
                pin: [255; 32],
                token: [7; 32],
                admin: Some([5; 32]),
                exp: Some(1234),
                alt: vec!["lan.local:123".into()],
            };
            let uri = pair.encode()?;
            let parsed = PairingUri::parse(&uri)?;
            assert_eq!(parsed.mode, mode);
            assert_eq!(parsed.pin, pair.pin);
            assert_eq!(parsed.token, pair.token);
            if mode.is_some() {
                assert_eq!(
                    (parsed.admin, parsed.exp, parsed.alt),
                    (pair.admin, pair.exp, pair.alt)
                );
            }
            assert!(PairingUri::parse(&format!("{uri}&v=1")).is_err());
            assert!(PairingUri::parse(&uri.replace("[::1]", "host@other")).is_err());
        }
        Ok(())
    }
}
