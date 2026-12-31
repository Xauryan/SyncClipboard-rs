//! Real loopback HTTP, pinned WSS and streaming route tests. No external services.
use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode as Status, header},
    response::Response,
};
use futures_util::{SinkExt, StreamExt, stream};
use http_body_util::{BodyExt, Full};
use rusqlite::params;
use sc_model::*;
use sc_protocol::{PairRequest, PairResponse, PairingUri, WireMessage as Msg, encrypted::Envelope};
use serde_json::{Value, json};
use std::{io, net::IpAddr};
use tokio::{net::TcpStream, time::timeout};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};
use tower::ServiceExt;

pub(super) fn sync(server: &Server) -> Router {
    http::routes(server.app.clone()).layer(Extension(IpAddr::from([127, 0, 0, 1])))
}

pub(super) async fn api(router: &Router, token: &[u8; 32], request: Request<Body>) -> Response {
    let mut request = request;
    request.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {}", hex::encode(token))
            .parse()
            .expect("bearer"),
    );
    router.clone().oneshot(request).await.expect("router")
}

async fn data(response: Response) -> Result<Value> {
    assert_eq!(response.status(), Status::OK);
    Ok(serde_json::from_slice(
        &to_bytes(response.into_body(), 64 * 1024).await?,
    )?)
}

pub(super) async fn pair(router: &Router, uri: &str) -> Result<PairResponse> {
    let pair = PairingUri::parse(uri)?;
    let req = PairRequest {
        space_id: pair.space_id,
        code: pair.token,
        name: "phone".into(),
        identity: None,
        recovery: None,
    };
    pair_device(router, req).await
}

async fn pair_device(router: &Router, req: PairRequest) -> Result<PairResponse> {
    let reply = router
        .clone()
        .oneshot(Request::post("/v1/devices/pair").body(Body::from(req.encode()?))?)
        .await?;
    assert_eq!(reply.status(), Status::OK);
    Ok(PairResponse::decode(
        &to_bytes(reply.into_body(), 4096).await?,
    )?)
}

pub(super) type Socket = WebSocketStream<tokio_rustls::client::TlsStream<TcpStream>>;
pub(super) async fn exchange(socket: &mut Socket, msg: Msg) -> Result<Msg> {
    socket.send(Message::Binary(msg.encode()?.into())).await?;
    let next = timeout(Duration::from_secs(5), socket.next())
        .await?
        .context("WSS closed")??;
    Ok(Msg::decode(&next.into_data())?)
}

pub(super) async fn connect(
    server: &Server,
    device: &PairResponse,
    space: SpaceId,
    mode: SpaceMode,
) -> Result<Socket> {
    let mut roots = rustls::RootCertStore::empty();
    roots.add(fs::read(server.app.db_path.with_file_name("cert.der"))?.into())?;
    #[expect(deprecated, reason = "same provider as the server")]
    let tls = rustls::ClientConfig::builder_with_provider(
        rustls::crypto::ring::default_provider().into(),
    )
    .with_protocol_versions(&[&rustls::version::TLS13])?
    .with_root_certificates(roots)
    .with_no_client_auth();
    let tcp = TcpStream::connect(server.address).await?;
    let tls = tokio_rustls::TlsConnector::from(Arc::new(tls))
        .connect("localhost".try_into()?, tcp)
        .await?;
    let mut req = format!("wss://{}/v1/connect", server.address).into_client_request()?;
    req.headers_mut().insert(
        header::AUTHORIZATION,
        format!("Bearer {}", hex::encode(device.token)).parse()?,
    );
    let (mut socket, _) = tokio_tungstenite::client_async(req, tls).await?;
    let state = SpaceState {
        mode,
        space_epoch: SpaceEpoch(1),
        event_seq: EventSeq::ZERO,
        head_rev: HeadRev(0),
        key_epoch: KeyEpoch(0),
        membership_rev: MembershipRev(0),
    };
    let welcome = exchange(
        &mut socket,
        Msg::Hello {
            space_id: space,
            device_id: device.device_id,
            state,
        },
    )
    .await?;
    assert!(matches!(welcome, Msg::Welcome { .. }));
    Ok(socket)
}

#[derive(Clone)]
struct Browser {
    address: SocketAddr,
    cookie: String,
    csrf: String,
}

