mod vault;
use crate::tls;
use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use futures_util::TryStreamExt;
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::UnsyncBoxBody};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Frame, Incoming},
    header,
    http::uri::Authority,
};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::{TokioExecutor, TokioTimer},
};
use rustls::pki_types::ServerName;
use sc_model::{BlobId, DeviceId, ObjectVisibility, SpaceId};
use sc_protocol::{CHANGES_LIMIT, PAIR_LIMIT, PairRequest, PairResponse, STREAM_BUFFER};
use sc_storage::Cas;
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpStream, sync::watch, time::timeout};
use tokio_rustls::{TlsConnector, client::TlsStream};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{client::IntoClientRequest, protocol::WebSocketConfig},
};
use tokio_util::io::ReaderStream;
pub use vault::EncryptedSession;
use zeroize::Zeroize;

pub type Socket = WebSocketStream<TlsStream<TcpStream>>;
type Body = UnsyncBoxBody<Bytes, io::Error>;
type Pool = Client<HttpsConnector<HttpConnector>, Body>;

fn pool(pin: [u8; 32]) -> Result<Pool> {
    let https = HttpsConnectorBuilder::new()
        .with_tls_config(tls::config(pin)?)
        .https_only()
        .enable_http1()
        .enable_http2()
        .build();
    Ok(Client::builder(TokioExecutor::new())
        .pool_timer(TokioTimer::new())
        .pool_idle_timeout(Duration::from_secs(30))
        .pool_max_idle_per_host(2)
        .build(https))
}

fn body(bytes: Vec<u8>) -> Body {
    Full::new(Bytes::from(bytes))
        .map_err(|never| match never {})
        .boxed_unsync()
}

fn authority(ep: &str) -> Result<Authority> {
    let ep: Authority = ep.parse()?;
    ensure!(
        ep.port_u16().is_some() && !ep.host().is_empty() && !ep.as_str().contains('@'),
        "expected host:port"
    );
    Ok(ep)
}

fn parse<const N: usize>(hex: &str) -> Result<[u8; N]> {
    let mut data = [0; N];
    hex::decode_to_slice(hex, &mut data)?;
    Ok(data)
}

/// Durable pairing, without the one-time invitation. Neither tokens nor URIs are Debug.
#[derive(Clone)]
pub struct Credentials {
    pub space: SpaceId,
    pub device: DeviceId,
    pub pin: [u8; 32],
    endpoint: Authority,
    token: [u8; 32],
    pub(crate) encrypted: bool,
}
impl Drop for Credentials {
    fn drop(&mut self) {
        self.token.zeroize();
    }
}
impl zeroize::ZeroizeOnDrop for Credentials {}

impl Credentials {
    pub fn set_endpoint(&mut self, ep: &str) -> Result<()> {
        self.endpoint = authority(ep)?;
        Ok(())
    }

    pub fn save(&self, root: &Path) -> Result<()> {
        use std::io::Write;
        ensure!(!self.encrypted, "use the sealed device profile");
        sc_storage::private_dir(root)?;
        let mut file = fs::File::create_new(root.join("device"))?;
        writeln!(
            file,
            "{} {} {} {} {}",
            self.endpoint,
            hex::encode(self.space.0),
            hex::encode(self.device.0),
            hex::encode(self.pin),
            hex::encode(self.token)
        )?;
        file.sync_all()?;
        Ok(())
    }

    pub fn load(root: &Path) -> Result<Self> {
        sc_storage::private_dir(root)?;
        let data = fs::read_to_string(root.join("device"))?;
        let parts: Vec<_> = data.split_whitespace().collect();
        let [ep, sid, device, pin, token] = &parts[..] else {
            anyhow::bail!("invalid device file")
        };
        Ok(Self {
            endpoint: authority(ep)?,
            space: SpaceId(parse(sid)?),
            device: DeviceId(parse(device)?),
            pin: parse(pin)?,
            token: parse(token)?,
            encrypted: false,
        })
    }
}

