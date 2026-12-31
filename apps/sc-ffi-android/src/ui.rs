use super::*;
use sc_ipc::{IpcEvent, IpcRequest as Request, IpcResponse as Response};
use sc_ui_core::UiRequest;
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
