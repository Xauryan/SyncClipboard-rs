//! One engine per Android application process. Handles never cross JNI.
//! An in-flight call holds a strong reference, even during concurrent stop.
#![cfg(unix)]
mod abi;
mod java;
mod ui;

use anyhow::{Context, Result, ensure};
use sc_client::{Client, Command, Credentials, Transport};
use sc_model::{BlobId, Mime, Payload};
use sc_ui_core::{Session, UiAction};
use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    runtime::{Builder, Runtime},
    sync::watch,
};

#[derive(Default)]
struct Engine {
    home: Option<PathBuf>,
    running: Option<Arc<Running>>,
}
static ENGINE: Mutex<Engine> = Mutex::new(Engine {
    home: None,
    running: None,
});

struct Running {
    client: Client,
    home: PathBuf,
    ui: Mutex<Option<Arc<Session>>>,
    writes: tokio::sync::Mutex<watch::Receiver<Option<sc_core::Write>>>,
    stopped: watch::Sender<bool>,
    runtime: Runtime,
}

fn runtime() -> Result<Runtime> {
    Ok(Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?)
}

fn init(home: String, invitation: String) -> Result<()> {
    {
        let state = ENGINE.lock().map_err(|_| anyhow::anyhow!("engine lock"))?;
        ensure!(state.running.is_none(), "already started");
    }
    let home = PathBuf::from(home);
    ensure!(home.is_absolute(), "expected private app directory");
    sc_storage::private_dir(&home)?;
    if !invitation.is_empty() {
        ensure!(!home.join("device").exists(), "already paired");
        runtime()?
            .block_on(sc_client::pair(&invitation, "Android"))?
            .save(&home)?;
    }
    let mut state = ENGINE.lock().map_err(|_| anyhow::anyhow!("engine lock"))?;
    ensure!(state.running.is_none(), "started during pairing");
    state.home = Some(home);
    Ok(())
}

fn start() -> Result<()> {
    let mut state = ENGINE.lock().map_err(|_| anyhow::anyhow!("engine lock"))?;
    if state.running.is_some() {
        return Ok(());
    }
    let home = state.home.clone().context("init required")?;
    let credentials = Credentials::load(&home)?;
    let runtime = runtime()?;
    let client = {
        let _guard = runtime.enter();
        Client::start(&home, credentials, Default::default())?
    };
    state.running = Some(Arc::new(Running {
        writes: tokio::sync::Mutex::new(client.writes.clone()),
        client,
        home,
        ui: Mutex::default(),
        stopped: watch::channel(false).0,
        runtime,
    }));
    Ok(())
}

fn stop() -> Result<()> {
    let running = ENGINE
        .lock()
        .map_err(|_| anyhow::anyhow!("engine lock"))?
        .running
        .take();
    if let Some(running) = running {
        running.stopped.send_replace(true);
        if let Some(ui) = running.ui.lock().expect("UI state").take() {
            let _ = ui.send(UiAction::WindowHidden);
        }
    }
    Ok(())
}

fn active() -> Result<Arc<Running>> {
    ENGINE
        .lock()
        .map_err(|_| anyhow::anyhow!("engine lock"))?
        .running
        .clone()
        .context("engine stopped")
}

fn command(cmd: Command) -> Result<String> {
    let engine = active()?;
    engine.runtime.block_on(engine.client.request(cmd))
}

fn submit_fd(file: File, mime: String, name: String) -> Result<()> {
    command(Command::SubmitFile(file, mime, name))?;
    Ok(())
}

fn submit_text(text: String) -> Result<()> {
    ensure!(
        sc_core::ContentPolicy::default().allows(&text, false),
        "text rejected by content policy"
    );
    command(Command::Capture {
        text,
        sensitive: false,
        receipt: None,
    })?;
    Ok(())
}

/// A tile can cold-start the process. Wait for the first replay if there
/// is no local head yet, but keep cached data usable without a network.
fn pull_text() -> Result<String> {
    let running = active()?;
    let mut status = running.client.status.clone();
    if status.borrow().head.is_none() {
        running.runtime.block_on(async {
            let _ = tokio::time::timeout(
                Duration::from_secs(3),
                status.wait_for(|s| s.online || s.head.is_some()),
            )
            .await;
        });
    }
    running
        .runtime
        .block_on(running.client.request(Command::Pull))
}

// A quick entry may be the only owner. Bound its background lifetime when
// offline, leaving unfinished operations in the durable outbox. Stop also wakes.
fn await_pending() -> Result<()> {
    await_pending_on(active()?)
}

