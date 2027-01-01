use super::*;
use sc_model::PushRegistration;
use serde_json::Value;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

#[derive(Clone, Copy)]
pub(super) struct EnvState {
    pub net_available: bool,
    pub metered: bool,
    pub screen_on: bool,
    pub battery_saver: bool,
}
impl Default for EnvState {
    fn default() -> Self {
        Self {
            net_available: true,
            metered: false,
            screen_on: true,
            battery_saver: false,
        }
    }
}

#[derive(Clone, Copy)]
struct MobilePolicy {
    screen_off_disconnect_secs: u64,
    pause_on_battery_saver: bool,
    pause_on_metered: bool,
    auto_download_max_bytes: u64,
    auto_download_on_metered: bool,
    e2ee_auto_write_images: bool,
    cas_max_bytes: u64,
}

impl MobilePolicy {
    fn parse(v: &Value) -> Result<Self> {
        let obj = v.as_object().context("expected mobile policy")?;
        let boolean = |k: &str, d: bool| {
            obj.get(k)
                .map_or(Ok(d), |v| v.as_bool().context("expected boolean"))
        };
        let number = |k: &str, d: u64| {
            obj.get(k).map_or(Ok(d), |v| {
                v.as_u64().context("expected byte count or interval")
            })
        };
        Ok(Self {
            screen_off_disconnect_secs: number("screen_off_disconnect_secs", 30)?,
            pause_on_battery_saver: boolean("pause_on_battery_saver", true)?,
            pause_on_metered: boolean("pause_on_metered", false)?,
            auto_download_max_bytes: number(
                "auto_download_max_bytes",
                sc_client::MediaPolicy::default().max_auto_download_bytes,
            )?,
            auto_download_on_metered: boolean("auto_download_on_metered", false)?,
            e2ee_auto_write_images: boolean("e2ee_auto_write_images", false)?,
            cas_max_bytes: number("cas_max_bytes", sc_core::ANDROID_CAS_MAX_BYTES)?,
        })
    }
}

#[derive(Clone)]
pub(super) struct Gate {
    env: EnvState,
    policy: MobilePolicy,
    off_since: Option<Instant>,
    pub until: i64,
}

const POLICY: &str = "mobile-policy.json";

impl Gate {
    pub fn load(home: &Path) -> Result<Self> {
        let file = home.join("pause");
        let until = if file.try_exists()? {
            std::fs::read_to_string(file)?.parse()?
        } else {
            0
        };
        let file = home.join(POLICY);
        let policy = if file.try_exists()? {
            serde_json::from_slice(&std::fs::read(file)?)?
        } else {
            serde_json::json!({})
        };
        let env = ENGINE.lock().expect("engine").environment;
        Ok(Self {
            env,
            policy: MobilePolicy::parse(&policy)?,
            off_since: (!env.screen_on).then(Instant::now),
            until,
        })
    }

    fn screen_delay(&self) -> Option<Duration> {
        self.off_since.map(|start| {
            Duration::from_secs(self.policy.screen_off_disconnect_secs)
                .saturating_sub(start.elapsed())
        })
    }

    pub fn manual(&self) -> bool {
        self.until > now()
    }

    pub fn reason(&self) -> Option<&'static str> {
        if self.manual() {
            Some("manual")
        } else if self.env.battery_saver && self.policy.pause_on_battery_saver {
            Some("battery_saver")
        } else if self.env.metered && self.policy.pause_on_metered {
            Some("metered")
        } else if self.screen_delay() == Some(Duration::ZERO) {
            Some("screen_off")
        } else {
            None
        }
    }

    pub fn paused(&self) -> bool {
        !matches!(self.reason(), None | Some("screen_off"))
    }

    fn can_sync(&self) -> bool {
        self.env.net_available && !self.paused()
    }

    fn set_environment(&mut self, env: EnvState) {
        if env.screen_on {
            self.off_since = None;
        } else {
            self.off_since.get_or_insert_with(Instant::now);
        }
        self.env = env;
    }

    fn auto_limit(&self) -> u64 {
        if self.env.metered && !self.policy.auto_download_on_metered {
            0
        } else {
            self.policy.auto_download_max_bytes
        }
    }

    pub fn mobile(&self, network: bool, screen: bool) -> Command {
        Command::Mobile {
            policy: sc_client::MediaPolicy {
                max_auto_download_bytes: if self.paused() { 0 } else { self.auto_limit() },
            },
            e2ee_auto_write_images: self.policy.e2ee_auto_write_images,
            network,
            screen,
            cas_max_bytes: self.policy.cas_max_bytes,
        }
    }

    async fn apply(&self, client: &Client) -> Result<()> {
        client
            .request(self.mobile(self.can_sync(), self.screen_delay() != Some(Duration::ZERO)))
            .await?;
        Ok(())
    }

    fn timer(&self) -> Option<Duration> {
        let left = self.until.saturating_sub(now());
        let manual =
            (left > 0 && self.until != i64::MAX).then(|| Duration::from_millis(left as u64));
        manual
            .into_iter()
            .chain(self.screen_delay().filter(|d| !d.is_zero()))
            .min()
    }
}

