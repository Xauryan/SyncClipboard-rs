use super::*;
use crate::{
    keystore::Desktop,
    vault::{Passphrase, parse},
};
use sc_client::VaultFile;
use sc_core::vault::{
    DeviceKeys, LocalVaultKey, Recovery, VaultKeyStore,
    envelope::{KeyEnvelope, OsKeystore},
};
use sc_ipc::{IpcRequest as Request, IpcResponse as Response, SecretText, VaultSummary};
use sc_model::DeviceId;
use std::path::PathBuf;
use tokio::task::spawn_blocking;
use zeroize::Zeroizing;

// A plain installation may host a new, physically independent encrypted
// space. Its existing DB, device credentials and server directory stay intact.
pub(crate) fn home(root: &Path) -> PathBuf {
    if root.join("device").exists() {
        root.join("encrypted")
    } else {
        root.to_owned()
    }
}

fn password(value: Option<SecretText>) -> Option<Passphrase> {
    value
        .filter(|v| !v.0.is_empty())
        .map(|s| Passphrase(Zeroizing::new(s.0)))
}

pub(super) async fn unlock(
    root: &Path,
    pass: Option<SecretText>,
    remember: bool,
) -> Result<EncryptedSession> {
    let root = home(root);
    let pass = password(pass);
    spawn_blocking(move || {
        EncryptedSession::unlock_slots(
            &root,
            Some(&Desktop),
            pass.as_ref().map(|p| p as &dyn VaultKeyStore),
            remember,
        )
    })
    .await?
}

fn slots(
    admin: bool,
    pass: Option<Passphrase>,
    remember: bool,
    os: &dyn OsKeystore,
) -> Result<(KeyEnvelope, LocalVaultKey)> {
    ensure!(
        !admin || pass.is_some(),
        "sole administrator requires a fallback passphrase"
    );
    if let Some(pass) = pass {
        let (mut envelope, key) = KeyEnvelope::create(None, Some(&pass))?;
        if remember && let Err(e) = envelope.add_os(&key, os) {
            eprintln!("OS keystore unavailable: {e}");
        }
        Ok((envelope, key))
    } else {
        ensure!(remember, "provide a passphrase or enable OS keystore");
        KeyEnvelope::create(Some(os), None).context("OS keystore unavailable, provide a passphrase")
    }
}

fn change_password(
    env: &mut KeyEnvelope,
    admin: bool,
    current: Option<Passphrase>,
    next: Option<Passphrase>,
    os: &dyn OsKeystore,
) -> Result<()> {
    if let Some(next) = next {
        if env.has_passphrase() {
            env.change_passphrase(&current.context("provide current passphrase")?, &next)
        } else {
            env.add_passphrase(&env.unlock_os(os)?, &next)
        }
    } else {
        ensure!(
            !admin,
            "sole administrator must retain a fallback passphrase"
        );
        env.unlock_passphrase(&current.context("provide current passphrase")?)?;
        env.remove_passphrase(os)
    }
}

fn set_keystore(
    root: &Path,
    enabled: bool,
    pass: Option<Passphrase>,
    os: &dyn OsKeystore,
) -> Result<Option<Vec<u8>>> {
    let mut file = VaultFile::read(root)?.context("unlock the legacy vault first")?;
    let env = &mut file.envelope;
    if enabled == env.has_os() {
        return Ok(None);
    }
    let pass = pass.context("provide a fallback passphrase")?;
    if enabled {
        let key = env.unlock_passphrase(&pass)?;
        env.add_os(&key, os)?;
        file.replace(root).inspect_err(|_| {
            if let Some(id) = file.envelope.os_handle()
                && let Err(e) = os.delete(id)
            {
                eprintln!("retire unused OS slot: {e}");
            }
        })?;
        Ok(None)
    } else {
        if !env.has_passphrase() {
            env.add_passphrase(&env.unlock_os(os)?, &pass)?;
        }
        let old = env.remove_os(&pass)?;
        file.replace(root)?;
        Ok(Some(old))
    }
}

