use anyhow::{Context, Result};
use sc_ipc::{IpcFrame, IpcResponse, Task, WorkerJob, asynchronous as ipc};
use std::{io, process::Stdio, time::Duration};
use tokio::{
    process::{Child, Command},
    sync::{mpsc, oneshot},
    time::{sleep, timeout},
};

type Request = (WorkerJob, oneshot::Sender<Result<()>>);

/// Only paths cross the anonymous pipes. Idle children are reaped even when
/// there is no next request. The worker announces immediate high-water exits.
pub struct Worker {
    send: mpsc::Sender<Option<Request>>,
    task: tokio::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

#[cfg(test)]
pub(crate) static LAUNCHES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn start() -> Result<Child> {
    #[cfg(test)]
    LAUNCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::current_exe()?
        .with_file_name(format!("sc-worker{}", std::env::consts::EXE_SUFFIX));
    start_at(&path)
}

fn start_at(path: &std::path::Path) -> Result<Child> {
    let mut command = Command::new(path);
    command.env_clear();
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    Ok(command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?)
}

pub async fn reap(mut child: Child, graceful: bool) {
    drop(child.stdin.take());
    if graceful
        && matches!(
            timeout(Duration::from_secs(2), child.wait()).await,
            Ok(Ok(_))
        )
    {
        return;
    }
    // Tokio kill also waits for the child to be reaped.
    let _ = child.kill().await;
}

async fn exchange(child: &mut Child, request: &IpcFrame) -> Result<bool> {
    ipc::write_frame(child.stdin.as_mut().context("worker stdin")?, request).await?;
    match ipc::read_frame(child.stdout.as_mut().context("worker stdout")?).await? {
        IpcFrame::Response(IpcResponse::WorkerDone { retire }) => Ok(retire),
        IpcFrame::Response(IpcResponse::Error(message)) => anyhow::bail!("{message}"),
        _ => anyhow::bail!("unexpected worker response"),
    }
}

async fn dispatch(
    process: &mut Option<Child>,
    job: WorkerJob,
    start: &impl Fn() -> Result<Child>,
) -> Result<()> {
    // Jobs always target fresh paths inside a private temporary directory.
    // Never remove a file that predates this request.
    anyhow::ensure!(
        !tokio::fs::try_exists(&job.output).await?,
        "worker output exists"
    );
    let output = job.output.clone();
    let request = IpcFrame::Work(job);
    let mut retried = false;
    loop {
        let mut child = match process.take() {
            Some(child) => child,
            None => start()?,
        };
        let result = timeout(Duration::from_secs(30), exchange(&mut child, &request))
            .await
            .unwrap_or_else(|e| Err(e.into()));
        match result {
            Ok(retire) => {
                if retire {
                    reap(child, true).await;
                } else {
                    *process = Some(child);
                }
                return Ok(());
            }
            Err(error) => {
                reap(child, false).await;
                let disconnected = error.downcast_ref::<io::Error>().is_some_and(|e| {
                    matches!(
                        e.kind(),
                        io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof
                    )
                });
                if retried || !disconnected {
                    return Err(error);
                }
                // The child has been reaped. Its output may have reached disk
                // just before we lost the response on the pipe.
                match tokio::fs::remove_file(&output).await {
                    Ok(()) => (),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e.into()),
                }
                retried = true;
            }
        }
    }
}

impl Worker {
    #[cfg(test)]
    pub(crate) fn test_binary() -> Result<Self> {
        let name = format!("sc-worker{}", std::env::consts::EXE_SUFFIX);
        let path = std::env::current_exe()?
            .ancestors()
            .find(|dir| {
                matches!(
                    dir.file_name().and_then(|n| n.to_str()),
                    Some("debug" | "release")
                )
            })
            .map(|dir| dir.join(name))
            .filter(|p| p.is_file())
            .context("missing sc-worker, run cargo build --locked -p sc-worker")?;
        Ok(Self::supervise(move || start_at(&path)))
    }

    pub fn lazy() -> Self {
        Self::supervise(start)
    }

    fn supervise(start: impl Fn() -> Result<Child> + Send + Sync + 'static) -> Self {
        let (send, mut requests) = mpsc::channel::<Option<Request>>(4);
        let task = tokio::spawn(async move {
            let mut process: Option<Child> = None;
            loop {
                let next = if let Some(child) = &mut process {
                    // Polling Child::wait closes its stdin even if a request wins
                    // the select. Keep the pipe outside Child until dispatch.
                    let input = child.stdin.take();
                    tokio::select! {
                        biased;
                        _ = child.wait() => { process = None; continue; }
                        req = requests.recv() => {
                            child.stdin = input;
                            req
                        }
                        _ = sleep(Duration::from_secs(4)) => {
                            drop(input);
                            reap(process.take().expect("idle child"), true).await;
                            continue;
                        }
                    }
                } else {
                    requests.recv().await
                };
                let Some(Some((job, reply))) = next else {
                    break;
                };
                let result = dispatch(&mut process, job, &start).await;
                let _ = reply.send(result);
            }
            if let Some(child) = process {
                reap(child, false).await;
            }
        });
        Self {
            send,
            task: tokio::sync::Mutex::new(Some(task)),
        }
    }