pub async fn pair(uri: &str, name: &str) -> Result<Credentials> {
    register(uri, name, None, None).await
}
async fn register(
    uri: &str,
    name: &str,
    identity: Option<sc_protocol::encrypted::Identity>,
    recovery: Option<[u8; 32]>,
) -> Result<Credentials> {
    let mut fields = BTreeMap::new();
    for field in uri
        .strip_prefix("syncclip://pair?")
        .context("invalid invitation")?
        .split('&')
    {
        let (key, value) = field.split_once('=').context("invalid field")?;
        ensure!(fields.insert(key, value).is_none(), "duplicate field");
    }
    let field = |k| fields.get(k).copied().context("incomplete invitation");
    ensure!(field("v")? == "1", "unsupported version");
    let endpoint = authority(field("ep")?)?;
    let pin = parse(field("pin")?)?;
    let space = SpaceId(parse(field("sid")?)?);
    let request = PairRequest {
        space_id: space,
        code: parse(field("tok")?)?,
        name: name.to_owned(),
        identity,
        recovery,
    };
    let req = Request::post(format!("https://{endpoint}/v1/devices/pair"))
        .header(header::CONTENT_TYPE, "application/cbor")
        .body(body(request.encode()?))?;
    let reply = timeout(Duration::from_secs(8), async {
        let res = pool(pin)?.request(req).await?;
        ensure!(
            res.status() == StatusCode::OK,
            "pair: HTTP {}",
            res.status()
        );
        let data = Limited::new(res.into_body(), PAIR_LIMIT)
            .collect()
            .await
            .map_err(io::Error::other)?
            .to_bytes();
        Ok::<_, anyhow::Error>(PairResponse::decode(&data)?)
    })
    .await??;
    Ok(Credentials {
        space,
        device: reply.device_id,
        pin,
        endpoint,
        token: reply.token,
        encrypted: identity.is_some(),
    })
}

// The final path includes both CAS root and content ID. Independent transports
// can share a store, including across reconnects. Only the spawned owner holds
// the sender, so even an aborted runtime cannot leave waiters hanging.
type Download = watch::Receiver<Option<Result<u64, Arc<anyhow::Error>>>>;
static DOWNLOADS: Mutex<BTreeMap<PathBuf, Download>> = Mutex::new(BTreeMap::new());

struct Flight(PathBuf);

impl Drop for Flight {
    fn drop(&mut self) {
        DOWNLOADS.lock().expect("downloads").remove(&self.0);
    }
}

/// The HTTPS pool never carries a control socket, even for the same authority.
#[derive(Clone)]
pub struct Transport {
    pub credentials: Credentials,
    https: Pool,
    recent_tree: std::sync::Arc<std::sync::Mutex<Option<BlobId>>>,
    local_peer: bool,
    pub(crate) epoch: std::sync::Arc<std::sync::atomic::AtomicU32>,
}

impl Transport {
    pub fn new(credentials: Credentials) -> Result<Self> {
        Ok(Self {
            https: pool(credentials.pin)?,
            recent_tree: Default::default(),
            local_peer: false,
            epoch: Default::default(),
            credentials,
        })
    }

    pub fn local_peer(mut self, enabled: bool) -> Self {
        self.local_peer = enabled
            && !self.credentials.encrypted
            && self
                .credentials
                .endpoint
                .host()
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
        self
    }

    fn visibility(&self) -> ObjectVisibility {
        if self.credentials.encrypted {
            ObjectVisibility::Ciphertext
        } else {
            ObjectVisibility::Plain
        }
    }
    fn bearer(&self) -> String {
        format!("Bearer {}", hex::encode(self.credentials.token))
    }

    pub async fn connect(&self) -> Result<Socket> {
        let ep = &self.credentials.endpoint;
        let host = ep.host().trim_matches(['[', ']']);
        let tcp = TcpStream::connect((host, ep.port_u16().context("missing port")?)).await?;
        tcp.set_nodelay(true)?;
        #[cfg(target_os = "linux")]
        socket2::SockRef::from(&tcp).set_tcp_user_timeout(Some(Duration::from_secs(8)))?;
        let stream = TlsConnector::from(std::sync::Arc::new(tls::config(self.credentials.pin)?))
            .connect(ServerName::try_from(host.to_owned())?, tcp)
            .await?;
        let mut req = format!("wss://{ep}/v1/connect").into_client_request()?;
        req.headers_mut()
            .insert(header::AUTHORIZATION, self.bearer().parse()?);
        let config = WebSocketConfig::default()
            .max_message_size(Some(CHANGES_LIMIT))
            .max_frame_size(Some(CHANGES_LIMIT));
        Ok(client_async_with_config(req, stream, Some(config)).await?.0)
    }