impl Session {
    pub(super) fn install(&mut self, root: &Path, mut vault: EncryptedSession) -> Result<()> {
        if let Some(server) = &self.server {
            let creds = &mut vault.transport.credentials;
            ensure!(
                server.space == creds.space && server.pin == creds.pin,
                "built-in service identity mismatch"
            );
            creds.set_endpoint(&server.local_endpoint())?;
        } else if let Some(ep) = &self.config.endpoint {
            vault.transport.credentials.set_endpoint(ep)?;
        }
        let client =
            Client::start_vault(&home(root), vault, ContentPolicy::default(), !self.paused())?;
        self.profile = Profile::Vault(client);
        self.attach();
        Ok(())
    }

    async fn info(&self, root: &Path) -> Result<VaultSummary> {
        let dir = home(root);
        let mut info = spawn_blocking(move || {
            let mut info = VaultSummary {
                exists: dir.join("vault").try_exists()?,
                keystore_available: Desktop::available(),
                ..Default::default()
            };
            if info.exists {
                if let Some(file) = VaultFile::read(&dir)? {
                    info.has_os_slot = file.envelope.has_os();
                    info.has_passphrase_slot = file.envelope.has_passphrase();
                } else {
                    info.has_passphrase_slot = true;
                }
            }
            Ok::<_, anyhow::Error>(info)
        })
        .await??;
        if let Profile::Vault(client) = &self.profile {
            let s = client.status.borrow();
            info.unlocked = true;
            info.admin = s.vault_admin;
            info.sole_admin = s.vault_admin;
            info.key_epoch = client.key_epoch().unwrap_or_default();
            info.membership_rev = s.membership_rev;
            info.pending_devices.clone_from(&s.pending_devices);
        }
        Ok(info)
    }

    async fn register_vault(
        &mut self,
        root: &Path,
        uri: Option<SecretText>,
        keys: DeviceKeys,
        pass: Option<SecretText>,
        mut config: Config,
    ) -> Result<()> {
        let dir = home(root);
        ensure!(
            !dir.join("vault").try_exists()?
                && !matches!(self.profile, Profile::Vault(_) | Profile::VaultLocked),
            "vault already exists"
        );
        let admin = keys.recovery_public().is_some();
        let remember = config.e2ee_remember_keystore;
        let remote = uri.map(|v| Zeroizing::new(v.0));
        config.builtin_server = remote.is_none();
        if let Some(uri) = &remote {
            config.endpoint = Some(sc_protocol::PairingUri::parse(uri)?.endpoint);
        }
        validate(&config)?;
        let mut tmp = stage(root, &config)?;
        let (env, key) =
            spawn_blocking(move || slots(admin, password(pass), remember, &Desktop)).await??;
        let handle = env.os_handle().map(<[u8]>::to_vec);
        let previous = self.server.is_some();
        if config.builtin_server {
            self.shutdown().await;
        }
        let mut server = None;
        let result = async {
            let uri = if let Some(uri) = remote {
                uri
            } else {
                let local =
                    Supervisor::launch(root, config.listen_mode, self.bind, SpaceMode::Encrypted)
                        .await?;
                let invite = local.invite(local.local_endpoint(), 60, true).await?;
                server = Some(local);
                Zeroizing::new(invite.uri)
            };
            EncryptedSession::register_wrapped(&dir, &uri, keys, env, key).await
        }
        .await;
        let mut vault = match result {
            Ok(v) => v,
            Err(e) => {
                if let Some(server) = server {
                    server.shutdown().await;
                }
                if let Some(id) = handle
                    && !dir.join("vault").try_exists()?
                    && let Err(err) = spawn_blocking(move || Desktop.delete(&id)).await?
                {
                    eprintln!("retire unused OS slot: {err}");
                }
                if previous && self.server.is_none() {
                    self.start_server(root, self.config.listen_mode).await?;
                    self.advertise();
                }
                return Err(e);
            }
        };
        if !config.builtin_server {
            // Keep the reachable, pinned fallback endpoint chosen during pairing.
            let endpoint = vault.transport.credentials.endpoint();
            if config.endpoint.as_deref() != Some(endpoint) {
                config.endpoint = Some(endpoint.to_owned());
                tmp = stage(root, &config)?;
            }
            self.shutdown().await;
        }
        if let Some(host) = &server {
            self.bind.set_port(host.address.port());
        }
        self.server = server;
        self.capture.send_replace(None);
        if let Profile::Plain(client) = std::mem::replace(&mut self.profile, Profile::VaultLocked) {
            client.stop().await;
        }
        self.config = config;
        self.advertise();
        tmp.persist(root.join("config.json"))?;
        // The authenticated profile is already durable if initialization is interrupted.
        let rotate = if admin {
            vault.rotate(None).await
        } else {
            Ok(())
        };
        self.install(root, vault)?;
        rotate
    }

