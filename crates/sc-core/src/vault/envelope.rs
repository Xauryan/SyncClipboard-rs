//! Local key slots. Persist only the envelope and the still-sealed device
//! profile. Atomically replace the envelope before retiring an OS handle.
//!
//! The passphrase argument is the existing scd Passphrase implementation of
//! VaultKeyStore (Argon2id v19, m=19456 KiB, t=2, p=1, 32 bytes). Version 1
//! fixes those parameters. Each wrap supplies an independent 16-byte salt.
//! sc-core neither collects passwords nor depends on an OS keyring.
use super::{LocalVaultKey, VaultKeyStore, random};
use anyhow::{Context, Result, ensure};
use zeroize::Zeroizing;

const MAGIC: &[u8; 4] = b"SCK1";
const CHECK: &[u8] = b"SyncClip local vault key confirmation v1";
const WRAP: &[u8] = b"SyncClip local vault key slot 2 Argon2id v1";
const V1_PROFILE: &[u8] = b"SyncClip sealed device v1";
const MAX_HANDLE: usize = u16::MAX as usize;

/// The returned bytes are an opaque OS handle or an OS-sealed blob, never
/// the raw key. Use a new handle for each store, including during migration.
pub trait OsKeystore {
    fn store(&self, key: &[u8; 32]) -> Result<Vec<u8>>;
    fn load(&self, handle: &[u8]) -> Result<LocalVaultKey>;
    /// Stateless OS-sealed blobs do not need retirement.
    fn delete(&self, _handle: &[u8]) -> Result<()> {
        Ok(())
    }
}

struct PassphraseSlot {
    salt: [u8; 16],
    sealed: [u8; 24 + 32 + 16],
}

pub struct KeyEnvelope {
    // A sealed empty string verifies *either* slot independently. The random
    // nonce also binds passphrase slots to this particular envelope.
    check: [u8; 24 + 16],
    os: Option<Vec<u8>>,
    passphrase: Option<PassphraseSlot>,
}

impl KeyEnvelope {
    /// For the sole administrator, supply and verify a fallback passphrase
    /// before enabling auto-unlock. The caller owns that account-level policy.
    pub fn create(
        os: Option<&dyn OsKeystore>,
        passphrase: Option<&dyn VaultKeyStore>,
    ) -> Result<(Self, LocalVaultKey)> {
        ensure!(os.is_some() || passphrase.is_some(), "no unlock slot");
        let mut key = LocalVaultKey([0; 32]);
        getrandom::fill(&mut key.0)?;
        let mut envelope = Self::new(&key)?;
        if let Some(passphrase) = passphrase {
            envelope.add_passphrase(&key, passphrase)?;
        }
        if let Some(os) = os {
            envelope.add_os(&key, os)?;
        }
        Ok((envelope, key))
    }

    fn new(key: &LocalVaultKey) -> Result<Self> {
        Ok(Self {
            check: key.seal(CHECK, &[])?.as_slice().try_into()?,
            os: None,
            passphrase: None,
        })
    }

