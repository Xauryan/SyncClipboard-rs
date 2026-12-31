use anyhow::{Context, Result, ensure};
use sc_client::EncryptedSession;
use sc_core::vault::{DeviceKeys, LocalVaultKey, Recovery, VaultKeyStore};
use sc_model::DeviceId;
use std::{io::IsTerminal, path::PathBuf};
use zeroize::Zeroizing;

pub(crate) struct Passphrase(pub(crate) Zeroizing<String>);
impl VaultKeyStore for Passphrase {
    fn unlock(&self, salt: &[u8; 16]) -> Result<LocalVaultKey> {
        let mut bytes = Zeroizing::new([0; 32]);
        argon2::Argon2::default()
            .hash_password_into(self.0.as_bytes(), salt, bytes.as_mut())
            .map_err(|_| anyhow::anyhow!("vault key derivation failed"))?;
        Ok(LocalVaultKey::from_bytes(bytes))
    }
}

fn secret() -> Result<Zeroizing<String>> {
    ensure!(
        !std::io::stdin().is_terminal(),
        "pipe the secret from a password manager on stdin"
    );
    let mut line = Zeroizing::new(String::new());
    std::io::stdin().read_line(&mut line)?;
    while line.ends_with(['\r', '\n']) {
        line.pop();
    }
    ensure!(!line.is_empty(), "expected a secret on stdin");
    Ok(line)
}
pub(crate) fn parse<const N: usize>(s: &str) -> Result<[u8; N]> {
    let mut bytes = [0; N];
    hex::decode_to_slice(s, &mut bytes)?;
    Ok(bytes)
}

pub async fn run(root: PathBuf, args: Vec<String>) -> Result<()> {
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let store = Passphrase(secret()?);
    let mut session = match args.as_slice() {
        ["create", uri] => {
            let mut session =
                EncryptedSession::register(&root, uri, DeviceKeys::owner()?, &store).await?;
            session.rotate(None).await?;
            session
        }
        ["join", uri, admin] => {
            EncryptedSession::register(&root, uri, DeviceKeys::new(parse(admin)?)?, &store).await?
        }
        _ => EncryptedSession::unlock(&crate::session::vault_home(&root), &store)?,
    };
    drop(store);
    if let Ok(ep) = std::env::var("SC_ENDPOINT") {
        session.transport.credentials.set_endpoint(&ep)?;
    }
    match args.as_slice() {
        ["unlock"] | ["unlock", "--mock"] => {
            return super::daemon(root, args.len() == 2, false, Some(session)).await;
        }
        ["admit", id] => session.admit(DeviceId(parse(id)?)).await?,
        ["rotate"] => session.rotate(None).await?,
        ["revoke", id] => session.rotate(Some(DeviceId(parse(id)?))).await?,
        ["recover"] => {
            let recovery = Recovery::parse(&secret()?)?;
            session.sync(Some(&recovery)).await?;
        }
        ["recovery"] => {
            let code = session
                .vault
                .device
                .recovery_code()
                .context("only the owner can export the recovery code")?;
            println!("{}", code.as_str());
            return Ok(());
        }
        ["create", _] | ["join", _, _] | ["info"] => {}
        _ => anyhow::bail!(
            "vault create URI | join URI ADMIN_KEY | admit DEVICE | unlock [--mock] | rotate | revoke DEVICE | recovery | recover | info"
        ),
    }
    let identity = session.vault.device.public();
    println!(
        "space={} device={} signing={} epoch={}",
        hex::encode(session.vault.space.0),
        hex::encode(identity.device_id().0),
        hex::encode(identity.signing),
        session.vault.epoch()
    );
    Ok(())
}
