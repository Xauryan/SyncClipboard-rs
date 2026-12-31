use super::*;
use sc_ipc::{IpcEvent, IpcRequest as Request, IpcResponse as Response};
use sc_ui_core::UiRequest;
use serde_json::{Value, json};
use tokio::sync::mpsc;

fn revision(s: &sc_client::Status) -> IpcEvent {
    IpcEvent::Revision {
        revision: s.history_revision,
        head_rev: s.head_rev.0,
        online: s.online,
        pending: s.pending,
    }
}

pub fn session(mut client: Client) -> Result<Session> {
    let (send, mut requests) = mpsc::channel::<UiRequest>(16);
    let (events, rx) = watch::channel(revision(&client.status.borrow()));
    tokio::spawn(async move {
        loop {
            tokio::select! {
                changed=client.status.changed()=>{
                    if changed.is_err() || events.send(revision(&client.status.borrow_and_update())).is_err(){break;}
                }
                next=requests.recv()=>{
                    let Some((req,reply))=next else{break};
                    let response=dispatch(&client,req).await.map_err(std::io::Error::other);
                    let _=reply.send(response);
                }
            }
        }
    });
    Ok(Session::embedded(send, rx)?)
}

async fn dispatch(client: &Client, req: Request) -> Result<Response> {
    let cmd = match req {
        Request::Capabilities => {
            return Ok(Response::Capabilities(
                client.transport.capabilities().await?,
            ));
        }
        Request::Devices => return Ok(Response::Devices(client.transport.devices().await?)),
        Request::RevokeDevice(id) => {
            client.remove_device(&id).await?;
            return Ok(Response::Ok);
        }
        Request::IssueInvitation(req) => {
            return Ok(Response::Invitation(client.transport.invite(&req).await?));
        }
        Request::InvitationStatus(id) => {
            return Ok(Response::InvitationStatus(
                client.transport.invitation(&id).await?,
            ));
        }
        Request::RevokeInvitation(id) => {
            client.transport.revoke_invitation(&id).await?;
            return Ok(Response::Ok);
        }
        Request::GetPolicy => return Ok(Response::Policy(client.transport.policy().await?)),
        Request::SetPolicy(policy) => {
            return Ok(Response::Policy(client.transport.set_policy(policy).await?));
        }
        Request::PurgeItems(ids) => Command::PurgeItems(ids),
        Request::BatchPatch { item_ids, patch } => {
            return batch(client, item_ids, patch, None).await;
        }
        Request::UiOpened => return Ok(Response::Reopened(false)),
        Request::Query(query) => return Ok(Response::Page(client.query(query).await?)),
        Request::Patch {
            item_id,
            expected_record_rev,
            patch,
        } => Command::Patch {
            item_id,
            expected_record_rev,
            patch,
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
        Request::Thumbnail(id) => {
            let (_, path) = client.image_source(id).await?;
            return Ok(Response::Thumbnail {
                item_id: id,
                path,
                cached: true,
            });
        }
        _ => anyhow::bail!("unsupported view request"),
    };
    client.request(cmd).await?;
    Ok(Response::Ok)
}

pub(super) fn invitation(uri: &str, endpoint: &str) -> Result<String> {
    let mut pair = sc_protocol::PairingUri::parse(uri)?;
    if !endpoint.is_empty() {
        pair.endpoint = endpoint.to_owned();
        pair.alt.clear();
    }
    let encoded = pair.encode()?;
    Ok(json!({
        "uri": encoded, "endpoint": pair.endpoint, "space": hex::encode(pair.space_id.0),
        "pin": hex::encode(pair.pin), "admin": pair.admin.map(hex::encode),
        "mode": pair.mode.map(|mode| if mode == sc_model::SpaceMode::Encrypted { "encrypted" } else { "plain" }),
        "expires": pair.exp
    }).to_string())
}

pub(super) fn status() -> Result<String> {
    let Ok(engine) = active() else {
        return Ok(json!({"vault": vault::locked_slots()?, "running": false}).to_string());
    };
    let c = &engine.client.transport.credentials;
    let state = engine.client.status.borrow().clone();
    Ok(json!({
        "running": true, "online": state.online, "pending": state.pending,
        "endpoint": c.endpoint(), "space": hex::encode(c.space.0),
        "device": hex::encode(c.device.0), "pin": hex::encode(c.pin),
        "pause_until_ms": engine.pause_until(), "vault": engine.summary()?
    })
    .to_string())
}

// Management is an explicit request/reply channel, independent of the
// history patch queue. Secret-bearing requests have dedicated byte-array JNI.
pub(super) fn control(json: &str) -> Result<String> {
    let engine = active()?;
    let input: Value = serde_json::from_str(json)?;
    let revisions = input
        .pointer("/BatchPatch/record_revs")
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()?;
    let request: Request = serde_json::from_value(input)?;
    let response = match request {
        Request::Pause(until) => {
            engine.pause(until)?;
            Response::Ok
        }
        Request::Resume => {
            engine.pause(0)?;
            Response::Ok
        }
        Request::VaultInfo => Response::Vault(engine.roster()?),
        Request::VaultApprove(id) => {
            engine.vault_edit(vault::Edit::Approve(&id))?;
            Response::Ok
        }
        Request::VaultRotate => {
            engine.vault_edit(vault::Edit::Rotate(None))?;
            Response::Ok
        }
        Request::RevokeDevice(ref id) if engine.client.encrypted() => {
            engine.vault_edit(vault::Edit::Rotate(Some(id)))?;
            Response::Ok
        }
        Request::PullAndApply => {
            ensure!(engine.pause_until() == 0, "sync paused");
            let mut writes = engine.client.writes.clone();
            writes.borrow_and_update();
            engine.run(Command::PullAndApply)?;
            ensure!(writes.has_changed()?, "no new clipboard write");
            let result = writes.borrow();
            let write = result.as_ref().context("clipboard changed")?;
            if write.image.is_none() {
                Response::Text(write.text.clone())
            } else {
                Response::Head(engine.client.status.borrow().head)
            }
        }
        Request::BatchPatch { item_ids, patch } if revisions.is_some() => engine
            .runtime
            .block_on(batch(&engine.client, item_ids, patch, revisions))?,
        req => engine.runtime.block_on(dispatch(&engine.client, req))?,
    };
    Ok(if response == Response::Ok {
        json!({"Ok":true}).to_string()
    } else {
        serde_json::to_string(&response)?
    })
}

async fn batch(
    client: &Client,
    ids: Vec<sc_model::ItemId>,
    patch: sc_model::RecordPatch,
    revisions: Option<Vec<i64>>,
) -> Result<Response> {
    use std::collections::HashMap;
    ensure!(!client.encrypted() && !ids.is_empty(), "unsupported batch");
    let mut selected: HashMap<_, _> = ids.iter().map(|&id| (id, None)).collect();
    ensure!(ids.len() == selected.len(), "duplicate item");
    if let Some(revs) = revisions {
        ensure!(revs.len() == ids.len(), "missing record revision");
        for (&id, rev) in ids.iter().zip(revs) {
            selected.insert(id, Some(rev));
        }
    } else {
        // The shared IPC contract only carries IDs. Resolve all revisions
        // before mutating the pinned/deleted sort order.
        let mut remaining = ids.len();
        for deleted in [false, true] {
            let mut query = sc_model::HistoryQuery {
                filter: sc_model::HistoryFilter {
                    deleted,
                    ..Default::default()
                },
                limit: 200,
                ..Default::default()
            };
            while remaining != 0 {
                let page = client.query(query.clone()).await?;
                for row in page.rows {
                    if let Some(rev) = selected.get_mut(&row.item_id)
                        && rev.is_none()
                    {
                        *rev = Some(row.record_rev);
                        remaining -= 1;
                    }
                }
                query.after = page.next;
                if query.after.is_none() {
                    break;
                }
            }
        }
        ensure!(remaining == 0, "selection changed");
    }
    // The wire protocol acknowledges a single record per mutation. Should
    // one conflict, return the exact committed prefix so UI can retain the rest.
    for (index, id) in ids.iter().enumerate() {
        let result = client
            .request(Command::Patch {
                item_id: *id,
                expected_record_rev: selected[id].context("missing revision")?,
                patch: patch.clone(),
            })
            .await;
        if let Err(error) = result {
            if index == 0 {
                return Err(error);
            }
            return Ok(Response::BatchUpdated(index as u32));
        }
    }
    Ok(Response::BatchUpdated(ids.len() as u32))
}
