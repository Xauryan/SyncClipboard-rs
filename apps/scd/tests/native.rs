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
    Ok(())
}
