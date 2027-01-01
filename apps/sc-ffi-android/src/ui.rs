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

pub fn session(mut client: Client, gate: Arc<tokio::sync::Mutex<sync::Gate>>) -> Result<Session> {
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
                    let response=dispatch(&client,&gate,req).await.map_err(std::io::Error::other);
                    let _=reply.send(response);
                }
            }
        }
    });
    Ok(Session::embedded(send, rx)?)
}

async fn dispatch(
    client: &Client,
    gate: &tokio::sync::Mutex<sync::Gate>,
    req: Request,
) -> Result<Response> {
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
            ensure!(!gate.lock().await.manual(), "manually paused");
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
        let gate = sync::Gate::load(&home()?)?;
        let reason = gate.reason();
        return Ok(json!({"vault": vault::locked_slots()?, "running": false,
            "pause_reason":reason, "pause_until_ms": if reason==Some("manual") { gate.until } else {0}
        }).to_string());
    };
    let c = &engine.client.transport.credentials;
    let reason = engine.gate.blocking_lock().reason();
    let state = engine.client.status.borrow().clone();
    Ok(json!({
        "running": true, "online": state.online, "pending": state.pending,
        "endpoint": engine.client.transport.endpoint().as_str(), "space": hex::encode(c.space.0),
        "device": hex::encode(c.device.0), "pin": hex::encode(c.pin),
        "pause_until_ms": engine.pause_until(), "pause_reason":reason, "vault": engine.summary()?,
        "revision":state.history_revision,"head_rev":state.head_rev.0,"head":state.head.map(|v|hex::encode(v.0)),
        "encrypted":engine.client.encrypted(), "local_clipboard_generation":engine.client.clipboard_generation()
    })
    .to_string())
}

