//! The owner signing key is pinned out of band, independently of the TLS pin.
//! No device secret, SRK, or recovery seed is serialized without a local seal.
mod stream;
pub use stream::wire_len;
pub mod envelope;
mod history;
use anyhow::{Context, Result, ensure};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305,
    aead::{Aead, Payload as Aad},
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hpke::{
    Deserializable, Kem, Serializable, aead::ChaCha20Poly1305, kdf::HkdfSha256,
    kem::X25519HkdfSha256 as X25519,
};
use rusqlite::{Connection, params};
use sc_model::*;
use sc_protocol::{
    decode_item, encode_item_raw,
    encrypted::{Envelope, EpochTransition, Identity, RECOVERY, Roster},
};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};
pub use stream::StreamKey;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

#[derive(Zeroize, ZeroizeOnDrop)]
pub struct LocalVaultKey([u8; 32]);

/// OS adapters unwrap an installation-specific key after user authentication.
/// The salt is public. Implementations must never store an unsealed key beside the database.
pub trait VaultKeyStore {
    fn unlock(&self, salt: &[u8; 16]) -> Result<LocalVaultKey>;
}

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes)?;
    Ok(bytes)
}

impl LocalVaultKey {
    pub fn from_bytes(bytes: Zeroizing<[u8; 32]>) -> Self {
        Self(*bytes)
    }
    pub fn seal(&self, aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
        seal(&self.0, aad, plaintext)
    }
    pub fn open(&self, aad: &[u8], data: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
        open(&self.0, aad, data)
    }
}

#[derive(Zeroize, ZeroizeOnDrop)]
struct Secret([u8; 32]);

fn seal(key: &[u8; 32], aad: &[u8], plaintext: &[u8]) -> Result<Vec<u8>> {
    let nonce = random::<24>()?;
    let mut output = nonce.to_vec();
    output.extend(
        XChaCha20Poly1305::new(key.into())
            .encrypt(
                (&nonce).into(),
                Aad {
                    aad,
                    msg: plaintext,
                },
            )
            .map_err(|_| anyhow::anyhow!("encryption failed"))?,
    );
    Ok(output)
}

fn open(key: &[u8; 32], aad: &[u8], data: &[u8]) -> Result<Zeroizing<Vec<u8>>> {
    let (nonce, msg) = data.split_at_checked(24).context("truncated nonce")?;
    Ok(Zeroizing::new(
        XChaCha20Poly1305::new(key.into())
            .decrypt(nonce.into(), Aad { aad, msg })
            .map_err(|_| anyhow::anyhow!("authentication failed"))?,
    ))
}

#[derive(Zeroize, ZeroizeOnDrop)]
pub struct DeviceKeys {
    signing: [u8; 32],
    exchange: [u8; 32],
    admin: [u8; 32],
    recovery: Option<[u8; 32]>,
}

fn exchange_public(seed: &[u8; 32]) -> [u8; 32] {
    X25519::derive_keypair(seed).1.to_bytes().into()
}

impl DeviceKeys {
    pub fn admin_key(&self) -> [u8; 32] {
        self.admin
    }
    pub fn owner() -> Result<Self> {
        let mut keys = Self::new([0; 32])?;
        keys.admin = keys.public().signing;
        keys.recovery = Some(random()?);
        Ok(keys)
    }
    pub fn new(admin: [u8; 32]) -> Result<Self> {
        Ok(Self {
            signing: random()?,
            exchange: random()?,
            admin,
            recovery: None,
        })
    }
    pub fn public(&self) -> Identity {
        Identity {
            signing: SigningKey::from_bytes(&self.signing)
                .verifying_key()
                .to_bytes(),
            exchange: exchange_public(&self.exchange),
        }
    }
    pub fn recovery_public(&self) -> Option<[u8; 32]> {
        self.recovery.as_ref().map(exchange_public)
    }
    pub fn recovery_code(&self) -> Result<Zeroizing<String>> {
        Ok(Zeroizing::new(bech32::encode::<bech32::Bech32m>(
            bech32::Hrp::parse("scvault")?,
            self.recovery
                .as_ref()
                .context("recovery seed unavailable")?,
        )?))
    }
    pub fn encode(&self) -> Zeroizing<Vec<u8>> {
        let mut secret = Zeroizing::new(Vec::with_capacity(128));
        secret.extend_from_slice(&self.signing);
        secret.extend_from_slice(&self.exchange);
        secret.extend(self.admin);
        if let Some(pk) = &self.recovery {
            secret.extend_from_slice(pk);
        }
        secret
    }
    pub fn decode(secret: &[u8]) -> Result<Self> {
        ensure!(matches!(secret.len(), 96 | 128), "invalid device identity");
        Ok(Self {
            signing: secret[..32].try_into()?,
            exchange: secret[32..64].try_into()?,
            admin: secret[64..96].try_into()?,
            recovery: secret[96..].try_into().ok(),
        })
    }
}