impl Browser {
    async fn local(server: &Server) -> Result<(Self, String)> {
        let url = server.open_local_webui().await?;
        let (url, token) = url.split_once("/#login=").context("fragment")?;
        let address = url.trim_start_matches("http://").parse()?;
        let mut browser = Self {
            address,
            cookie: String::new(),
            csrf: String::new(),
        };
        let session = browser.get().await?;
        assert_eq!(session, json!({"csrf":browser.csrf,"user":null}));
        Ok((browser, token.to_owned()))
    }
    async fn send(
        &mut self,
        method: &str,
        path: &str,
        body: Value,
        status: Status,
    ) -> Result<Value> {
        let stream = TcpStream::connect(self.address).await?;
        let (mut sender, conn) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(conn);
        let mut req = Request::builder()
            .method(method)
            .uri(format!("/api/web{path}"))
            .header(header::HOST, self.address.to_string())
            .header(header::COOKIE, &self.cookie);
        if method != "GET" {
            req = req
                .header(header::ORIGIN, format!("http://{}", self.address))
                .header("x-sc-web", "1")
                .header("x-csrf-token", &self.csrf);
        }
        let bytes = if body.is_null() {
            vec![]
        } else {
            req = req.header(header::CONTENT_TYPE, "application/json");
            serde_json::to_vec(&body)?
        };
        let res = sender
            .send_request(req.body(Full::new(Bytes::from(bytes)))?)
            .await?;
        assert_eq!(res.status(), status, "{method} {path}");
        assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
        if let Some(header) = res.headers().get(header::SET_COOKIE) {
            let cookie = header.to_str()?;
            assert!(cookie.contains("HttpOnly; SameSite=Strict") && !cookie.contains("Secure"));
            self.cookie = cookie.split_once(';').context("cookie")?.0.into();
        }
        let bytes = res.into_body().collect().await?.to_bytes();
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_slice(&bytes)?)
    }
    async fn get(&mut self) -> Result<Value> {
        let data = self
            .send("GET", "/session", Value::Null, Status::OK)
            .await?;
        self.csrf = data["csrf"].as_str().context("csrf")?.into();
        Ok(data)
    }
    async fn write(&mut self, method: &str, path: &str, body: Value) -> Result<()> {
        self.send(method, path, body, Status::NO_CONTENT).await?;
        Ok(())
    }
}