// Management is an explicit request/reply channel, independent of the
// history patch queue. Secret-bearing requests have dedicated byte-array JNI.
pub(super) fn control(json: &str) -> Result<String> {
    let input: Value = serde_json::from_str(json)?;
    if let Some(policy) = input.get("UpdateMobilePolicy") {
        sync::update_policy(policy.get("policy").unwrap_or(policy))?;
        return Ok(json!({"Ok":true}).to_string());
    }
    let engine = active()?;
    if let Some(result) = mobile_control(&engine, &input)? {
        return Ok(result.to_string());
    }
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
        Request::PullAndApply if engine.gate.blocking_lock().paused() => {
            // An explicit read is still possible while background WSS is
            // sleeping. The caller applies the returned content itself.
            engine.check_foreground()?;
            let id = media::owner(&engine, "")?;
            let item = engine.runtime.block_on(engine.client.describe(id))?;
            if item.representations.iter().any(|r| r.mime == Mime::Text) {
                Response::Text(engine.runtime.block_on(engine.client.read_item_text(id))?)
            } else {
                Response::Head(Some(id))
            }
        }
        Request::PullAndApply => {
            engine.check_foreground()?;
            let mut writes = engine.client.writes.clone();
            writes.borrow_and_update();
            engine.run(Command::PullAndApply)?;
            ensure!(writes.has_changed()?, "no new clipboard write");
            let result = writes.borrow();
            let write = result.as_ref().context("clipboard changed")?;
            if !write.text.is_empty() {
                Response::Text(write.text.clone())
            } else {
                Response::Head(engine.client.status.borrow().head)
            }
        }
        Request::BatchPatch { item_ids, patch } if revisions.is_some() => engine
            .runtime
            .block_on(batch(&engine.client, item_ids, patch, revisions))?,
        req => engine
            .runtime
            .block_on(dispatch(&engine.client, &engine.gate, req))?,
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

// The Quick Sheet is a read-only subscriber. Neither snapshots nor revision
// waits open a Session or consume MainActivity's patch queue.
fn mobile_control(engine: &Running, input: &Value) -> Result<Option<Value>> {
    let client = &engine.client;
    let field = |cmd: &str, k: &str| input.get(cmd).map(|v| v.get(k).unwrap_or(v));
    if let Some(limit) = field("RecentItems", "limit") {
        let limit = limit.as_u64().context("expected limit")?.clamp(1, 200) as u16;
        return engine.runtime.block_on(async {
            let page = client
                .query(sc_model::HistoryQuery {
                    recent_first: true,
                    limit,
                    ..Default::default()
                })
                .await?;
            recent_snapshot(engine, page).await.map(Some)
        });
    }
    if let Some(item) = field("ReadItemText", "item_id") {
        engine.check_foreground()?;
        let id = media::owner(engine, item.as_str().context("expected item id")?)?;
        let text = engine.runtime.block_on(client.read_item_text(id))?;
        ensure!(!*engine.stopped.borrow(), "engine stopped");
        return Ok(Some(json!({"Text":text})));
    }
    if let Some(v) = field("SetEndpoint", "ep") {
        let ep = v.as_str().context("expected endpoint")?;
        let _gate = engine.gate.blocking_lock();
        ensure!(!*engine.stopped.borrow(), "engine stopped");
        if let Some(vault) = engine.unlocked.as_deref() {
            sc_client::VaultFile::replace_endpoint(&engine.home, vault, ep)?;
        } else {
            client
                .transport
                .credentials
                .replace_endpoint(&engine.home, ep)?;
        }
        engine
            .runtime
            .block_on(client.request(Command::Endpoint(ep.into())))?;
        return Ok(Some(json!({"Ok":true})));
    }
    if let Some(v) = field("IgnoreSavedImage", "blake3_hex") {
        let mut hash = [0; 32];
        hex::decode_to_slice(v.as_str().context("expected digest")?, &mut hash)?;
        client.ignore_saved_image(hash);
        return Ok(Some(json!({"Ok":true})));
    }
    let stats = if let Some(v) = field("TrimCache", "target_bytes") {
        engine
            .runtime
            .block_on(client.trim_cache(v.as_u64().context("expected target")?))?
    } else if input == "CacheStats" || input.get("CacheStats").is_some() {
        engine.runtime.block_on(client.cache_stats())?
    } else {
        return Ok(None);
    };
    Ok(Some(
        json!({"CacheStats":{"bytes":stats.bytes,"blobs":stats.blobs,"cas_max_bytes":stats.cas_max_bytes}}),
    ))
}

pub(super) async fn recent_snapshot(
    engine: &Running,
    page: sc_model::HistoryPage,
) -> Result<Value> {
    let client = &engine.client;
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();
    for row in page.rows {
        if !seen.insert(row.item_id) {
            continue;
        }
        let item = match client.describe(row.item_id).await {
            Ok(item) => item,
            // A purge between the page read and this lookup only
            // invalidates that row. Do not mask a stable-page error.
            Err(_) if client.status.borrow().history_revision != page.revision => continue,
            Err(error) => return Err(error),
        };
        let rep = item
            .representations
            .iter()
            .find(|r| r.mime != Mime::Html)
            .context("missing content")?;
        let kind = match row.kind {
            sc_model::HistoryKind::Text => "text",
            sc_model::HistoryKind::Image => "image",
            sc_model::HistoryKind::File => "file",
        };
        items.push(json!({
            "item_id":hex::encode(row.item_id.0), "kind":kind, "mime":rep.mime.as_str(),
            "size_bytes":row.size_bytes,"cached":client.cached(rep),"preview":row.preview,
            "title":row.title,"name":item.title,"accessed_at_ms":row.accessed_at_ms,
            "record_rev":row.record_rev,"is_tree":row.is_tree,"pinned":row.pinned,
        }));
    }
    ensure!(!*engine.stopped.borrow(), "engine stopped");
    Ok(
        json!({"RecentItems":items,"revision":page.revision,"head_rev":page.head_rev,
                "head":client.status.borrow().head.map(|v|hex::encode(v.0)),"encrypted":client.encrypted()}),
    )
}
