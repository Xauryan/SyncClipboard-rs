use super::*;
use sc_model::PushRegistration;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(Clone)]
pub(super) struct Gate {
    network: bool,
    screen: bool,
    pub until: i64,
}
impl Gate {
    pub fn load(home: &Path) -> Result<Self> {
        let file = home.join("pause");
        let until = if file.try_exists()? {
            std::fs::read_to_string(file)?.parse()?
        } else {
            0
        };
        Ok(Self {
            network: true,
            screen: true,
            until,
        })
    }

    pub fn paused(&self) -> bool {
        self.until > now()
    }
}

impl Running {
    pub fn pause_until(&self) -> i64 {
        let gate = self.gate.blocking_lock();
        if gate.paused() { gate.until } else { 0 }
    }

    pub fn pause(&self, until: i64) -> Result<()> {
        ensure!(until == 0 || until > now(), "pause has already expired");
        let mut gate = self.gate.blocking_lock();
        ensure!(!*self.stopped.borrow(), "engine stopped");
        atomic_write(&self.home, "pause", until.to_string().as_bytes())?;
        gate.until = until;
        self.schedule_resume(until);
        self.runtime.block_on(
            self.client
                .request(Command::Network(gate.network && !gate.paused())),
        )?;
        Ok(())
    }

    pub fn schedule_resume(&self, until: i64) {
        if until == 0 || until == i64::MAX {
            return;
        }
        let gate = self.gate.clone();
        let client = self.client.clone();
        self.runtime.spawn(async move {
            while until > now() {
                tokio::time::sleep(Duration::from_millis((until - now()).max(1) as u64)).await;
            }
            let mut state = gate.lock().await;
            if state.until == until {
                state.until = 0;
                let _ = client.request(Command::Network(state.network)).await;
            }
        });
    }

    // Recovery installed epochs using the recovery seed. The old actor
    // cannot fetch missing device grants, so replace it with an offline
    // client opened from the sealed epochs, then restore its connection gates.
    pub fn reload_recovered_vault(&self) -> Result<()> {
        let runtime = runtime()?;
        let client = {
            let _guard = runtime.enter();
            let session = self.vault()?.session(&self.home)?;
            Client::start_vault(&self.home, session, Default::default(), false)?
        };
        let mut gate = self.gate.blocking_lock();
        if !gate.screen {
            runtime.block_on(client.request(Command::Screen(false)))?;
        }
        self.runtime
            .block_on(self.client.request(Command::Network(false)))?;
        let mut state = ENGINE.lock().expect("engine");
        ensure!(
            state
                .running
                .as_deref()
                .is_some_and(|current| std::ptr::eq(current, self)),
            "engine stopped during recovery"
        );
        if gate.network && !gate.paused() {
            runtime.block_on(client.request(Command::Network(true)))?;
        }
        state.running = Some(Arc::new(Self::from_client(
            self.home.clone(),
            self.unlocked.clone(),
            client,
            gate.clone(),
            runtime,
        )));
        // Cancel any timed resume still held by an in-flight old lease.
        gate.until = 0;
        self.retire();
        Ok(())
    }

    pub fn reconnect(&self) -> Result<()> {
        let gate = self.gate.blocking_lock();
        self.runtime.block_on(async {
            self.client.request(Command::Network(false)).await?;
            self.client
                .request(Command::Network(gate.network && !gate.paused()))
                .await
        })?;
        Ok(())
    }

    pub fn run(&self, mut command: Command) -> Result<String> {
        let mut gate = self.gate.blocking_lock();
        ensure!(!*self.stopped.borrow(), "engine stopped");
        match &mut command {
            Command::Network(on) => {
                gate.network = *on;
                *on &= !gate.paused();
            }
            Command::Screen(on) => gate.screen = *on,
            _ => {
                ensure!(!gate.paused(), "synchronization paused");
                drop(gate);
            }
        }
        self.runtime.block_on(self.client.request(command))
    }

    // Screen(true) issues SyncSince on an existing WSS connection and
    // wakes a sleeping reconnect. Wait for a fresh replay, not stale online.
    fn catch_up(&self, budget: Duration, cold: bool) -> Result<()> {
        let mut stop = self.stopped.subscribe();
        let mut status = self.client.status.clone();
        self.runtime.block_on(async {
            let mut restore = false;
            let result = tokio::time::timeout(budget, async {
                let gate = self.gate.lock().await;
                ensure!(!gate.paused() && gate.network, "paused or offline");
                let queued = status.borrow_and_update().pending != 0;
                if !cold {
                    restore = !gate.screen;
                    self.client.request(Command::Screen(true)).await?;
                }
                drop(gate);
                tokio::select! {
                    _ = stop.wait_for(|v| *v) => anyhow::bail!("engine stopped"),
                    result = async {
                        if !cold { status.changed().await?; }
                        drop(status.wait_for(|s| s.online && s.pending == 0).await?);
                        if queued {
                            // AppendAck clears the outbox before Changes advances
                            // the cursor. Let the actor finish that replay too.
                            status.borrow_and_update();
                            self.client.request(Command::Wake).await?;
                            status.changed().await?;
                            drop(status.wait_for(|s| s.online && s.pending == 0).await?);
                        }
                        Ok::<_, anyhow::Error>(())
                    } => result
                }
            })
            .await;
            if restore {
                let gate = self.gate.clone();
                let client = self.client.clone();
                // Never let a stalled control socket extend the FCM budget.
                // Re-check the latest screen signal under the same gate.
                self.runtime.spawn(async move {
                    let state = gate.lock().await;
                    if !state.screen {
                        let _ = client.request(Command::Screen(false)).await;
                    }
                });
            }
            result?
        })
    }
}

// Android serializes a cold call with acquire/release. A one-shot runtime
// is never installed as a process owner and drops on every result path.
pub(super) fn once(timeout_ms: i32, os: Option<&dyn OsKeystore>) -> Result<()> {
    ensure!(timeout_ms > 0, "invalid timeout");
    let budget = Duration::from_millis(timeout_ms.min(30_000) as u64);
    let start = Instant::now();
    if let Ok(engine) = active() {
        return engine.catch_up(budget, false);
    }
    ensure!(!Gate::load(&home()?)?.paused(), "paused");
    let engine = Running::load(os)?;
    let remaining = budget.saturating_sub(start.elapsed());
    let result = engine.catch_up(remaining, true);
    engine
        .runtime
        .shutdown_timeout(budget.saturating_sub(start.elapsed()));
    result
}

pub(super) fn push(reg: Option<PushRegistration>) -> Result<()> {
    let engine = active()?;
    let api = &engine.client.transport;
    engine.runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(8), async {
            match reg {
                Some(reg) => api.register_push_token(&reg).await,
                None => api.unregister_push_token().await,
            }
        })
        .await?
    })
}
