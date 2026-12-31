use super::*;
use crate::{
    integration::{api, connect, exchange, pair, sync},
    push::{Push, dispatch},
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::HeaderMap,
    routing::post,
};
use ring::signature::{KeyPair, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
use sc_model::{ClipItem, FcmClientConfig, Mime, OpId, Payload, Representation, SpaceMode};
use sc_protocol::{PairResponse, WireMessage as Msg};
use std::collections::HashMap;
use tokio::{
    net::TcpListener,
    sync::{mpsc, oneshot},
};
use tokio_util::sync::CancellationToken;

struct Call {
    url: String,
    headers: HeaderMap,
    body: Bytes,
    reply: oneshot::Sender<(Status, String)>,
}
struct Mock {
    origin: String,
    rx: mpsc::Receiver<Call>,
    stop: CancellationToken,
}
impl Drop for Mock {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
impl Mock {
    async fn listen(version: &'static rustls::SupportedProtocolVersion) -> Result<(Self, Https)> {
        let identity = rcgen::generate_simple_self_signed(vec!["localhost".into()])?;
        let key = PrivatePkcs8KeyDer::from(identity.signing_key.serialize_der());
        let cert = identity.cert.der().clone();
        let mut roots = RootCertStore::empty();
        roots.add(cert.clone())?;
        #[expect(deprecated, reason = "same ring provider as the server")]
        let config = rustls::ServerConfig::builder_with_provider(
            rustls::crypto::ring::default_provider().into(),
        )
        .with_protocol_versions(&[version])?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key.into())?;
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let socket = TcpListener::bind("127.0.0.1:0").await?;
        let origin = format!("https://localhost:{}", socket.local_addr()?.port());
        let (tx, rx) = mpsc::channel(8);
        let routes =
            Router::new().fallback(post(move |uri: Uri, headers: HeaderMap, body: Bytes| {
                let tx = tx.clone();
                async move {
                    let (reply, answer) = oneshot::channel();
                    tx.send(Call {
                        url: uri.to_string(),
                        headers,
                        body,
                        reply,
                    })
                    .await
                    .expect("mock waiting");
                    answer.await.expect("mock response")
                }
            }));
        let stop = CancellationToken::new();
        tokio::spawn(crate::serve(socket, Some(acceptor), routes, stop.clone()));
        Ok((Self { origin, rx, stop }, Https::new(roots)?))
    }
    async fn next(&mut self) -> Result<Call> {
        timeout(Duration::from_secs(5), self.rx.recv())
            .await?
            .context("expected HTTPS request")
    }
}

#[tokio::test]
async fn direct_signs_jwt_refreshes_once_and_recognizes_only_unregistered() -> Result<()> {
    let (mut mock, http) = Mock::listen(&rustls::version::TLS13).await?;
    // Synthetic test-only key, generated offline. It has no associated account.
    let account = ServiceAccount {
        project_id: "demo-fcm".into(),
        private_key_id: "kid".into(),
        private_key: format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            base64::engine::general_purpose::STANDARD.encode(include_bytes!("test-key.pk8"))
        ),
        client_email: "sender@example.test".into(),
    };
    let mut direct = FcmDirect::new(account, http)?;
    assert_eq!(
        direct.endpoint.to_string(),
        "https://fcm.googleapis.com/v1/projects/demo-fcm/messages:send"
    );
    let public = direct.key.public_key().as_ref().to_vec();
    direct.endpoint = format!("{}/v1/projects/demo-fcm/messages:send", mock.origin).parse()?;
    direct.oauth = format!("{}/token", mock.origin).parse()?;
    let provider = PushProvider::Direct(Box::new(direct));
    let run = tokio::spawn(async move {
        assert_eq!(provider.wake("device.1").await?, Delivery::Accepted);
        assert!(provider.wake("device.1").await.is_err());
        assert_eq!(provider.wake("device.1").await?, Delivery::Unregistered);
        Ok::<_, anyhow::Error>(())
    });
    for (i, status) in [
        Status::UNAUTHORIZED,
        Status::OK,
        Status::NOT_FOUND,
        Status::NOT_FOUND,
    ]
    .into_iter()
    .enumerate()
    {
        if i < 2 {
            let auth = mock.next().await?;
            assert_eq!(auth.url, "/token");
            assert!(!auth.headers.contains_key(header::AUTHORIZATION));
            assert_eq!(
                auth.headers[header::CONTENT_TYPE],
                "application/x-www-form-urlencoded"
            );
            let jwt = std::str::from_utf8(&auth.body)?
                .strip_prefix(
                    "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion=",
                )
                .context("assertion")?;
            let (input, signature) = jwt.rsplit_once('.').context("signature")?;
            UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, &public)
                .verify(input.as_bytes(), &URL_SAFE_NO_PAD.decode(signature)?)
                .expect("valid RS256 signature");
            let (header, claims) = input.split_once('.').context("JWT")?;
            assert_eq!(
                serde_json::from_slice::<Value>(&URL_SAFE_NO_PAD.decode(header)?)?,
                json!({"alg":"RS256","kid":"kid","typ":"JWT"})
            );
            let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims)?)?;
            assert_eq!(claims["iss"], "sender@example.test");
            assert_eq!(claims["aud"], OAUTH);
            assert_eq!(claims["scope"], SCOPE);
            assert_eq!(
                claims["exp"].as_i64().context("exp")? - claims["iat"].as_i64().context("iat")?,
                3600
            );
            auth.reply
                .send((
                    Status::OK,
                    json!({"access_token":format!("access-{i}"),"expires_in":3600}).to_string(),
                ))
                .expect("oauth");
        }
        let req = mock.next().await?;
        assert_eq!(req.url, "/v1/projects/demo-fcm/messages:send");
        assert_eq!(
            req.headers[header::AUTHORIZATION],
            format!("Bearer access-{}", i.min(1))
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&req.body)?,
            json!({"message":{"token":"device.1","data":{"type":"sync","v":"1"},"android":{"priority":"HIGH","ttl":"60s","collapse_key":"sc_sync"}}})
        );
        let body = if i == 3 {
            json!({"error":{"details":[{"errorCode":"UNREGISTERED"}]}})
        } else {
            json!({})
        };
        req.reply.send((status, body.to_string())).expect("reply");
    }
    run.await??;
    Ok(())
}