#[derive(Zeroize, ZeroizeOnDrop)]
pub struct Recovery(Secret);

impl Recovery {
    pub fn parse(code: &str) -> Result<Self> {
        let checked = bech32::primitives::decode::CheckedHrpstring::new::<bech32::Bech32m>(code)?;
        ensure!(
            checked.hrp() == bech32::Hrp::parse("scvault")? && checked.byte_iter().len() == 32,
            "invalid recovery code"
        );
        let mut seed = Secret([0; 32]);
        for (dst, src) in seed.0.iter_mut().zip(checked.byte_iter()) {
            *dst = src;
        }
        Ok(Self(seed))
    }
}

pub struct Vault {
    pub space: SpaceId,
    pub device: DeviceKeys,
    local: LocalVaultKey,
    path: PathBuf,
    epochs: Vec<(Secret, [u8; 32])>,
    approved: HashSet<DeviceId>,
    index: history::Index,
}

fn epoch_aad(space: SpaceId, epoch: u32) -> Vec<u8> {
    [
        b"SyncClip SRK v1".as_slice(),
        &space.0,
        &epoch.to_be_bytes(),
    ]
    .concat()
}

impl Vault {
    pub fn unlock(
        root: &Path,
        space: SpaceId,
        device: DeviceKeys,
        local: LocalVaultKey,
    ) -> Result<Self> {
        sc_storage::private_dir(root)?;
        let path = root.join(format!("e2ee_{}.db", hex::encode(space.0)));
        let db = sc_storage::open(&path)?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS vault_epochs(epoch INTEGER PRIMARY KEY, sealed BLOB NOT NULL);
          CREATE TABLE IF NOT EXISTS approved(device BLOB PRIMARY KEY, seal BLOB NOT NULL);")?;
        let mut epochs = Vec::new();
        let mut stmt = db.prepare("SELECT epoch,sealed FROM vault_epochs ORDER BY epoch")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let epoch: u32 = r.get(0)?;
            ensure!(epoch as usize == epochs.len() + 1, "missing epoch");
            let data = local.open(&epoch_aad(space, epoch), r.get_ref(1)?.as_blob()?)?;
            ensure!(data.len() == 64, "invalid sealed epoch");
            epochs.push((Secret(data[..32].try_into()?), data[32..].try_into()?));
        }
        let mut approved = HashSet::from([device.public().device_id()]);
        let mut stmt = db.prepare("SELECT device,seal FROM approved")?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let id = DeviceId(r.get(0)?);
            ensure!(
                local.open(&space.0, r.get_ref(1)?.as_blob()?)?.as_slice() == id.0,
                "invalid approval"
            );
            approved.insert(id);
        }
        Ok(Self {
            space,
            device,
            local,
            path,
            epochs,
            approved,
            index: Default::default(),
        })
    }
    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn epoch(&self) -> u32 {
        self.epochs.len() as u32
    }
    fn tip(&self) -> [u8; 32] {
        self.epochs.last().map(|x| x.1).unwrap_or_default()
    }
    fn epoch_key(&self, epoch: u32) -> Result<&Secret> {
        Ok(&self
            .epochs
            .get(epoch.checked_sub(1).context("zero epoch")? as usize)
            .context("unknown key epoch")?
            .0)
    }
    fn verify(&self, t: &EpochTransition) -> Result<()> {
        ensure!(t.space == self.space, "wrong space");
        VerifyingKey::from_bytes(&self.device.admin)
            .map_err(|_| anyhow::anyhow!("invalid admin key"))?
            .verify_strict(&t.unsigned()?, &Signature::from_bytes(&t.signature))
            .map_err(|_| anyhow::anyhow!("invalid epoch signature"))?;
        Ok(())
    }
    fn sign(&self, mut t: EpochTransition) -> Result<EpochTransition> {
        ensure!(
            self.device.public().signing == self.device.admin,
            "owner required"
        );
        t.boxes.sort_by_key(|(id, _)| id.0);
        t.signature = SigningKey::from_bytes(&self.device.signing)
            .sign(&t.unsigned()?)
            .to_bytes();
        Ok(t)
    }
    pub fn rotate(&self, roster: &Roster, revoke: Option<DeviceId>) -> Result<EpochTransition> {
        let owner = self.device.public().device_id();
        ensure!(
            self.epoch() == roster.epoch && revoke != Some(owner),
            "stale roster or self revocation"
        );
        let epoch = self.epoch().checked_add(1).context("epoch overflow")?;
        let srk = Secret(random()?);
        let mut t = EpochTransition {
            space: self.space,
            expected_key_epoch: self.epoch(),
            membership_rev: roster.revision,
            previous: self.tip(),
            grant: false,
            revoke,
            boxes: vec![],
            signature: [0; 64],
        };
        let mut seen = HashSet::new();
        for (member, active) in &roster.members {
            let id = member.device_id();
            ensure!(seen.insert(id), "duplicate roster member");
            ensure!(id != owner || *active, "inactive space administrator");
            if *active && Some(id) != revoke {
                ensure!(self.approved.contains(&id), "unapproved public key");
                t.boxes
                    .push((id, key_box(self.space, epoch, id, &member.exchange, &srk)?));
            }
        }
        ensure!(seen.contains(&owner), "missing space administrator");
        let recovery = self.device.recovery_public().context("owner required")?;
        t.boxes.push((
            RECOVERY,
            key_box(self.space, epoch, RECOVERY, &recovery, &srk)?,
        ));
        self.sign(t)
    }

    pub fn grant(&self, roster: &Roster, id: DeviceId, epoch: u32) -> Result<EpochTransition> {
        let (member, _) = roster
            .members
            .iter()
            .find(|(key, active)| !*active && key.device_id() == id)
            .context("unknown pending device")?;
        let srk = self.epoch_key(epoch)?;
        self.sign(EpochTransition {
            space: self.space,
            expected_key_epoch: epoch - 1,
            membership_rev: roster.revision,
            previous: self.epochs[epoch as usize - 1].1,
            grant: true,
            revoke: None,
            boxes: vec![(id, key_box(self.space, epoch, id, &member.exchange, srk)?)],
            signature: [0; 64],
        })
    }

    pub fn remember(&mut self, id: DeviceId) -> Result<()> {
        let db = sc_storage::open(&self.path)?;
        db.execute(
            "INSERT OR REPLACE INTO approved VALUES(?,?)",
            params![id.0, self.local.seal(&self.space.0, &id.0)?],
        )?;
        self.approved.insert(id);
        Ok(())
    }
    pub fn install(
        &mut self,
        t: &EpochTransition,
        grant: Option<&EpochTransition>,
        recovery: Option<&Recovery>,
    ) -> Result<()> {
        self.verify(t)?;
        ensure!(
            !t.grant && self.epoch() == t.expected_key_epoch && t.previous == self.tip(),
            "broken epoch chain"
        );
        let epoch = t
            .expected_key_epoch
            .checked_add(1)
            .context("epoch overflow")?;
        let hash = *blake3::hash(&t.encode()?).as_bytes();
        let (id, seed) = match recovery {
            Some(r) => (RECOVERY, &r.0.0),
            None => (self.device.public().device_id(), &self.device.exchange),
        };
        let source = if let Some(g) = grant {
            self.verify(g)?;
            ensure!(
                g.grant
                    && g.expected_key_epoch == t.expected_key_epoch
                    && g.previous == hash
                    && g.boxes.len() == 1
                    && g.revoke.is_none(),
                "invalid historical grant"
            );
            g
        } else {
            t
        };
        let (_, key) = source
            .boxes
            .iter()
            .find(|(recipient, _)| *recipient == id)
            .context("no key box for device")?;
        let srk = unbox(self.space, epoch, id, seed, key)?;
        let mut bytes = Zeroizing::new([0; 64]);
        bytes[..32].copy_from_slice(&srk.0);
        bytes[32..].copy_from_slice(&hash);
        let mut db = sc_storage::open(&self.path)?;
        let tx = db.transaction()?;
        let aad = epoch_aad(self.space, epoch);
        if tx.execute(
            "INSERT OR IGNORE INTO vault_epochs VALUES(?,?)",
            params![epoch, self.local.seal(&aad, &bytes[..])?],
        )? == 0
        {
            let saved = tx.query_row(
                "SELECT sealed FROM vault_epochs WHERE epoch=?",
                [epoch],
                |r| r.get::<_, Vec<u8>>(0),
            )?;
            ensure!(
                self.local.open(&aad, &saved)?.as_slice() == bytes.as_slice(),
                "conflicting epoch"
            );
        }
        if let Some(id) = t.revoke {
            tx.execute("DELETE FROM approved WHERE device=?", [id.0])?;
            self.approved.remove(&id);
        }
        tx.commit()?;
        self.epochs.push((srk, hash));
        Ok(())
    }
}