fn await_pending_on(engine: Arc<Running>) -> Result<()> {
    let mut status = engine.client.status.clone();
    let mut stop = engine.stopped.subscribe();
    engine.runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(30), async {
            tokio::select! {
                biased;
                _ = stop.wait_for(|v| *v) => anyhow::bail!("stopped"),
                result = status.wait_for(|s| s.pending == 0) => {
                    let _ = result?;
                    Ok(())
                }
            }
        })
        .await?
    })
}

/// Block on the remote write channel. Stop also wakes the receiver.
fn wait_text() -> Result<String> {
    let engine = active()?;
    engine.runtime.block_on(async {
        let mut stop = engine.stopped.subscribe();
        let mut writes = engine.writes.lock().await;
        loop {
            tokio::select! {
                _=stop.wait_for(|v|*v)=>anyhow::bail!("stopped"),
                result=writes.changed()=>{
                    result?;
                    if let Some(write)=writes.borrow_and_update().as_ref() && write.image.is_none(){
                        return Ok(write.text.clone());
                    }
                }
            }
        }
    })
}

fn ui_send_action(json: String) -> Result<()> {
    let action: UiAction = serde_json::from_str(&json)?;
    let engine = active()?;
    let mut ui = engine.ui.lock().expect("UI state");
    if matches!(action, UiAction::WindowHidden) {
        if let Some(session) = ui.take() {
            let _ = session.send(action);
        }
        return Ok(());
    }
    if ui.is_none() {
        let _guard = engine.runtime.enter();
        *ui = Some(Arc::new(ui::session(engine.client.clone())?));
    }
    ui.as_ref().context("no UI")?.send(action)?;
    Ok(())
}

fn ui_poll_patch(ms: u32) -> Result<String> {
    let engine = active()?;
    let ui = engine
        .ui
        .lock()
        .expect("UI state")
        .clone()
        .context("no UI")?;
    let patch = ui
        .wait(Duration::from_millis(ms.min(30_000).into()))
        .context("no patch")?;
    Ok(serde_json::to_string(&patch)?)
}

// A local blob ID can be exported directly. A history ID (or empty for
// Head) also permits fetching a missing file with its authoritative size.
fn export_blob_to_path(item: String, path: String) -> Result<()> {
    let engine = active()?;
    let client = &engine.client;
    let owner = if item.is_empty() {
        client.status.borrow().head.context("no head")?
    } else {
        sc_model::ItemId(
            hex::decode(&item)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("invalid item id"))?,
        )
    };
    let cas = sc_storage::Cas::new(sc_core::SyncCoordinator::cas_dir(&engine.home))?;
    let dest = Path::new(&path);
    ensure!(!dest.try_exists()?, "destination already exists");
    let parent = dest.parent().context("expected destination")?;
    let mut out = tempfile::NamedTempFile::new_in(parent)?;
    let local = BlobId(owner.0);
    if !item.is_empty()
        && let Ok(file) = cas.open(local)
    {
        copy_blob(&cas, local, file.metadata()?.len(), &mut out)?;
    } else {
        let item = engine.runtime.block_on(client.describe(owner))?;
        let rep = item
            .representations
            .iter()
            .find(|r| r.mime != Mime::Html && r.mime != Mime::Tree)
            .context("no exportable representation")?;
        match &rep.payload {
            Payload::Inline(data) => out.write_all(data)?,
            Payload::BlobRef { id, size } => {
                ensure!(*size <= sc_protocol::MAX_FILE_SIZE, "file too large");
                if cas.path(*id).is_file() {
                    copy_blob(&cas, *id, *size, &mut out)?;
                } else {
                    let transport = Transport::new(Credentials::load(&engine.home)?)?;
                    engine
                        .runtime
                        .block_on(transport.export(out.reopen()?, *id, *size))?;
                }
            }
        }
    }
    out.as_file().sync_all()?;
    out.persist_noclobber(dest)?;
    Ok(())
}

fn copy_blob(cas: &sc_storage::Cas, id: BlobId, size: u64, out: &mut impl Write) -> Result<()> {
    ensure!(
        std::io::copy(&mut cas.open(id)?, out)? == size,
        "wrong blob length"
    );
    Ok(())
}

