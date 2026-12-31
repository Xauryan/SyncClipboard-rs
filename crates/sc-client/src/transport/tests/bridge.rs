use super::*;
use serde_json::Value;

async fn call(
    api: &Transport,
    auth: &str,
    path: &str,
    post: Option<(&str, &[u8])>,
) -> Result<Response<Incoming>> {
    let url = format!("https://{}{path}", api.credentials.endpoint);
    let (req, bytes) = match post {
        None => (Request::get(url), vec![]),
        Some((content, bytes)) => (
            Request::post(url).header(header::CONTENT_TYPE, content),
            bytes.to_vec(),
        ),
    };
    Ok(api
        .https
        .request(req.header(header::AUTHORIZATION, auth).body(body(bytes))?)
        .await?)
}

async fn json(response: Response<Incoming>) -> Result<Value> {
    assert_eq!(response.status(), StatusCode::OK);
    Ok(serde_json::from_slice(
        &response.into_body().collect().await?.to_bytes(),
    )?)
}

#[tokio::test]
async fn shortcuts_share_live_head_but_never_device_scope_or_encrypted_spaces() -> Result<()> {
    use crate::Client;
    let root = tempfile::tempdir()?;
    let dir = root.path().join("server");
    let server = run_server(&dir, "127.0.0.1:0".parse()?).await?;
    let uri = server.pairing_uri(&server.address.to_string()).await?;
    let creds = pair(&uri, "desktop").await?;
    let api = Transport::new(creds.clone())?;
    let mut desktop = Client::start(&root.path().join("desktop"), creds, Default::default())?;
    let _ = timeout(
        Duration::from_secs(3),
        desktop.status.wait_for(|s| s.online),
    )
    .await??;
    let issue = || api.request(Method::POST, "devices/bridge-token", body(vec![]));
    let token = json(issue().await?).await?;
    let auth = format!("Bearer {}", token["token"].as_str().context("token")?);
    let bridge = DeviceId(parse(token["device_id"].as_str().context("device")?)?);
    let current = "/bridge/v1/current";
    for path in [
        "/v1/devices",
        "/v1/invitations/00000000000000000000000000000000",
        "/v1/capabilities",
        "/v1/policy",
    ] {
        assert_eq!(
            call(&api, &auth, path, None).await?.status(),
            StatusCode::FORBIDDEN
        );
    }
    let write = "/bridge/v1/clipboard";
    assert_eq!(
        call(&api, &api.bearer(), current, None).await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(
            &api,
            &auth,
            "/v1/devices/bridge-token",
            Some(("text/plain", b""))
        )
        .await?
        .status(),
        StatusCode::FORBIDDEN
    );
    let web = Request::post(format!("https://{}{write}", server.address))
        .header(header::ORIGIN, "null")
        .header(header::AUTHORIZATION, &auth)
        .body(body(vec![]))?;
    assert_eq!(
        api.https.request(web).await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&api, &auth, write, Some(("image/png", b"not an image")))
            .await?
            .status(),
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let png = include_bytes!("../../../../../tests/4k.png");
    let text = "快捷指令 → WSS";
    for (mime, bytes) in [
        ("text/plain;charset=utf-8", text.as_bytes()),
        ("image/png", png.as_slice()),
        (
            "image/jpeg",
            include_bytes!("../../../../../tests/exif-p3.jpg").as_slice(),
        ),
    ] {
        let response = call(&api, &auth, write, Some((mime, bytes))).await?;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        timeout(Duration::from_secs(2), desktop.writes.changed()).await??;
        {
            let writes = desktop.writes.borrow_and_update();
            let clip = writes.as_ref().context("clipboard")?;
            if let Some(image) = &clip.image {
                assert_eq!(image.bytes.as_ref(), bytes);
            } else {
                assert_eq!(clip.text.as_bytes(), bytes);
            }
        }
        let raw = call(&api, &auth, "/bridge/v1/current?format=raw", None).await?;
        assert_eq!(raw.status(), StatusCode::OK);
        assert_eq!(raw.headers()[header::CONTENT_TYPE], mime);
        assert_eq!(&raw.into_body().collect().await?.to_bytes()[..], bytes);
        let summary = json(call(&api, &auth, current, None).await?).await?;
        assert_eq!(summary["mime"], mime);
        assert_eq!(
            summary["item_id"],
            hex::encode(desktop.status.borrow().head.context("head")?.0)
        );
        if mime.starts_with("image/") {
            let url = summary["attachment_url"].as_str().context("attachment")?;
            let image = call(&api, &auth, url, None).await?;
            assert_eq!(&image.into_body().collect().await?.to_bytes()[..], bytes);
        } else {
            assert_eq!(summary["text"], text);
        }
    }
    let orphan = BlobId::digest(b"orphan");
    api.request(
        Method::PUT,
        &format!("blobs/{}", hex::encode(orphan.0)),
        body(b"orphan".to_vec()),
    )
    .await?;
    let attachment = format!("/bridge/v1/attachments/{}", hex::encode(orphan.0));
    assert_eq!(
        call(&api, &auth, &attachment, None).await?.status(),
        StatusCode::NOT_FOUND
    );
    let db = rusqlite::Connection::open(dir.join("server.db"))?;
    db.execute("UPDATE spaces SET space_mode=1", [])?;
    assert_eq!(issue().await?.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        call(&api, &auth, current, None).await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&api, &auth, &attachment, None).await?.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        call(&api, &auth, write, Some(("text/plain", b"blocked")))
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    db.execute("UPDATE spaces SET space_mode=0", [])?;
    api.revoke(bridge).await?;
    assert_eq!(
        call(&api, &auth, current, None).await?.status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM server_events", [], |r| r
            .get::<_, i64>(0))?,
        3
    );
    Ok(())
}
