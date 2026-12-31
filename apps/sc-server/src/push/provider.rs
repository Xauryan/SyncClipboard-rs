//! The only provider input is a registration token. Neither the relay nor
//! Google receives a space, device identity, sequence or clipboard payload.
use crate::now_ms;
use anyhow::{Context, Result, ensure};
use axum::http::{Request, StatusCode as Status, Uri, header};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper_util::rt::TokioIo;
use ring::{
    rand::SystemRandom,
    signature::{RSA_PKCS1_SHA256, RsaKeyPair},
};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{PrivatePkcs8KeyDer, ServerName, pem::PemObject},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{env, fs, sync::Arc, time::Duration};
use tokio::{
    net::TcpStream,
    sync::Mutex,
    time::{Instant, timeout},
};
use tokio_rustls::TlsConnector;

const OAUTH: &str = "https://oauth2.googleapis.com/token";
const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";

pub(super) enum PushProvider {
    Direct(Box<FcmDirect>),
    Relay(FcmRelay),
}

#[derive(PartialEq, Eq, Debug)]
pub(super) enum Delivery {
    Accepted,
    Unregistered,
}

impl PushProvider {
    pub fn configured(project: Option<&str>) -> Result<Option<Self>> {
        let direct = env::var_os("SC_FCM_SERVICE_ACCOUNT_FILE");
        let relay = env::var("SC_PUSH_RELAY_URL").ok();
        let token = env::var("SC_PUSH_RELAY_TOKEN").ok();
        Ok(Some(match (direct, relay, token) {
            (None, None, None) => return Ok(None),
            (Some(file), None, None) => {
                let account: ServiceAccount = serde_json::from_slice(&fs::read(file)?)
                    .map_err(|_| anyhow::anyhow!("invalid FCM service account JSON"))?;
                ensure!(
                    project.is_none_or(|p| p == account.project_id),
                    "FCM project mismatch"
                );
                Self::Direct(Box::new(FcmDirect::new(account, Https::public()?)?))
            }
            (None, Some(url), Some(secret)) => {
                Self::Relay(FcmRelay::new(&url, secret, Https::public()?)?)
            }
            _ => anyhow::bail!("configure either an FCM service account or both relay settings"),
        }))
    }

    pub async fn wake(&self, token: &str) -> Result<Delivery> {
        match self {
            Self::Direct(direct) => direct.wake(token).await,
            Self::Relay(relay) => relay.wake(token).await,
        }
    }
}

struct Https(TlsConnector);

impl Https {
    fn public() -> Result<Self> {
        Self::new(RootCertStore::from_iter(
            webpki_roots::TLS_SERVER_ROOTS.iter().cloned(),
        ))
    }
    fn new(roots: RootCertStore) -> Result<Self> {
        #[expect(deprecated, reason = "use the same ring provider as the sync port")]
        let tls =
            ClientConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
                .with_protocol_versions(&[&rustls::version::TLS13])?
                .with_root_certificates(roots)
                .with_no_client_auth();
        Ok(Self(Arc::new(tls).into()))
    }

    async fn post(&self, uri: &Uri, bearer: Option<&str>, body: String) -> Result<(Status, Bytes)> {
        // A single, bounded HTTP/1.1 request. Never follow redirects or
        // forward a bearer to a server chosen by a response.
        timeout(Duration::from_secs(10), async {
            let host = uri
                .host()
                .context("missing push host")?
                .trim_matches(['[', ']']);
            let name = ServerName::try_from(host.to_owned())?;
            let tcp = TcpStream::connect((host, uri.port_u16().unwrap_or(443))).await?;
            let tls = self.0.connect(name, tcp).await?;
            let (mut sender, connection) =
                hyper::client::conn::http1::handshake(TokioIo::new(tls)).await?;
            tokio::spawn(connection);
            let mut request = Request::post(uri.path()).header(
                header::HOST,
                uri.authority().context("missing push authority")?.as_str(),
            );
            request = if let Some(token) = bearer {
                request
                    .header(header::AUTHORIZATION, format!("Bearer {token}"))
                    .header(header::CONTENT_TYPE, "application/json")
            } else {
                request.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            };
            let response = sender
                .send_request(request.body(Full::new(Bytes::from(body)))?)
                .await?;
            let status = response.status();
            let bytes = Limited::new(response.into_body(), 64 * 1024)
                .collect()
                .await
                .map_err(|_| anyhow::anyhow!("invalid push response"))?
                .to_bytes();
            Ok((status, bytes))
        })
        .await?
    }
}

pub(super) struct FcmRelay {
    http: Https,
    endpoint: Uri,
    secret: String,
}