pub(super) fn environment(env: EnvState) -> Result<()> {
    let running = {
        let mut state = ENGINE.lock().expect("engine");
        let Some(engine) = state.running.clone() else {
            state.environment = env;
            return Ok(());
        };
        engine
    };
    running.update_environment(|value| *value = env)
}

pub(super) fn update_policy(value: &Value) -> Result<()> {
    let policy = MobilePolicy::parse(value)?;
    let path = home()?;
    let bytes = serde_json::to_vec(value)?;
    if std::fs::read(path.join(POLICY)).ok().as_ref() != Some(&bytes) {
        atomic_write(&path, POLICY, &bytes)?;
    }
    if let Ok(engine) = active() {
        let mut gate = engine.gate.blocking_lock();
        gate.policy = policy;
        engine.apply_gate(&gate)?;
    }
    Ok(())
}

impl Running {
    pub fn check_foreground(&self) -> Result<()> {
        ensure!(!self.gate.blocking_lock().manual(), "manually paused");
        ensure!(!*self.stopped.borrow(), "engine stopped");
        Ok(())
    }

    // Legacy one-field notifications and the combined API update the same
    // process snapshot so a subsequent cold wake sees the latest environment.
    fn update_environment(&self, update: impl FnOnce(&mut EnvState)) -> Result<()> {
        let mut gate = self.gate.blocking_lock();
        let env = {
            let mut state = ENGINE.lock().expect("engine");
            ensure!(
                state
                    .running
                    .as_deref()
                    .is_some_and(|engine| std::ptr::eq(engine, self)),
                "engine stopped"
            );
            update(&mut state.environment);
            state.environment
        };
        gate.set_environment(env);
        self.apply_gate(&gate)
    }

    pub fn pause_until(&self) -> i64 {
        let until = self.gate.blocking_lock().until;
        if until > now() { until } else { 0 }
    }

    pub fn pause(&self, until: i64) -> Result<()> {
        ensure!(until == 0 || until > now(), "pause has already expired");
        let mut gate = self.gate.blocking_lock();
        ensure!(!*self.stopped.borrow(), "engine stopped");
        atomic_write(&self.home, "pause", until.to_string().as_bytes())?;
        gate.until = until;
        if gate.manual() {
            self.fetch_jobs.lock().expect("fetch jobs").clear();
        }
        self.apply_gate(&gate)
    }

    // One cancellable deadline per engine. Unrelated network broadcasts
    // cannot restart screen-off grace or overwrite the durable manual pause.
    pub fn apply_gate(&self, state: &Gate) -> Result<()> {
        ensure!(!*self.stopped.borrow(), "engine stopped");
        if let Some(old) = self.timer.lock().expect("gate timer").take() {
            old.abort();
        }
        self.runtime.block_on(state.apply(&self.client))?;
        let mut timer = self.timer.lock().expect("gate timer");
        ensure!(!*self.stopped.borrow(), "engine stopped");
        if let Some(mut delay) = state.timer() {
            let gate = self.gate.clone();
            let client = self.client.clone();
            let mut stopped = self.stopped.subscribe();
            *timer = Some(
                self.runtime
                    .spawn(async move {
                        loop {
                            tokio::select! {
                                _ = stopped.wait_for(|s| *s) => break,
                                _ = tokio::time::sleep(delay.min(Duration::from_secs(86400))) => {}
                            }
                            let state = gate.lock().await;
                            if state.apply(&client).await.is_err() {
                                break;
                            }
                            let Some(next) = state.timer() else { break };
                            delay = next;
                        }
                    })
                    .abort_handle(),
            );
        }
        Ok(())
    }