    async fn unlock_vault(
        &mut self,
        root: &Path,
        pass: Option<SecretText>,
        remember: bool,
    ) -> Result<()> {
        ensure!(
            matches!(self.profile, Profile::VaultLocked),
            "vault is not locked"
        );
        let mut vault = unlock(root, pass, remember).await?;
        if let Some(server) = &self.server {
            vault
                .transport
                .credentials
                .set_endpoint(&server.local_endpoint())?;
        }
        if vault.vault.epoch() == 0 && vault.vault.device.recovery_public().is_some() {
            vault.rotate(None).await?;
        }
        self.install(root, vault)?;
        self.remember(root, remember)
    }

    fn remember(&mut self, root: &Path, remember: bool) -> Result<()> {
        let mut config = self.config.clone();
        config.e2ee_remember_keystore = remember;
        if self.config != config {
            stage(root, &config)?.persist(root.join("config.json"))?;
            self.config = config;
        }
        Ok(())
    }

    pub async fn vault(&mut self, root: &Path, req: Request) -> Result<Response> {
        match req {
            Request::VaultInfo => return Ok(Response::Vault(self.info(root).await?)),
            Request::VaultCreate {
                uri,
                listen_mode,
                endpoint,
                passphrase,
                remember_keystore,
            } => {
                let config = Config {
                    listen_mode,
                    endpoint,
                    e2ee_remember_keystore: remember_keystore,
                    ..self.config.clone()
                };
                self.register_vault(root, uri, DeviceKeys::owner()?, passphrase, config)
                    .await?;
            }
            Request::VaultJoin {
                uri,
                admin_signing_hex,
                passphrase,
                remember_keystore,
            } => {
                let invitation = sc_protocol::PairingUri::parse(&uri.0)?;
                let key = admin_signing_hex
                    .as_deref()
                    .map(parse)
                    .transpose()?
                    .or(invitation.admin)
                    .context("missing administrator public key")?;
                ensure!(
                    invitation.admin.is_none_or(|pk| pk == key),
                    "administrator key mismatch"
                );
                let config = Config {
                    e2ee_remember_keystore: remember_keystore,
                    ..self.config.clone()
                };
                self.register_vault(root, Some(uri), DeviceKeys::new(key)?, passphrase, config)
                    .await?;
            }
            Request::VaultUnlock {
                passphrase,
                remember_keystore,
            } => {
                self.unlock_vault(root, passphrase, remember_keystore)
                    .await?
            }
            Request::VaultRecover {
                code,
                passphrase,
                remember_keystore,
            } => {
                let recovery = Recovery::parse(&Zeroizing::new(code.0))?;
                if matches!(self.profile, Profile::VaultLocked) {
                    self.unlock_vault(root, passphrase, remember_keystore)
                        .await?;
                }
                let Profile::Vault(client) = &self.profile else {
                    anyhow::bail!("join a vault first")
                };
                client.request(Command::Recover(recovery)).await?;
            }
            Request::LockVault => {
                ensure!(
                    matches!(self.profile, Profile::Vault(_)),
                    "no unlocked vault"
                );
                self.capture.send_replace(None);
                if let Profile::Vault(client) =
                    std::mem::replace(&mut self.profile, Profile::VaultLocked)
                {
                    client.stop().await;
                }
            }
            req => {
                let Profile::Vault(client) = &self.profile else {
                    anyhow::bail!("unlock the vault first")
                };
                let admin = client.status.borrow().vault_admin;
                let dir = home(root);
                match req {
                    Request::VaultChangePassphrase { current, next } => {
                        spawn_blocking(move || {
                            let mut file = VaultFile::read(&dir)?.context("legacy vault")?;
                            change_password(
                                &mut file.envelope,
                                admin,
                                password(current),
                                password(Some(next)),
                                &Desktop,
                            )?;
                            file.replace(&dir)
                        })
                        .await??;
                    }
                    Request::VaultSetKeystore {
                        enabled,
                        passphrase,
                    } => {
                        let retired = spawn_blocking(move || {
                            set_keystore(&dir, enabled, password(passphrase), &Desktop)
                        })
                        .await??;
                        self.remember(root, enabled)?;
                        if let Some(id) = retired {
                            spawn_blocking(move || Desktop.delete(&id))
                                .await?
                                .context("OS slot disabled, could not retire old credential")?;
                        }
                    }
                    Request::VaultRecoveryCode => {
                        return Ok(Response::RecoveryCode(SecretText(
                            client.request(Command::RecoveryCode).await?,
                        )));
                    }
                    Request::VaultApprove(id) => {
                        client
                            .request(Command::Approve(DeviceId(parse(&id)?)))
                            .await?;
                    }
                    Request::VaultRotate => {
                        client.request(Command::Rotate).await?;
                    }
                    _ => anyhow::bail!("unsupported vault command"),
                }
            }
        }
        Ok(Response::Ok)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Keyring {
        key: LocalVaultKey,
        block_replace: Option<PathBuf>,
        deleted: std::cell::Cell<usize>,
    }
    impl Keyring {
        fn new() -> Self {
            Self {
                key: LocalVaultKey::from_bytes(Zeroizing::new([7; 32])),
                block_replace: None,
                deleted: std::cell::Cell::new(0),
            }
        }
    }
    impl OsKeystore for Keyring {
        fn store(&self, key: &[u8; 32]) -> Result<Vec<u8>> {
            // Make replacement fail after the original file has been read.
            if let Some(path) = &self.block_replace {
                fs::rename(path, path.with_extension("backup"))?;
                fs::create_dir(path)?;
            }
            self.key.seal(b"mock keychain", key)
        }
        fn load(&self, handle: &[u8]) -> Result<LocalVaultKey> {
            let value = self.key.open(b"mock keychain", handle)?;
            Ok(LocalVaultKey::from_bytes(Zeroizing::new(
                value.as_slice().try_into()?,
            )))
        }
        fn delete(&self, handle: &[u8]) -> Result<()> {
            self.load(handle)?;
            self.deleted.set(self.deleted.get() + 1);
            Ok(())
        }
    }

    #[test]
    fn sole_admin_keeps_fallback_even_with_verified_os_slot() -> Result<()> {
        let os = Keyring::new();
        let pass = || password(Some(SecretText("fallback".into())));
        assert!(slots(true, None, true, &os).is_err());
        let (mut env, _) = slots(true, pass(), true, &os)?;
        let bytes = env.encode();
        assert!(change_password(&mut env, true, pass(), None, &os).is_err());
        assert_eq!(env.encode(), bytes);
        assert!(env.has_os() && env.has_passphrase());
        let (mut member, key) = slots(false, None, true, &os)?;
        let stored = key.seal(b"row", b"persisted")?;
        change_password(&mut member, false, None, pass(), &os)?;
        change_password(&mut member, false, pass(), None, &os)?;
        assert!(member.has_os() && !member.has_passphrase());
        assert_eq!(*member.unlock_os(&os)?.open(b"row", &stored)?, b"persisted");
        Ok(())
    }

    #[tokio::test]
    async fn rollback_only_new_credentials_when_unlock_or_replacement_fails() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("owner");
        let server =
            sc_server::run_encrypted(tmp.path().join("server"), "127.0.0.1:0".parse()?).await?;
        let uri = server.pairing_uri(&server.address.to_string()).await?;
        let pass = || Passphrase(Zeroizing::new("fallback".into()));
        let session =
            EncryptedSession::register(&root, &uri, DeviceKeys::owner()?, &pass()).await?;
        let db = session.vault.path().to_owned();
        drop(session);
        let path = root.join("vault");
        let original = fs::read(&path)?;
        let mut os = Keyring::new();
        os.block_replace = Some(path.clone());
        for count in 1..=2 {
            if count == 1 {
                assert!(set_keystore(&root, true, Some(pass()), &os).is_err());
            } else {
                assert!(
                    EncryptedSession::unlock_slots(&root, Some(&os), Some(&pass()), true).is_err()
                );
            }
            assert_eq!(os.deleted.get(), count);
            fs::remove_dir(&path)?;
            fs::rename(path.with_extension("backup"), &path)?;
            assert_eq!(fs::read(&path)?, original);
        }
        os.block_replace = None;
        fs::rename(&db, db.with_extension("backup"))?;
        fs::create_dir(&db)?;
        assert!(EncryptedSession::unlock_slots(&root, Some(&os), Some(&pass()), true).is_err());
        assert_eq!(os.deleted.get(), 3);
        assert_eq!(fs::read(&path)?, original);
        set_keystore(&root, true, Some(pass()), &os)?;
        assert!(EncryptedSession::unlock_slots(&root, Some(&os), None, true).is_err());
        assert_eq!(
            os.deleted.get(),
            3,
            "existing OS slot must survive a database error"
        );
        fs::remove_dir(&db)?;
        fs::rename(db.with_extension("backup"), &db)?;
        EncryptedSession::unlock_slots(&root, Some(&os), None, true)?;
        Ok(())
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires an isolated Secret Service with an unlocked default keyring"]
    async fn externally_retired_key_cannot_leave_remember_enabled() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("owner");
        sc_storage::private_dir(&root)?;
        let server =
            sc_server::run_encrypted(tmp.path().join("server"), "127.0.0.1:0".parse()?).await?;
        let (tx, _active) = watch::channel(None);
        let mut session = Session::open(&root, false, None, tx).await?;
        let pass = || Some(SecretText("local fallback".into()));
        session
            .vault(
                &root,
                Request::VaultCreate {
                    uri: Some(SecretText(
                        server.pairing_uri(&server.address.to_string()).await?,
                    )),
                    listen_mode: ListenMode::Loopback,
                    endpoint: None,
                    passphrase: pass(),
                    remember_keystore: true,
                },
            )
            .await?;
        let file = VaultFile::read(&root)?.context("vault")?;
        let handle = file.envelope.os_handle().context("OS slot")?.to_vec();
        spawn_blocking(move || Desktop.delete(&handle)).await??;
        let err = session
            .vault(
                &root,
                Request::VaultSetKeystore {
                    enabled: false,
                    passphrase: pass(),
                },
            )
            .await
            .expect_err("already removed");
        assert!(err.to_string().contains("OS slot disabled"));
        assert!(!session.config.e2ee_remember_keystore);
        let config: Config = serde_json::from_slice(&fs::read(root.join("config.json"))?)?;
        assert!(!config.e2ee_remember_keystore);
        let file = VaultFile::read(&root)?.context("vault")?;
        assert!(!file.envelope.has_os() && file.envelope.has_passphrase());
        Ok(())
    }
}
