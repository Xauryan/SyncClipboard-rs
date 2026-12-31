use anyhow::{Context, Result};
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    process::{Child, Command},
    sync::oneshot,
    task::JoinHandle,
    time::Instant,
};

pub struct Supervisor {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

fn start(root: &Path) -> Result<Child> {
    let exe = std::env::current_exe()?
        .with_file_name(format!("sc-server{}", std::env::consts::EXE_SUFFIX));
    let peer = sc_core::SyncCoordinator::cas_dir(root);
    Ok(Command::new(exe)
        .arg("--supervised")
        .arg(format!(
            "--peer-cas-readonly-dir={}",
            peer.to_str().context("UTF-8 CAS path")?
        ))
        .env("SC_SERVER_DIR", root.join("server"))
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?)
}

fn restart_delay(previous: Duration, uptime: Duration) -> Duration {
    let first = Duration::from_secs(2);
    if uptime > Duration::from_secs(10) {
        first
    } else {
        (previous * 2).clamp(first, Duration::from_secs(30))
    }
}

impl Supervisor {
    pub fn launch(root: &Path) -> Result<Self> {
        let mut child = start(root)?;
        let root = root.to_path_buf();
        let (stop, mut closing) = oneshot::channel();
        let task = tokio::spawn(async move {
            let mut delay = Duration::ZERO;
            loop {
                let started = Instant::now();
                // Child::wait closes an attached stdin. Keep it outside the select.
                let pipe = child.stdin.take();
                tokio::select! {
                    _=&mut closing=>{
                        drop(pipe);
                        scd::worker::reap(child,true).await;
                        return;
                    }
                    status=child.wait()=>eprintln!("sc-server exited: {status:?}"),
                }
                delay = restart_delay(delay, started.elapsed());
                loop {
                    tokio::select! {
                        _=&mut closing=>return,
                        _=tokio::time::sleep(delay)=>{}
                    }
                    match start(&root) {
                        Ok(next) => {
                            child = next;
                            break;
                        }
                        Err(e) => {
                            eprintln!("restart sc-server: {e}");
                            delay = restart_delay(delay, Duration::ZERO);
                        }
                    }
                }
            }
        });
        Ok(Self { stop, task })
    }
    pub async fn shutdown(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
