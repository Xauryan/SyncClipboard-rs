//! Standalone and supervised servers share this TLS-only listener.
mod bridge;
mod db;
mod download;
mod epochs;
mod http;
mod policy;
mod snapshots;
mod trees;
mod uploads;
mod ws;

use anyhow::{Context, Result};
use axum::{Extension, Router, body::Bytes};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto,
    service::TowerToHyperService,
};
use ring::digest::{SHA256, digest};
use rusqlite::{Connection, TransactionBehavior::Immediate};
use rustls::{ServerConfig, pki_types::PrivatePkcs8KeyDer};
use sc_model::{DeviceId, EventSeq, SpaceId};
use std::{
    fs,
    io::Write,
    net::SocketAddr,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
#[cfg(feature = "test-barriers")]
use tokio::sync::oneshot;
use tokio::{net::TcpListener, sync::broadcast, task::JoinHandle};
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(Clone, Copy)]
struct Device {
    key_epoch: Option<u32>,
    id: DeviceId,
    space: SpaceId,
}

// Integration tests can stop one request at a protocol boundary without
// holding SQLite locks or pausing unrelated control/transfer connections.
#[cfg(feature = "test-barriers")]
#[derive(Default)]
pub struct RequestBarrier(Mutex<Option<oneshot::Sender<oneshot::Sender<()>>>>);

#[cfg(feature = "test-barriers")]
impl RequestBarrier {
    pub fn arm(&self) -> oneshot::Receiver<oneshot::Sender<()>> {
        let (tx, rx) = oneshot::channel();
        *self.0.lock().expect("test barrier") = Some(tx);
        rx
    }

    async fn reached(&self) {
        let ready = self.0.lock().expect("test barrier").take();
        if let Some(ready) = ready {
            let (resume, wait) = oneshot::channel();
            let _ = ready.send(resume);
            let _ = wait.await;
        }
    }
}

struct App {
    #[cfg(feature = "test-barriers")]
    next_page: RequestBarrier,
    #[cfg(feature = "test-barriers")]
    complete_upload: RequestBarrier,
    db: Mutex<Connection>,
    db_path: std::path::PathBuf,
    verifiers: Arc<tokio::sync::Semaphore>,
    cas: sc_storage::Cas,
    peer: Option<sc_storage::Cas>,
    space: SpaceId,
    encrypted: bool,
    attempts: Mutex<http::PairingLimit>,
    changes: broadcast::Sender<(SpaceId, u64, EventSeq, Bytes)>,
    revoked: broadcast::Sender<DeviceId>,
    stop: CancellationToken,
}

impl App {
    async fn maintain(self: &Arc<Self>, now: i64) -> Result<(usize, usize)> {
        let app = self.clone();
        self.query(move |db| policy::maintain(db, &app, now))
            .await?;
        self.collect(now / 1000).await
    }

    async fn collect(&self, now: i64) -> Result<(usize, usize)> {
        // A dedicated connection leaves control requests free during filesystem unlinks.
        let path = self.db_path.clone();
        let cas = self.cas.clone();
        tokio::task::spawn_blocking(move || {
            let mut db = sc_storage::open(path)?;
            let tx = db.transaction_with_behavior(Immediate)?;
            uploads::protect_active(&tx, now)?;
            let marked = sc_storage::mark_in(&tx, now)?;
            tx.commit()?;
            Ok((marked, sc_storage::sweep_limited(&mut db, &cas, 500)?))
        })
        .await?
    }

    async fn query<T: Send + 'static>(
        self: &Arc<Self>,
        f: impl FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let app = self.clone();
        tokio::task::spawn_blocking(move || f(&mut app.db.lock().expect("database lock"))).await?
    }
}

pub struct Server {
    pub address: SocketAddr,
    pub spki_sha256: [u8; 32],
    app: Arc<App>,
    task: JoinHandle<Result<()>>,
}

