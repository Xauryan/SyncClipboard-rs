//! Run via tests/loopback.py, which supplies distinct, valid 3840×2160 PNGs.
use anyhow::{Context, Result, ensure};
use sc_client::{Client, Command, EncryptedSession, pair};
use sc_core::{
    ContentPolicy, Image,
    vault::{DeviceKeys, LocalVaultKey, VaultKeyStore},
};
use sc_model::Mime;
use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};
use tokio::time::timeout;
use zeroize::Zeroizing;

struct Ephemeral;
impl VaultKeyStore for Ephemeral {
    fn unlock(&self, _: &[u8; 16]) -> Result<LocalVaultKey> {
        let mut key = Zeroizing::new([0; 32]);
        getrandom::fill(key.as_mut())?;
        Ok(LocalVaultKey::from_bytes(key))
    }
}

async fn ready(client: &mut Client, seq: i64) -> Result<()> {
    let status = client.status.clone();
    timeout(
        Duration::from_secs(20),
        client
            .status
            .wait_for(|s| s.online && s.pending == 0 && s.cursor.get() >= seq),
    )
    .await
    .with_context(|| format!("sync timed out: {:?}", status.borrow()))??;
    Ok(())
}
async fn measure(
    root: &Path,
    fixtures: &Path,
    kind: &str,
    results: &mut Vec<Duration>,
) -> Result<()> {
    let encrypted = kind.starts_with("encrypted");
    let bind = "127.0.0.1:0".parse()?;
    let dir = root.join("server");
    let server = if encrypted {
        sc_server::run_encrypted(dir, bind).await?
    } else {
        sc_server::run_server(dir, bind).await?
    };
    let ep = server.address.to_string();
    let (a, b) = (root.join("a"), root.join("b"));
    let (ia, ib) = (
        server.pairing_uri(&ep).await?,
        server.pairing_uri(&ep).await?,
    );
    let policy = ContentPolicy::default();
    let (mut sender, mut receiver) = if encrypted {
        let mut owner =
            EncryptedSession::register(&a, &ia, DeviceKeys::owner()?, &Ephemeral).await?;
        owner.rotate(None).await?;
        let mut peer = EncryptedSession::register(
            &b,
            &ib,
            DeviceKeys::new(owner.vault.device.public().signing)?,
            &Ephemeral,
        )
        .await?;
        owner.admit(peer.transport.credentials.device).await?;
        peer.sync(None).await?;
        (
            Client::start_encrypted(&a, owner, policy)?,
            Client::start_encrypted(&b, peer, policy)?,
        )
    } else {
        (
            Client::start(&a, pair(&ia, "sender").await?, policy)?,
            Client::start(&b, pair(&ib, "receiver").await?, policy)?,
        )
    };
    ready(&mut sender, 0).await?;
    ready(&mut receiver, 0).await?;
    let file = root.join("attachment.bin");
    let mut payload = vec![0u8; 8 * 1024 * 1024];
    for n in 0..=10 {
        let seq = n + 1;
        let text = format!("SyncClip 回环测试 {n:04}");
        let mut png = None;
        let command = match kind {
            "png" => {
                let bytes = fs::read(fixtures.join(format!("{n}.png")))?;
                let image = Image {
                    mime: Mime::Png,
                    bytes: bytes.into(),
                };
                png = Some(image.bytes.clone());
                Command::Image(image)
            }
            "encrypted-file" => {
                getrandom::fill(&mut payload)?;
                fs::write(&file, &payload)?;
                Command::PushFile(file.clone())
            }
            _ => Command::Push(text.clone()),
        };
        let start = Instant::now();
        sender.request(command).await?;
        let elapsed = if kind == "encrypted-file" {
            ready(&mut receiver, seq).await?;
            let saved = receiver
                .request(Command::PullFile(root.join("output")))
                .await?;
            let elapsed = start.elapsed();
            ensure!(fs::read(&saved)? == payload, "wrong file");
            fs::remove_file(saved)?;
            elapsed
        } else {
            timeout(Duration::from_secs(10), receiver.writes.changed()).await??;
            let elapsed = start.elapsed();
            let write = receiver.writes.borrow_and_update();
            let w = write.as_ref().context("missing clipboard write")?;
            if let Some(png) = png {
                ensure!(
                    w.image.as_ref().is_some_and(|image| image.bytes == png),
                    "wrong image"
                );
            } else {
                ensure!(w.text == text, "wrong text");
            }
            elapsed
        };
        if n > 0 {
            results.push(elapsed);
        }
        ready(&mut sender, seq).await?;
    }
    drop((sender, receiver));
    server.shutdown().await?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let fixtures = std::env::args().nth(1).context("run tests/loopback.py")?;
    for kind in ["text", "png", "encrypted-text", "encrypted-file"] {
        let mut results = Vec::new();
        for _ in 0..10 {
            let tmp = tempfile::tempdir()?;
            fs::create_dir(tmp.path().join("output"))?;
            measure(tmp.path(), Path::new(&fixtures), kind, &mut results).await?;
        }
        results.sort();
        let ms = |p: usize| results[p - 1].as_secs_f64() * 1000.0;
        println!(
            "{kind} n={} p50={:.3} p95={:.3} p99={:.3} ms",
            results.len(),
            ms(50),
            ms(95),
            ms(99)
        );
        println!(
            "sorted_us={:?}",
            results.iter().map(Duration::as_micros).collect::<Vec<_>>()
        );
    }
    Ok(())
}