#[tokio::test]
async fn web_accounts_control_plane_and_live_deactivation() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let server = run_server(tmp.path().join("server"), "127.0.0.1:0".parse()?).await?;
    assert!(server.web_address.is_none());
    let router = sync(&server);
    let db = sc_storage::open(&server.app.db_path)?;
    let (mut admin, token) = Browser::local(&server).await?;
    let mut old = admin.clone();
    admin
        .write("POST", "/login", json!({"token":token}))
        .await?;
    let initial = admin.get().await?;
    assert_ne!(admin.cookie, old.cookie);
    assert_ne!(admin.csrf, old.csrf);
    assert_eq!(initial["user"]["role"], "admin");
    let admin_sid = initial["spaces"][0]["id"].as_str().context("sid")?;
    old.send("POST", "/logout", Value::Null, Status::FORBIDDEN)
        .await?;
    assert!(old.get().await?["user"].is_null());
    old.send(
        "POST",
        "/login",
        json!({"token":token}),
        Status::UNAUTHORIZED,
    )
    .await?;

    let mut defaults = initial["admin"]["policy"].clone();
    defaults["max_items"] = json!(321);
    admin
        .write("PUT", "/admin/policy", defaults.clone())
        .await?;
    admin
        .send("PUT", "/admin/policy", defaults, Status::CONFLICT)
        .await?;
    let new = json!({"username":"alice","password":"sample-only","quota_bytes":17});
    admin.write("POST", "/admin/accounts", new.clone()).await?;
    admin
        .send("POST", "/admin/accounts", new, Status::CONFLICT)
        .await?;
    let users = admin.get().await?;
    assert_eq!(users["spaces"][0]["policy"]["max_items"], 5000);
    let owner = users["admin"]["accounts"][1]["id"]
        .as_str()
        .context("account")?;
    let path = format!("/admin/accounts/{owner}");
    let hash: String = db.query_row(
        "SELECT password_hash FROM accounts WHERE username='alice'",
        [],
        |r| r.get(0),
    )?;
    assert!(hash.starts_with("$argon2id$"));
    let mut alice = old;
    alice
        .write(
            "POST",
            "/login",
            json!({"username":"alice","password":"sample-only"}),
        )
        .await?;
    let personal = alice.get().await?;
    assert!(personal.get("admin").is_none());
    assert_eq!(personal["spaces"][0]["policy"]["max_items"], 321);
    assert_eq!(personal["user"]["quota_bytes"], 17);
    let id = personal["spaces"][0]["id"].as_str().context("space")?;
    assert_ne!(id, admin_sid);
    let base = format!("/spaces/{id}");
    let mut policy = personal["spaces"][0]["policy"].clone();
    policy["enabled"] = json!(false);
    alice
        .write("PUT", &format!("{base}/policy"), policy.clone())
        .await?;
    admin
        .send("PUT", &format!("{base}/policy"), policy, Status::NOT_FOUND)
        .await?;
    alice
        .send("POST", "/admin/gc", Value::Null, Status::FORBIDDEN)
        .await?;
    alice
        .send(
            "POST",
            &format!("/spaces/{admin_sid}/bridge-token"),
            Value::Null,
            Status::NOT_FOUND,
        )
        .await?;
    let issue = alice
        .send(
            "POST",
            &format!("{base}/invitations"),
            json!({"endpoint":"example.test:8765"}),
            Status::OK,
        )
        .await?;
    assert!(
        issue["ttl_ms"]
            .as_i64()
            .is_some_and(|n| n > 0 && n <= 300000)
    );
    assert!(
        issue["expires_at_ms"]
            .as_i64()
            .is_some_and(|n| n > now_ms())
    );
    let uri = issue["uri"].as_str().context("uri")?;
    let sid = PairingUri::parse(uri)?.space_id;
    let device = pair(&router, uri).await?;
    let mut socket = connect(&server, &device, sid, SpaceMode::Plain).await?;
    let bridge = alice
        .send(
            "POST",
            &format!("{base}/bridge-token"),
            Value::Null,
            Status::OK,
        )
        .await?;
    let device_id = bridge["device_id"].as_str().context("bridge")?;
    let auth = hex::decode(bridge["token"].as_str().context("bridge token")?)?
        .try_into()
        .ok()
        .context("token")?;
    assert_eq!(
        api(
            &router,
            &auth,
            Request::put("/v1/devices/push-token").body(Body::empty())?
        )
        .await
        .status(),
        Status::FORBIDDEN
    );
    let append = Request::post("/bridge/v1/clipboard")
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from("private clip"))?;
    assert_eq!(
        api(&router, &auth, append).await.status(),
        Status::NO_CONTENT
    );
    timeout(Duration::from_secs(3), socket.next())
        .await?
        .context("change")??;
    let view = alice.get().await?.to_string();
    assert!(
        !view.contains("private clip")
            && !view.contains("sample-only")
            && !view.contains("argon2")
            && !view.contains("token")
    );
    admin
        .send(
            "POST",
            &format!("/spaces/{admin_sid}/devices/{device_id}/revoke"),
            Value::Null,
            Status::NOT_FOUND,
        )
        .await?;
    alice
        .write(
            "POST",
            &format!("{base}/devices/{device_id}/revoke"),
            Value::Null,
        )
        .await?;
    assert_eq!(
        api(
            &router,
            &auth,
            Request::get("/bridge/v1/current").body(Body::empty())?
        )
        .await
        .status(),
        Status::UNAUTHORIZED
    );
    let mut before = alice.clone();
    alice
        .write(
            "PUT",
            "/password",
            json!({"current_password":"sample-only","new_password":"changed"}),
        )
        .await?;
    assert!(before.get().await?["user"].is_null());
    assert_eq!(alice.get().await?["user"]["username"], "alice");
    admin
        .write("PATCH", &path, json!({"disabled":true}))
        .await?;
    assert!(!matches!(
        timeout(Duration::from_secs(3), socket.next()).await?,
        Some(Ok(Message::Binary(_)))
    ));
    assert!(alice.get().await?["user"].is_null());
    for resource in ["devices", "capabilities", "policy", "blobs/have"] {
        let req = Request::builder()
            .method(if resource == "blobs/have" {
                "POST"
            } else {
                "GET"
            })
            .uri(format!("/v1/{resource}"))
            .body(Body::empty())?;
        assert_eq!(
            api(&router, &device.token, req).await.status(),
            Status::UNAUTHORIZED
        );
    }
    admin
        .write("PATCH", &path, json!({"disabled":false}))
        .await?;
    admin
        .write("PATCH", &path, json!({"quota_bytes":null}))
        .await?;
    admin
        .write(
            "PUT",
            &format!("{path}/password"),
            json!({"new_password":"reset"}),
        )
        .await?;
    alice
        .write(
            "POST",
            "/login",
            json!({"username":"alice","password":"reset"}),
        )
        .await?;
    assert!(alice.get().await?["user"]["quota_bytes"].is_null());
    alice.write("POST", "/logout", Value::Null).await?;
    assert!(alice.get().await?["user"].is_null());
    admin.write("DELETE", &path, Value::Null).await?;
    admin
        .send("DELETE", "/admin/accounts/1", Value::Null, Status::CONFLICT)
        .await?;
    admin
        .write("POST", "/admin/rebuild-usage", Value::Null)
        .await?;
    admin.write("POST", "/admin/gc", Value::Null).await?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM spaces", [], |r| r.get::<_, i64>(0))?,
        1
    );
    assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
    server.shutdown().await
}

fn unread() -> Body {
    Body::from_stream(stream::poll_fn(
        |_| -> std::task::Poll<Option<io::Result<Bytes>>> {
            panic!("rejected upload body was polled")
        },
    ))
}
fn put(id: BlobId, n: usize, body: Body) -> Result<Request<Body>> {
    Ok(Request::put(format!("/v1/blobs/{}", hex::encode(id.0)))
        .header(header::CONTENT_LENGTH, n)
        .body(body)?)
}

async fn wait_for_release(db: &Connection) -> Result<()> {
    let mut holds = db.prepare("SELECT 1 FROM reservations LIMIT 1")?;
    timeout(Duration::from_secs(3), async {
        while holds.exists([])? {
            tokio::task::yield_now().await;
        }
        Ok::<_, rusqlite::Error>(())
    })
    .await??;
    Ok(())
}