impl Server {
    #[cfg(feature = "test-barriers")]
    pub fn next_page(&self) -> &RequestBarrier {
        &self.app.next_page
    }

    #[cfg(feature = "test-barriers")]
    pub fn complete_upload(&self) -> &RequestBarrier {
        &self.app.complete_upload
    }

    /// Use a LAN IP or DNS name here if the listener was bound to a wildcard.
    pub async fn pairing_uri(&self, endpoint: &str) -> Result<String> {
        let authority: hyper::http::uri::Authority = endpoint.parse()?;
        anyhow::ensure!(
            authority.port_u16().is_some() && !endpoint.contains('@'),
            "expected host:port"
        );
        let mut code = [0; 32];
        getrandom::fill(&mut code)?;
        let hash = *blake3::hash(&code).as_bytes();
        let sid = self.app.space.0;
        self.app
            .query(move |db| {
                let now = now_ms();
                db.execute("DELETE FROM pairing_codes WHERE expires_at_ms<=?", [now])?;
                db.execute(
                    "INSERT INTO pairing_codes VALUES (?,?,?)",
                    rusqlite::params![hash, sid, now + 300_000],
                )?;
                Ok(())
            })
            .await?;
        Ok(format!(
            "syncclip://pair?v=1&sid={}&pin={}&tok={}&ep={endpoint}",
            hex::encode(sid),
            hex::encode(self.spki_sha256),
            hex::encode(code)
        ))
    }

    pub async fn compact_events(&self, through: EventSeq) -> Result<usize> {
        let space = self.app.space;
        self.app
            .query(move |db| snapshots::compact(db, space, through, now_ms() / 1000))
            .await
    }

    pub async fn collect_garbage(&self) -> Result<(usize, usize)> {
        self.app.collect(now_ms() / 1000).await
    }

    /// Run exactly one maintenance tick with a supplied Unix millisecond clock.
    pub async fn maintain_at(&self, now: i64) -> Result<(usize, usize)> {
        self.app.maintain(now).await
    }

    pub async fn shutdown(mut self) -> Result<()> {
        self.app.stop.cancel();
        (&mut self.task).await?
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.app.stop.cancel();
    }
}

fn tls(root: &Path) -> Result<(TlsAcceptor, [u8; 32])> {
    use rcgen::PublicKeyData;
    let (key_file, cert_file) = (root.join("key.der"), root.join("cert.der"));
    if !key_file.try_exists()? && !cert_file.try_exists()? {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
        let cert = rcgen::CertificateParams::new(vec!["localhost".into()])?.self_signed(&key)?;
        fs::File::create_new(&key_file)?.write_all(&key.serialize_der())?;
        fs::File::create_new(&cert_file)?.write_all(cert.der())?;
    }
    let key = PrivatePkcs8KeyDer::from(fs::read(key_file)?);
    let spki = rcgen::KeyPair::try_from(&key)?.subject_public_key_info();
    let pin = digest(&SHA256, &spki).as_ref().try_into().expect("SHA-256");
    #[expect(
        deprecated,
        reason = "ring keeps the TLS provider shared with rcgen on MinGW"
    )]
    let mut config =
        ServerConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .with_no_client_auth()
            .with_single_cert(vec![fs::read(cert_file)?.into()], key.into())?;
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok((TlsAcceptor::from(Arc::new(config)), pin))
}

pub async fn run_server(root: impl AsRef<Path>, bind: SocketAddr) -> Result<Server> {
    run_with_peer(root, bind, None).await
}

pub async fn run_with_peer(
    root: impl AsRef<Path>,
    bind: SocketAddr,
    peer: Option<&Path>,
) -> Result<Server> {
    start(root, bind, peer, false).await
}

pub async fn run_encrypted(root: impl AsRef<Path>, bind: SocketAddr) -> Result<Server> {
    start(root, bind, None, true).await
}

