#![cfg(target_os = "linux")]

use anyhow::{Context, Result, ensure};
use sc_core::{Image, Write};
use sc_model::Mime;
use scd::clipboard::ClipboardPort;
use scd::clipboard::Read;
use tokio::time::{Duration, timeout};

async fn port() -> Result<ClipboardPort> {
    let mut port = ClipboardPort::open(false);
    let name = port.capability.wait_for(|s| s != "starting").await?.clone();
    ensure!(!name.starts_with("limited"), "{name}");
    eprintln!("native backend: {name}");
    Ok(port)
}

/// Operates on the active selection. Only run in a disposable display.
#[tokio::test]
#[ignore = "requires a dedicated Xvfb or headless Wayland compositor"]
async fn native_roundtrip() -> Result<()> {
    let mut a = port().await?;
    let mut b = port().await?;
    for (i, text) in [
        "短文本 🌍".to_string(),
        "大文本 🖥".repeat(18000),
        "back".into(),
    ]
    .into_iter()
    .enumerate()
    {
        let (sender, receiver) = if i % 2 == 0 {
            (&mut a, &mut b)
        } else {
            (&mut b, &mut a)
        };
        sender
            .writes
            .send(Write {
                file: None,
                text: text.clone(),
                receipt: 1,
                activated: false,
                image: None,
                html: None,
            })
            .await?;
        let copied = timeout(Duration::from_secs(4), receiver.reads.recv())
            .await?
            .context("backend stopped")?;
        let Read::Text(copied) = copied else {
            anyhow::bail!("expected text")
        };
        assert_eq!(text, copied);
    }
    let png = include_bytes!("../../../tests/4k.png");
    assert!(png.len() > 65536);
    b.writes
        .send(Write {
            file: None,
            receipt: 2,
            activated: false,
            text: String::new(),
            image: Some(Image {
                mime: Mime::Png,
                bytes: png.as_slice().into(),
            }),
            html: None,
        })
        .await?;
    let Some(Read::Image(image)) = timeout(Duration::from_secs(5), a.reads.recv()).await? else {
        anyhow::bail!("expected native image")
    };
    assert_eq!(image.mime, Mime::Png);
    assert_eq!(image.bytes.as_ref(), png);
    let file = std::path::PathBuf::from("/tmp/clipboard 中文 #1.txt");
    a.writes
        .send(Write {
            file: Some(sc_core::ClipboardFile {
                owner: sc_model::ItemId([7; 32]),
                head_rev: sc_model::HeadRev(3),
                generation: 0,
                directory: false,
                path: file.clone(),
            }),
            receipt: 3,
            activated: false,
            text: String::new(),
            image: None,
            html: None,
        })
        .await?;
    assert!(
        matches!(timeout(Duration::from_secs(4),b.reads.recv()).await?,Some(Read::File(path)) if path==file)
    );
    // Keep the second native owner as an independent observer. Reapplying
    // an unchanged Head must publish a second real selection.
    let dir = tempfile::tempdir()?;
    let server = sc_server::run_server(dir.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let code = server.pairing_uri(&server.address.to_string()).await?;
    let credentials = sc_client::pair(&code, "native").await?;
    let mut client =
        sc_client::Client::start(&dir.path().join("client"), credentials, Default::default())?;
    let _ = timeout(Duration::from_secs(5), client.status.wait_for(|s| s.online)).await??;
    let capability = a.capability.borrow().clone();
    let capture = tokio::spawn(a.attach(client.clone()));
    let text = "manual pull";
    for cmd in [
        sc_client::Command::Push(text.into()),
        sc_client::Command::PullAndApply,
    ] {
        client.request(cmd).await?;
        let read = timeout(Duration::from_secs(5), b.reads.recv())
            .await?
            .context("clipboard closed")?;
        ensure!(
            matches!(read,Read::Text(t) if t==text),
            "missing native apply"
        );
        let _ = timeout(
            Duration::from_secs(5),
            client
                .status
                .wait_for(|s| s.cursor.get() == 1 && s.pending == 0),
        )
        .await??;
    }
    let worker = scd::worker::Worker::lazy();
    scd::clipboard::upload_current(&capability, &worker, &client).await?;
    let _ = timeout(
        Duration::from_secs(5),
        client
            .status
            .wait_for(|s| s.cursor.get() == 2 && s.pending == 0),
    )
    .await??;
    capture.abort();
    worker.shutdown().await?;
    Ok(())
}