impl FcmRelay {
    fn new(url: &str, secret: String, http: Https) -> Result<Self> {
        let uri: Uri = url
            .parse()
            .map_err(|_| anyhow::anyhow!("invalid relay URL"))?;
        ensure!(
            uri.scheme_str() == Some("https")
                && !url.contains(['@', '#', '?'])
                && matches!(uri.path(), "/" | "/v1/wake")
                && uri.host().is_some(),
            "expected HTTPS relay origin or /v1/wake"
        );
        ensure!(
            !secret.is_empty() && secret.bytes().all(|c| c.is_ascii_graphic() && c != b','),
            "invalid relay secret"
        );
        let endpoint = Uri::builder()
            .scheme("https")
            .authority(uri.authority().context("missing relay host")?.clone())
            .path_and_query("/v1/wake")
            .build()?;
        Ok(Self {
            http,
            endpoint,
            secret,
        })
    }
    async fn wake(&self, token: &str) -> Result<Delivery> {
        let (status, _) = self
            .http
            .post(
                &self.endpoint,
                Some(&self.secret),
                json!({"token":token}).to_string(),
            )
            .await?;
        match status {
            Status::NO_CONTENT => Ok(Delivery::Accepted),
            Status::GONE => Ok(Delivery::Unregistered),
            _ => anyhow::bail!("relay rejected wake ({status})"),
        }
    }
}

#[derive(Deserialize)]
struct ServiceAccount {
    project_id: String,
    private_key_id: String,
    private_key: String,
    client_email: String,
}
#[derive(Deserialize)]
struct AccessToken {
    access_token: String,
    expires_in: u64,
}
pub(super) struct FcmDirect {
    http: Https,
    oauth: Uri,
    endpoint: Uri,
    key: RsaKeyPair,
    kid: String,
    email: String,
    cache: Mutex<Option<(String, Instant)>>,
}

impl FcmDirect {
    fn new(account: ServiceAccount, http: Https) -> Result<Self> {
        ensure!(
            !account.project_id.is_empty()
                && account
                    .project_id
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
            "invalid Firebase project"
        );
        let der = PrivatePkcs8KeyDer::from_pem_slice(account.private_key.as_bytes())?;
        let key = RsaKeyPair::from_pkcs8(der.secret_pkcs8_der())
            .map_err(|_| anyhow::anyhow!("invalid FCM signing key"))?;
        Ok(Self {
            http,
            oauth: OAUTH.parse()?,
            endpoint: format!(
                "https://fcm.googleapis.com/v1/projects/{}/messages:send",
                account.project_id
            )
            .parse()?,
            key,
            kid: account.private_key_id,
            email: account.client_email,
            cache: Mutex::default(),
        })
    }

    fn assertion(&self) -> Result<String> {
        let now = now_ms() / 1000;
        let encode = |value: Value| URL_SAFE_NO_PAD.encode(value.to_string());
        let header = encode(json!({"alg":"RS256","typ":"JWT","kid":self.kid}));
        let claims =
            encode(json!({"iss":self.email,"scope":SCOPE,"aud":OAUTH,"iat":now,"exp":now+3600}));
        let input = format!("{header}.{claims}");
        let mut signature = vec![0; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                input.as_bytes(),
                &mut signature,
            )
            .map_err(|_| anyhow::anyhow!("FCM signing failed"))?;
        Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }

    async fn access(&self) -> Result<String> {
        let mut cache = self.cache.lock().await;
        let now = Instant::now();
        if let Some((token, expiry)) = &*cache
            && *expiry > now
        {
            return Ok(token.clone());
        }
        let body = format!(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={}",
            self.assertion()?
        );
        let (status, bytes) = self.http.post(&self.oauth, None, body).await?;
        ensure!(status.is_success(), "OAuth refused");
        let reply: AccessToken = serde_json::from_slice(&bytes)?;
        ensure!(
            !reply.access_token.is_empty() && reply.expires_in > 0,
            "invalid OAuth token"
        );
        let expiry = now + Duration::from_secs(reply.expires_in.min(3600).saturating_sub(60));
        *cache = Some((reply.access_token.clone(), expiry));
        Ok(reply.access_token)
    }

    async fn wake(&self, token: &str) -> Result<Delivery> {
        let body = json!({"message":{"token":token,"data":{"v":"1","type":"sync"},
            "android":{"priority":"HIGH","ttl":"60s","collapse_key":"sc_sync"}}})
        .to_string();
        for _ in 0..2 {
            let bearer = self.access().await?;
            let (status, bytes) = self
                .http
                .post(&self.endpoint, Some(&bearer), body.clone())
                .await?;
            if status == Status::UNAUTHORIZED {
                let mut cache = self.cache.lock().await;
                if cache.as_ref().is_some_and(|(used, _)| used == &bearer) {
                    *cache = None;
                }
                continue;
            }
            if status == Status::NOT_FOUND {
                let error: Value = serde_json::from_slice(&bytes)?;
                if error["error"]["details"]
                    .as_array()
                    .is_some_and(|entries| entries.iter().any(|e| e["errorCode"] == "UNREGISTERED"))
                {
                    return Ok(Delivery::Unregistered);
                }
            }
            ensure!(status.is_success(), "FCM rejected wake ({status})");
            return Ok(Delivery::Accepted);
        }
        anyhow::bail!("FCM refused refreshed credentials")
    }
}

#[cfg(test)]
mod tests;