    pub async fn shutdown(&self) -> Result<()> {
        if let Some(task) = self.task.lock().await.take() {
            let _ = self.send.send(None).await;
            task.await?;
        }
        Ok(())
    }

    pub async fn run(&self, job: WorkerJob) -> Result<()> {
        let (send, recv) = oneshot::channel();
        self.send
            .send(Some((job, send)))
            .await
            .map_err(|_| anyhow::anyhow!("worker stopped"))?;
        recv.await?
    }

    pub async fn convert(&self, task: Task, bytes: &[u8]) -> Result<Vec<u8>> {
        let mut builder = tempfile::Builder::new();
        builder.prefix("sc-worker-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = builder.tempdir()?;
        let input = dir.path().join("in");
        let output = dir.path().join("out");
        tokio::fs::write(&input, bytes).await?;
        self.run(WorkerJob {
            task,
            input,
            output: output.clone(),
        })
        .await?;
        Ok(tokio::fs::read(output).await?)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use sc_ipc::encode_frame;
    use std::{fs, path::Path, time::Instant};

    fn job(dir: &Path) -> WorkerJob {
        WorkerJob {
            task: Task::SanitizeHtml,
            input: "in".into(),
            output: dir.join("out"),
        }
    }

    // The pipe peer deliberately loses the third reply. Recording each PID
    // lets the test distinguish a reaped child from a zombie awaiting wait().
    fn peer(dir: &Path, retire: bool) -> Result<Worker> {
        let len = encode_frame(&IpcFrame::Work(job(dir)))?.len();
        let response = encode_frame(&IpcFrame::Response(IpcResponse::WorkerDone { retire }))?;
        let escaped = response
            .iter()
            .map(|byte| format!("\\{byte:03o}"))
            .collect::<String>();
        let script = format!(
            r#"
            echo $$ >> pids
            for attempt in 1 2 3; do
                dd bs=1 count={len} of=frame 2>/dev/null
                if [ ! -s frame ]; then echo $$ >> closed; exit 0; fi
                if [ "$attempt" = 3 ]; then echo lost > out; exit 0; fi
                if [ "$(wc -l < pids)" = 2 ]; then
                    (set -C; echo retried > out) || exit 1
                fi
                printf '{escaped}'
            done
        "#
        );
        let root = dir.to_owned();
        Ok(Worker::supervise(move || {
            Ok(Command::new("/bin/sh")
                .env_clear()
                .arg("-c")
                .arg(&script)
                .current_dir(&root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .kill_on_drop(true)
                .spawn()?)
        }))
    }

    #[tokio::test]
    async fn reuse_recovers_lost_reply_and_idle_reaps_both_children() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let worker = peer(dir.path(), false)?;
        worker.run(job(dir.path())).await?;
        worker.run(job(dir.path())).await?;
        let pids = dir.path().join("pids");
        let first = fs::read_to_string(&pids)?;
        assert_eq!(first.lines().count(), 1);
        worker.run(job(dir.path())).await?;
        assert_eq!(fs::read_to_string(dir.path().join("out"))?, "retried\n");
        let children = fs::read_to_string(&pids)?;
        let [old, new] = children.lines().collect::<Vec<_>>()[..] else {
            anyhow::bail!("expected one retry")
        };
        assert!(!Path::new(&format!("/proc/{old}")).exists());
        let current = format!("/proc/{new}");
        let start = Instant::now();
        timeout(Duration::from_secs(7), async {
            while Path::new(&current).exists() {
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await?;
        assert!(start.elapsed() >= Duration::from_secs(3));
        assert_eq!(fs::read_to_string(dir.path().join("closed"))?.trim(), new);
        Ok(())
    }

    #[tokio::test]
    async fn shutdown_waits_for_idle_child() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let worker = peer(dir.path(), false)?;
        worker.run(job(dir.path())).await?;
        let pid = fs::read_to_string(dir.path().join("pids"))?;
        worker.shutdown().await?;
        assert!(!Path::new(&format!("/proc/{}", pid.trim())).exists());
        assert!(worker.run(job(dir.path())).await.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn retire_waits_for_graceful_exit_before_reply() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let worker = peer(dir.path(), true)?;
        worker.run(job(dir.path())).await?;
        let pid = fs::read_to_string(dir.path().join("pids"))?;
        assert_eq!(fs::read_to_string(dir.path().join("closed"))?, pid);
        assert!(!Path::new(&format!("/proc/{}", pid.trim())).exists());
        Ok(())
    }
}
