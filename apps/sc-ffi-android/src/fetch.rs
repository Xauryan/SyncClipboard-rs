//! Jobs belong to one Running. Retirement cancels all consumers and old IDs
//! are never accepted by a new profile, even after an immediate re-unlock.
use super::*;
use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicI64, AtomicU64, Ordering},
};

static NEXT: AtomicI64 = AtomicI64::new(1);
pub(super) type Jobs = Mutex<BTreeMap<i64, Job>>;

pub(super) struct Job {
    progress: Arc<AtomicU64>,
    total: u64,
    state: watch::Receiver<&'static str>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Job {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) fn start(item: &str) -> Result<i64> {
    let engine = foreground()?;
    let owner = media::owner(&engine, item)?;
    let fetch = engine
        .runtime
        .block_on(engine.client.start_media_fetch(owner))?;
    // Gate -> jobs is also the order used by manual pause. Never retain
    // the registry lock while waiting for the client actor.
    let gate = engine.gate.blocking_lock();
    ensure!(!gate.manual(), "manually paused");
    let mut jobs = engine.fetch_jobs.lock().expect("fetch jobs");
    ensure!(!*engine.stopped.borrow(), "engine stopped");
    if jobs.len() >= 64 {
        jobs.retain(|_, job| !job.task.is_finished());
    }
    ensure!(jobs.len() < 64, "too many transfers");
    let (send, state) = watch::channel("running");
    let progress = fetch.progress.clone();
    let total = fetch.total;
    let task = engine.runtime.spawn(async move {
        let result = fetch.wait().await;
        send.send_replace(if result.is_ok() { "complete" } else { "failed" });
    });
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    jobs.insert(
        id,
        Job {
            progress,
            total,
            state,
            task,
        },
    );
    Ok(id)
}

pub(super) fn wait(id: i64, timeout_ms: i32) -> Result<String> {
    let engine = active()?;
    let (progress, total, mut state) = {
        let jobs = engine.fetch_jobs.lock().expect("fetch jobs");
        let job = jobs.get(&id).context("unknown transfer")?;
        (job.progress.clone(), job.total, job.state.clone())
    };
    let status = engine.runtime.block_on(async {
        let wait = state.wait_for(|s| *s != "running");
        match tokio::time::timeout(
            Duration::from_millis(timeout_ms.clamp(0, 30000) as u64),
            wait,
        )
        .await
        {
            Ok(Ok(v)) => *v,
            Ok(Err(_)) => "cancelled",
            Err(_) => "running",
        }
    });
    if status != "running" {
        engine.fetch_jobs.lock().expect("fetch jobs").remove(&id);
    }
    Ok(serde_json::json!({
        "job_id":id,"state":status,"received_bytes":progress.load(Ordering::Acquire),"total_bytes":total,
    }).to_string())
}

pub(super) fn cancel(id: i64) -> Result<()> {
    let engine = active()?;
    let mut job = engine
        .fetch_jobs
        .lock()
        .expect("fetch jobs")
        .remove(&id)
        .context("unknown transfer")?;
    job.task.abort();
    let _ = engine.runtime.block_on(&mut job.task);
    Ok(())
}