    pub fn reload_recovered_vault(&self) -> Result<()> {
        let runtime = runtime()?;
        let client = {
            let _guard = runtime.enter();
            Client::start_vault(
                &self.home,
                self.vault()?.session(&self.home)?,
                Default::default(),
                false,
            )?
        };
        let gate = self.gate.blocking_lock();
        self.runtime
            .block_on(self.client.request(Command::Network(false)))?;
        let next = Arc::new(Self::from_client(
            self.home.clone(),
            self.unlocked.clone(),
            client,
            gate.clone(),
            runtime,
            Startup::Persistent,
        )?);
        {
            let mut state = ENGINE.lock().expect("engine");
            ensure!(
                state
                    .running
                    .as_deref()
                    .is_some_and(|current| std::ptr::eq(current, self)),
                "engine stopped during recovery"
            );
            state.running = Some(next);
        }
        drop(gate);
        self.retire();
        Ok(())
    }

    pub fn reconnect(&self) -> Result<()> {
        let gate = self.gate.blocking_lock();
        self.runtime
            .block_on(self.client.request(Command::Network(false)))?;
        self.apply_gate(&gate)
    }

    pub fn run(&self, command: Command) -> Result<String> {
        match command {
            Command::Network(on) => self.update_environment(|env| env.net_available = on)?,
            Command::Screen(on) => self.update_environment(|env| env.screen_on = on)?,
            Command::SubmitFile(..)
            | Command::SubmitProvider(
                _,
                _,
                _,
                sc_core::CaptureOrigin::Share | sc_core::CaptureOrigin::ManualUpload,
            ) => {
                self.check_foreground()?;
                let result = self.runtime.block_on(self.client.request(command))?;
                // Share acknowledges the durable outbox immediately. A user
                // action may borrow a connection while background sync sleeps.
                let gate = self.gate.clone();
                let client = self.client.clone();
                self.runtime.spawn(async move {
                    let state = gate.lock().await;
                    if state.env.net_available && !state.manual() && state.reason().is_some() {
                        drop(state);
                        let _ = client.sync_once(Duration::from_secs(30)).await;
                    }
                });
                return Ok(result);
            }
            _ => {
                ensure!(!*self.stopped.borrow(), "engine stopped");
                ensure!(
                    !self.gate.blocking_lock().paused(),
                    "synchronization paused"
                );
                return self.runtime.block_on(self.client.request(command));
            }
        }
        Ok(String::new())
    }

    fn catch_up(&self, budget: Duration) -> Result<()> {
        ensure!(self.gate.blocking_lock().can_sync(), "paused or offline");
        let mut stop = self.stopped.subscribe();
        self.runtime.block_on(async {
            tokio::select! {
                _ = stop.wait_for(|v| *v) => anyhow::bail!("engine stopped"),
                result = self.client.sync_once(budget) => result,
            }
        })
    }
}

pub(super) fn once(timeout_ms: i32, os: Option<&dyn OsKeystore>) -> Result<()> {
    ensure!(timeout_ms > 0, "invalid timeout");
    let budget = Duration::from_millis(timeout_ms.min(30_000) as u64);
    let start = Instant::now();
    if let Ok(engine) = active() {
        return engine.catch_up(budget);
    }
    ensure!(Gate::load(&home()?)?.can_sync(), "paused or offline");
    let engine = Running::load(os, Startup::Borrowed)?;
    let result = engine.catch_up(budget.saturating_sub(start.elapsed()));
    engine.retire();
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orthogonal_gates_and_metered_cap() -> Result<()> {
        let mut gate = Gate {
            env: EnvState::default(),
            policy: MobilePolicy::parse(&serde_json::json!({}))?,
            off_since: None,
            until: 0,
        };
        assert_eq!(gate.auto_limit(), 5 * 1024 * 1024);
        assert_eq!(gate.policy.screen_off_disconnect_secs, 30);
        assert!(!gate.policy.e2ee_auto_write_images);
        gate.set_environment(EnvState {
            screen_on: false,
            ..gate.env
        });
        assert_eq!(gate.reason(), None);
        gate.off_since = Some(Instant::now() - Duration::from_secs(31));
        gate.set_environment(EnvState {
            metered: true,
            ..gate.env
        });
        assert_eq!(gate.auto_limit(), 0);
        assert_eq!(gate.reason(), Some("screen_off"));
        assert!(gate.can_sync());
        gate.policy.pause_on_metered = true;
        assert_eq!(gate.reason(), Some("metered"));
        assert!(!gate.can_sync());
        gate.env.battery_saver = true;
        assert_eq!(gate.reason(), Some("battery_saver"));
        assert!(!gate.can_sync());
        gate.until = i64::MAX;
        assert_eq!(gate.reason(), Some("manual"));
        gate.set_environment(EnvState::default());
        assert_eq!(gate.reason(), Some("manual"));
        gate.until = 0;
        assert_eq!(gate.reason(), None);
        gate.env.net_available = false;
        assert!(!gate.can_sync());
        Ok(())
    }
}
