//! The IPC listener and native clipboard outlive a profile. All changes to
//! registration, the child process and the persisted settings are serialized.
mod encrypted;
use crate::{autostart, supervisor::Supervisor};
use anyhow::{Context, Result, ensure};
pub(crate) use encrypted::home as vault_home;
use sc_client::{Client, Command, Credentials, EncryptedSession};
use sc_core::ContentPolicy;
use sc_ipc::{Config, Invitation, IssueInvitation, ListenMode, RuntimeStatus, SessionState};
use sc_model::SpaceMode;
use std::{
    env, fs,
    net::SocketAddr,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::watch;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

async fn set_autostart(enabled: bool) -> Result<()> {
    tokio::task::spawn_blocking(move || autostart::set(enabled)).await?
}

fn validate(config: &Config) -> Result<()> {
    config.validate()?;
    if let Some(ep) = &config.endpoint {
        ensure!(
            sc_protocol::valid_endpoint(ep),
            "expected endpoint host:port"
        );
    }
    Ok(())
}

fn stage(root: &Path, config: &Config) -> Result<tempfile::NamedTempFile> {
    use std::io::Write;
    let mut tmp = tempfile::NamedTempFile::new_in(root)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    serde_json::to_writer_pretty(&mut tmp, config)?;
    tmp.write_all(b"\n")?;
    tmp.as_file().sync_all()?;
    Ok(tmp)
}

enum Profile {
    Unpaired,
    Plain(Client),
    VaultLocked,
    Vault(Client),
}
impl Profile {
    fn state(&self) -> SessionState {
        match self {
            Self::Unpaired => SessionState::Unpaired,
            Self::Plain(_) => SessionState::PlainReady,
            Self::VaultLocked => SessionState::VaultLocked,
            Self::Vault(c) if !c.status.borrow().approved || c.key_epoch() == Some(0) => {
                SessionState::VaultPendingApproval
            }
            Self::Vault(_) => SessionState::VaultReady,
        }
    }
    fn client(&self) -> Option<&Client> {
        match self {
            Self::Plain(client) | Self::Vault(client) => Some(client),
            _ => None,
        }
    }
}

pub struct Session {
    pub config: Config,
    server: Option<Supervisor>,
    advertisements: tokio::task::JoinSet<()>,
    profile: Profile,
    bind: SocketAddr,
    capture: watch::Sender<Option<Client>>,
}

impl Session {
    pub async fn open(
        root: &Path,
        builtin: bool,
        vault: Option<EncryptedSession>,
        capture: watch::Sender<Option<Client>>,
    ) -> Result<Self> {
        let path = root.join("config.json");
        let mut config: Config = if path.try_exists()? {
            serde_json::from_reader(fs::File::open(&path)?)?
        } else {
            Config::default()
        };
        if !config.paused(now_ms()) {
            config.pause_until_ms = None;
        }
        config.builtin_server |= builtin;
        let bind: SocketAddr = env::var("SC_LISTEN")
            .unwrap_or_else(|_| "127.0.0.1:8765".into())
            .parse()?;
        if builtin && !bind.ip().is_loopback() {
            config.listen_mode = ListenMode::Lan;
        }
        if let Ok(ep) = env::var("SC_ENDPOINT")
            && !ep.is_empty()
        {
            config.endpoint = Some(ep);
        }
        validate(&config)?;
        let online = config.pause_until_ms.is_none();
        let profile = if vault.is_some() || encrypted::home(root).join("vault").try_exists()? {
            Profile::VaultLocked
        } else {
            Profile::Unpaired
        };
        let mut session = Self {
            config,
            profile,
            server: None,
            advertisements: tokio::task::JoinSet::new(),
            bind,
            capture,
        };
        if session.config.builtin_server {
            session
                .start_server(root, session.config.listen_mode)
                .await?;
        } else if matches!(session.profile, Profile::Unpaired)
            && root.join("device").try_exists()?
        {
            let mut creds = Credentials::load(root)?;
            if let Some(ep) = &session.config.endpoint {
                creds.set_endpoint(ep)?;
            }
            session.config.endpoint = Some(creds.endpoint().to_owned());
            session.profile = Profile::Plain(Client::start_plain(
                root,
                creds,
                Default::default(),
                false,
                online,
            )?);
        }
        if let Some(vault) = vault {
            session.install(root, vault)?;
        } else if matches!(session.profile, Profile::VaultLocked)
            && session.config.e2ee_remember_keystore
        {
            // A locked or unavailable keyring is a normal startup state.
            if let Ok(vault) = encrypted::unlock(root, None, false).await {
                session.install(root, vault)?;
            }
        }
        stage(root, &session.config)?.persist(&path)?;
        session.attach();
        session.advertise();
        Ok(session)
    }

    pub fn client(&self) -> Option<&Client> {
        self.profile.client()
    }
    pub fn encrypted(&self) -> bool {
        matches!(self.profile, Profile::Vault(_) | Profile::VaultLocked)
    }
    pub fn paused(&self) -> bool {
        self.config.pause_until_ms.is_some()
    }

    fn clipboard_settings(&self) {
        if let Some(client) = self.client() {
            let c = &self.config;
            client.configure_files((c.file_sync_enabled && !self.paused()).then_some(
                sc_core::tree::preflight::Limits {
                    max_file_bytes: c.file_sync_max_bytes,
                    max_total_bytes: c.dir_sync_max_bytes,
                    max_entries: c.dir_sync_max_entries as usize,
                    max_depth: if c.dir_sync_enabled {
                        c.dir_sync_max_depth as usize
                    } else {
                        0
                    },
                    ..Default::default()
                },
            ));
            #[cfg(target_os = "linux")]
            scd::clipboard::set_auto_paste(c.auto_paste_enabled);
        }
    }

    fn attach(&self) {
        self.clipboard_settings();
        self.capture
            .send_replace(self.client().filter(|_| !self.paused()).cloned());
    }

    pub fn status(&self, clipboard: String) -> RuntimeStatus {
        let client = self.client();
        let status = client.map(|c| c.status.borrow());
        RuntimeStatus {
            state: self.profile.state(),
            online: !self.paused() && status.as_ref().is_some_and(|s| s.online),
            pending: status.as_ref().map_or(0, |s| s.pending),
            paused: self.paused(),
            clipboard,
            server_address: self
                .server
                .as_ref()
                .filter(|s| s.running())
                .map(|s| s.address.to_string()),
            endpoint: self
                .config
                .endpoint
                .clone()
                .or_else(|| self.server.as_ref().and_then(Supervisor::advertised)),
            error: status
                .as_ref()
                .filter(|_| !self.paused())
                .and_then(|s| s.error.clone()),
            encrypted: self.encrypted(),
            pending_approvals: status.as_ref().map_or(0, |s| s.pending_approvals),
            web_admin_url: None,
        }
    }

    pub async fn pair(&mut self, root: &Path, uri: &str) -> Result<()> {
        ensure!(
            matches!(self.profile, Profile::Unpaired) && !root.join("device").try_exists()?,
            "already paired"
        );
        let creds = sc_client::pair(uri, "scd").await?;
        let endpoint = creds.endpoint().to_owned();
        let mut config = self.config.clone();
        config.endpoint = Some(endpoint);
        let tmp = stage(root, &config)?;
        self.register(root, creds, false)?;
        self.config = config;
        self.attach();
        tmp.persist(root.join("config.json"))?;
        Ok(())
    }

    fn register(&mut self, root: &Path, creds: Credentials, local: bool) -> Result<()> {
        let client = Client::start_plain(
            root,
            creds.clone(),
            Default::default(),
            local && cfg!(unix),
            !self.paused(),
        )?;
        creds.save(root)?;
        self.profile = Profile::Plain(client);
        Ok(())
    }

    async fn start_server(&mut self, root: &Path, mode: ListenMode) -> Result<()> {
        if matches!(self.profile, Profile::Vault(_) | Profile::VaultLocked) {
            ensure!(
                root.join("vault-server/server.db").is_file(),
                "this vault belongs to a remote server"
            );
            let server = Supervisor::launch(root, mode, self.bind, SpaceMode::Encrypted).await?;
            if let Profile::Vault(client) = &mut self.profile {
                let creds = &client.transport.credentials;
                ensure!(
                    creds.space == server.space && creds.pin == server.pin,
                    "built-in service identity mismatch"
                );
                client.set_endpoint(&server.local_endpoint()).await?;
            }
            self.bind.set_port(server.address.port());
            self.server = Some(server);
            return Ok(());
        }
        let stored = if root.join("device").try_exists()? {
            ensure!(
                root.join("server/server.db").is_file(),
                "already paired to a different service"
            );
            Some(Credentials::load(root)?)
        } else {
            None
        };
        let server = Supervisor::launch(root, mode, self.bind, SpaceMode::Plain).await?;
        let endpoint = server.local_endpoint();
        let result = async {
            if let Some(mut creds) = stored {
                ensure!(
                    creds.space == server.space && creds.pin == server.pin,
                    "built-in service identity mismatch"
                );
                creds.set_endpoint(&endpoint)?;
                if let Profile::Plain(client) = &mut self.profile {
                    if client.transport.credentials.endpoint() != endpoint {
                        client.set_endpoint(&endpoint).await?;
                    }
                } else {
                    self.profile = Profile::Plain(Client::start_plain(
                        root,
                        creds,
                        Default::default(),
                        cfg!(unix),
                        !self.paused(),
                    )?);
                }
            } else {
                let bootstrap = server.invite(endpoint, 60, true).await?;
                let creds = sc_client::pair(&bootstrap.uri, "scd").await?;
                self.register(root, creds, true)?;
            }
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(e) = result {
            server.shutdown().await;
            return Err(e);
        }
        self.bind.set_port(server.address.port());
        self.server = Some(server);
        Ok(())
    }
    fn advertise(&mut self) {
        self.advertisements = tokio::task::JoinSet::new();
        if self.config.lan_mdns_enabled
            && self.config.listen_mode == ListenMode::Lan
            && let Some(server) = &self.server
            && let Some(address) = server.advertised().and_then(|ep| ep.parse().ok())
        {
            let running = server.running.clone();
            self.advertisements.spawn(async move {
                if let Err(e) = sc_client::mdns::advertise(address, running).await {
                    eprintln!("LAN discovery: {e}");
                }
            });
        }
    }

    pub async fn shutdown(&mut self) {
        self.advertisements.shutdown().await;
        if let Some(server) = self.server.take() {
            server.shutdown().await;
        }
    }

    pub async fn invite(&self, mut req: IssueInvitation) -> Result<Invitation> {
        let client = self.client().context("pair this device first")?;
        if req.endpoint.is_empty() {
            req.endpoint = if let Some(ep) = &self.config.endpoint {
                ep.clone()
            } else if let Some(server) = &self.server {
                server
                    .advertised()
                    .context("set a reachable LAN host:port")?
            } else {
                client.transport.credentials.endpoint().to_owned()
            };
        }
        if let Some(server) = &self.server
            && req.alt.is_empty()
        {
            return server.invite(req.endpoint, req.ttl_secs, false).await;
        }
        client.transport.invite(&req).await
    }

    pub async fn configure(&mut self, root: &Path, mut next: Config) -> Result<()> {
        validate(&next)?;
        if !next.paused(now_ms()) {
            next.pause_until_ms = None;
        }
        let old = self.config.clone();
        if old == next {
            return Ok(());
        }
        let tmp = stage(root, &next)?;
        let restart =
            next.builtin_server && (self.server.is_none() || old.listen_mode != next.listen_mode);
        let change_endpoint =
            !old.builtin_server && !next.builtin_server && old.endpoint != next.endpoint;
        let login = next.auto_start;
        if login != old.auto_start {
            set_autostart(login).await?;
        }
        let change = async {
            if restart {
                self.shutdown().await;
                self.start_server(root, next.listen_mode).await?;
            }
            if change_endpoint
                && let Profile::Plain(client) | Profile::Vault(client) = &mut self.profile
            {
                let ep = next.endpoint.as_deref().context("missing endpoint")?;
                client.set_endpoint(ep).await?;
            }
            tmp.persist(root.join("config.json"))?;
            Ok::<_, anyhow::Error>(())
        }
        .await;
        if let Err(error) = change {
            if login != old.auto_start
                && let Err(e) = set_autostart(old.auto_start).await
            {
                eprintln!("restore login entry: {e}");
            }
            if restart {
                self.shutdown().await;
                if old.builtin_server {
                    self.start_server(root, old.listen_mode)
                        .await
                        .context("restore previous listener")?;
                    self.advertise();
                }
            } else if change_endpoint
                && let (Some(ep), Profile::Plain(client) | Profile::Vault(client)) =
                    (old.endpoint.as_deref(), &mut self.profile)
                && client.transport.credentials.endpoint() != ep
            {
                client.set_endpoint(ep).await?;
            }
            return Err(error);
        }
        if !next.builtin_server {
            self.shutdown().await;
        }
        self.config = next;
        if restart || old.lan_mdns_enabled != self.config.lan_mdns_enabled {
            self.advertise();
        }
        self.clipboard_settings();
        if self.paused() != old.pause_until_ms.is_some() || restart {
            let paused = self.paused();
            if paused {
                self.capture.send_replace(None);
            }
            if let Some(client) = self.profile.client() {
                if !paused {
                    // Consume writes from before the pause, never echo them on resume.
                    let mut fresh = client.clone();
                    fresh.writes.mark_unchanged();
                    self.capture.send_replace(Some(fresh));
                }
                client.request(Command::Network(!paused)).await?;
            }
        }
        Ok(())
    }
}
