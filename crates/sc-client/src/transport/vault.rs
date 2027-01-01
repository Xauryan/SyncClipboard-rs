use super::*;
use sc_core::vault::{
    DeviceKeys, LocalVaultKey, Recovery, Vault, VaultKeyStore,
    envelope::{KeyEnvelope, OsKeystore},
};
use sc_protocol::encrypted::{EpochTransition, Roster};
use zeroize::Zeroizing;

pub struct EncryptedSession {
    pub transport: Transport,
    pub vault: Vault,
}

const PROFILE: &[u8] = b"SyncClip sealed device v1";

// One atomic file keeps the slot table and its authenticated device profile
// together. The v1 salt is never retained alongside the new envelope.
const MAGIC: &[u8] = b"SCV2\0";

pub struct VaultFile {
    pub envelope: KeyEnvelope,
    profile: Vec<u8>,
}

impl VaultFile {
    fn decode(bytes: &[u8]) -> Result<Self> {
        let body = bytes
            .strip_prefix(MAGIC)
            .context("unlock the legacy vault with its passphrase first")?;
        let (len, rest) = body.split_at_checked(4).context("truncated vault")?;
        let (slots, profile) = rest
            .split_at_checked(u32::from_be_bytes(len.try_into()?) as usize)
            .context("truncated slots")?;
        Ok(Self {
            envelope: KeyEnvelope::decode(slots)?,
            profile: profile.to_vec(),
        })
    }

    pub fn read(root: &Path) -> Result<Option<Self>> {
        let bytes = fs::read(root.join("vault"))?;
        bytes
            .starts_with(MAGIC)
            .then(|| Self::decode(&bytes))
            .transpose()
    }

    fn persist(&self, root: &Path, create: bool) -> Result<()> {
        use std::io::Write;
        let mut tmp = tempfile::NamedTempFile::new_in(root)?;
        let slots = self.envelope.encode();
        tmp.write_all(MAGIC)?;
        tmp.write_all(&(slots.len() as u32).to_be_bytes())?;
        tmp.write_all(&slots)?;
        tmp.write_all(&self.profile)?;
        tmp.as_file().sync_all()?;
        let path = root.join("vault");
        if create {
            tmp.persist_noclobber(path)?;
        } else {
            tmp.persist(path)?;
        }
        #[cfg(unix)]
        fs::File::open(root)?.sync_all()?;
        Ok(())
    }

    /// Keep the device key, slot table and certificate pin intact.
    pub fn replace_endpoint(root: &Path, store: &dyn VaultKeyStore, ep: &str) -> Result<()> {
        let ep = authority(ep)?;
        let mut file = Self::read(root)?.context("sealed profile required")?;
        let key = file.envelope.unlock_passphrase(store)?;
        let mut data = key.open(PROFILE, &file.profile)?;
        let base = 81 + *data.get(80).context("invalid device")? as usize;
        ensure!(base <= data.len(), "invalid device");
        data.truncate(base);
        data.extend_from_slice(ep.as_str().as_bytes());
        file.profile = key.seal(PROFILE, &data)?;
        file.replace(root)
    }

    pub fn replace(&self, root: &Path) -> Result<()> {
        self.persist(root, false)
    }
}

impl EncryptedSession {
    pub async fn register(
        root: &Path,
        uri: &str,
        keys: DeviceKeys,
        store: &dyn VaultKeyStore,
    ) -> Result<Self> {
        let (envelope, local) = KeyEnvelope::create(None, Some(store))?;
        Self::register_wrapped(root, uri, keys, envelope, local).await
    }

