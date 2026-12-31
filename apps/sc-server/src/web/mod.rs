//! A separate listener and cookie namespace. No sync routes or CAS downloads.
mod accounts;
mod session;
use crate::{
    App, Permissions, Principal, Revocation, Server, bridge, http, management, now_ms, policy,
    quota,
};
use anyhow::{Result, ensure};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderValue, StatusCode as Status, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, patch, post, put},
};
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior::Immediate, params,
};
use rustls::{
    ServerConfig,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
};
use sc_model::{DeviceId, SpaceId, SpaceMode, SpacePolicy};
use serde::Deserialize;
use serde_json::{Value, json};
use session::Session;
use std::{
    env,
    net::SocketAddr,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{net::TcpListener, time::Instant};
use tokio_rustls::TlsAcceptor;

pub(super) fn initialize(db: &mut Connection) -> Result<()> {
    // The sole control connection owns these rows. Restart drops every cookie.
    db.execute_batch(
        "CREATE TEMP TABLE web_sessions(
        id BLOB PRIMARY KEY, csrf TEXT NOT NULL, account_id INTEGER, expires INTEGER NOT NULL
    ) WITHOUT ROWID;",
    )?;
    accounts::bootstrap(db)
}

pub(super) struct Listener {
    pub socket: TcpListener,
    tls: Option<TlsAcceptor>,
    proxy: bool,
}

impl Listener {
    async fn bind(address: SocketAddr, tls: Option<TlsAcceptor>, proxy: bool) -> Result<Self> {
        ensure!(
            address.ip().to_canonical().is_loopback() || tls.is_some() || proxy,
            "non-loopback SC_WEBUI_LISTEN requires WebUI TLS or SC_WEBUI_BEHIND_PROXY=1"
        );
        Ok(Self {
            socket: TcpListener::bind(address).await?,
            tls,
            proxy,
        })
    }

    pub async fn configured(sync: &TlsAcceptor) -> Result<Option<Self>> {
        let Some(bind) = env::var_os("SC_WEBUI_LISTEN") else {
            return Ok(None);
        };
        let tls = match (
            env::var_os("SC_WEBUI_TLS_CERT"),
            env::var_os("SC_WEBUI_TLS_KEY"),
            env::var("SC_WEBUI_REUSE_TLS").as_deref() == Ok("1"),
        ) {
            (None, None, false) => None,
            (None, None, true) => Some(sync.clone()),
            (Some(cert), Some(key), false) => {
                let chain = CertificateDer::pem_file_iter(cert)?.collect::<Result<Vec<_>, _>>()?;
                let key = PrivateKeyDer::from_pem_file(key)?;
                #[expect(deprecated, reason = "use the same ring provider as the sync port")]
                let config = ServerConfig::builder_with_provider(
                    rustls::crypto::ring::default_provider().into(),
                )
                .with_protocol_versions(&[&rustls::version::TLS13])?
                .with_no_client_auth()
                .with_single_cert(chain, key)?;
                Some(TlsAcceptor::from(Arc::new(config)))
            }
            _ => anyhow::bail!("provide both WebUI PEM files or SC_WEBUI_REUSE_TLS=1"),
        };
        let proxy = env::var("SC_WEBUI_BEHIND_PROXY").as_deref() == Ok("1");
        Ok(Some(
            Self::bind(bind.to_string_lossy().parse()?, tls, proxy).await?,
        ))
    }

    pub async fn run(self, app: Arc<App>, once: Option<OneTime>) -> Result<()> {
        let address = self.socket.local_addr()?;
        let stop = app.stop.child_token();
        let ephemeral = once.is_some();
        let mut cookie_key = [0; 32];
        getrandom::fill(&mut cookie_key)?;
        let routes = routes(Arc::new(Web {
            cookie_key,
            app,
            address,
            secure: self.tls.is_some() || self.proxy,
            proxy: self.proxy,
            once: Mutex::new(once),
            attempts: Mutex::default(),
        }));
        let serving = crate::serve(self.socket, self.tls, routes, stop.clone());
        if ephemeral {
            tokio::select! {
                result=serving=>result,
                _=tokio::time::sleep(Duration::from_secs(1800))=>{stop.cancel();Ok(())}
            }
        } else {
            serving.await
        }
    }
}

pub(super) struct OneTime {
    digest: blake3::Hash,
    expires: Instant,
}

