mod autostart;
mod history_cli;
mod keystore;
mod session;
mod supervisor;
mod thumbnails;
mod vault;
use anyhow::{Context, Result, ensure};
use sc_client::{Client, Command};
use sc_ipc::{IpcEvent, endpoint, home};
use sc_ipc::{IpcFrame, IpcRequest as Request, IpcResponse as Response, asynchronous as ipc};
use scd::clipboard::ClipboardPort;
use std::{env, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{Mutex, Notify, watch},
    time::timeout,
};

fn main() -> Result<()> {
    #[cfg(target_os = "linux")]
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)?;
    #[cfg(target_os = "macos")]
    if (env::args().nth(1).as_deref() == Some("daemon")
        || (env::args().nth(1).as_deref() == Some("vault")
            && env::args().nth(2).as_deref() == Some("unlock")))
        && !env::args().any(|a| a == "--mock")
    {
        std::thread::spawn(|| {
            let result = runtime();
            if let Err(e) = result {
                eprintln!("{e:#}");
                std::process::exit(1);
            }
            std::process::exit(0);
        });
        scd::clipboard::macos::main_loop();
        return Ok(());
    }
    runtime()
}

fn runtime() -> Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(4)
        .build()?
        .block_on(run())
}

async fn run() -> Result<()> {
    let mut args = env::args().skip(1).peekable();
    let root = home()?;
    let request = match args.next().as_deref() {
        Some("vault") => return vault::run(root, args.collect()).await,
        Some("daemon") => {
            let (mut mock, mut builtin) = (false, false);
            for flag in args {
                match flag.as_str() {
                    "--mock" => mock = true,
                    "--builtin-server" => builtin = true,
                    _ => anyhow::bail!("usage: scd daemon [--mock] [--builtin-server]"),
                }
            }
            return daemon(root, mock, builtin, None).await;
        }
        Some("pair") => Request::Pair(args.next().context("expected pairing URI")?),
        Some("push") => Request::Push(args.next().context("expected text")?),
        Some("pull") => Request::Pull,
        Some("pull-and-apply") => Request::PullAndApply,
        Some("pause") => Request::Pause(
            args.next()
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(i64::MAX),
        ),
        Some("resume") => Request::Resume,
        Some("push-dir") => Request::PushDir(std::path::absolute(
            args.next().context("expected source directory")?,
        )?),
        Some("pull-dir") => Request::PullDir(std::path::absolute(
            args.next().context("expected destination directory")?,
        )?),
        Some("push-file") => Request::PushFile(std::path::absolute(
            args.next().context("expected file path")?,
        )?),
        Some("pull-file") => Request::PullFile(std::path::absolute(
            args.next().context("expected destination directory")?,
        )?),
        Some("history") if args.peek().is_none() => Request::History,
        Some(
            command @ ("history" | "search" | "star" | "pin" | "title" | "tags" | "delete"
            | "restore" | "activate" | "thumbnail"),
        ) => history_cli::parse(command, &mut args)?,
        Some("status") => Request::Status,
        Some("wake") => Request::Wake,
        Some("stop") => Request::Stop,
        _ => anyhow::bail!(
            "scd daemon [--mock] [--builtin-server] | vault ... | pair <uri> | push <text> | pull | pull-and-apply | pause [UNTIL_MS] | resume | push-file <path> | pull-file <dest_dir> | push-dir <dir> | pull-dir <dest_dir> | history [--json] | search | star | pin | title | tags | delete | restore | activate | thumbnail | status | wake | stop"
        ),
    };
    ensure!(args.next().is_none(), "unexpected argument");
    let raw = matches!(request, Request::Pull);
    let endpoint = endpoint(&root);
    let mut stream = ipc::connect(&endpoint)
        .await
        .context("start scd daemon first")?;
    ipc::write_frame(&mut stream, &IpcFrame::Request(request)).await?;
    match ipc::read_frame(&mut stream).await? {
        IpcFrame::Response(Response::Ok) => Ok(()),
        IpcFrame::Response(Response::Page(page)) => history_cli::print_page(page),
        IpcFrame::Response(Response::Thumbnail { path, .. }) => {
            println!("{}", path.display());
            Ok(())
        }
        IpcFrame::Response(Response::Text(text)) => {
            if raw {
                print!("{text}");
            } else {
                println!("{text}");
            }
            Ok(())
        }
        IpcFrame::Response(Response::Error(text)) => anyhow::bail!("{text}"),
        _ => anyhow::bail!("invalid daemon response"),
    }
}