    pub async fn register_wrapped(
        root: &Path,
        uri: &str,
        keys: DeviceKeys,
        envelope: KeyEnvelope,
        local: LocalVaultKey,
    ) -> Result<Self> {
        sc_storage::private_dir(root)?;
        ensure!(
            !root.join("device").try_exists()? && !root.join("vault").try_exists()?,
            "already paired"
        );
        ensure!(
            keys.recovery_public().is_none() || envelope.has_passphrase(),
            "sole administrator requires a fallback passphrase"
        );
        envelope.verify(&local)?;
        if let Some(admin) = sc_protocol::PairingUri::parse(uri)?.admin {
            ensure!(keys.admin_key() == admin, "administrator key mismatch");
        }
        let identity = keys.public();
        let creds = register(uri, "encrypted", Some(identity), keys.recovery_public()).await?;
        ensure!(
            identity.device_id() == creds.device,
            "wrong device registration"
        );
        let mut secret = Zeroizing::new(Vec::with_capacity(256 + creds.endpoint.as_str().len()));
        secret.extend(creds.space.0);
        secret.extend(creds.pin);
        secret.extend_from_slice(&creds.token);
        let private = keys.encode();
        secret.push(private.len() as u8);
        secret.extend_from_slice(&private);
        secret.extend(creds.endpoint.as_str().as_bytes());
        VaultFile {
            envelope,
            profile: local.seal(PROFILE, &secret)?,
        }
        .persist(root, true)?;
        let vault = Vault::unlock(root, creds.space, keys, local)?;
        Ok(Self {
            transport: Transport::new(creds)?,
            vault,
        })
    }

    pub fn unlock(root: &Path, store: &dyn VaultKeyStore) -> Result<Self> {
        Self::unlock_slots(root, None, Some(store), false)
    }

    pub fn unlock_slots(
        root: &Path,
        os: Option<&dyn OsKeystore>,
        pass: Option<&dyn VaultKeyStore>,
        remember: bool,
    ) -> Result<Self> {
        sc_storage::private_dir(root)?;
        let bytes = fs::read(root.join("vault"))?;
        let (mut file, local, migrated) = if bytes.starts_with(MAGIC) {
            let file = VaultFile::decode(&bytes)?;
            let local = match os.and_then(|os| file.envelope.unlock_os(os).ok()) {
                Some(key) => key,
                None => file
                    .envelope
                    .unlock_passphrase(pass.context("vault passphrase required")?)?,
            };
            (file, local, false)
        } else {
            let (envelope, data, local) =
                KeyEnvelope::migrate_v1(&bytes, pass.context("legacy vault passphrase required")?)?;
            (
                VaultFile {
                    envelope,
                    profile: data.to_vec(),
                },
                local,
                true,
            )
        };
        let data = local.open(PROFILE, &file.profile)?;
        let (header, rest) = data.split_at_checked(81).context("truncated device")?;
        let (identity, endpoint) = rest
            .split_at_checked(header[80] as usize)
            .context("invalid device")?;
        let keys = DeviceKeys::decode(identity)?;
        let creds = Credentials {
            space: SpaceId(header[..16].try_into()?),
            pin: header[16..48].try_into()?,
            token: header[48..80].try_into()?,
            device: keys.public().device_id(),
            endpoint: authority(std::str::from_utf8(endpoint)?)?,
            encrypted: true,
        };
        ensure!(
            keys.recovery_public().is_none() || file.envelope.has_passphrase(),
            "sole administrator requires a fallback passphrase"
        );
        let mut added = None;
        if remember
            && !file.envelope.has_os()
            && let Some(os) = os
        {
            match file.envelope.add_os(&local, os) {
                Ok(()) => added = Some(os),
                Err(e) => eprintln!("OS keystore unavailable: {e}"),
            }
        }
        let vault = Vault::unlock(root, creds.space, keys, local)
            .and_then(|vault| {
                if migrated || added.is_some() {
                    file.replace(root)?;
                }
                Ok(vault)
            })
            .inspect_err(|_| {
                // A pre-existing slot belongs to the persisted profile.
                if let Some(os) = added
                    && let Some(id) = file.envelope.os_handle()
                    && let Err(e) = os.delete(id)
                {
                    eprintln!("retire unused OS slot: {e}");
                }
            })?;
        let transport = Transport::new(creds)?;
        transport.set_epoch(vault.epoch());
        Ok(Self { transport, vault })
    }

