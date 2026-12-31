use super::*;
use std::{collections::HashMap, time::Duration};
use zbus::{
    Connection, Proxy,
    zvariant::{OwnedObjectPath, OwnedValue, Value},
};

const SERVICE: &str = "org.freedesktop.secrets";
const BASE: &str = "/org/freedesktop/secrets";
const COLLECTION: &str = "org.freedesktop.Secret.Collection";
const ITEM: &str = "org.freedesktop.Secret.Item";
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

fn wait<T>(op: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::runtime::Handle::current()
        .block_on(async { tokio::time::timeout(Duration::from_secs(3), op).await? })
}

// The private bus connection owns this short-lived Secret Service session.
// Never prompt to unlock a collection inside the daemon.
async fn open() -> Result<(Proxy<'static>, OwnedObjectPath)> {
    let bus = Connection::session().await?;
    let api =
        Proxy::new_owned(bus.clone(), SERVICE, BASE, "org.freedesktop.Secret.Service").await?;
    let (_, path): (OwnedValue, OwnedObjectPath) =
        api.call("OpenSession", &("plain", Value::from(""))).await?;
    ensure!(path.as_str() != "/", "no Secret Service session");
    let default: OwnedObjectPath = api.call("ReadAlias", &("default",)).await?;
    ensure!(default.as_str() != "/", "no default keyring");
    let collection = Proxy::new_owned(bus, SERVICE, default, COLLECTION).await?;
    ensure!(
        !collection.get_property::<bool>("Locked").await?,
        "keyring locked"
    );
    Ok((collection, path))
}

async fn find(collection: &Proxy<'_>, handle: &[u8]) -> Result<Proxy<'static>> {
    let attrs = HashMap::from([("application", name(handle)?)]);
    let mut paths: Vec<OwnedObjectPath> = collection.call("SearchItems", &(attrs,)).await?;
    ensure!(paths.len() == 1, "missing or ambiguous keyring item");
    Ok(Proxy::new_owned(
        collection.connection().clone(),
        SERVICE,
        paths.remove(0),
        ITEM,
    )
    .await?)
}

impl Desktop {
    pub fn available() -> bool {
        wait(open()).is_ok()
    }
}

impl OsKeystore for Desktop {
    fn store(&self, key: &[u8; 32]) -> Result<Vec<u8>> {
        wait(async {
            let id = random::<16>()?;
            let (collection, path) = open().await?;
            let attrs = HashMap::from([("application", name(&id)?)]);
            let props = HashMap::from([
                (
                    "org.freedesktop.Secret.Item.Label",
                    Value::from("SyncClipboard"),
                ),
                ("org.freedesktop.Secret.Item.Attributes", Value::from(attrs)),
            ]);
            let secret = (
                path,
                Vec::<u8>::new(),
                key.as_slice(),
                "application/octet-stream",
            );
            let (item, prompt): (OwnedObjectPath, OwnedObjectPath) = collection
                .call("CreateItem", &(props, secret, false))
                .await?;
            ensure!(
                item.as_str() != "/" && prompt.as_str() == "/",
                "keyring requires interaction"
            );
            Ok(id.to_vec())
        })
    }

    fn load(&self, handle: &[u8]) -> Result<LocalVaultKey> {
        wait(async {
            let (collection, path) = open().await?;
            let item = find(&collection, handle).await?;
            let (session, params, bytes, _): Secret = item.call("GetSecret", &(&path,)).await?;
            let bytes = Zeroizing::new(bytes);
            ensure!(
                session == path && params.is_empty(),
                "unexpected secret session"
            );
            Ok(LocalVaultKey::from_bytes(Zeroizing::new(
                bytes.as_slice().try_into()?,
            )))
        })
    }

    fn delete(&self, handle: &[u8]) -> Result<()> {
        wait(async {
            let (collection, _) = open().await?;
            let item = find(&collection, handle).await?;
            let prompt: OwnedObjectPath = item.call("Delete", &()).await?;
            ensure!(prompt.as_str() == "/", "keyring requires interaction");
            Ok(())
        })
    }
}