    /// Authenticate the v1.0 file (salt || sealed profile) before adopting
    /// its original DB key. Retain the returned ciphertext **without** the
    /// legacy salt. The returned key can immediately unlock the existing DB.
    pub fn migrate_v1<'a>(
        vault: &'a [u8],
        passphrase: &dyn VaultKeyStore,
    ) -> Result<(Self, &'a [u8], LocalVaultKey)> {
        let (salt, profile) = vault.split_at_checked(16).context("truncated v1 vault")?;
        let key = passphrase.unlock(salt.try_into()?)?;
        key.open(V1_PROFILE, profile)?;
        let mut envelope = Self::new(&key)?;
        envelope.add_passphrase(&key, passphrase)?;
        Ok((envelope, profile, key))
    }

    pub fn os_handle(&self) -> Option<&[u8]> {
        self.os.as_deref()
    }

    pub fn has_os(&self) -> bool {
        self.os.is_some()
    }

    pub fn has_passphrase(&self) -> bool {
        self.passphrase.is_some()
    }

    pub fn verify(&self, key: &LocalVaultKey) -> Result<()> {
        key.open(CHECK, &self.check)?;
        Ok(())
    }

    pub fn unlock_os(&self, os: &dyn OsKeystore) -> Result<LocalVaultKey> {
        let key = os.load(self.os.as_deref().context("missing OS slot")?)?;
        self.verify(&key)?;
        Ok(key)
    }

    pub fn add_os(&mut self, key: &LocalVaultKey, os: &dyn OsKeystore) -> Result<()> {
        ensure!(!self.has_os(), "OS slot already present");
        self.verify(key)?;
        let handle = os.store(&key.0)?;
        ensure!(
            (1..=MAX_HANDLE).contains(&handle.len()),
            "invalid OS handle"
        );
        if let Err(err) = os.load(&handle).and_then(|loaded| self.verify(&loaded)) {
            os.delete(&handle)?;
            return Err(err);
        }
        self.os = Some(handle);
        Ok(())
    }

    /// The caller may delete the returned OS handle after durable commit.
    pub fn remove_os(&mut self, passphrase: &dyn VaultKeyStore) -> Result<Vec<u8>> {
        ensure!(self.has_os(), "missing OS slot");
        self.unlock_passphrase(passphrase)?;
        self.os.take().context("missing OS slot")
    }

    fn aad(&self, salt: &[u8; 16]) -> Vec<u8> {
        [WRAP, &self.check, salt].concat()
    }

    pub fn unlock_passphrase(&self, passphrase: &dyn VaultKeyStore) -> Result<LocalVaultKey> {
        let slot = self
            .passphrase
            .as_ref()
            .context("missing passphrase slot")?;
        let kek = passphrase.unlock(&slot.salt)?;
        let raw = kek.open(&self.aad(&slot.salt), &slot.sealed)?;
        let key = LocalVaultKey::from_bytes(Zeroizing::new(raw.as_slice().try_into()?));
        self.verify(&key)?;
        Ok(key)
    }

    fn wrap(&mut self, key: &LocalVaultKey, passphrase: &dyn VaultKeyStore) -> Result<()> {
        let salt = random()?;
        let kek = passphrase.unlock(&salt)?;
        let sealed = kek.seal(&self.aad(&salt), &key.0)?;
        self.passphrase = Some(PassphraseSlot {
            salt,
            sealed: sealed.as_slice().try_into()?,
        });
        Ok(())
    }

    pub fn add_passphrase(
        &mut self,
        key: &LocalVaultKey,
        passphrase: &dyn VaultKeyStore,
    ) -> Result<()> {
        ensure!(!self.has_passphrase(), "passphrase slot already present");
        self.verify(key)?;
        self.wrap(key, passphrase)
    }

    pub fn change_passphrase(
        &mut self,
        old: &dyn VaultKeyStore,
        new: &dyn VaultKeyStore,
    ) -> Result<()> {
        let key = self.unlock_passphrase(old)?;
        self.wrap(&key, new)
    }

    pub fn remove_passphrase(&mut self, os: &dyn OsKeystore) -> Result<()> {
        ensure!(self.has_passphrase(), "missing passphrase slot");
        self.unlock_os(os)?;
        self.passphrase = None;
        Ok(())
    }

    /// SCK1 || flags || check || u16be handle length || handle || [salt || sealed].
    pub fn encode(&self) -> Vec<u8> {
        let handle = self.os.as_deref().unwrap_or_default();
        let mut bytes = MAGIC.to_vec();
        bytes.push(u8::from(self.has_os()) | (u8::from(self.has_passphrase()) << 1));
        bytes.extend(self.check);
        bytes.extend((handle.len() as u16).to_be_bytes());
        bytes.extend(handle);
        if let Some(slot) = &self.passphrase {
            bytes.extend(slot.salt);
            bytes.extend(slot.sealed);
        }
        bytes
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let bytes = bytes.strip_prefix(MAGIC).context("unknown envelope")?;
        let (&flags, bytes) = bytes.split_first().context("missing flags")?;
        ensure!(matches!(flags, 1..=3), "invalid slots");
        let (check, bytes) = bytes.split_at_checked(40).context("missing check")?;
        let (len, bytes) = bytes.split_at_checked(2).context("missing length")?;
        let len = u16::from_be_bytes(len.try_into()?) as usize;
        ensure!((len > 0) == (flags & 1 != 0), "invalid handle length");
        let (handle, bytes) = bytes.split_at_checked(len).context("missing handle")?;
        let passphrase = if flags & 2 != 0 {
            let (salt, sealed) = bytes.split_at_checked(16).context("missing salt")?;
            Some(PassphraseSlot {
                salt: salt.try_into()?,
                sealed: sealed.try_into()?,
            })
        } else {
            ensure!(bytes.is_empty(), "trailing envelope data");
            None
        };
        Ok(Self {
            check: check.try_into()?,
            os: (len > 0).then(|| handle.to_vec()),
            passphrase,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Test doubles exercise slot integrity separately from platform adapters.
    struct Os(LocalVaultKey);
    impl OsKeystore for Os {
        fn store(&self, key: &[u8; 32]) -> Result<Vec<u8>> {
            self.0.seal(b"test OS", key)
        }
        fn load(&self, handle: &[u8]) -> Result<LocalVaultKey> {
            let raw = self.0.open(b"test OS", handle)?;
            Ok(LocalVaultKey(raw.as_slice().try_into()?))
        }
    }
    struct Password(u8);
    impl VaultKeyStore for Password {
        fn unlock(&self, salt: &[u8; 16]) -> Result<LocalVaultKey> {
            ensure!(self.0 != 0, "derivation cancelled");
            let mut key = LocalVaultKey([self.0; 32]);
            key.0[..16].copy_from_slice(salt);
            Ok(key)
        }
    }

    #[test]
    fn os_only_to_dual_to_session_and_back() -> Result<()> {
        let os = Os(LocalVaultKey([7; 32]));
        let pass = Password(1);
        assert!(KeyEnvelope::create(None, None).is_err());
        let (mut e, key) = KeyEnvelope::create(Some(&os), None)?;
        assert_eq!(KeyEnvelope::decode(&e.encode())?.unlock_os(&os)?.0, key.0);
        assert!(e.remove_os(&pass).is_err());
        assert!(e.add_os(&key, &os).is_err());
        assert!(e.add_passphrase(&os.0, &pass).is_err());
        e.add_passphrase(&key, &pass)?;
        assert!(e.add_passphrase(&key, &pass).is_err());
        assert!(e.remove_os(&Password(2)).is_err());
        assert!(e.remove_passphrase(&Os(LocalVaultKey([3; 32]))).is_err());
        assert!(e.has_os() && e.has_passphrase());
        let retired = e.remove_os(&pass)?;
        assert_eq!(os.load(&retired)?.0, key.0);
        assert!(e.unlock_os(&os).is_err());
        assert_eq!(
            e.remove_os(&Password(0))
                .expect_err("already removed")
                .to_string(),
            "missing OS slot"
        );
        assert!(e.remove_passphrase(&os).is_err());
        let mut e = KeyEnvelope::decode(&e.encode())?;
        assert_eq!(e.unlock_passphrase(&pass)?.0, key.0);
        assert!(e.add_os(&os.0, &os).is_err());
        e.add_os(&key, &os)?;
        e.remove_passphrase(&os)?;
        assert!(!e.has_passphrase());
        assert_eq!(
            e.remove_passphrase(&Os(LocalVaultKey([3; 32])))
                .expect_err("already removed")
                .to_string(),
            "missing passphrase slot"
        );
        assert_eq!(e.unlock_os(&os)?.0, key.0);
        Ok(())
    }

    #[test]
    fn rotation_preserves_both_unlock_paths_and_database_key() -> Result<()> {
        let os = Os(LocalVaultKey([7; 32]));
        let (old, new) = (Password(1), Password(2));
        for store in [None, Some(&os as &dyn OsKeystore)] {
            let (mut e, key) = KeyEnvelope::create(store, Some(&old))?;
            let before = e.encode();
            let record = key.seal(b"row", b"existing")?;
            assert!(e.change_passphrase(&new, &old).is_err());
            assert!(e.change_passphrase(&old, &Password(0)).is_err());
            assert_eq!(e.encode(), before);
            let salt = e.passphrase.as_ref().expect("created").salt;
            e.change_passphrase(&old, &new)?;
            assert_ne!(e.passphrase.as_ref().expect("rotated").salt, salt);
            let e = KeyEnvelope::decode(&e.encode())?;
            assert!(e.unlock_passphrase(&old).is_err());
            let unlocked = e.unlock_passphrase(&new)?;
            assert_eq!(unlocked.0, key.0);
            assert_eq!(*unlocked.open(b"row", &record)?, b"existing");
            if store.is_some() {
                assert_eq!(e.unlock_os(&os)?.0, key.0);
            }
        }
        Ok(())
    }

    #[test]
    fn tampering_cannot_retire_the_good_slot() -> Result<()> {
        let os = Os(LocalVaultKey([7; 32]));
        let pass = Password(9);
        let (mut e, key) = KeyEnvelope::create(Some(&os), Some(&pass))?;
        let bytes = e.encode();
        for end in 0..bytes.len() {
            assert!(KeyEnvelope::decode(&bytes[..end]).is_err());
        }
        assert!(KeyEnvelope::decode(&[&bytes[..], &[0]].concat()).is_err());
        let slot = e.passphrase.as_mut().expect("dual");
        slot.sealed[25] ^= 1;
        assert!(e.remove_os(&pass).is_err());
        assert_eq!(e.unlock_os(&os)?.0, key.0);
        // A valid seal under the same KEK in a different domain must fail.
        let slot = e.passphrase.as_mut().expect("dual");
        slot.sealed = pass
            .unlock(&slot.salt)?
            .seal(CHECK, &key.0)?
            .as_slice()
            .try_into()?;
        assert!(e.remove_os(&pass).is_err());
        let (other, _) = KeyEnvelope::create(Some(&os), Some(&pass))?;
        e.passphrase = other.passphrase;
        assert!(e.remove_os(&pass).is_err());
        e.os = other.os;
        assert!(e.remove_passphrase(&os).is_err());
        Ok(())
    }

    #[test]
    fn legacy_salt_is_retired_only_after_authentication() -> Result<()> {
        let pass = Password(1);
        let salt = [5; 16];
        let key = pass.unlock(&salt)?;
        let profile = key.seal(V1_PROFILE, b"device profile")?;
        let mut bytes = [salt.as_slice(), &profile].concat();
        assert!(KeyEnvelope::migrate_v1(&bytes, &Password(2)).is_err());
        let (e, saved, migrated) = KeyEnvelope::migrate_v1(&bytes, &pass)?;
        assert_eq!(saved, profile);
        assert_eq!(migrated.0, key.0);
        assert_eq!(*migrated.open(V1_PROFILE, saved)?, b"device profile");
        assert_ne!(e.passphrase.as_ref().expect("migrated").salt, salt);
        assert_eq!(e.unlock_passphrase(&pass)?.0, key.0);
        bytes[16] ^= 1;
        assert!(KeyEnvelope::migrate_v1(&bytes, &pass).is_err());
        assert!(KeyEnvelope::migrate_v1(&bytes[..15], &pass).is_err());
        Ok(())
    }
}