impl Server {
    /// Hand this URL directly to the local browser. The fragment never reaches
    /// HTTP access logs. The temporary listener expires after 30 minutes.
    pub async fn open_local_webui(&self) -> Result<String> {
        let listener = Listener::bind("127.0.0.1:0".parse()?, None, false).await?;
        let address = listener.socket.local_addr()?;
        let token = session::nonce()?;
        let once = OneTime {
            digest: blake3::hash(token.as_bytes()),
            expires: Instant::now() + Duration::from_secs(60),
        };
        let app = self.app.clone();
        tokio::spawn(async move {
            if let Err(e) = listener.run(app, Some(once)).await {
                eprintln!("local web listener: {e}");
            }
        });
        Ok(format!("http://{address}/#login={token}"))
    }
}

struct Web {
    cookie_key: [u8; 32],
    app: Arc<App>,
    address: SocketAddr,
    secure: bool,
    proxy: bool,
    once: Mutex<Option<OneTime>>,
    attempts: Mutex<http::PairingLimit>,
}

fn routes(web: Arc<Web>) -> Router {
    let writes = Router::new()
        .route("/login", post(session::login))
        .route("/logout", post(session::logout))
        .route("/password", put(accounts::password))
        .route("/spaces/{space}/policy", put(space_policy))
        .route("/spaces/{space}/devices/{device}/revoke", post(revoke))
        .route("/spaces/{space}/invitations", post(invite))
        .route("/spaces/{space}/bridge-token", post(issue_bridge))
        .route("/admin/policy", put(defaults))
        .route("/admin/accounts", post(accounts::create))
        .route(
            "/admin/accounts/{id}",
            patch(accounts::patch).delete(accounts::delete),
        )
        .route("/admin/accounts/{id}/password", put(accounts::reset))
        .route("/admin/gc", post(gc))
        .route("/admin/rebuild-usage", post(rebuild))
        .route_layer(middleware::from_fn_with_state(
            web.clone(),
            session::authorize,
        ));
    Router::new()
        .route("/", get(index))
        .route("/index.html", get(index))
        .route(
            "/app.css",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                    include_str!("../../web/app.css"),
                )
            }),
        )
        .route(
            "/app.js",
            get(async || {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    include_str!("../../web/app.js"),
                )
            }),
        )
        .nest("/api/web", writes.route("/session", get(session::get)))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(middleware::from_fn_with_state(web.clone(), headers))
        .with_state(web)
}

async fn index() -> axum::response::Html<&'static str> {
    axum::response::Html(include_str!("../../web/index.html"))
}

async fn headers(State(web): State<Arc<Web>>, request: Request, next: Next) -> Response {
    let mut response = if web.same_origin(&request) {
        next.run(request).await
    } else {
        Status::FORBIDDEN.into_response()
    };
    let h = response.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::CONTENT_SECURITY_POLICY,HeaderValue::from_static("default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'"));
    response
}

type User = Principal<(), ()>;
type Reply = Result<Response, Status>;
type Write = Result<Result<Action, Status>>;
enum Action {
    Done,
    Data(Value),
    Rotate(Option<i64>),
    Revoke(Revocation),
}