fn guarded<T: Default>(f: impl FnOnce() -> Result<T>) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .ok()
        .and_then(Result::ok)
        .unwrap_or_default()
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use abi::*;
    use std::{
        os::fd::{AsRawFd, IntoRawFd},
        time::Instant,
    };

    // The exported ABI has one process-wide engine, just like the app.
    static ENGINE_TEST: Mutex<()> = Mutex::new(());

    fn wait(mut ok: impl FnMut() -> bool) -> Result<()> {
        let start = Instant::now();
        while !ok() {
            ensure!(
                start.elapsed() < Duration::from_secs(12),
                "timeout: {:?}",
                active()?.client.status.borrow()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    #[test]
    fn owned_descriptors_lifecycle_sync_ui_and_export() -> Result<()> {
        let _serial = ENGINE_TEST.lock().expect("test lock");
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let rt = runtime()?;
        let server = rt.block_on(sc_server::run_server(
            dir.join("server"),
            "127.0.0.1:0".parse()?,
        ))?;
        let pair = || rt.block_on(server.pairing_uri(&server.address.to_string()));
        let root = dir.join("android");
        init(root.display().to_string(), pair()?)?;
        start()?;
        let creds = rt.block_on(sc_client::pair(&pair()?, "desktop"))?;
        let desktop = {
            let _guard = rt.enter();
            Client::start(&dir.join("desktop"), creds, Default::default())?
        };
        let running = active()?;
        wait(|| running.client.status.borrow().online && desktop.status.borrow().online)?;
        assert!(sc_android_on_screen_state_changed(false));
        assert!(sc_android_on_network_changed(false));
        wait(|| !running.client.status.borrow().online)?;
        rt.block_on(desktop.request(Command::Push("while asleep".into())))?;
        wait(|| desktop.status.borrow().cursor.get() == 1)?;
        assert!(sc_android_on_network_changed(true));
        assert!(!running.client.status.borrow().online);
        assert!(sc_android_on_screen_state_changed(true));
        wait(|| running.client.status.borrow().cursor.get() == 1)?;
        assert_eq!(pull_text()?, "while asleep");
        assert_eq!(wait_text()?, "while asleep");
        assert!(sc_android_submit_text(c"from Android".as_ptr()));
        await_pending()?;
        assert_eq!(running.client.status.borrow().pending, 0);
        wait(|| desktop.status.borrow().cursor.get() == 2)?;
        assert_eq!(rt.block_on(desktop.request(Command::Pull))?, "from Android");
        assert!(sc_android_ui_send_action(c"\"WindowShown\"".as_ptr()));
        let mut seen = false;
        for _ in 0..8 {
            let Ok(json) = ui_poll_patch(500) else {
                continue;
            };
            if json.contains("ResetSnapshot") && json.contains("from Android") {
                seen = true;
                break;
            }
        }
        assert!(seen);
        ui_send_action(r#"{"SetQuery":{"query_id":1,"text":"asleep"}}"#.into())?;
        let patch = ui_poll_patch(2000)?;
        assert!(
            patch.contains("while asleep") && !patch.contains("from Android"),
            "{patch}"
        );
        let invalid = File::open(dir)?.into_raw_fd();
        let fd_path = |n| PathBuf::from(format!("/proc/self/fd/{n}"));
        let old = fd_path(invalid).read_link()?;
        assert!(!sc_android_submit_fd(
            invalid,
            std::ptr::null(),
            c"bad".as_ptr()
        ));
        assert_ne!(fd_path(invalid).read_link().ok(), Some(old));
        let (read, write) = rustix::pipe::pipe()?;
        let fd = read.as_raw_fd();
        let pipe = fd_path(fd).read_link()?;
        let bytes = vec![7; 5 * 1024 * 1024 + 11];
        let payload = bytes.clone();
        let writer = std::thread::spawn(move || File::from(write).write_all(&payload));
        assert!(sc_android_submit_fd(
            read.into_raw_fd(),
            c"application/octet-stream".as_ptr(),
            c"pipe.dat".as_ptr()
        ));
        writer.join().expect("writer")?;
        assert_ne!(fd_path(fd).read_link().ok(), Some(pipe));
        wait(|| desktop.status.borrow().cursor.get() == 3)?;
        rt.block_on(desktop.request(Command::PullFile(dir.into())))?;
        assert_eq!(std::fs::read(dir.join("pipe.dat"))?, bytes);
        let file = File::open(dir.join("pipe.dat"))?;
        let fd = file.as_raw_fd();
        let before = fd_path(fd).read_link()?;
        assert!(sc_android_submit_fd(
            file.into_raw_fd(),
            c"application/octet-stream".as_ptr(),
            c"file.dat".as_ptr()
        ));
        assert_ne!(fd_path(fd).read_link().ok(), Some(before));
        wait(|| running.client.status.borrow().cursor.get() == 4)?;
        let dest = dir.join("export");
        export_blob_to_path(String::new(), dest.display().to_string())?;
        assert_eq!(std::fs::read(&dest)?, bytes);
        assert!(export_blob_to_path(String::new(), dest.display().to_string()).is_err());
        let by_id = dir.join("by-id");
        export_blob_to_path(
            hex::encode(BlobId::digest(&bytes).0),
            by_id.display().to_string(),
        )?;
        assert_eq!(std::fs::read(by_id)?, bytes);
        assert!(sc_android_stop());
        drop(running);
        assert!(active().is_err());
        assert!(sc_android_start());
        assert!(sc_android_stop());
        rt.block_on(server.shutdown())?;
        Ok(())
    }

    #[test]
    fn stalled_pairing_leaves_engine_lock_free() -> Result<()> {
        let _serial = ENGINE_TEST.lock().expect("test lock");
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().join("android").display().to_string();
        runtime()?.block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let server =
                sc_server::run_server(tmp.path().join("server"), "127.0.0.1:0".parse()?).await?;
            let uri = server
                .pairing_uri(&listener.local_addr()?.to_string())
                .await?;
            let pairing = tokio::task::spawn_blocking(move || init(home, uri));
            let (socket, _) =
                tokio::time::timeout(Duration::from_secs(3), listener.accept()).await??;
            // Keep the TLS handshake pending until we have checked the lock.
            assert!(ENGINE.try_lock().is_ok());
            drop(socket);
            assert!(pairing.await?.is_err());
            server.shutdown().await
        })
    }

    #[test]
    fn remote_file_exports_without_populating_the_client_cas() -> Result<()> {
        let _serial = ENGINE_TEST.lock().expect("test lock");
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let rt = runtime()?;
        let server = rt.block_on(sc_server::run_server(
            dir.join("server"),
            "127.0.0.1:0".parse()?,
        ))?;
        let pair = || rt.block_on(server.pairing_uri(&server.address.to_string()));
        let root = dir.join("android");
        init(root.display().to_string(), pair()?)?;
        start()?;
        let creds = rt.block_on(sc_client::pair(&pair()?, "sender"))?;
        let desktop = {
            let _guard = rt.enter();
            Client::start(&dir.join("desktop"), creds, Default::default())?
        };
        let android = active()?;
        wait(|| desktop.status.borrow().online && android.client.status.borrow().online)?;
        let input = dir.join("remote.dat");
        let bytes = vec![42; 5 * 1024 * 1024 + 3];
        std::fs::write(&input, &bytes)?;
        rt.block_on(desktop.request(Command::PushFile(input)))?;
        wait(|| android.client.status.borrow().cursor.get() == 1)?;
        let local = sc_storage::Cas::new(sc_core::SyncCoordinator::cas_dir(&root))?
            .path(BlobId::digest(&bytes));
        assert!(!local.exists());
        let output = dir.join("received");
        let owner = android.client.status.borrow().head.context("head")?;
        export_blob_to_path(hex::encode(owner.0), output.display().to_string())?;
        assert_eq!(std::fs::read(output)?, bytes);
        assert!(!local.exists() && !local.with_extension("part").exists());
        // A remote chunk with unchanged length but wrong content must never
        // be published, even temporarily under the requested export name.
        let remote = sc_storage::Cas::new(dir.join("server/cas"))?;
        let first = &bytes[..sc_model::CHUNK_SIZE as usize];
        let chunk = remote.path(BlobId::digest(first));
        std::fs::remove_file(&chunk)?;
        std::fs::write(&chunk, vec![0; first.len()])?;
        let corrupt = dir.join("corrupt");
        let error = export_blob_to_path(String::new(), corrupt.display().to_string())
            .expect_err("digest mismatch");
        assert!(error.to_string().contains("digest"), "{error:#}");
        assert!(!corrupt.exists() && !local.exists());
        stop()?;
        drop(android);
        rt.block_on(server.shutdown())?;
        Ok(())
    }

    #[test]
    fn stop_wakes_await_pending_immediately() -> Result<()> {
        let _serial = ENGINE_TEST.lock().expect("test lock");
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path();
        let rt = runtime()?;
        let server = rt.block_on(sc_server::run_server(
            dir.join("server"),
            "127.0.0.1:0".parse()?,
        ))?;
        let uri = rt.block_on(server.pairing_uri(&server.address.to_string()))?;
        let root = dir.join("android");
        init(root.display().to_string(), uri)?;
        start()?;
        let android = active()?;
        wait(|| android.client.status.borrow().online)?;
        rt.block_on(server.shutdown())?;
        wait(|| !android.client.status.borrow().online)?;
        submit_text("offline pending".into())?;
        wait(|| android.client.status.borrow().pending > 0)?;
        let started = Instant::now();
        let waiter = std::thread::spawn(move || await_pending_on(android));
        stop()?;
        let error = waiter
            .join()
            .expect("await_pending thread")
            .expect_err("expected stop wakeup");
        assert!(error.to_string().contains("stopped"), "{error:#}");
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "await_pending took {:?}",
            started.elapsed()
        );
        Ok(())
    }
}