async fn start(
    root: impl AsRef<Path>,
    bind: SocketAddr,
    peer: Option<&Path>,
    encrypted: bool,
) -> Result<Server> {
    let root = root.as_ref();
    sc_storage::private_dir(root)?;
    let listener = TcpListener::bind(bind).await?;
    let address = listener.local_addr()?;
    let (acceptor, spki_sha256) = tls(root).context("load server identity")?;
    let mut db = sc_storage::open(root.join("server.db"))?;
    db::initialize(&mut db, encrypted)?;
    // Preserve sessions created before upload completion receipts were added.
    if !db.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('uploads') WHERE name='completed')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        db.execute(
            "ALTER TABLE uploads ADD COLUMN completed INTEGER NOT NULL DEFAULT 0
             CHECK(completed IN (0,1))",
            [],
        )?;
    }
    let space = SpaceId(db.query_row("SELECT space_id FROM spaces", [], |r| r.get(0))?);
    let app = Arc::new(App {
        #[cfg(feature = "test-barriers")]
        next_page: RequestBarrier::default(),
        #[cfg(feature = "test-barriers")]
        complete_upload: RequestBarrier::default(),
        db: Mutex::new(db),
        peer: peer.map(|root| sc_storage::Cas::peer(root, sc_protocol::BLOB_LIMIT as u64)),
        db_path: root.join("server.db"),
        verifiers: Arc::new(tokio::sync::Semaphore::new(2)),
        space,
        encrypted,
        cas: sc_storage::Cas::new(if root.join("server-cas").is_dir() {
            root.join("server-cas")
        } else {
            root.join("cas")
        })?,
        attempts: Mutex::default(),
        changes: broadcast::channel(64).0,
        revoked: broadcast::channel(32).0,
        stop: CancellationToken::new(),
    });
    let collector = app.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = collector.stop.cancelled() => return,
                _ = tokio::time::sleep(Duration::from_secs(300)) => {}
            }
            if let Err(e) = collector.maintain(now_ms()).await {
                eprintln!("gc: {e}");
            }
        }
    });
    let routes = http::routes(app.clone());
    let stop = app.stop.clone();
    let task = tokio::spawn(async move {
        loop {
            let (stream, peer) = tokio::select! {
                _ = stop.cancelled() => return Ok(()),
                accepted = listener.accept() => match accepted {
                    Ok(peer) => peer,
                    Err(error) => {
                        eprintln!("accept: {error}");
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                },
            };
            let _ = stream.set_nodelay(true);
            #[cfg(target_os = "linux")]
            let _ =
                socket2::SockRef::from(&stream).set_tcp_user_timeout(Some(Duration::from_secs(8)));
            let routes: Router = routes.clone().layer(Extension(peer.ip()));
            let acceptor = acceptor.clone();
            let stop = stop.clone();
            tokio::spawn(async move {
                let Ok(Ok(tls)) =
                    tokio::time::timeout(Duration::from_secs(8), acceptor.accept(stream)).await
                else {
                    return;
                };
                let service = TowerToHyperService::new(routes);
                let mut http = auto::Builder::new(TokioExecutor::new());
                http.http1()
                    .timer(TokioTimer::new())
                    .header_read_timeout(Duration::from_secs(8));
                tokio::select! {
                    _ = stop.cancelled() => {},
                    _ = http.serve_connection_with_upgrades(TokioIo::new(tls), service) => {},
                }
            });
        }
    });
    Ok(Server {
        address,
        spki_sha256,
        app,
        task,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_persistent_p256() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("server");
        sc_storage::private_dir(&dir)?;
        let (_, pin) = tls(&dir)?;
        let key = rcgen::KeyPair::try_from(fs::read(dir.join("key.der"))?)?;
        assert_eq!(key.algorithm(), &rcgen::PKCS_ECDSA_P256_SHA256);
        assert_eq!(tls(&dir)?.1, pin);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(dir.metadata()?.permissions().mode() & 0o777, 0o700);
        }
        Ok(())
    }
}
