//! The persistent profile belongs to sc-client. Only the envelope changes on
//! password/keystore edits. A separate, memory-only wrap lasts for one lease
//! group so that media reads never need a passphrase or a second sync actor.
use super::*;
use sc_client::EncryptedSession;
use sc_core::vault::{
    DeviceKeys, LocalVaultKey, Recovery, VaultKeyStore,
    envelope::{KeyEnvelope, OsKeystore},
};
use sc_model::{DeviceId, SpaceMode, VaultSummary};
use sc_protocol::PairingUri;
use zeroize::Zeroizing;

struct Pass<'a>(&'a [u8]);
impl VaultKeyStore for Pass<'_> {
    fn unlock(&self, salt: &[u8; 16]) -> Result<LocalVaultKey> {
        ensure!(!self.0.is_empty(), "empty passphrase");
        let mut out = Zeroizing::new([0; 32]);
        argon2::Argon2::default()
            .hash_password_into(self.0, salt, out.as_mut())
            .map_err(|_| anyhow::anyhow!("key derivation failed"))?;
        Ok(LocalVaultKey::from_bytes(out))
    }
}

struct Ephemeral(Zeroizing<[u8; 32]>);
impl VaultKeyStore for Ephemeral {
    fn unlock(&self, _: &[u8; 16]) -> Result<LocalVaultKey> {
        Ok(LocalVaultKey::from_bytes(self.0.clone()))
    }
}

pub(super) struct Unlocked {
    memory: KeyEnvelope,
    wrapping: Ephemeral,
    pub admin: bool,
    edits: Mutex<()>,
}
impl VaultKeyStore for Unlocked {
    fn unlock(&self, _: &[u8; 16]) -> Result<LocalVaultKey> {
        self.memory.unlock_passphrase(&self.wrapping)
    }
}

const SLOTS: &str = "key-envelope";

fn envelope(root: &Path) -> Result<KeyEnvelope> {
    KeyEnvelope::decode(&std::fs::read(root.join(SLOTS))?)
}

impl Unlocked {
    fn open(mut memory: KeyEnvelope, pass: &[u8], os: Option<&dyn OsKeystore>) -> Result<Self> {
        let mut wrapping = Ephemeral(Zeroizing::new([0; 32]));
        getrandom::fill(wrapping.0.as_mut())?;
        if pass.is_empty() {
            let os = os.context("locked")?;
            let local = memory.unlock_os(os)?;
            if memory.has_passphrase() {
                memory.remove_passphrase(os)?;
            }
            memory.add_passphrase(&local, &wrapping)?;
        } else {
            memory.change_passphrase(&Pass(pass), &wrapping)?;
        }
        Ok(Self {
            memory,
            wrapping,
            admin: false,
            edits: Mutex::new(()),
        })
    }

    pub fn load(home: &Path, pass: &[u8], os: Option<&dyn OsKeystore>) -> Result<Self> {
        Self::open(envelope(home)?, pass, os)
    }

    pub fn session(&self, root: &Path) -> Result<EncryptedSession> {
        EncryptedSession::unlock(root, self)
    }
}

pub(super) fn pair(
    uri: &str,
    create: bool,
    admin: &str,
    pass: &[u8],
    os: Option<&dyn OsKeystore>,
) -> Result<()> {
    let home = home()?;
    ensure!(
        !home.join("device").try_exists()? && !home.join("vault").try_exists()?,
        "already paired"
    );
    let invite = PairingUri::parse(uri)?;
    ensure!(invite.mode != Some(SpaceMode::Plain), "standard space");
    let keys = if create {
        ensure!(!pass.is_empty(), "administrator must keep a passphrase");
        ensure!(
            invite.admin.is_none() && admin.is_empty(),
            "existing administrator"
        );
        DeviceKeys::owner()?
    } else {
        let signing = if let Some(key) = invite.admin {
            ensure!(
                admin.is_empty() || admin.eq_ignore_ascii_case(&hex::encode(key)),
                "administrator mismatch"
            );
            key
        } else {
            let mut key = [0; 32];
            hex::decode_to_slice(admin, &mut key)?;
            key
        };
        DeviceKeys::new(signing)?
    };
    let password = Pass(pass);
    let slot = (!pass.is_empty()).then_some(&password as &dyn VaultKeyStore);
    // Verify both slots and durably store them *before* consuming the
    // invitation. A failed registration leaves only a replaceable envelope.
    let (slots, _) = KeyEnvelope::create(os, slot)?;
    let unlocked = Unlocked::open(KeyEnvelope::decode(&slots.encode())?, pass, os)?;
    atomic_write(&home, SLOTS, &slots.encode())?;
    let rt = runtime()?;
    let mut session = rt.block_on(EncryptedSession::register(&home, uri, keys, &unlocked))?;
    if create {
        rt.block_on(session.rotate(None))?;
    }
    drop(session);
    launch(Running::open(
        home,
        Some(unlocked),
        rt,
        Startup::Persistent,
    )?)
}

pub(super) fn unlock(pass: &[u8], os: &dyn OsKeystore) -> Result<()> {
    let root = home()?;
    let unlocked = Unlocked::load(&root, pass, Some(os))?;
    let running = Running::open(
        root.clone(),
        Some(unlocked),
        runtime()?,
        Startup::Persistent,
    )?;
    let marker = root.join("locked");
    if marker.try_exists()? {
        std::fs::remove_file(marker)?;
    }
    launch(running)
}

