mod provider;
use crate::{App, Principal, db, http::failure};
use anyhow::{Result, ensure};
use axum::{Extension, Json, extract::State, http::StatusCode as Status};
use futures_util::{StreamExt, stream};
use provider::{Delivery, PushProvider};
use rusqlite::{TransactionBehavior::Immediate, params};
use sc_model::{DeviceId, FcmClientConfig, PushRegistration, SpaceId};
use std::{
    collections::HashMap,
    env,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{sync::mpsc, time::Instant};

#[derive(Default)]
pub(super) struct Push {
    pub config: Option<FcmClientConfig>,
    online: Mutex<HashMap<DeviceId, usize>>,
    queue: OnceLock<mpsc::Sender<(SpaceId, DeviceId)>>,
}

impl Push {
    pub fn configured() -> Result<Self> {
        let params = [
            "SC_FCM_PROJECT_ID",
            "SC_FCM_APP_ID",
            "SC_FCM_API_KEY",
            "SC_FCM_GCM_SENDER_ID",
        ]
        .map(|name| env::var(name).ok().filter(|v| !v.trim().is_empty()));
        let config = match params {
            [None, None, None, None] => None,
            [
                Some(project_id),
                Some(application_id),
                Some(api_key),
                Some(gcm_sender_id),
            ] => Some(FcmClientConfig {
                project_id,
                application_id,
                api_key,
                gcm_sender_id,
            }),
            _ => anyhow::bail!("configure all four public SC_FCM client values together"),
        };
        Ok(Self {
            config,
            ..Self::default()
        })
    }

    pub fn start(app: &Arc<App>) -> Result<()> {
        let project = app.push.config.as_ref().map(|f| f.project_id.as_str());
        if let Some(provider) = PushProvider::configured(project)? {
            Self::launch(app, provider)?;
        }
        Ok(())
    }

    fn launch(app: &Arc<App>, provider: PushProvider) -> Result<()> {
        let (tx, mut rx) = mpsc::channel(256);
        ensure!(app.push.queue.set(tx).is_ok(), "duplicate push worker");
        let app = app.clone();
        tokio::spawn(async move {
            let mut recent = HashMap::new();
            let work = async {
                while let Some((sid, source)) = rx.recv().await {
                    if dispatch(&app, &provider, sid, source, &mut recent)
                        .await
                        .is_err()
                    {
                        eprintln!("push: could not load registrations");
                    }
                }
            };
            tokio::select! { _=app.stop.cancelled()=>{}, _=work=>{} }
        });
        Ok(())
    }

    pub fn appended(&self, peer: Principal) {
        // Wake-ups are hints. A full queue must never stall the event log or
        // WSS broadcaster. Android catches up from its cursor on any wake.
        if let Some(queue) = self.queue.get() {
            let _ = queue.try_send((peer.space, peer.id));
        }
    }

    pub fn connected(&self, id: DeviceId) -> Online<'_> {
        *self
            .online
            .lock()
            .expect("online devices")
            .entry(id)
            .or_default() += 1;
        Online(self, id)
    }
}

pub(super) struct Online<'a>(&'a Push, DeviceId);
impl Drop for Online<'_> {
    fn drop(&mut self) {
        let mut map = self.0.online.lock().expect("online devices");
        let count = map.get_mut(&self.1).expect("active connection");
        *count -= 1;
        if *count == 0 {
            map.remove(&self.1);
        }
    }
}

async fn dispatch(
    app: &Arc<App>,
    provider: &PushProvider,
    sid: SpaceId,
    source: DeviceId,
    recent: &mut HashMap<DeviceId, Instant>,
) -> Result<()> {
    let devices = app.query(move |db| {
        let mut query=db.prepare(
            "SELECT device_id,token FROM push_tokens JOIN devices USING(device_id)
            JOIN spaces USING(space_id) JOIN accounts USING(account_id)
            LEFT JOIN device_keys USING(device_id)
            WHERE space_id=? AND device_id<>? AND revoked_at IS NULL AND NOT disabled
            AND (space_mode=0 OR approved) AND device_id NOT IN (SELECT device_id FROM bridge_devices)"
        )?;
        Ok(query.query_map(params![sid.0,source.0],|r| {
            Ok((DeviceId(r.get(0)?),r.get::<_,String>(1)?))
        })?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }).await?;
    let now = Instant::now();
    recent.retain(|_, time| *time > now);
    let offline = devices.into_iter().filter(|(device, _)| {
        if recent.contains_key(device)
            || app
                .push
                .online
                .lock()
                .expect("online devices")
                .contains_key(device)
        {
            return false;
        }
        recent.insert(*device, Instant::now() + Duration::from_secs(10));
        true
    });
    stream::iter(offline)
        .for_each_concurrent(8, |(id, token)| async move {
            match provider.wake(&token).await {
                Ok(Delivery::Accepted) => {}
                Ok(Delivery::Unregistered) => {
                    let result = app
                        .query(move |db| {
                            db.execute(
                                "DELETE FROM push_tokens WHERE device_id=? AND token=?",
                                params![id.0, token],
                            )?;
                            Ok(())
                        })
                        .await;
                    if result.is_err() {
                        eprintln!("push: could not clear expired registration");
                    }
                }
                Err(_) => eprintln!("push: provider did not accept wake"),
            }
        })
        .await;
    Ok(())
}

pub(super) async fn register(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
    Json(reg): Json<PushRegistration>,
) -> Result<Status, Status> {
    if !(1..=2048).contains(&reg.token.len())
        || !reg
            .token
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b":._-".contains(&c))
        || reg.fid.as_ref().is_some_and(|f| {
            !(1..=128).contains(&f.len())
                || !f
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c))
        })
    {
        return Err(Status::BAD_REQUEST);
    }
    app.query(move |db| {
        let tx = db.transaction_with_behavior(Immediate)?;
        if !db::active(&tx, peer)? {
            return Ok(Status::UNAUTHORIZED);
        }
        tx.execute(
            "INSERT INTO push_tokens VALUES(?,?,?) ON CONFLICT(device_id)
            DO UPDATE SET token=excluded.token,fid=excluded.fid",
            params![peer.id.0, reg.token, reg.fid],
        )?;
        tx.commit()?;
        Ok(Status::NO_CONTENT)
    })
    .await
    .map_err(failure)
}

pub(super) async fn unregister(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Principal>,
) -> Result<Status, Status> {
    app.query(move |db| {
        db.execute("DELETE FROM push_tokens WHERE device_id=?", [peer.id.0])?;
        Ok(Status::NO_CONTENT)
    })
    .await
    .map_err(failure)
}