    pub async fn sync(&mut self, recovery: Option<&Recovery>) -> Result<Roster> {
        let roster = self.transport.roster().await?;
        self.transport
            .catch_up(&mut self.vault, roster.epoch, recovery)
            .await?;
        Ok(roster)
    }

    pub async fn rotate(&mut self, revoke: Option<DeviceId>) -> Result<()> {
        self.transport.rotate(&mut self.vault, revoke).await
    }

    pub async fn admit(&mut self, device: DeviceId) -> Result<()> {
        self.transport.admit(&mut self.vault, device).await
    }
}

impl Transport {
    pub(crate) async fn rotate(&self, vault: &mut Vault, revoke: Option<DeviceId>) -> Result<()> {
        let roster = self.roster().await?;
        self.catch_up(vault, roster.epoch, None).await?;
        let t = vault.rotate(&roster, revoke)?;
        self.submit_transition(&t).await?;
        vault.install(&t, None, None)?;
        self.set_epoch(vault.epoch());
        Ok(())
    }

    pub(crate) async fn admit(&self, vault: &mut Vault, device: DeviceId) -> Result<()> {
        let roster = self.roster().await?;
        self.catch_up(vault, roster.epoch, None).await?;
        ensure!(roster.epoch != 0, "initialize the space first");
        for epoch in 1..=roster.epoch {
            let grant = vault.grant(&roster, device, epoch)?;
            // Retain the approved fingerprint across an ambiguous final HTTP response.
            if epoch == roster.epoch {
                vault.remember(device)?;
            }
            self.submit_transition(&grant).await?;
        }
        Ok(())
    }

    pub(crate) fn set_epoch(&self, epoch: u32) {
        self.epoch
            .store(epoch, std::sync::atomic::Ordering::Release);
    }
    async fn epoch_data(&self, path: &str) -> Result<Bytes> {
        let res = self.request(Method::GET, path, body(vec![])).await?;
        ensure!(
            res.status() == StatusCode::OK,
            "epoch: HTTP {}",
            res.status()
        );
        Ok(timeout(
            Duration::from_secs(8),
            Limited::new(res.into_body(), sc_protocol::CONTROL_LIMIT).collect(),
        )
        .await?
        .map_err(io::Error::other)?
        .to_bytes())
    }
    pub async fn roster(&self) -> Result<Roster> {
        Ok(Roster::decode(&self.epoch_data("epochs").await?)?)
    }
    pub async fn transition(&self, epoch: u32) -> Result<EpochTransition> {
        Ok(EpochTransition::decode(
            &self.epoch_data(&format!("epochs/{epoch}")).await?,
        )?)
    }
    pub(crate) async fn revoke_encrypted(&self, vault: &mut Vault, id: DeviceId) -> Result<()> {
        let roster = self.roster().await?;
        self.catch_up(vault, roster.epoch, None).await?;
        let transition = vault.rotate(&roster, Some(id))?;
        let res = self
            .request(
                Method::DELETE,
                &format!("devices/{}", hex::encode(id.0)),
                body(transition.encode()?),
            )
            .await?;
        ensure!(
            res.status() == StatusCode::NO_CONTENT,
            "revoke: HTTP {}",
            res.status()
        );
        vault.install(&transition, None, None)?;
        self.set_epoch(vault.epoch());
        Ok(())
    }