struct Daemon {
    root: PathBuf,
    session: Mutex<session::Session>,
    changes: watch::Sender<()>,
    revisions: watch::Sender<IpcEvent>,
    roster: watch::Sender<u32>,
    capability: watch::Receiver<String>,
    writes: tokio::sync::mpsc::Sender<sc_core::Write>,
    stop: Notify,
    thumbnails: thumbnails::Thumbnails,
    clipboard_worker: Arc<scd::worker::Worker>,
    last_open: std::sync::Mutex<Option<std::time::Instant>>,
}

impl Daemon {
    fn new(root: PathBuf, session: session::Session, port: &ClipboardPort) -> Self {
        Self {
            thumbnails: thumbnails::Thumbnails::new(&root),
            clipboard_worker: Arc::new(scd::worker::Worker::lazy()),
            last_open: Default::default(),
            root,
            session: Mutex::new(session),
            changes: watch::channel(()).0,
            roster: watch::channel(0).0,
            revisions: watch::channel(IpcEvent::Revision {
                revision: -1,
                head_rev: 0,
                online: false,
                pending: 0,
            })
            .0,
            capability: port.capability.clone(),
            writes: port.writes.clone(),
            stop: Notify::new(),
        }
    }
    async fn observe(&self) -> Result<()> {
        let mut changes = self.changes.subscribe();
        loop {
            let (mut status, deadline, mut tray) = {
                let session = self.session.lock().await;
                changes.borrow_and_update();
                let client = session.client();
                let tray = scd::desktop::TrayState {
                    paired: client.is_some(),
                    paused: session.paused(),
                    vault: client.is_some_and(Client::encrypted),
                    ..Default::default()
                };
                (
                    client.map(|c| c.status.clone()),
                    session.config.pause_until_ms,
                    tray,
                )
            };
            // Keep observing the client and settings during a retry backoff.
            let mut retry_at = None;
            loop {
                let event = if let Some(status) = &mut status {
                    let s = status.borrow_and_update();
                    tray.online = s.online && !tray.paused;
                    tray.pending = s.pending;
                    IpcEvent::Revision {
                        revision: s.history_revision,
                        head_rev: s.head_rev.0,
                        online: tray.online,
                        pending: s.pending,
                    }
                } else {
                    IpcEvent::Revision {
                        revision: -1,
                        head_rev: 0,
                        online: false,
                        pending: 0,
                    }
                };
                let pending = status.as_ref().map_or(0, |s| s.borrow().pending_approvals);
                self.roster.send_if_modified(|old| {
                    let changed = *old != pending;
                    *old = pending;
                    changed
                });
                scd::desktop::update(tray);
                self.revisions.send_if_modified(|old| {
                    if *old != event {
                        *old = event;
                        true
                    } else {
                        false
                    }
                });
                tokio::select! {
                    changed=changes.changed()=>{changed?;break;}
                    result=async{match &mut status{
                        Some(s)=>s.changed().await,
                        None=>std::future::pending().await,
                    }}=>if result.is_err(){break;},
                    _ = async {
                        match retry_at {
                            Some(at) => tokio::time::sleep_until(at).await,
                            None => resume_timer(deadline).await,
                        }
                    } => {
                        let mut session = self.session.lock().await;
                        if session.config.pause_until_ms != deadline { break; }
                        let mut config = session.config.clone();
                        config.pause_until_ms = None;
                        if let Err(error) = session.configure(&self.root, config).await {
                            eprintln!("automatic resume: {error:#}");
                            retry_at = Some(tokio::time::Instant::now() + Duration::from_secs(5));
                            continue;
                        }
                        break;
                    }
                }
            }
        }
    }

