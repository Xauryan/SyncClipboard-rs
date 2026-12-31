use super::*;
use anyhow::Context;
use axum::body::{Body, to_bytes};
use std::net::IpAddr;
use tower::ServiceExt;

#[tokio::test]
async fn listener_isolation_secure_cookie_and_write_guards() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let server = crate::run_server(tmp.path().join("server"), "127.0.0.1:0".parse()?).await?;
    assert!(
        Listener::bind("0.0.0.0:0".parse()?, None, false)
            .await
            .is_err()
    );
    let listener = Listener::bind("127.0.0.1:0".parse()?, None, true).await?;
    let address = listener.socket.local_addr()?;
    let web = routes(Arc::new(Web {
        cookie_key: [43; 32],
        address,
        app: server.app.clone(),
        secure: true,
        proxy: true,
        once: Mutex::new(None),
        attempts: Mutex::default(),
    }))
    .layer(Extension(IpAddr::from([127, 0, 0, 1])));
    let sync = crate::integration::sync(&server);
    let host = "control.example.test";
    let origin = "https://control.example.test";
    for (path, mime) in [
        ("/", "text/html"),
        ("/app.css", "text/css"),
        ("/app.js", "text/javascript"),
    ] {
        let req = || {
            axum::http::Request::get(path)
                .header(header::HOST, host)
                .body(Body::empty())
        };
        let res = web.clone().oneshot(req()?).await?;
        assert!(
            res.headers()[header::CONTENT_TYPE]
                .to_str()?
                .starts_with(mime)
        );
        assert!(
            res.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()?
                .contains("frame-ancestors 'none'")
        );
        assert_eq!(res.headers()[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(res.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert_eq!(res.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            sync.clone().oneshot(req()?).await?.status(),
            Status::NOT_FOUND
        );
    }
    for path in ["/", "/api/web/session", "/v1/connect", "/v1/devices/pair"] {
        let req = axum::http::Request::get(path)
            .header(header::ORIGIN, origin)
            .body(Body::empty())?;
        let response = sync.clone().oneshot(req).await?;
        assert_eq!(response.status(), Status::FORBIDDEN, "sync {path}");
        assert!(!response.headers().contains_key(header::SET_COOKIE));
    }
    let req = |url| {
        axum::http::Request::get(url)
            .header(header::HOST, host)
            .body(Body::empty())
    };
    assert_eq!(
        web.clone()
            .oneshot(req("/v1/capabilities")?)
            .await?
            .status(),
        Status::NOT_FOUND
    );
    assert_eq!(
        sync.oneshot(req("/api/web/session")?).await?.status(),
        Status::NOT_FOUND
    );
    let response = web.clone().oneshot(req("/api/web/session")?).await?;
    let cookie = response.headers()[header::SET_COOKIE].to_str()?.to_owned();
    assert!(cookie.ends_with("HttpOnly; SameSite=Strict; Secure"));
    let session: Value = serde_json::from_slice(&to_bytes(response.into_body(), 4096).await?)?;
    let csrf = session["csrf"].as_str().context("csrf")?;
    for (from, marker, key) in [
        (None, "1", csrf),
        (Some("null"), "1", csrf),
        (Some("http://control.example.test"), "1", csrf),
        (Some("https://other.test"), "1", csrf),
        (Some(origin), "0", csrf),
        (Some(origin), "1", "wrong"),
    ] {
        let mut req = axum::http::Request::post("/api/web/login")
            .header(header::HOST, host)
            .header(header::COOKIE, &cookie)
            .header("x-sc-web", marker)
            .header("x-csrf-token", key);
        if let Some(value) = from {
            req = req.header(header::ORIGIN, value);
        }
        let response = web.clone().oneshot(req.body(Body::empty())?).await?;
        assert_eq!(response.status(), Status::FORBIDDEN);
    }
    let req = axum::http::Request::post("/api/web/logout")
        .header(header::HOST, host)
        .header(header::COOKIE, &cookie)
        .header("x-sc-web", "1")
        .header("x-csrf-token", csrf)
        .header(header::ORIGIN, origin)
        .body(Body::empty())?;
    assert_eq!(web.oneshot(req).await?.status(), Status::NO_CONTENT);
    server.shutdown().await
}