    pub async fn submit_transition(&self, t: &EpochTransition) -> Result<()> {
        let res = self
            .request(Method::POST, "epochs", body(t.encode()?))
            .await?;
        ensure!(
            res.status() == StatusCode::NO_CONTENT,
            "epoch: HTTP {}",
            res.status()
        );
        Ok(())
    }
    pub(crate) async fn catch_up(
        &self,
        vault: &mut Vault,
        target: u32,
        recovery: Option<&Recovery>,
    ) -> Result<()> {
        ensure!(target >= vault.epoch(), "refusing epoch rollback");
        ensure!(
            recovery.is_none() || target > vault.epoch(),
            "no missing epochs to recover"
        );
        while vault.epoch() < target {
            let n = vault.epoch() + 1;
            let t = self.transition(n).await?;
            let grant = if recovery.is_none()
                && !t.boxes.iter().any(|(id, _)| *id == self.credentials.device)
            {
                Some(EpochTransition::decode(
                    &self.epoch_data(&format!("epochs/{n}/grant")).await?,
                )?)
            } else {
                None
            };
            vault.install(&t, grant.as_ref(), recovery)?;
        }
        self.set_epoch(target);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    struct Password(u8, Cell<u32>);
    impl VaultKeyStore for Password {
        fn unlock(&self, salt: &[u8; 16]) -> Result<LocalVaultKey> {
            self.1.set(self.1.get() + 1);
            Ok(LocalVaultKey::from_bytes(Zeroizing::new(
                *blake3::keyed_hash(&[self.0; 32], salt).as_bytes(),
            )))
        }
    }
    struct Store(LocalVaultKey);
    impl OsKeystore for Store {
        fn store(&self, key: &[u8; 32]) -> Result<Vec<u8>> {
            self.0.seal(b"test keyring", key)
        }
        fn load(&self, handle: &[u8]) -> Result<LocalVaultKey> {
            let raw = self.0.open(b"test keyring", handle)?;
            Ok(LocalVaultKey::from_bytes(Zeroizing::new(
                raw.as_slice().try_into()?,
            )))
        }
    }

    #[tokio::test]
    async fn migrate_the_authenticated_v1_profile_without_rederiving_the_database_key() -> Result<()>
    {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("device");
        sc_storage::private_dir(&root)?;
        let pass = Password(1, Cell::new(0));
        let new = Password(2, Cell::new(0));
        let os = Store(LocalVaultKey::from_bytes(Zeroizing::new([17; 32])));
        let salt = [7; 16];
        let local = pass.unlock(&salt)?;
        let keys = DeviceKeys::owner()?;
        let identity = keys.public().device_id();
        let mut header = vec![1; 80];
        let secret = keys.encode();
        header.push(secret.len() as u8);
        header.extend_from_slice(&secret);
        header.extend_from_slice(b"127.0.0.1:8765");
        let profile = local.seal(PROFILE, &header)?;
        let original = [salt.as_slice(), &profile].concat();
        fs::write(root.join("vault"), &original)?;
        let v = Vault::unlock(&root, SpaceId([1; 16]), keys, local)?;
        let db = v.path().to_owned();
        drop(v);
        let before = fs::read(&db)?;
        assert!(EncryptedSession::unlock(&root, &new).is_err());
        assert_eq!(fs::read(root.join("vault"))?, original);
        pass.1.set(0);
        let unlocked = EncryptedSession::unlock_slots(&root, Some(&os), Some(&pass), true)?;
        // Exactly one legacy derivation plus the wrap under the independent
        // new salt. The migrated DB key must never be derived a second time.
        assert_eq!(pass.1.get(), 2);
        assert_eq!(unlocked.transport.credentials.device, identity);
        let mut file = VaultFile::read(&root)?.context("envelope")?;
        assert_eq!(file.profile, profile);
        file.envelope.change_passphrase(&pass, &new)?;
        file.replace(&root)?;
        assert!(EncryptedSession::unlock(&root, &pass).is_err());
        assert_eq!(
            EncryptedSession::unlock_slots(&root, Some(&os), None, false)?
                .transport
                .credentials
                .device,
            identity
        );
        assert_eq!(
            EncryptedSession::unlock(&root, &new)?
                .transport
                .credentials
                .device,
            identity
        );
        assert_eq!(fs::read(db)?, before);
        Ok(())
    }
}
