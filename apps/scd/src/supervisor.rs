//! Only the owner task reads the pipe. A cancelled caller cannot desynchronize
//! the next request, and loss of either pipe causes a fresh Ready handshake.
use anyhow::{Context, Result, ensure};
use sc_ipc::{Invitation, ListenMode};
use sc_model::{SpaceId, SpaceMode};
use sc_protocol::{
    PairingUri,
    supervisor::{LIMIT, Message},
};
use std::{
    net::{IpAddr, SocketAddr},
    path::Path,
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time::{Instant, timeout},
};

type Request = (Message, oneshot::Sender<Result<Message>>);

pub struct Supervisor {
    pub address: SocketAddr,
    pub pin: [u8; 32],
    pub space: SpaceId,
    mode: SpaceMode,
    requests: mpsc::Sender<Request>,
    pub running: watch::Receiver<bool>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

struct Process {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    address: SocketAddr,
    pin: [u8; 32],
    space: SpaceId,
}

async fn read(input: &mut ChildStdout) -> Result<Message> {
    let len = input.read_u32_le().await? as usize;
    ensure!(len <= LIMIT, "oversized server frame");
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes).await?;
    Ok(Message::decode(&bytes)?)
}

impl Process {
    async fn start(root: &Path, bind: SocketAddr, expected: SpaceMode) -> Result<Self> {
        let exe = std::env::current_exe()?
            .with_file_name(format!("sc-server{}", std::env::consts::EXE_SUFFIX));
        let mut cmd = Command::new(exe);
        cmd.arg("--supervised");
        if expected == SpaceMode::Encrypted {
            cmd.arg("--encrypted")
                .env("SC_SERVER_DIR", root.join("vault-server"));
        } else {
            let peer = sc_core::SyncCoordinator::cas_dir(root);
            cmd.arg(format!(
                "--peer-cas-readonly-dir={}",
                peer.to_str().context("UTF-8 CAS path")?
            ))
            .env("SC_SERVER_DIR", root.join("server"));
        }
        let mut child = cmd
            .env("SC_LISTEN", bind.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdin = child.stdin.take().context("server stdin")?;
        let mut stdout = child.stdout.take().context("server stdout")?;
        let Message::Ready {
            address,
            spki_pin,
            space_id,
            mode,
        } = timeout(Duration::from_secs(10), read(&mut stdout)).await??
        else {
            anyhow::bail!("expected server Ready");
        };
        ensure!(mode == expected, "built-in server mode mismatch");
        Ok(Self {
            child,
            stdin,
            stdout,
            address: address.parse()?,
            pin: spki_pin,
            space: space_id,
        })
    }

    async fn request(&mut self, req: Message) -> Result<Message> {
        self.stdin.write_all(&req.frame()?).await?;
        read(&mut self.stdout).await
    }
    async fn stop(self) {
        drop(self.stdin);
        scd::worker::reap(self.child, true).await;
    }
}

fn listener(mode: ListenMode, mut preferred: SocketAddr) -> SocketAddr {
    // Preserve an explicitly selected interface, but never carry a LAN
    // binding over when the user switches back to loopback.
    match mode {
        ListenMode::Loopback if !preferred.ip().is_loopback() => {
            preferred.set_ip(IpAddr::from([127, 0, 0, 1]))
        }
        ListenMode::Lan if preferred.ip().is_loopback() => {
            preferred.set_ip(IpAddr::from([0, 0, 0, 0]))
        }
        _ => {}
    }
    preferred
}

impl Supervisor {
    pub async fn launch(
        root: &Path,
        mode: ListenMode,
        preferred: SocketAddr,
        space_mode: SpaceMode,
    ) -> Result<Self> {
        let mut process = Process::start(root, listener(mode, preferred), space_mode).await?;
        let (address, pin, space) = (process.address, process.pin, process.space);
        let root = root.to_path_buf();
        let (stop, mut closing) = oneshot::channel();
        let (requests, mut rx) = mpsc::channel::<Request>(8);
        let (live, running) = watch::channel(true);
        let task = tokio::spawn(async move {
            let mut delay = Duration::ZERO;
            loop {
                let started = Instant::now();
                loop {
                    tokio::select! {
                        _=&mut closing=>{process.stop().await;return;}
                        status=process.child.wait()=>{eprintln!("sc-server exited: {status:?}");break;}
                        req=rx.recv()=>{
                            let Some((message,reply))=req else{process.stop().await;return};
                            let response=timeout(Duration::from_secs(8),process.request(message)).await.map_err(anyhow::Error::from).and_then(|v|v);
                            let failed=response.is_err();
                            let _=reply.send(response);
                            if failed{process.stop().await;break;}
                        }
                    }
                }
                live.send_replace(false);
                delay = restart_delay(delay, started.elapsed());
                loop {
                    tokio::select! {
                        _=&mut closing=>return,
                        _=tokio::time::sleep(delay)=>{}
                    }
                    match Process::start(&root, address, space_mode).await {
                        Ok(next) if next.pin == pin && next.space == space => {
                            process = next;
                            live.send_replace(true);
                            break;
                        }
                        Ok(other) => {
                            other.stop().await;
                            eprintln!("server identity changed");
                            return;
                        }
                        Err(e) => {
                            eprintln!("restart sc-server: {e}");
                            delay = restart_delay(delay, Duration::ZERO);
                        }
                    }
                }
            }
        });
        Ok(Self {
            address,
            pin,
            space,
            mode: space_mode,
            requests,
            running,
            stop,
            task,
        })
    }