pub(super) fn lock() -> Result<()> {
    let engine = active()?;
    engine.vault()?;
    atomic_write(&engine.home, "locked", b"1")?;
    stop()
}

impl Running {
    pub fn vault(&self) -> Result<&Unlocked> {
        self.unlocked
            .as_deref()
            .context("unlock an encrypted space first")
    }

    fn edit_slots(
        &self,
        edit: impl FnOnce(&mut KeyEnvelope, &LocalVaultKey) -> Result<()>,
    ) -> Result<()> {
        let unlocked = self.vault()?;
        let _guard = unlocked.edits.lock().expect("vault edits");
        let mut slots = envelope(&self.home)?;
        let key = unlocked.unlock(&[0; 16])?;
        edit(&mut slots, &key)?;
        ensure!(
            !unlocked.admin || slots.has_passphrase(),
            "administrator needs a passphrase"
        );
        atomic_write(&self.home, SLOTS, &slots.encode())
    }

    pub fn change_pass(&self, current: &[u8], next: &[u8]) -> Result<()> {
        self.edit_slots(|slots, key| {
            let new = Pass(next);
            if slots.has_passphrase() {
                slots.change_passphrase(&Pass(current), &new)?;
            } else {
                slots.add_passphrase(key, &new)?;
            }
            slots.unlock_passphrase(&new)?;
            Ok(())
        })
    }

    pub fn hardware(&self, enable: bool, pass: &[u8], os: &dyn OsKeystore) -> Result<()> {
        self.edit_slots(|slots, key| {
            if enable {
                if slots.has_passphrase() {
                    slots.unlock_passphrase(&Pass(pass))?;
                }
                slots.add_os(key, os)?;
            } else {
                slots.remove_os(&Pass(pass))?;
            }
            Ok(())
        })
    }

    pub fn recovery_code(&self) -> Result<Zeroizing<String>> {
        self.vault()?
            .session(&self.home)?
            .vault
            .device
            .recovery_code()
    }

    pub fn vault_edit(&self, action: Edit<'_>) -> Result<()> {
        let unlocked = self.vault()?;
        let _guard = unlocked.edits.lock().expect("vault edits");
        ensure!(
            self.client.status.borrow().pending == 0,
            "wait for pending uploads"
        );
        let mut session = unlocked.session(&self.home)?;
        self.runtime.block_on(async {
            match action {
                Edit::Approve(id) => session.admit(device_id(id)?).await?,
                Edit::Rotate(id) => session.rotate(id.map(device_id).transpose()?).await?,
                Edit::Recover(code) => {
                    let recovery = Recovery::parse(std::str::from_utf8(code)?.trim())?;
                    session.sync(Some(&recovery)).await?;
                }
            }
            Ok::<_, anyhow::Error>(())
        })?;
        if self.client.key_epoch() != Some(session.vault.epoch()) {
            if matches!(action, Edit::Recover(_)) {
                self.reload_recovered_vault()?;
            } else {
                self.reconnect()?;
            }
        }
        Ok(())
    }

    pub fn summary(&self) -> Result<VaultSummary> {
        let Some(unlocked) = &self.unlocked else {
            return Ok(VaultSummary::default());
        };
        let slots = envelope(&self.home)?;
        Ok(VaultSummary {
            exists: true,
            unlocked: true,
            admin: unlocked.admin,
            sole_admin: unlocked.admin,
            key_epoch: self.client.key_epoch().unwrap_or_default(),
            has_os_slot: slots.has_os(),
            has_passphrase_slot: slots.has_passphrase(),
            ..Default::default()
        })
    }

    pub fn roster(&self) -> Result<VaultSummary> {
        let mut info = self.summary()?;
        ensure!(info.admin, "administrator required");
        let roster = self.runtime.block_on(self.client.transport.roster())?;
        info.membership_rev = roster.revision;
        info.pending_devices = roster
            .members
            .into_iter()
            .filter(|(_, approved)| !approved)
            .map(|(identity, _)| sc_model::DeviceInfo {
                device_id: hex::encode(identity.device_id().0),
                name: "待审批设备".into(),
                current: false,
                admin: false,
                bridge: false,
                approved: false,
                revoked_at_ms: None,
            })
            .collect();
        Ok(info)
    }
}

fn device_id(id: &str) -> Result<DeviceId> {
    let mut bytes = [0; 16];
    hex::decode_to_slice(id, &mut bytes)?;
    Ok(DeviceId(bytes))
}

pub(super) enum Edit<'a> {
    Approve(&'a str),
    Rotate(Option<&'a str>),
    Recover(&'a [u8]),
}

pub(super) fn locked_slots() -> Result<VaultSummary> {
    let root = home()?;
    if !root.join("vault").try_exists()? {
        return Ok(VaultSummary::default());
    }
    let slots = envelope(&root)?;
    Ok(VaultSummary {
        exists: true,
        has_os_slot: slots.has_os(),
        has_passphrase_slot: slots.has_passphrase(),
        ..Default::default()
    })
}