impl Web {
    // Re-read the session under the same writer lock as the operation. A
    // concurrent logout, password change or deactivation wins even during KDF.
    async fn write(
        &self,
        session: Session,
        run: impl FnOnce(&Transaction<'_>) -> Write + Send + 'static,
    ) -> Reply {
        let revoked = self.app.revoked.clone();
        let cookie_key = self.cookie_key;
        let action = self
            .app
            .query(move |db| {
                let tx = db.transaction_with_behavior(Immediate)?;
                if !session.current(&tx)? {
                    return Ok(Err(Status::UNAUTHORIZED));
                }
                let action = match run(&tx)? {
                    Ok(a) => a,
                    Err(status) => return Ok(Err(status)),
                };
                let (cookie, data, revocation) = match action {
                    Action::Rotate(account) => {
                        tx.execute("DELETE FROM web_sessions WHERE id=?", [session.id])?;
                        (
                            Some(session::create(&tx, &cookie_key, account)?.0),
                            None,
                            None,
                        )
                    }
                    Action::Data(value) => (None, Some(value), None),
                    Action::Done => (None, None, None),
                    Action::Revoke(event) => (None, None, Some(event)),
                };
                tx.commit()?;
                if let Some(event) = revocation {
                    let _ = revoked.send(event);
                }
                Ok(Ok((cookie, data)))
            })
            .await
            .map_err(http::failure)??;
        let mut response = match action.1 {
            Some(value) => Json(value).into_response(),
            None => Status::NO_CONTENT.into_response(),
        };
        if let Some(key) = action.0 {
            self.cookie(&mut response, &key);
        }
        Ok(response)
    }

    async fn space(
        &self,
        session: Session,
        raw: String,
        run: impl FnOnce(&Transaction<'_>, SpaceId, bool) -> Write + Send + 'static,
    ) -> Reply {
        let sid = SpaceId(management::parse(&raw)?);
        let user = session.user()?;
        self.write(session, move |tx| {
            let mode = tx
                .query_row(
                    "SELECT space_mode FROM spaces WHERE space_id=? AND account_id=?",
                    params![sid.0, user.account_id],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(encrypted) = mode else {
                return Ok(Err(Status::NOT_FOUND));
            };
            run(tx, sid, encrypted)
        })
        .await
    }
}

fn update(tx: &Transaction<'_>, sid: Option<SpaceId>, p: SpacePolicy) -> Write {
    let status = policy::update(tx, sid, p)?;
    Ok(if status.is_success() {
        Ok(Action::Done)
    } else {
        Err(status)
    })
}

async fn space_policy(
    State(web): State<Arc<Web>>,
    Extension(s): Extension<Session>,
    Path(raw): Path<String>,
    Json(p): Json<SpacePolicy>,
) -> Reply {
    web.space(s, raw, move |tx, sid, _| update(tx, Some(sid), p))
        .await
}
async fn defaults(
    State(web): State<Arc<Web>>,
    Extension(s): Extension<Session>,
    Json(p): Json<SpacePolicy>,
) -> Reply {
    s.admin()?;
    web.write(s, move |tx| update(tx, None, p)).await
}

async fn revoke(
    State(web): State<Arc<Web>>,
    Extension(s): Extension<Session>,
    Path((space, id)): Path<(String, String)>,
) -> Reply {
    let device = DeviceId(management::parse(&id)?);
    web.space(s, space, move |tx, sid, encrypted| {
        // Revoking an approved E2EE member requires the owner's signed epoch
        // rotation. The browser never holds that key. Pending joins have no SRK.
        if encrypted
            && tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM device_keys JOIN devices USING(device_id)
            WHERE space_id=? AND device_id=? AND approved AND revoked_at IS NULL)",
                params![sid.0, device.0],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Ok(Err(Status::CONFLICT));
        }
        Ok(if http::revoke_in(tx, sid, device)? {
            Ok(Action::Revoke(Revocation::Device(device)))
        } else {
            Err(Status::NOT_FOUND)
        })
    })
    .await
}

#[derive(Deserialize)]
struct Invite {
    endpoint: String,
}
async fn invite(
    State(web): State<Arc<Web>>,
    Extension(s): Extension<Session>,
    Path(raw): Path<String>,
    Json(req): Json<Invite>,
) -> Reply {
    if !sc_protocol::valid_endpoint(&req.endpoint) {
        return Err(Status::BAD_REQUEST);
    }
    let pin = web.app.spki_pin;
    web.space(s, raw, move |tx, sid, encrypted| {
        let code = match management::create_in(tx, sid, None, false, 300)? {
            Ok(code) => code,
            Err(status) => return Ok(Err(status)),
        };
        let mode = if encrypted {
            SpaceMode::Encrypted
        } else {
            SpaceMode::Plain
        };
        let uri = code.uri(sid, pin, Some(mode), &req.endpoint, &[])?;
        Ok(Ok(Action::Data(
            json!({"uri":uri,"expires_at_ms":code.expires,"ttl_ms":code.expires-now_ms()}),
        )))
    })
    .await
}

async fn issue_bridge(
    State(web): State<Arc<Web>>,
    Extension(s): Extension<Session>,
    Path(raw): Path<String>,
) -> Reply {
    web.space(s, raw, |tx, sid, _| {
        Ok(bridge::issue_in(tx, sid)?
            .map(Action::Data)
            .ok_or(Status::FORBIDDEN))
    })
    .await
}

async fn gc(
    State(web): State<Arc<Web>>,
    Extension(s): Extension<Session>,
) -> Result<Status, Status> {
    s.admin()?;
    web.app
        .collect(now_ms() / 1000)
        .await
        .map_err(http::failure)?;
    Ok(Status::NO_CONTENT)
}
async fn rebuild(State(web): State<Arc<Web>>, Extension(s): Extension<Session>) -> Reply {
    s.admin()?;
    let cas = web.app.cas.clone();
    web.write(s, move |tx| {
        quota::rebuild(tx, &cas)?;
        tx.execute("DELETE FROM reservations WHERE upload_id IS NOT NULL", [])?;
        crate::uploads::protect_active(tx, now_ms() / 1000)?;
        Ok(Ok(Action::Done))
    })
    .await
}

#[cfg(test)]
mod tests;