async fn register(router: &Router, peer: &PairResponse, token: &str, status: Status) -> Result<()> {
    let body = json!({"token":token,"fid":"test_FID-1"}).to_string();
    let req = Request::put("/v1/devices/push-token")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))?;
    assert_eq!(api(router, &peer.token, req).await.status(), status);
    Ok(())
}

#[tokio::test]
async fn relay_wss_suppression_debounce_and_exact_token_cleanup() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (mut mock, http) = Mock::listen(&rustls::version::TLS12).await?;
    for url in [
        "http://localhost",
        "https://relay.test/path",
        "https://relay.test/?secret=1",
        "https://user@relay.test",
    ] {
        assert!(FcmRelay::new(url, "secret".into(), Https::public()?).is_err());
    }
    let provider = PushProvider::Relay(FcmRelay::new(&mock.origin, "relay-test".into(), http)?);
    let mut push = Push::default();
    let config = FcmClientConfig {
        project_id: "example".into(),
        application_id: "app".into(),
        api_key: "public".into(),
        gcm_sender_id: "123".into(),
    };
    push.config = Some(config.clone());
    let server = crate::start(
        tmp.path().join("server"),
        "127.0.0.1:0".parse()?,
        None,
        false,
        None,
        push,
    )
    .await?;
    let server_app = &server.app;
    let sid = server_app.space;
    let db = sc_storage::open(&server_app.db_path)?;
    let r = sync(&server);
    let ep = server.address.to_string();
    let source = pair(&r, &server.pairing_uri(&ep).await?).await?;
    let online = pair(&r, &server.pairing_uri(&ep).await?).await?;
    let target = pair(&r, &server.pairing_uri(&ep).await?).await?;
    let cap = api(
        &r,
        &source.token,
        Request::get("/v1/capabilities").body(Body::empty())?,
    )
    .await;
    let value: Value = serde_json::from_slice(&to_bytes(cap.into_body(), 4096).await?)?;
    assert_eq!(value["fcm"], json!(config));
    for bad in ["", "token with spaces", "a/b", &"A".repeat(2049)] {
        register(&r, &source, bad, Status::BAD_REQUEST).await?;
    }
    register(&r, &source, "source", Status::NO_CONTENT).await?;
    register(&r, &online, "online", Status::NO_CONTENT).await?;
    register(
        &r,
        &target,
        "abc123:APA91b-Example_token",
        Status::NO_CONTENT,
    )
    .await?;
    let _online = connect(&server, &online, sid, SpaceMode::Plain).await?;
    let mut writer = connect(&server, &source, sid, SpaceMode::Plain).await?;
    let (tx, mut events) = mpsc::channel(8);
    server_app.push.queue.set(tx).expect("queue");
    let append = || Msg::AppendClip {
        op_id: OpId([4; 16]),
        client_ts_ms: now_ms(),
        is_live: true,
        item: ClipItem {
            representations: vec![Representation {
                mime: Mime::Text,
                payload: Payload::Inline(b"secret".to_vec()),
            }],
            title: None,
            tags: vec![],
        },
    };
    let Msg::AppendAck {
        head_item_id: Some(item),
        ..
    } = exchange(&mut writer, append()).await?
    else {
        anyhow::bail!("append")
    };
    assert_eq!(events.try_recv()?, (sid, source.device_id));
    exchange(&mut writer, append()).await?;
    exchange(
        &mut writer,
        Msg::PurgeItems {
            item_ids: vec![item],
        },
    )
    .await?;
    assert!(events.try_recv().is_err());
    let mut recent = HashMap::new();
    // The only offline registration is itself the source. It must be
    // excluded even though the WSS presence filter would not exclude it.
    timeout(
        Duration::from_secs(3),
        dispatch(server_app, &provider, sid, target.device_id, &mut recent),
    )
    .await??;
    assert!(recent.is_empty() && mock.rx.try_recv().is_err());
    let send = dispatch(server_app, &provider, sid, source.device_id, &mut recent);
    let answer = async {
        let call = mock.next().await?;
        assert_eq!(call.url, "/v1/wake");
        assert_eq!(call.headers[header::AUTHORIZATION], "Bearer relay-test");
        assert_eq!(call.headers[header::CONTENT_TYPE], "application/json");
        assert_eq!(
            serde_json::from_slice::<Value>(&call.body)?,
            json!({"token":"abc123:APA91b-Example_token"})
        );
        register(&r, &target, "refreshed", Status::NO_CONTENT).await?;
        call.reply.send((Status::GONE, String::new())).expect("410");
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(5), async {
        tokio::try_join!(send, answer)
    })
    .await??;
    assert_eq!(
        recent.keys().copied().collect::<Vec<_>>(),
        vec![target.device_id]
    );
    let stored = || {
        db.query_row(
            "SELECT count(*) FROM push_tokens WHERE device_id=? AND token='refreshed'",
            [target.device_id.0],
            |r| r.get::<_, i64>(0),
        )
    };
    assert_eq!(stored()?, 1);
    timeout(
        Duration::from_secs(3),
        dispatch(server_app, &provider, sid, source.device_id, &mut recent),
    )
    .await??;
    assert!(mock.rx.try_recv().is_err());
    recent.clear();
    let answer = async {
        let call = mock.next().await?;
        assert_eq!(
            serde_json::from_slice::<Value>(&call.body)?,
            json!({"token":"refreshed"})
        );
        call.reply.send((Status::GONE, String::new())).expect("410");
        Ok::<_, anyhow::Error>(())
    };
    tokio::try_join!(
        dispatch(server_app, &provider, sid, source.device_id, &mut recent),
        answer
    )?;
    assert_eq!(stored()?, 0);
    let unregister = Request::delete("/v1/devices/push-token").body(Body::empty())?;
    assert_eq!(
        api(&r, &source.token, unregister).await.status(),
        Status::NO_CONTENT
    );
    let revoke = Request::delete(format!("/v1/devices/{}", hex::encode(online.device_id.0)))
        .body(Body::empty())?;
    assert_eq!(
        api(&r, &source.token, revoke).await.status(),
        Status::NO_CONTENT
    );
    register(&r, &online, "new", Status::UNAUTHORIZED).await?;
    assert_eq!(
        db.query_row("SELECT count(*) FROM push_tokens", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    server.shutdown().await
}