    pub fn local_endpoint(&self) -> String {
        if self.address.ip().is_unspecified() {
            let local = if self.address.is_ipv6() {
                IpAddr::from(std::net::Ipv6Addr::LOCALHOST)
            } else {
                IpAddr::from([127, 0, 0, 1])
            };
            SocketAddr::new(local, self.address.port()).to_string()
        } else {
            self.address.to_string()
        }
    }
    /// Ask the kernel for its preferred outbound interface without sending
    /// a packet. An explicit advertised endpoint takes priority on multi-NIC hosts.
    pub fn advertised(&self) -> Option<String> {
        if !self.address.ip().is_unspecified() {
            return Some(self.local_endpoint());
        }
        let (bind, target) = if self.address.is_ipv6() {
            ("[::]:0", "[2001:db8::1]:9")
        } else {
            ("0.0.0.0:0", "192.0.2.1:9")
        };
        let route = std::net::UdpSocket::bind(bind).ok()?;
        route.connect(target).ok()?;
        let ip = route.local_addr().ok()?.ip();
        (!ip.is_unspecified() && !ip.is_loopback())
            .then(|| SocketAddr::new(ip, self.address.port()).to_string())
    }
    pub fn running(&self) -> bool {
        *self.running.borrow() && !self.task.is_finished()
    }

    pub async fn invite(
        &self,
        endpoint: String,
        ttl_secs: u32,
        bootstrap: bool,
    ) -> Result<Invitation> {
        ensure!(self.running(), "built-in server unavailable");
        ensure!(sc_protocol::valid_endpoint(&endpoint), "expected host:port");
        let message = if bootstrap {
            Message::BootstrapLocalDevice
        } else {
            Message::IssueInvitation {
                endpoint: endpoint.clone(),
                ttl_secs,
            }
        };
        let (reply, rx) = oneshot::channel();
        self.requests
            .send((message, reply))
            .await
            .map_err(|_| anyhow::anyhow!("server pipe closed"))?;
        let result = timeout(Duration::from_secs(10), rx).await???;
        if let Message::Rejected { code } = result {
            anyhow::bail!("server rejected invitation ({code})");
        }
        let Message::LocalInvitation {
            invitation_id,
            token,
            expires_at_ms,
            admin,
        } = result
        else {
            anyhow::bail!("unexpected supervisor reply")
        };
        let uri = PairingUri {
            space_id: self.space,
            endpoint,
            pin: self.pin,
            token,
            mode: Some(self.mode),
            admin,
            exp: Some((expires_at_ms + 999) / 1000),
            alt: vec![],
        }
        .encode()?;
        Ok(Invitation {
            invitation_id: hex::encode(invitation_id),
            uri,
            expires_at_ms,
        })
    }
    pub async fn shutdown(self) {
        let _ = self.stop.send(());
        if let Err(e) = self.task.await {
            eprintln!("server supervisor: {e}");
        }
    }
}
fn restart_delay(previous: Duration, uptime: Duration) -> Duration {
    let first = Duration::from_secs(2);
    if uptime > Duration::from_secs(10) {
        first
    } else {
        (previous * 2).clamp(first, Duration::from_secs(30))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn listener_respects_interface_and_loopback_switch() -> Result<()> {
        let local = "127.0.0.1:8765".parse()?;
        let fixed = "192.0.2.5:8765".parse()?;
        assert_eq!(listener(ListenMode::Loopback, fixed), local);
        assert_eq!(listener(ListenMode::Lan, fixed), fixed);
        assert_eq!(listener(ListenMode::Lan, local), "0.0.0.0:8765".parse()?);
        Ok(())
    }
    #[test]
    fn repeated_exits_back_off_until_a_stable_run() {
        let mut delay = Duration::ZERO;
        for expected in [2, 4, 8, 16, 30, 30] {
            delay = restart_delay(delay, Duration::ZERO);
            assert_eq!(delay, Duration::from_secs(expected));
        }
        assert_eq!(restart_delay(delay, Duration::from_secs(10)), delay);
        assert_eq!(
            restart_delay(delay, Duration::from_secs(11)),
            Duration::from_secs(2)
        );
    }
}