    async fn handle(&self, request: Request) -> Result<Response> {
        match request {
            Request::UiOpened => {
                let previous = self
                    .last_open
                    .lock()
                    .expect("last UI opening")
                    .replace(std::time::Instant::now());
                return Ok(Response::Reopened(
                    previous.is_some_and(|t| t.elapsed() < Duration::from_secs(6)),
                ));
            }
            Request::Stop | Request::Ping => return Ok(Response::Ok),
            Request::DiscoverLan => {
                return Ok(Response::LanServices(sc_client::mdns::discover().await?));
            }
            Request::OpenWebAdmin => {
                anyhow::bail!(
                    "Web administration is disabled on the built-in server. Use native settings."
                );
            }
            Request::VaultInfo
            | Request::VaultCreate { .. }
            | Request::VaultJoin { .. }
            | Request::VaultUnlock { .. }
            | Request::VaultApprove(_)
            | Request::VaultRotate
            | Request::VaultRecoveryCode
            | Request::VaultRecover { .. }
            | Request::VaultChangePassphrase { .. }
            | Request::VaultSetKeystore { .. }
            | Request::LockVault => {
                let changed = !matches!(request, Request::VaultInfo | Request::VaultRecoveryCode);
                let result = self.session.lock().await.vault(&self.root, request).await;
                if changed {
                    self.changes.send_replace(());
                }
                return result;
            }
            Request::Pair(uri) => {
                self.session.lock().await.pair(&self.root, &uri).await?;
                self.changes.send_replace(());
                return Ok(Response::Ok);
            }
            Request::Runtime => {
                let session = self.session.lock().await;
                return Ok(Response::Runtime(
                    session.status(self.capability.borrow().clone()),
                ));
            }
            Request::GetConfig => {
                return Ok(Response::Config(self.session.lock().await.config.clone()));
            }
            Request::SetConfig(_)
            | Request::ConfigureBuiltin { .. }
            | Request::SetAutoStart(_)
            | Request::SetZoom(_)
            | Request::Pause(_)
            | Request::Resume => {
                let mut session = self.session.lock().await;
                let mut config = session.config.clone();
                match request {
                    Request::SetConfig(settings) => config = settings,
                    Request::ConfigureBuiltin {
                        enabled,
                        listen_mode,
                        endpoint,
                    } => {
                        config.builtin_server = enabled;
                        config.listen_mode = listen_mode;
                        config.endpoint = endpoint;
                    }
                    Request::SetAutoStart(enabled) => config.auto_start = enabled,
                    Request::SetZoom(zoom) => config.ui_zoom_percent = zoom,
                    Request::Pause(until) => config.pause_until_ms = Some(until),
                    Request::Resume => config.pause_until_ms = None,
                    _ => unreachable!(),
                }
                session.configure(&self.root, config).await?;
                self.changes.send_replace(());
                return Ok(Response::Ok);
            }
            Request::IssueInvitation(req) => {
                let code = self.session.lock().await.invite(req).await?;
                return Ok(Response::Invitation(code));
            }
            Request::CopyInvitation(uri) => {
                sc_protocol::PairingUri::parse(&uri)?;
                let capability = self.capability.borrow().clone();
                ensure!(
                    matches!(
                        capability.as_str(),
                        "mock"
                            | "x11"
                            | "ext-data-control"
                            | "wlr-data-control"
                            | "win32"
                            | "macos"
                    ),
                    "sensitive clipboard format unavailable"
                );
                self.writes
                    .send(sc_core::Write {
                        file: None,
                        receipt: 0,
                        activated: false,
                        text: uri,
                        image: None,
                        html: None,
                    })
                    .await
                    .context("clipboard unavailable")?;
                return Ok(Response::Ok);
            }
            Request::Status => {
                let session = self.session.lock().await;
                let Some(client) = session.client() else {
                    return Ok(Response::Text(
                        if session.encrypted() {
                            "vault locked"
                        } else {
                            "unpaired"
                        }
                        .into(),
                    ));
                };
                let status = client.status.borrow();
                return Ok(Response::Text(format!(
                    "{} clipboard={} event_seq={} head_rev={} pending={} notice={:?} {}",
                    if session.paused() {
                        "paused"
                    } else if status.online {
                        "online"
                    } else {
                        "offline"
                    },
                    self.capability.borrow().as_str(),
                    status.cursor.get(),
                    status.head_rev.0,
                    status.pending,
                    status.notice,
                    status.error.as_deref().unwrap_or_default()
                )));
            }
            _ => {}
        }
        let (client, paused) = {
            let session = self.session.lock().await;
            (
                session
                    .client()
                    .cloned()
                    .context("pair this device first")?,
                session.paused(),
            )
        };
        let api = &client.transport;
        let cmd = match request {
            Request::Capabilities => return Ok(Response::Capabilities(api.capabilities().await?)),
            Request::InvitationStatus(id) => {
                return Ok(Response::InvitationStatus(api.invitation(&id).await?));
            }
            Request::RevokeInvitation(id) => {
                api.revoke_invitation(&id).await?;
                return Ok(Response::Ok);
            }
            Request::Devices => return Ok(Response::Devices(api.devices().await?)),
            Request::RevokeDevice(id) => {
                client.remove_device(&id).await?;
                return Ok(Response::Ok);
            }
            Request::GetPolicy => return Ok(Response::Policy(api.policy().await?)),
            Request::SetPolicy(p) => return Ok(Response::Policy(api.set_policy(p).await?)),
            Request::PurgeItems(ids) => Command::PurgeItems(ids),
            Request::PullAndApply => {
                ensure!(
                    !paused && !self.writes.is_closed(),
                    "clipboard paused or unavailable"
                );
                Command::PullAndApply
            }
            Request::UploadCurrent => {
                ensure!(!paused, "sync paused");
                let capability = self.capability.borrow().clone();
                scd::clipboard::upload_current(&capability, &self.clipboard_worker, &client)
                    .await?;
                return Ok(Response::Ok);
            }
            Request::BatchPatch { item_ids, patch } => {
                return Ok(Response::BatchUpdated(
                    client.batch_patch(item_ids, patch).await?,
                ));
            }
            Request::Push(text) => Command::Push(text),
            Request::Pull => Command::Pull,
            Request::PushDir(path) => Command::PushDir(path),
            Request::PullDir(path) => Command::PullDir(path),
            Request::PushFile(path) => Command::PushFile(path),
            Request::PullFile(path) => Command::PullFile(path),
            Request::History => Command::History,
            Request::Query(query) => return Ok(Response::Page(client.query(query).await?)),
            Request::PanelPage => {
                return Ok(Response::Page(match scd::desktop::take_page(&client) {
                    Some(page) => page,
                    None => client.query(Default::default()).await?,
                }));
            }
            Request::Patch {
                item_id,
                expected_record_rev,
                patch,
            } => Command::Patch {
                item_id,
                expected_record_rev,
                patch,
            },
            Request::Paste(item_id) => Command::Activate {
                item_id,
                expected_head_rev: None,
                plain_text_only: false,
            },
            Request::Activate {
                item_id,
                expected_head_rev,
                plain_text_only,
            } => Command::Activate {
                item_id,
                expected_head_rev,
                plain_text_only,
            },
            Request::Thumbnail(id) => return self.thumbnails.load(&client, id).await,
            Request::Wake => Command::Wake,
            Request::GetHead => return Ok(Response::Head(client.status.borrow().head)),
            _ => anyhow::bail!("unsupported command"),
        };
        let result = client.request(cmd).await?;
        if result.is_empty() {
            Ok(Response::Ok)
        } else {
            Ok(Response::Text(result))
        }
    }