#[tokio::test]
async fn cancelled_tree_and_overflowing_stream_release_the_instance_budget() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let server = start(
        tmp.path().join("server"),
        "127.0.0.1:0".parse()?,
        None,
        false,
        Some(4),
        push::Push::default(),
    )
    .await?;
    let router = sync(&server);
    let device = pair(
        &router,
        &server.pairing_uri(&server.address.to_string()).await?,
    )
    .await?;
    let db = sc_storage::open(&server.app.db_path)?;
    let holds = || {
        db.query_row("SELECT count(*) FROM reservations", [], |r| {
            r.get::<_, i64>(0)
        })
    };
    let id = BlobId::digest(b"data");
    let (tx, rx) = tokio::sync::oneshot::channel();
    let stalled = Body::from_stream(stream::once(async move {
        let _ = tx.send(());
        std::future::pending::<io::Result<Bytes>>().await
    }));
    let tree = Request::put(format!("/v1/trees/{}", hex::encode(id.0)))
        .header(header::CONTENT_LENGTH, 4)
        .body(stalled)?;
    // Dropping the request after the first body poll models an HTTP/2 reset
    // between reservation and publication, without a timing-dependent sleep.
    let mut request = Box::pin(api(&router, &device.token, tree));
    tokio::select! {
        _ = &mut request => anyhow::bail!("tree body must be pending"),
        ready = timeout(Duration::from_secs(3), rx) => ready??,
    }
    assert_eq!(holds()?, 1);
    drop(request);
    wait_for_release(&db).await?;

    let stream = Body::from_stream(stream::iter(
        [b"data".as_slice(), b"!"].map(Ok::<_, io::Error>),
    ));
    let upload = Request::put(format!("/v1/blobs/{}", hex::encode(id.0))).body(stream)?;
    assert_eq!(
        api(&router, &device.token, upload).await.status(),
        Status::INSUFFICIENT_STORAGE
    );
    assert_eq!(holds()?, 0);
    assert!(!server.app.cas.path(id).exists());
    // Failing after consume rolls the DELETE back. The guard must remain armed.
    db.execute_batch(
        "CREATE TRIGGER reject_grant BEFORE INSERT ON blob_spaces
        BEGIN SELECT raise(ABORT,'injected grant failure'); END;",
    )?;
    assert_eq!(
        api(&router, &device.token, put(id, 4, Body::from("data"))?)
            .await
            .status(),
        Status::INTERNAL_SERVER_ERROR
    );
    wait_for_release(&db).await?;
    db.execute("DROP TRIGGER reject_grant", [])?;
    assert_eq!(
        api(&router, &device.token, put(id, 4, Body::from("data"))?)
            .await
            .status(),
        Status::NO_CONTENT
    );
    assert_eq!(holds()?, 0);
    server.shutdown().await
}

