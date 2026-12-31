mod history_cli;
mod supervisor;
mod thumbnails;
mod vault;
use anyhow::{Context, Result, ensure};
use sc_client::{Client, Command, Credentials};
use sc_core::ContentPolicy;
use sc_ipc::{IpcEvent, endpoint, home};
use sc_ipc::{IpcFrame, IpcRequest as Request, IpcResponse as Response, asynchronous as ipc};
use scd::clipboard::ClipboardPort;
use std::{env, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{Notify, OnceCell, watch},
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
            ensure!(!root.join("vault").try_exists()?, "use scd vault unlock");
            return daemon(root, mock, builtin, None).await;
        }
        Some("pair") => Request::Pair(args.next().context("expected pairing URI")?),
        Some("push") => Request::Push(args.next().context("expected text")?),
        Some("pull") => Request::Pull,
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
            "scd daemon [--mock] [--builtin-server] | vault ... | pair <uri> | push <text> | pull | push-file <path> | pull-file <dest_dir> | push-dir <dir> | pull-dir <dest_dir> | history [--json] | search | star | pin | title | tags | delete | restore | activate | thumbnail | status | wake | stop"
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
    mock: bool,
    builtin: bool,
    session: OnceCell<(Client, watch::Receiver<String>)>,
    stop: Notify,
    thumbnails: thumbnails::Thumbnails,
    clipboard_worker: Arc<scd::worker::Worker>,
    last_open: std::sync::Mutex<Option<std::time::Instant>>,
}

impl Daemon {
    fn start(&self, mut credentials: Credentials) -> Result<(Client, watch::Receiver<String>)> {
        if let Ok(endpoint) = env::var("SC_ENDPOINT") {
            credentials.set_endpoint(&endpoint)?;
        }
        let client = Client::start_with_peer(
            &self.root,
            credentials,
            ContentPolicy::default(),
            self.builtin && cfg!(unix),
        )?;
        self.attach(client)
    }
    fn attach(&self, client: Client) -> Result<(Client, watch::Receiver<String>)> {
        #[cfg(target_os = "linux")]
        if !self.mock {
            let tray = client.clone();
            tokio::spawn(async move {
                if let Err(e) = scd::desktop::integrate(tray).await {
                    eprintln!("desktop bus: {e}");
                }
            });
        }
        let port = ClipboardPort::open(self.mock);
        let capability = port.capability.clone();
        let sync = client.clone();
        let worker = self.clipboard_worker.clone();
        tokio::spawn(async move {
            if let Err(e) = port.attach_with_worker(sync, &worker).await {
                eprintln!("clipboard: {e}");
            }
        });
        Ok((client, capability))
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
            Request::Pair(uri) => {
                ensure!(!self.root.join("vault").try_exists()?, "encrypted profile");
                let mut paired = false;
                self.session
                    .get_or_try_init(|| async {
                        let creds = sc_client::pair(&uri, "scd").await?;
                        creds.save(&self.root)?;
                        paired = true;
                        self.start(creds)
                    })
                    .await?;
                ensure!(paired, "already paired");
                return Ok(Response::Ok);
            }
            Request::Status => {
                let Some((client, capability)) = self.session.get() else {
                    return Ok(Response::Text("unpaired".into()));
                };
                let status = client.status.borrow();
                return Ok(Response::Text(format!(
                    "{} clipboard={} event_seq={} head_rev={} pending={} notice={:?} {}",
                    if status.online { "online" } else { "offline" },
                    capability.borrow().as_str(),
                    status.cursor.get(),
                    status.head_rev.0,
                    status.pending,
                    status.notice,
                    status.error.as_deref().unwrap_or_default()
                )));
            }
            _ => {}
        }
        let (client, _) = self.session.get().context("pair this device first")?;
        let cmd = match request {
            Request::Push(text) => Command::Push(text),
            Request::Pull => Command::Pull,
            Request::PushDir(path) => Command::PushDir(path),
            Request::PullDir(path) => Command::PullDir(path),
            Request::PushFile(path) => Command::PushFile(path),
            Request::PullFile(path) => Command::PullFile(path),
            Request::History => Command::History,
            Request::Query(query) => return Ok(Response::Page(client.query(query).await?)),
            Request::PanelPage => {
                return Ok(Response::Page(match scd::desktop::take_page(client) {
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
            Request::Thumbnail(id) => return self.thumbnails.load(client, id).await,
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
        if matches!(request, Request::Subscribe)
            && let Some((client, _)) = self.session.get()
        {
            let mut status = client.status.clone();
            let (mut read, mut write) = tokio::io::split(stream);
            let disconnected = ipc::read_frame(&mut read);
            tokio::pin!(disconnected);
            loop {
                let event = {
                    let s = status.borrow_and_update();
                    IpcEvent::Revision {
                        revision: s.history_revision,
                        head_rev: s.head_rev.0,
                        online: s.online,
                        pending: s.pending,
                    }
                };
                ipc::write_frame(&mut write, &IpcFrame::Event(event)).await?;
                tokio::select! {
                    _=&mut disconnected=>return Ok(()),
                    result=status.changed()=>result?,
                }
            }
        }
        let stopping = matches!(request, Request::Stop);
        let response = self
            .handle(request)
            .await
            .unwrap_or_else(|e| Response::Error(format!("{e:#}")));
        ipc::write_frame(&mut stream, &IpcFrame::Response(response)).await?;
        if stopping {
            self.stop.notify_one();
        }
        Ok(())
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
    let daemon = Arc::new(Daemon {
        thumbnails: thumbnails::Thumbnails::new(&root),
        clipboard_worker: Arc::new(scd::worker::Worker::lazy()),
        last_open: Default::default(),
        root,
        mock,
        builtin,
        session: OnceCell::new(),
        stop: Notify::new(),
    });
    if let Some(session) = vault {
        let client = Client::start_encrypted(&daemon.root, session, ContentPolicy::default())?;
        let session = daemon.attach(client)?;
        daemon
            .session
            .set(session)
            .map_err(|_| anyhow::anyhow!("already started"))?;
    } else if daemon.root.join("device").try_exists()? {
        let session = daemon.start(Credentials::load(&daemon.root)?)?;
        daemon
            .session
            .set(session)
            .map_err(|_| anyhow::anyhow!("already started"))?;
    }
    let supervisor = builtin
        .then(|| supervisor::Supervisor::launch(&daemon.root))
        .transpose()?;
    let result = loop {
        tokio::select! {
            stream = listener.accept() => {
                let stream = match stream { Ok(stream) => stream, Err(error) => break Err(error.into()) };
                let state = daemon.clone();
                tokio::spawn(async move {
                    let _ = state.serve(stream).await;
                });
            }
            _ = daemon.stop.notified() => break Ok(()),
            _ = tokio::signal::ctrl_c() => break Ok(()),
        }
    };
    let (clipboard, thumbnails) = tokio::join!(
        daemon.clipboard_worker.shutdown(),
        daemon.thumbnails.shutdown(),
    );
    if let Some(supervisor) = supervisor {
        supervisor.shutdown().await;
    }
    clipboard?;
    thumbnails?;
    result
}