    async fn request(&self, method: Method, path: &str, body: Body) -> Result<Response<Incoming>> {
        let cipher = self.visibility() == ObjectVisibility::Ciphertext
            && (path.starts_with("blobs/") || path.starts_with("uploads"));
        let prefix = if cipher { "cipher/" } else { "" };
        let mut req = Request::builder()
            .method(method)
            .uri(format!(
                "https://{}/v1/{prefix}{path}",
                self.credentials.endpoint
            ))
            .header(header::AUTHORIZATION, self.bearer());
        if cipher {
            req = req.header(
                "x-key-epoch",
                self.epoch.load(std::sync::atomic::Ordering::Acquire),
            );
        }
        if matches!(path, "policy" | "invitations") {
            req = req.header(header::CONTENT_TYPE, "application/json");
        }
        if path == "uploads" {
            req = req.header(header::CONTENT_TYPE, "application/cbor");
        }
        let req = req.body(body)?;
        // Completing a manifest includes a full sequential server-side hash pass.
        let seconds = if path.ends_with("/complete") {
            sc_storage::UPLOAD_TTL_SECS as u64
        } else {
            30
        };
        Ok(timeout(Duration::from_secs(seconds), self.https.request(req)).await??)
    }

    async fn management<T: serde::de::DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        data: Vec<u8>,
    ) -> Result<T> {
        let res = self.request(method, path, body(data)).await?;
        ensure!(
            res.status().is_success(),
            "management: HTTP {}",
            res.status()
        );
        let data = timeout(
            Duration::from_secs(10),
            Limited::new(res.into_body(), CHANGES_LIMIT).collect(),
        )
        .await?
        .map_err(io::Error::other)?
        .to_bytes();
        Ok(serde_json::from_slice(&data)?)
    }
    pub async fn policy(&self) -> Result<sc_model::SpacePolicy> {
        self.management(Method::GET, "policy", vec![]).await
    }
    pub async fn set_policy(&self, policy: sc_model::SpacePolicy) -> Result<sc_model::SpacePolicy> {
        self.management(Method::PUT, "policy", serde_json::to_vec(&policy)?)
            .await
    }

    pub async fn revoke(&self, device: DeviceId) -> Result<()> {
        let response = self
            .request(
                Method::POST,
                &format!("devices/{}/revoke", hex::encode(device.0)),
                body(vec![]),
            )
            .await?;
        ensure!(
            response.status() == StatusCode::NO_CONTENT,
            "revoke: HTTP {}",
            response.status()
        );
        Ok(())
    }

    pub async fn has(&self, id: BlobId) -> Result<bool> {
        let response = self
            .request(
                Method::HEAD,
                &format!("blobs/{}", hex::encode(id.0)),
                body(vec![]),
            )
            .await?;
        match response.status() {
            StatusCode::OK => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            status => anyhow::bail!("HEAD: HTTP {status}"),
        }
    }
}

#[cfg(test)]
mod tests;
mod transfer;

impl Transport {
    async fn snapshot_request(&self, method: Method, path: &str) -> Result<Bytes> {
        let response = self.request(method, path, body(vec![])).await?;
        ensure!(
            response.status().is_success(),
            "snapshot: HTTP {}",
            response.status()
        );
        Ok(timeout(
            Duration::from_secs(30),
            Limited::new(response.into_body(), CHANGES_LIMIT).collect(),
        )
        .await?
        .map_err(io::Error::other)?
        .to_bytes())
    }

    pub async fn snapshot(&self) -> Result<sc_protocol::Snapshot> {
        Ok(sc_protocol::Snapshot::decode(
            &self.snapshot_request(Method::POST, "snapshots").await?,
        )?)
    }

    pub async fn snapshot_page(
        &self,
        id: [u8; 16],
        after: Option<sc_model::ItemId>,
        limit: u16,
    ) -> Result<sc_protocol::SnapshotPage> {
        let mut path = format!("snapshots/{}/page?limit={limit}", hex::encode(id));
        if let Some(item) = after {
            path.push_str(&format!("&after_item={}", hex::encode(item.0)));
        }
        Ok(sc_protocol::SnapshotPage::decode(
            &self.snapshot_request(Method::GET, &path).await?,
        )?)
    }

    pub async fn release_snapshot(&self, id: [u8; 16]) -> Result<()> {
        self.snapshot_request(Method::DELETE, &format!("snapshots/{}", hex::encode(id)))
            .await?;
        Ok(())
    }
}

mod tree;
pub use tree::TreeTransfer;