#[tokio::test]
async fn unknown_length_bridge_text_only_charges_blobs() -> Result<()> {
    use sc_protocol::INLINE_LIMIT;
    let tmp = tempfile::tempdir()?;
    let server = run_server(tmp.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let router = sync(&server);
    let owner = pair(
        &router,
        &server.pairing_uri(&server.address.to_string()).await?,
    )
    .await?;
    let issue = Request::post("/v1/devices/bridge-token").body(Body::empty())?;
    let bridge = data(api(&router, &owner.token, issue).await).await?;
    let mut token = [0; 32];
    hex::decode_to_slice(
        bridge["token"].as_str().context("bridge token")?,
        &mut token,
    )?;
    let db = sc_storage::open(&server.app.db_path)?;
    db.execute("UPDATE accounts SET quota_bytes=0", [])?;
    let post = |body| {
        Request::post("/bridge/v1/clipboard")
            .header(header::CONTENT_TYPE, "text/plain")
            .body(body)
    };
    let current = || Request::get("/bridge/v1/current?format=raw").body(Body::empty());
    let text = "t".repeat(INLINE_LIMIT);
    let inline = Body::from_stream(stream::iter([
        Ok::<_, io::Error>("t".to_owned()),
        Ok(text[1..].to_owned()),
    ]));
    assert_eq!(
        api(&router, &token, post(inline)?).await.status(),
        Status::NO_CONTENT
    );
    let reply = api(&router, &token, current()?).await;
    assert_eq!(to_bytes(reply.into_body(), INLINE_LIMIT).await?, text);
    assert_eq!(
        db.query_row("SELECT count(*) FROM blobs", [], |r| r.get::<_, i64>(0))?,
        0
    );

    let oversized = Body::from_stream(
        stream::iter([Ok::<_, io::Error>(format!("{text}!"))]).chain(stream::pending()),
    );
    let response = timeout(
        Duration::from_secs(3),
        api(&router, &token, post(oversized)?),
    )
    .await?;
    assert_eq!(response.status(), Status::INSUFFICIENT_STORAGE);
    assert_eq!(
        db.query_row("SELECT count(*) FROM reservations", [], |r| r
            .get::<_, i64>(0))?,
        0
    );

    let large = format!("{text}abcdef");
    db.execute("UPDATE accounts SET quota_bytes=?", [large.len() as i64])?;
    // The bridge discovers the digest after reservation. A deleting object
    // forces begin_upload to fail before the CAS writer takes the ticket.
    let id = BlobId::digest(large.as_bytes());
    db.execute("INSERT INTO blobs VALUES(?,2,0)", [id.0])?;
    assert_eq!(
        api(&router, &token, post(Body::from(large.clone()))?)
            .await
            .status(),
        Status::SERVICE_UNAVAILABLE
    );
    wait_for_release(&db).await?;
    db.execute("DELETE FROM blobs WHERE blob_id=?", [id.0])?;

    // The first frame crosses the inline boundary and the second completes it.
    let body = Body::from_stream(stream::iter([
        Ok::<_, io::Error>(format!("{text}abc")),
        Ok("def".to_owned()),
    ]));
    assert_eq!(
        api(&router, &token, post(body)?).await.status(),
        Status::NO_CONTENT
    );
    let reply = api(&router, &token, current()?).await;
    assert_eq!(to_bytes(reply.into_body(), large.len()).await?, large);
    assert_eq!(quota::logical(&db, 1)?, large.len() as i64);
    server.shutdown().await
}

#[tokio::test]
async fn snapshot_creation_rechecks_the_authenticated_principal() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let server = run_server(tmp.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let device = pair(
        &sync(&server),
        &server.pairing_uri(&server.address.to_string()).await?,
    )
    .await?;
    let peer = Principal {
        account_id: 1,
        space: server.app.space,
        id: device.device_id,
        permissions: Permissions::Manager,
        key_epoch: None,
    };
    let db = sc_storage::open(&server.app.db_path)?;
    // The request passed authentication before the account or device changed.
    for change in [
        "UPDATE accounts SET disabled=1",
        "UPDATE accounts SET disabled=0; UPDATE devices SET revoked_at=1",
        "DELETE FROM pairing_codes; DELETE FROM devices; DELETE FROM spaces; DELETE FROM accounts",
    ] {
        db.execute_batch(change)?;
        let result =
            snapshots::create(axum::extract::State(server.app.clone()), Extension(peer)).await;
        assert_eq!(result.err(), Some(Status::UNAUTHORIZED));
        assert_eq!(
            db.query_row("SELECT count(*) FROM snapshot_leases", [], |r| r
                .get::<_, i64>(0))?,
            0
        );
    }
    server.shutdown().await
}

#[tokio::test]
async fn transactional_quota_blocks_before_read_and_charges_each_space() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("server");
    let bind = "127.0.0.1:0".parse()?;
    let server = start(&root, bind, None, false, Some(8), push::Push::default()).await?;
    let router = sync(&server);
    let db = sc_storage::open(&server.app.db_path)?;
    let a = pair(
        &router,
        &server.pairing_uri(&server.address.to_string()).await?,
    )
    .await?;
    let b = pair(
        &router,
        &server.pairing_uri(&server.address.to_string()).await?,
    )
    .await?;
    let sid = SpaceId([7; 16]);
    db.execute_batch(
        "UPDATE accounts SET quota_bytes=4;
        INSERT INTO accounts(username,quota_bytes) VALUES('other',3);",
    )?;
    db.execute(
        "INSERT INTO spaces(space_id,account_id) VALUES(?,2)",
        [sid.0],
    )?;
    db.execute(
        "UPDATE devices SET space_id=? WHERE device_id=?",
        params![sid.0, b.device_id.0],
    )?;
    let id = BlobId::digest(b"data");
    let other = BlobId::digest(b"more");
    let status = Status::INSUFFICIENT_STORAGE;
    let (wake, ready) = tokio::sync::oneshot::channel();
    let (send, body) = tokio::sync::oneshot::channel::<Bytes>();
    let stalled = Body::from_stream(stream::once(async move {
        let _ = wake.send(());
        Ok::<_, io::Error>(body.await.expect("send bytes"))
    }));
    let r = router.clone();
    let first = tokio::spawn(async move {
        api(&r, &a.token, put(id, 4, stalled).expect("PUT"))
            .await
            .status()
    });
    timeout(Duration::from_secs(3), ready).await??;
    assert_eq!(
        api(&router, &a.token, put(other, 4, unread())?)
            .await
            .status(),
        status
    );
    send.send(Bytes::from_static(b"data")).expect("waiting");
    assert_eq!(first.await?, Status::NO_CONTENT);
    let path = format!("/v1/blobs/{}", hex::encode(id.0));
    assert_eq!(
        api(&router, &b.token, Request::get(&path).body(Body::empty())?)
            .await
            .status(),
        Status::NOT_FOUND
    );
    for blob in [id, other] {
        assert_eq!(
            api(&router, &b.token, put(blob, 4, unread())?)
                .await
                .status(),
            status
        );
    }
    db.execute("UPDATE accounts SET quota_bytes=12 WHERE account_id=2", [])?;
    assert_eq!(
        api(&router, &b.token, put(id, 4, Body::from("data"))?)
            .await
            .status(),
        Status::NO_CONTENT
    );
    assert_eq!(
        (
            quota::logical(&db, 1)?,
            quota::logical(&db, 2)?,
            quota::physical(&db)?
        ),
        (4, 4, 4)
    );
    assert_eq!(
        api(&router, &b.token, put(other, 4, Body::from("oops"))?)
            .await
            .status(),
        Status::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        api(&router, &b.token, put(other, 4, Body::from("more"))?)
            .await
            .status(),
        Status::NO_CONTENT
    );
    assert_eq!(quota::physical(&db)?, 8);
    db.execute("UPDATE accounts SET quota_bytes=NULL", [])?;
    // No instance-quota probe can tell a foreign digest from a new digest.
    for blob in [other, BlobId::digest(b"test")] {
        assert_eq!(
            api(&router, &a.token, put(blob, 4, unread())?)
                .await
                .status(),
            status
        );
    }
    assert_eq!(
        db.query_row("SELECT count(*) FROM reservations", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    db.execute(
        "INSERT INTO reservations(device_id,bytes,expires_at) VALUES(?,123,?)",
        params![a.device_id.0, now_ms() / 1000 + 120],
    )?;
    db.execute("UPDATE blob_sizes SET bytes=0", [])?;
    server.shutdown().await?;
    let server = run_server(&root, bind).await?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM reservations", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    assert_eq!(quota::physical(&db)?, 8);
    assert_eq!(
        api(
            &sync(&server),
            &a.token,
            Request::get(&path).body(Body::empty())?
        )
        .await
        .status(),
        Status::OK
    );
    server.shutdown().await
}

#[tokio::test]
async fn resumable_quota_recovery_expiry_and_revocation() -> Result<()> {
    use sc_protocol::{UploadPlan, UploadRequest};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("server");
    let bind = "127.0.0.1:0".parse()?;
    let server = run_server(&root, bind).await?;
    let r = sync(&server);
    let a = pair(&r, &server.pairing_uri(&server.address.to_string()).await?).await?;
    let db = sc_storage::open(&server.app.db_path)?;
    let data = vec![1u8; CHUNK_SIZE as usize];
    let size = 2 * CHUNK_SIZE + 1;
    let manifest = ChunkManifest::new(
        size,
        vec![BlobId::digest(&data), BlobId([2; 32]), BlobId::digest(b"x")],
    )?;
    let request = sc_protocol::UploadRequest {
        blob_id: BlobId([9; 32]),
        manifest,
    };
    let post = |req: &UploadRequest| -> Result<_> {
        Ok(Request::post("/v1/uploads").body(Body::from(req.encode()?))?)
    };
    let set = |n: u64| db.execute("UPDATE accounts SET quota_bytes=?", [n as i64]);
    let reserved = || {
        db.query_row("SELECT coalesce(sum(bytes),0) FROM reservations", [], |r| {
            r.get::<_, i64>(0)
        })
    };
    set(size - 1)?;
    assert_eq!(
        api(&r, &a.token, post(&request)?).await.status(),
        Status::INSUFFICIENT_STORAGE
    );
    assert_eq!(reserved()?, 0);
    set(size)?;
    let plan = api(&r, &a.token, post(&request)?).await;
    assert_eq!(plan.status(), Status::OK);
    let plan = UploadPlan::decode(&to_bytes(plan.into_body(), 4096).await?)?;
    let url = format!("/v1/uploads/{}/chunks/0", hex::encode(plan.upload_id));
    assert_eq!(reserved()?, size as i64);
    set(size - 1)?;
    assert_eq!(
        api(&r, &a.token, Request::put(&url).body(unread())?)
            .await
            .status(),
        Status::INSUFFICIENT_STORAGE
    );
    set(size)?;
    assert_eq!(
        api(&r, &a.token, Request::put(&url).body(Body::from(data))?)
            .await
            .status(),
        Status::NO_CONTENT
    );
    assert_eq!(reserved()?, (size - CHUNK_SIZE) as i64);
    assert_eq!(quota::logical(&db, 1)?, CHUNK_SIZE as i64);
    server.shutdown().await?;
    let server = run_server(&root, bind).await?;
    let r = sync(&server);
    assert_eq!(reserved()?, (size - CHUNK_SIZE) as i64);
    db.execute("UPDATE uploads SET expires_at=0", [])?;
    server.collect_garbage().await?;
    assert_eq!(reserved()?, 0);
    assert_eq!(
        api(&r, &a.token, post(&request)?).await.status(),
        Status::OK
    );
    assert!(reserved()? > 0);
    // A second declaration supersedes the old session while its final chunk
    // is on the wire. The old zero-byte ticket must not publish a new grant.
    let previous = db.query_row("SELECT upload_id FROM uploads", [], |r| {
        r.get::<_, [u8; 16]>(0)
    })?;
    let (begin, started) = tokio::sync::oneshot::channel();
    let (release, waiting) = tokio::sync::oneshot::channel();
    let delayed = Body::from_stream(stream::once(async move {
        let _ = begin.send(());
        waiting.await.expect("release final chunk");
        Ok::<_, io::Error>(Bytes::from_static(b"x"))
    }));
    let old =
        Request::put(format!("/v1/uploads/{}/chunks/2", hex::encode(previous))).body(delayed)?;
    let clone = r.clone();
    let inflight = tokio::spawn(async move { api(&clone, &a.token, old).await.status() });
    timeout(Duration::from_secs(3), started).await??;
    assert_eq!(
        api(&r, &a.token, post(&request)?).await.status(),
        Status::OK
    );
    release.send(()).expect("old request still open");
    assert_eq!(inflight.await?, Status::CONFLICT);
    assert!(!crate::db::sealed(
        &db,
        server.app.space,
        BlobId::digest(b"x")
    )?);
    assert_eq!(reserved()?, (size - CHUNK_SIZE) as i64);
    let revoke = format!("/v1/devices/{}/revoke", hex::encode(a.device_id.0));
    assert_eq!(
        api(&r, &a.token, Request::post(revoke).body(Body::empty())?)
            .await
            .status(),
        Status::NO_CONTENT
    );
    assert_eq!(reserved()?, 0);
    server.shutdown().await
}

#[tokio::test]
async fn encrypted_web_revocation_only_removes_pending_members() -> Result<()> {
    use sc_protocol::encrypted::Identity;
    let tmp = tempfile::tempdir()?;
    let server = run_encrypted(tmp.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let router = sync(&server);
    let db = sc_storage::open(&server.app.db_path)?;
    let join = async |n: u8| {
        let uri = server.pairing_uri(&server.address.to_string()).await?;
        let invitation = PairingUri::parse(&uri)?;
        pair_device(
            &router,
            PairRequest {
                space_id: invitation.space_id,
                code: invitation.token,
                name: "phone".into(),
                identity: Some(Identity {
                    signing: [n; 32],
                    exchange: [n + 1; 32],
                }),
                recovery: (n == 1).then_some([42; 32]),
            },
        )
        .await
    };
    let owner = join(1).await?;
    let member = join(2).await?;
    let pending = join(3).await?;
    db.execute(
        "UPDATE device_keys SET approved=1 WHERE device_id=?",
        [member.device_id.0],
    )?;
    let (mut browser, token) = Browser::local(&server).await?;
    browser
        .write("POST", "/login", json!({"token":token}))
        .await?;
    let session = browser.get().await?;
    let space = session["spaces"][0]["id"]
        .as_str()
        .context("encrypted space")?;
    for (device, expected) in [
        (&owner, Status::CONFLICT),
        (&member, Status::CONFLICT),
        (&pending, Status::NO_CONTENT),
    ] {
        // A pending device may still poll the roster until revoked.
        let roster = || Request::get("/v1/epochs").body(Body::empty());
        assert_eq!(
            api(&router, &device.token, roster()?).await.status(),
            Status::OK
        );
        let path = format!(
            "/spaces/{space}/devices/{}/revoke",
            hex::encode(device.device_id.0)
        );
        browser.send("POST", &path, Value::Null, expected).await?;
        let status = api(&router, &device.token, roster()?).await.status();
        assert_eq!(
            status,
            if expected == Status::CONFLICT {
                Status::OK
            } else {
                Status::UNAUTHORIZED
            }
        );
    }
    assert_eq!(
        db.query_row(
            "SELECT device_id FROM devices WHERE revoked_at IS NOT NULL",
            [],
            |r| r.get::<_, [u8; 16]>(0)
        )?,
        pending.device_id.0
    );
    server.shutdown().await
}

#[tokio::test]
async fn encrypted_retention_and_device_purge_release_only_owned_roots() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let server = run_encrypted(tmp.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let router = sync(&server);
    let db = sc_storage::open(&server.app.db_path)?;
    let sid = server.app.space;
    let device = PairResponse {
        device_id: DeviceId([9; 16]),
        token: [13; 32],
    };
    db.execute(
        "INSERT INTO devices VALUES(?,?,'encrypted',?,NULL)",
        params![
            device.device_id.0,
            sid.0,
            blake3::hash(&device.token).as_bytes()
        ],
    )?;
    db.execute(
        "INSERT INTO device_keys VALUES(?,zeroblob(32),zeroblob(32),1)",
        [device.device_id.0],
    )?;
    db.execute("UPDATE spaces SET key_epoch=1", [])?;
    let cap = data(
        api(
            &router,
            &device.token,
            Request::get("/v1/capabilities").body(Body::empty())?,
        )
        .await,
    )
    .await?;
    assert_eq!(cap["can_manage"], false);
    for key in ["encrypted", "can_purge", "policy"] {
        assert_eq!(cap[key], true);
    }
    let (mut admin, token) = Browser::local(&server).await?;
    admin
        .write("POST", "/login", json!({"token":token}))
        .await?;
    let session = admin.get().await?;
    let sid_hex = hex::encode(sid.0);
    assert_eq!(session["spaces"][0]["mode"], "encrypted");
    let mut policy = session["spaces"][0]["policy"].clone();
    assert!(policy.is_object());
    policy["max_items"] = json!(2);
    admin
        .write("PUT", &format!("/spaces/{sid_hex}/policy"), policy)
        .await?;
    admin
        .send(
            "POST",
            &format!("/spaces/{sid_hex}/bridge-token"),
            Value::Null,
            Status::FORBIDDEN,
        )
        .await?;
    let view = data(
        api(
            &router,
            &device.token,
            Request::get("/v1/policy").body(Body::empty())?,
        )
        .await,
    )
    .await?;
    assert_eq!(view["max_items"], 2);
    let mut socket = connect(&server, &device, sid, SpaceMode::Encrypted).await?;
    let bytes = b"opaque bytes";
    let blob = BlobId::digest(bytes);
    let path = format!("/v1/cipher/blobs/{}", hex::encode(blob.0));
    let upload = Request::put(&path)
        .header("x-key-epoch", "1")
        .body(Body::from(bytes.as_slice()))?;
    assert_eq!(
        api(&router, &device.token, upload).await.status(),
        Status::NO_CONTENT
    );
    let append = |n: u8| Msg::AppendEncrypted {
        envelope: Envelope {
            op: OpId([n; 16]),
            epoch: 1,
            object: Some((CiphertextObjectId(blob.0), bytes.len() as u64)),
            ciphertext: vec![n; 120],
        },
        client_ts_ms: now_ms(),
        is_live: n == 1,
    };
    for n in 1..=3 {
        assert!(matches!(
            exchange(&mut socket, append(n)).await?,
            Msg::AppendAck { .. }
        ));
    }
    let mut changes = server.app.changes.subscribe();
    server.maintain_at(now_ms()).await?;
    let (_, _, _, frame) = changes.try_recv()?;
    assert!(
        matches!(Msg::decode(&frame)?,Msg::Changes{events,..} if events.len()==1 && events[0].meta.deleted && events[0].encrypted.is_none())
    );
    timeout(Duration::from_secs(3), socket.next())
        .await?
        .context("retention broadcast")??;
    let head = Envelope::id_for(OpId([1; 16]));
    let count = || {
        db.query_row("SELECT count(*) FROM server_items", [], |r| {
            r.get::<_, i64>(0)
        })
    };
    assert_eq!(count()?, 2);
    assert_eq!(quota::logical(&db, 1)?, bytes.len() as i64);
    server.maintain_at(now_ms() + 91 * 86_400_000).await?;
    assert_eq!(count()?, 1);
    assert_eq!(
        db.query_row("SELECT item_id FROM server_items", [], |r| r
            .get::<_, [u8; 32]>(0))?,
        head.0
    );
    timeout(Duration::from_secs(3), socket.next())
        .await?
        .context("age broadcast")??;
    assert!(matches!(
        exchange(
            &mut socket,
            Msg::PurgeItems {
                item_ids: vec![head]
            }
        )
        .await?,
        Msg::PurgeAck { purged: 1, .. }
    ));
    assert_eq!(count()?, 0);
    assert_eq!(quota::logical(&db, 1)?, 0);
    assert_eq!(
        api(
            &router,
            &device.token,
            Request::get(&path).body(Body::empty())?
        )
        .await
        .status(),
        Status::NOT_FOUND
    );
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM blob_roots WHERE removed_seq IS NULL",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        0
    );
    assert!(matches!(
        exchange(
            &mut socket,
            Msg::SyncSince {
                space_epoch: SpaceEpoch(1),
                event_seq: EventSeq::ZERO
            }
        )
        .await?,
        Msg::SnapshotRequired { .. }
    ));
    assert!(matches!(
        exchange(&mut socket, append(1)).await?,
        Msg::AppendAck { .. }
    ));
    assert_eq!(count()?, 0);
    server.shutdown().await
}

#[tokio::test]
async fn upgrade_keeps_legacy_identity_credentials_and_cas_across_restarts() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("server");
    let bind = "127.0.0.1:0".parse()?;
    let server = run_server(&root, bind).await?;
    let pin = server.spki_sha256;
    let sid = server.app.space;
    let router = sync(&server);
    let device = pair(
        &router,
        &server.pairing_uri(&server.address.to_string()).await?,
    )
    .await?;
    let id = BlobId::digest(b"legacy");
    assert_eq!(
        api(&router, &device.token, put(id, 6, Body::from("legacy"))?)
            .await
            .status(),
        Status::NO_CONTENT
    );
    drop(router);
    server.shutdown().await?;
    let db = sc_storage::open(root.join("server.db"))?;
    // Restore the Wave 1 ownership and grant schema, preserving real credentials.
    db.execute_batch(
        "DROP TRIGGER revoke_access; DROP TRIGGER new_space_policy;
        DROP TABLE reservations; DROP TABLE push_tokens; DROP TABLE blob_sizes;
        DROP TABLE default_policy; ALTER TABLE blob_spaces DROP COLUMN expires_at;
        ALTER TABLE spaces DROP COLUMN account_id; DROP TABLE accounts;",
    )?;
    for _ in 0..2 {
        let server = run_server(&root, bind).await?;
        assert_eq!(server.spki_sha256, pin);
        assert_eq!(server.app.space, sid);
        let router = sync(&server);
        assert_eq!(quota::logical(&db, 1)?, 6);
        let req = Request::get(format!("/v1/blobs/{}", hex::encode(id.0))).body(Body::empty())?;
        let response = api(&router, &device.token, req).await;
        assert_eq!(to_bytes(response.into_body(), 16).await?, "legacy");
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM accounts WHERE role='admin'",
                [],
                |r| r.get::<_, i64>(0)
            )?,
            1
        );
        assert!(!db.prepare("PRAGMA foreign_key_check")?.exists([])?);
        server.shutdown().await?;
    }
    Ok(())
}
