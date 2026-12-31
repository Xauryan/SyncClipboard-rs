use anyhow::{Context, Result, ensure};
use std::{
    path::{Path, PathBuf},
    process::{Child, Command},
    time::Duration,
};
use tokio::time::{sleep, timeout};

struct Daemon {
    child: Child,
    root: PathBuf,
}

fn scd(root: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_scd"));
    command.env("SC_HOME", root).env_remove("SC_ENDPOINT");
    command
}

fn require_worker() -> Result<()> {
    let worker = Path::new(env!("CARGO_BIN_EXE_scd"))
        .with_file_name(format!("sc-worker{}", std::env::consts::EXE_SUFFIX));
    ensure!(
        worker.is_file(),
        "missing {} — run cargo build --locked -p sc-worker",
        worker.display()
    );
    Ok(())
}

impl Daemon {
    async fn start(root: PathBuf) -> Result<Self> {
        let child = scd(&root).args(["daemon", "--mock"]).spawn()?;
        let daemon = Self { child, root };
        daemon.wait("status", "unpaired").await?;
        Ok(daemon)
    }

    async fn run(&self, args: &[&str]) -> Result<String> {
        let mut command = scd(&self.root);
        command.args(args);
        let output = tokio::task::spawn_blocking(move || command.output()).await??;
        ensure!(
            output.status.success(),
            "{}: {}",
            args[0],
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    }

    async fn wait(&self, command: &str, expected: &str) -> Result<()> {
        timeout(Duration::from_secs(8), async {
            loop {
                if self
                    .run(&[command])
                    .await
                    .is_ok_and(|result| result.contains(expected))
                {
                    return;
                }
                sleep(Duration::from_millis(40)).await;
            }
        })
        .await?;
        Ok(())
    }

    async fn stop(&mut self) -> Result<()> {
        self.run(&["stop"]).await?;
        timeout(Duration::from_secs(4), async {
            while self.child.try_wait()?.is_none() {
                sleep(Duration::from_millis(25)).await;
            }
            Ok::<_, std::io::Error>(())
        })
        .await??;
        assert!(self.child.wait()?.success());
        Ok(())
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[tokio::test]
async fn two_daemons_and_cli_over_local_ipc() -> Result<()> {
    let root = tempfile::tempdir()?;
    let server = sc_server::run_server(root.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let mut a = Daemon::start(root.path().join("a")).await?;
    let mut b = Daemon::start(root.path().join("b")).await?;
    for daemon in [&a, &b] {
        let uri = server.pairing_uri(&server.address.to_string()).await?;
        daemon.run(&["pair", &uri]).await?;
        daemon.wait("status", "online clipboard=mock").await?;
    }
    a.run(&["push", "短文本 hello 🪁"]).await?;
    b.wait("pull", "短文本 hello 🪁").await?;
    let long = "长文本".repeat(7200) + "  \n";
    b.run(&["push", &long]).await?;
    a.wait("pull", &long).await?;
    assert_eq!(a.run(&["pull"]).await?, long);
    assert!(a.run(&["history"]).await?.contains("短文本 hello 🪁"));
    let file = root.path().join("中文 test.bin");
    let bytes = (0..11 * 524288)
        .map(|n| (n / 2097152 + 1) as u8)
        .collect::<Vec<_>>();
    std::fs::write(&file, &bytes)?;
    let dest = root.path().join("received");
    std::fs::create_dir(&dest)?;
    a.run(&["push-file", file.to_str().context("name")?])
        .await?;
    b.wait("status", "event_seq=3 head_rev=3").await?;
    let args = ["pull-file", dest.to_str().context("destination")?];
    b.run(&args).await?;
    let copy = dest.join("中文 test.bin");
    assert_eq!(std::fs::read(&copy)?, bytes);
    std::fs::write(&copy, b"keep")?;
    assert!(b.run(&args).await.is_err());
    assert_eq!(std::fs::read(&copy)?, b"keep");
    for daemon in [&a, &b] {
        daemon
            .wait("status", "event_seq=3 head_rev=3 pending=0")
            .await?;
    }
    server.shutdown().await?;
    b.wait("status", "offline").await?;
    std::fs::remove_file(&copy)?;
    b.run(&args).await?;
    assert_eq!(std::fs::read(copy)?, bytes);
    a.stop().await?;
    b.stop().await?;
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
#[ignore = "needs an isolated Wayland session and cargo build -p sc-worker"]
async fn wayland_daemon_sanitizes_html_in_both_directions() -> Result<()> {
    require_worker()?;
    use sc_client::{Client, Command};
    use scd::clipboard::{ClipboardPort, Read};
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("daemon");
    let server = sc_server::run_server(tmp.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let child = scd(&root).arg("daemon").spawn()?;
    let mut daemon = Daemon { root, child };
    daemon.wait("status", "unpaired").await?;
    let endpoint = server.address.to_string();
    daemon
        .run(&["pair", &server.pairing_uri(&endpoint).await?])
        .await?;
    daemon.wait("status", "data-control").await?;
    let creds = sc_client::pair(&server.pairing_uri(&endpoint).await?, "peer").await?;
    let mut peer = Client::start(&tmp.path().join("peer"), creds, Default::default())?;
    let _ = timeout(Duration::from_secs(5), peer.status.wait_for(|s| s.online)).await??;
    let mut app = ClipboardPort::open(false);
    let _ = timeout(
        Duration::from_secs(5),
        app.capability.wait_for(|s| s.contains("data-control")),
    )
    .await??;
    let html = r#"<b onclick="evil()">hello</b><img src="\\evil\smb"><script>evil()</script>"#;
    app.writes
        .send(sc_core::Write {
            file: None,
            receipt: 1,
            activated: false,
            text: "first".into(),
            image: None,
            html: Some(html.into()),
        })
        .await?;
    let write = timeout(
        Duration::from_secs(5),
        peer.writes
            .wait_for(|s| s.as_ref().is_some_and(|w| w.text == "first")),
    )
    .await??
    .clone()
    .context("write")?;
    assert_eq!(write.html.as_deref(), Some("<b>hello</b>"));
    let pid = daemon.child.id();
    let children = format!("/proc/{pid}/task/{pid}/children");
    let worker = std::fs::read_to_string(&children)?;
    let worker_pid = worker.trim().parse::<u32>()?;
    assert_eq!(
        std::fs::read_to_string(format!("/proc/{worker_pid}/comm"))?.trim(),
        "sc-worker"
    );
    daemon
        .wait("status", "event_seq=1 head_rev=1 pending=0")
        .await?;
    peer.request(Command::Rich {
        text: "second".into(),
        html: html.into(),
    })
    .await?;
    let Some(Read::Rich(text, safe)) = timeout(Duration::from_secs(5), app.reads.recv()).await?
    else {
        anyhow::bail!("expected text and html")
    };
    assert_eq!(text, "second");
    assert_eq!(safe, b"<b>hello</b>");
    assert_eq!(std::fs::read_to_string(&children)?, worker);
    timeout(Duration::from_secs(7), async {
        while Path::new(&format!("/proc/{worker_pid}")).exists() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await?;
    assert!(std::fs::read_to_string(&children)?.trim().is_empty());
    daemon.stop().await?;
    Ok(())
}

async fn patch_where(
    session: &sc_ui_core::Session,
    stage: &str,
    expected: &str,
    accept: impl Fn(&sc_ui_core::UiPatch) -> bool,
) -> Result<sc_ui_core::UiPatch> {
    let mut last = None;
    timeout(Duration::from_secs(7), async {
        loop {
            while let Some(patch) = session.poll() {
                if accept(&patch) {
                    return patch;
                }
                if let sc_ui_core::UiPatch::ThumbnailFailed { .. } = patch {
                    panic!("{stage}: expected {expected}, got {patch:?}");
                }
                if let sc_ui_core::UiPatch::CommandResult(ref result) = patch {
                    assert!(
                        result.error.is_none(),
                        "{stage}: expected {expected}, got {result:?}"
                    );
                }
                last = Some(patch);
            }
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .with_context(|| format!("{stage}: expected {expected}, last UiPatch: {last:?}"))
}

#[tokio::test]
async fn ui_session_over_real_ipc_and_worker() -> Result<()> {
    require_worker()?;
    use sc_client::{Client, Command as SyncCommand};
    use sc_core::{ContentPolicy, Image};
    use sc_ipc::{IpcRequest as Request, IpcResponse as Response, asynchronous::request};
    use sc_ui_core::{Activation, Rows, Session, UiAction as Action, UiPatch as Patch};
    let root = tempfile::tempdir()?;
    let server = sc_server::run_server(root.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let mut daemon = Daemon::start(root.path().join("scd")).await?;
    let endpoint = server.address.to_string();
    let uri = server.pairing_uri(&endpoint).await?;
    daemon.run(&["pair", &uri]).await?;
    daemon.wait("status", "online").await?;
    for n in 0..58 {
        request(&daemon.root, Request::Push(format!("示例文本 {n}"))).await?;
    }
    daemon.wait("status", "event_seq=58 ").await?;
    let uri = server.pairing_uri(&endpoint).await?;
    let peer = Client::start(
        &root.path().join("peer"),
        sc_client::pair(&uri, "other").await?,
        ContentPolicy::default(),
    )?;
    peer.request(SyncCommand::Image(Image {
        mime: sc_model::Mime::Png,
        bytes: include_bytes!("../../../tests/4k.png").to_vec().into(),
    }))
    .await?;
    daemon.wait("status", "event_seq=59 ").await?;
    let mut ui = Session::open(daemon.root.clone(), 12)?;
    let mut rows = Rows::default();
    let reset = |p: &Patch| matches!(p, Patch::ResetSnapshot { .. });
    assert!(rows.apply(
        patch_where(&ui, "initial history", "ResetSnapshot", reset).await?,
        &ui
    ));
    assert!(rows.has_more);
    let image = rows
        .items
        .iter()
        .find(|row| row.kind == sc_model::HistoryKind::Image)
        .context("image")?
        .item_id;
    ui.send(Action::RequestThumbnails(vec![image]))?;
    let Patch::ThumbnailReady { path, .. } =
        patch_where(&ui, "image preview", "ThumbnailReady", |p| {
            matches!(p, Patch::ThumbnailReady { .. })
        })
        .await?
    else {
        unreachable!()
    };
    let png = std::fs::read(&path)?;
    assert_eq!(
        sc_model::image_size(sc_model::Mime::Png, &png),
        Some((320, 180))
    );
    assert_eq!(
        request(&daemon.root, Request::Thumbnail(image)).await?,
        Response::Thumbnail {
            item_id: image,
            path,
            cached: true
        }
    );
    ui.send(Action::ViewportChanged {
        first_index: 0,
        visible_count: 10,
    })?;
    sleep(Duration::from_millis(30)).await;
    assert!(!matches!(ui.poll(), Some(Patch::ApplyPatch { .. })));
    ui.send(Action::ViewportChanged {
        first_index: 40,
        visible_count: 10,
    })?;
    let append = patch_where(&ui, "prefetch", "ApplyPatch", |p| {
        matches!(p, Patch::ApplyPatch { .. })
    })
    .await?;
    rows.revision += 10;
    assert!(!rows.apply(append, &ui));
    assert!(rows.apply(
        patch_where(&ui, "revision recovery", "ResetSnapshot", reset).await?,
        &ui
    ));
    ui.send(Action::ViewportChanged {
        first_index: 40,
        visible_count: 10,
    })?;
    assert!(
        rows.apply(
            patch_where(&ui, "load more", "ApplyPatch", |p| matches!(
                p,
                Patch::ApplyPatch { .. }
            ))
            .await?,
            &ui
        )
    );
    assert_eq!(rows.items.len(), 59);
    let start = std::time::Instant::now();
    for (query_id, text) in [(1, "不存在"), (3, "示例文本 33"), (2, "示例文本 34")] {
        ui.send(Action::SetQuery {
            query_id,
            text: text.into(),
        })?;
    }
    assert!(rows.apply(
        patch_where(&ui, "debounced search", "ResetSnapshot", reset).await?,
        &ui
    ));
    assert!(start.elapsed() >= Duration::from_millis(105));
    assert_eq!(rows.items.len(), 1);
    assert_eq!(rows.items[0].preview, "示例文本 33");
    let item_id = rows.items[0].item_id;
    ui.send(Action::ToggleStar(item_id))?;
    patch_where(
        &ui,
        "toggle star",
        "ResetSnapshot with starred row",
        |p| matches!(p,Patch::ResetSnapshot{rows,..} if rows.first().is_some_and(|r|r.starred)),
    )
    .await?;
    let page: serde_json::Value =
        serde_json::from_str(&daemon.run(&["search", "示例文本 33", "--starred"]).await?)?;
    assert_eq!(page["rows"][0]["item_id"], hex::encode(item_id.0));
    ui.send(Action::WindowHidden)?;
    patch_where(&ui, "hide", "ShouldExit", |p| {
        matches!(p, Patch::ShouldExit)
    })
    .await?;
    assert!(ui.send(Action::WindowShown).is_err());
    ui.reopen(
        "示例文本 33".into(),
        sc_model::HistoryFilter {
            starred: Some(true),
            ..Default::default()
        },
    )?;
    assert!(rows.apply(
        patch_where(&ui, "reopen", "ResetSnapshot", reset).await?,
        &ui
    ));
    assert_eq!(rows.items.len(), 1);
    assert_eq!(rows.items[0].item_id, item_id);
    ui.send(Action::CloseRequested {
        handoff_paste: Some(Activation {
            item_id,
            plain_text_only: true,
        }),
    })?;
    let event = patch_where(
        &ui,
        "paste handoff",
        "CommandResult before ShouldExit",
        |p| matches!(p, Patch::CommandResult(_) | Patch::ShouldExit),
    )
    .await?;
    assert!(matches!(event,Patch::CommandResult(r) if r.handoff && r.error.is_none()));
    daemon.wait("pull", "示例文本 33").await?;
    sleep(Duration::from_millis(120)).await;
    while let Some(p) = ui.poll() {
        assert!(!matches!(p, Patch::ShouldExit));
    }
    ui.send(Action::MemoryPressure)?;
    patch_where(&ui, "memory pressure", "ShouldExit", |p| {
        matches!(p, Patch::ShouldExit)
    })
    .await?;
    daemon.stop().await?;
    Ok(())
}

#[tokio::test]
#[allow(unsafe_code)]
async fn ffi_json_abi_to_daemon_and_activation() -> Result<()> {
    use sc_ffi_ui::*;
    use std::ffi::{CStr, CString};
    let root = tempfile::tempdir()?;
    let server = sc_server::run_server(root.path().join("server"), "127.0.0.1:0".parse()?).await?;
    let mut daemon = Daemon::start(root.path().join("scd")).await?;
    let uri = server.pairing_uri(&server.address.to_string()).await?;
    daemon.run(&["pair", &uri]).await?;
    daemon.wait("status", "online").await?;
    daemon.run(&["push", "FFI 记录"]).await?;
    daemon.run(&["push", "other"]).await?;
    daemon.wait("status", "event_seq=2 ").await?;
    let home = CString::new(daemon.root.to_string_lossy().as_bytes())?;
    tokio::task::spawn_blocking(move ||->Result<()> {
        // SAFETY: The single owner keeps home and each NUL-terminated action
        // alive, frees each returned string once and finally destroys the session.
        unsafe{
            let handle=sc_ui_create(home.as_ptr(),0);
            assert!(!handle.is_null());
            assert!(!sc_ui_send(handle,c"invalid".as_ptr()));
            let query=CString::new(r#"{"SetQuery":{"query_id":4,"text":"FFI 记录"}}"#)?;
            assert!(sc_ui_send(handle,query.as_ptr()));
            let mut sent=false;
            let mut ack=false;
            for _ in 0..40{
                let ptr=sc_ui_poll(handle,200);
                if ptr.is_null(){continue;}
                let value:serde_json::Value=serde_json::from_slice(CStr::from_ptr(ptr).to_bytes())?;
                sc_ui_free(ptr);
                if !sent && let Some(rows)=value["ResetSnapshot"]["rows"].as_array() && rows.len()==1 {
                    let request=CString::new(serde_json::json!({"Activate":{"item_id":rows[0]["item_id"],"plain_text_only":true}}).to_string())?;
                    assert!(sc_ui_send(handle,request.as_ptr()));
                    sent=true;
                }
                if value.get("CommandResult").is_some(){
                    assert!(value["CommandResult"]["error"].is_null(),"{value}");
                    ack=true;
                    break;
                }
            }
            sc_ui_destroy(handle);
            ensure!(sent && ack,"missing FFI result");
        }
        Ok(())
    }).await??;
    daemon.wait("pull", "FFI 记录").await?;
    daemon.stop().await?;
    Ok(())
}