    async fn serve(&self, mut stream: impl AsyncRead + AsyncWrite + Unpin) -> Result<()> {
        let IpcFrame::Request(request) =
            timeout(Duration::from_secs(15), ipc::read_frame(&mut stream)).await??
        else {
            anyhow::bail!("expected request")
        };
        if matches!(request, Request::Subscribe) {
            let mut status = self.revisions.subscribe();
            let mut roster = self.roster.subscribe();
            let (mut read, mut write) = tokio::io::split(stream);
            let disconnected = ipc::read_frame(&mut read);
            tokio::pin!(disconnected);
            let mut event = status.borrow_and_update().clone();
            if *roster.borrow() != 0 {
                roster.mark_changed();
            }
            loop {
                ipc::write_frame(&mut write, &IpcFrame::Event(event)).await?;
                event = tokio::select! {
                    _=&mut disconnected=>return Ok(()),
                    result=status.changed()=>{result?;status.borrow_and_update().clone()},
                    result=roster.changed()=>{result?; IpcEvent::RosterChanged { pending: *roster.borrow_and_update() }},
                };
            }
        }
        let stopping = matches!(request, Request::Stop);
        let response = self
            .handle(request)
            .await
            .unwrap_or_else(|e| Response::Error(format!("{e:#}")));
        let stopping = stopping && matches!(response, Response::Ok);
        ipc::write_frame(&mut stream, &IpcFrame::Response(response)).await?;
        if stopping {
            self.stop.notify_one();
        }
        Ok(())
    }
}

async fn resume_timer(deadline: Option<i64>) {
    match deadline {
        None | Some(i64::MAX) => std::future::pending().await,
        Some(end) => loop {
            // Bound each Instant addition, not the persisted pause deadline.
            const MAX_WAIT: Duration = Duration::from_secs(365 * 24 * 60 * 60);
            let remaining =
                Duration::from_millis(end.saturating_sub(session::now_ms()).max(0) as u64);
            tokio::time::sleep(remaining.min(MAX_WAIT)).await;
            if remaining <= MAX_WAIT {
                return;
            }
        },
    }
}