fn key_box(
    space: SpaceId,
    epoch: u32,
    id: DeviceId,
    pubkey: &[u8; 32],
    srk: &Secret,
) -> Result<[u8; 80]> {
    use rand_core::TryRngCore;
    let pk = <X25519 as Kem>::PublicKey::from_bytes(pubkey)
        .map_err(|_| anyhow::anyhow!("invalid recipient"))?;
    let (enc, ct) = hpke::single_shot_seal::<ChaCha20Poly1305, HkdfSha256, X25519, _>(
        &hpke::OpModeS::Base,
        &pk,
        &epoch_aad(space, epoch),
        &srk.0,
        &id.0,
        &mut rand_core::OsRng.unwrap_err(),
    )
    .map_err(|_| anyhow::anyhow!("HPKE seal failed"))?;
    let mut out = [0; 80];
    out[..32].copy_from_slice(&enc.to_bytes());
    out[32..].copy_from_slice(&ct);
    Ok(out)
}

fn unbox(
    space: SpaceId,
    epoch: u32,
    id: DeviceId,
    seed: &[u8; 32],
    key: &[u8; 80],
) -> Result<Secret> {
    let enc = <X25519 as Kem>::EncappedKey::from_bytes(&key[..32])
        .map_err(|_| anyhow::anyhow!("invalid key box"))?;
    let bytes = Zeroizing::new(
        hpke::single_shot_open::<ChaCha20Poly1305, HkdfSha256, X25519>(
            &hpke::OpModeR::Base,
            &X25519::derive_keypair(seed).0,
            &enc,
            &epoch_aad(space, epoch),
            &key[32..],
            &id.0,
        )
        .map_err(|_| anyhow::anyhow!("HPKE open failed"))?,
    );
    Ok(Secret(bytes.as_slice().try_into()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_requires_unique_members_and_an_active_owner() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let owner = DeviceKeys::owner()?;
        let admin = owner.public();
        let vault = Vault::unlock(
            &dir.path().join("profile"),
            SpaceId([1; 16]),
            owner,
            LocalVaultKey([2; 32]),
        )?;
        let mut roster = Roster {
            epoch: 0,
            revision: 1,
            members: vec![],
        };
        assert!(vault.rotate(&roster, None).is_err());
        roster.members.push((admin, false));
        assert!(vault.rotate(&roster, None).is_err());
        roster.members[0].1 = true;
        roster.members.push((admin, true));
        assert!(vault.rotate(&roster, None).is_err());
        roster.members[1].1 = false;
        assert!(vault.rotate(&roster, None).is_err());
        roster.members.pop();
        assert!(vault.rotate(&roster, None).is_ok());
        Ok(())
    }
}