async fn daemon(
    root: PathBuf,
    mock: bool,
    builtin: bool,
    vault: Option<sc_client::EncryptedSession>,
) -> Result<()> {
    sc_storage::private_dir(&root)?;
    let endpoint = endpoint(&root);
    let listener = ipc::Listener::bind(&endpoint)?;
    let (capture, active) = watch::channel(None);
    let session = session::Session::open(&root, builtin, vault, capture).await?;
    let port = ClipboardPort::open_for_session(mock, Some(active.clone()));
    let daemon = Arc::new(Daemon::new(root, session, &port));
    #[cfg(target_os = "linux")]
    if !mock {
        let tray = active.clone();
        tokio::spawn(async move {
            if let Err(e) = scd::desktop::integrate(tray).await {
                eprintln!("desktop bus: {e}");
            }
        });
    }
    let worker = daemon.clipboard_worker.clone();
    let clipboard_task = tokio::spawn(async move {
        if let Err(e) = port.drive(active, &worker).await {
            eprintln!("clipboard: {e:#}");
        }
    });
    let result = {
        let observe = daemon.observe();
        tokio::pin!(observe);
        loop {
            tokio::select! {
                stream = listener.accept() => {
                    let stream = match stream { Ok(stream) => stream, Err(error) => break Err(error.into()) };
                    let state = daemon.clone();
                    tokio::spawn(async move {
                        if let Err(e)=state.serve(stream).await{eprintln!("IPC: {e}");}
                    });
                }
                error=&mut observe=>break error,
                _ = daemon.stop.notified() => break Ok(()),
                _ = tokio::signal::ctrl_c() => break Ok(()),
            }
        }
    };
    clipboard_task.abort();
    let _ = clipboard_task.await;
    daemon.session.lock().await.shutdown().await;
    let (clipboard, thumbnails) = tokio::join!(
        daemon.clipboard_worker.shutdown(),
        daemon.thumbnails.shutdown(),
    );
    clipboard?;
    thumbnails?;
    result
}

#[tokio::test(start_paused = true)]
async fn timed_pause_resumes_and_persists_without_a_wall_clock_wait() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("home");
    sc_storage::private_dir(&root)?;
    let (tx, _active) = watch::channel(None);
    let session = session::Session::open(&root, false, None, tx).await?;
    let port = ClipboardPort::open(true);
    let daemon = Daemon::new(root.clone(), session, &port);
    let until = session::now_ms() + 900_000;
    daemon.handle(Request::Pause(until)).await?;
    assert!(daemon.session.lock().await.paused());
    // Poll the observer before advancing its virtual clock. No task scheduling
    // or IPC startup timing determines whether the timer is installed.
    let observe = daemon.observe();
    tokio::pin!(observe);
    tokio::select! {biased;
        result=&mut observe=>result?,
        _=std::future::ready(())=>{}
    }
    tokio::time::advance(Duration::from_secs(901)).await;
    tokio::select! {biased;
        result=&mut observe=>result?,
        _=std::future::ready(())=>{}
    }
    assert!(!daemon.session.lock().await.paused());
    let persisted: sc_ipc::Config =
        serde_json::from_reader(std::fs::File::open(root.join("config.json"))?)?;
    assert_eq!(persisted.pause_until_ms, None);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn distant_pause_does_not_resume_at_the_first_timer_limit() {
    let span = Duration::from_secs(366 * 24 * 60 * 60);
    for deadline in [i64::MAX - 1, i64::MAX] {
        assert!(timeout(span, resume_timer(Some(deadline))).await.is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn timed_resume_retries_after_persist_failure_without_holding_session() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("home");
    sc_storage::private_dir(&root)?;
    let (tx, _active) = watch::channel(None);
    let session = session::Session::open(&root, false, None, tx).await?;
    let daemon = Daemon::new(root.clone(), session, &ClipboardPort::open(true));
    let until = session::now_ms() + 60_000;
    daemon.handle(Request::Pause(until)).await?;
    let config = root.join("config.json");
    // A directory in the destination slot makes atomic replacement fail,
    // even when run as a privileged user.
    std::fs::remove_file(&config)?;
    std::fs::create_dir(&config)?;
    let observe = daemon.observe();
    tokio::pin!(observe);
    tokio::select! {biased;
        result=&mut observe=>result?,
        _=std::future::ready(())=>{}
    }
    tokio::time::advance(Duration::from_secs(61)).await;
    tokio::select! {biased;
        result=&mut observe=>result?,
        _=std::future::ready(())=>{}
    }
    assert!(daemon.session.try_lock()?.paused());
    std::fs::remove_dir(&config)?;
    tokio::time::advance(Duration::from_secs(6)).await;
    tokio::select! {biased;
        result=&mut observe=>result?,
        _=std::future::ready(())=>{}
    }
    assert!(!daemon.session.try_lock()?.paused());
    let persisted: sc_ipc::Config = serde_json::from_reader(std::fs::File::open(config)?)?;
    assert_eq!(persisted.pause_until_ms, None);
    Ok(())
}
