use crate::{App, Device, db};
use anyhow::{Result, ensure};
use axum::{
    Extension,
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    response::Response,
};
use sc_model::EventSeq;
use sc_protocol::{CONTROL_LIMIT, WireMessage as Msg};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use tokio::time::{Duration, timeout};

pub async fn connect(
    State(app): State<Arc<App>>,
    Extension(peer): Extension<Device>,
    ws: WebSocketUpgrade,
) -> Response {
    let mut revocations = app.revoked.subscribe();
    ws.max_message_size(CONTROL_LIMIT)
        .max_frame_size(CONTROL_LIMIT)
        .on_upgrade(move |socket| async move {
            // Subscribe before the second check to cover revocation during the HTTP upgrade.
            let active = app
                .query(move |db| {
                    Ok(db.query_row(
                        "SELECT revoked_at IS NULL FROM devices WHERE device_id=?",
                        [peer.id.0],
                        |r| r.get::<_, bool>(0),
                    )?)
                })
                .await;
            if !matches!(active, Ok(true)) {
                return;
            }
            let revoked = async {
                while let Ok(id) = revocations.recv().await {
                    if id == peer.id {
                        break;
                    }
                }
            };
            tokio::select! {
                biased;
                _ = app.stop.cancelled() => {},
                _ = revoked => {},
                _ = session(socket, &app, peer) => {},
            }
        })
}

async fn session(mut socket: WebSocket, app: &Arc<App>, peer: Device) -> Result<()> {
    static CONNECTIONS: AtomicU64 = AtomicU64::new(1);
    let connection = CONNECTIONS.fetch_add(1, Ordering::Relaxed);
    let mut changes = app.changes.subscribe();
    let mut ready = false;
    let mut cursor = EventSeq::ZERO;
    let mut catching_up = false;
    let mut ping = tokio::time::interval(Duration::from_secs(25));
    ping.tick().await;
    let mut waiting = false;
    loop {
        let response = tokio::select! {
            packet = socket.recv() => match packet {
                Some(Ok(Message::Binary(data))) => {
                    let request = Msg::decode(&data)?;
                    ensure!(matches!(request, Msg::Hello { .. }) != ready, "expected a single Hello");
                    let replay = matches!(request, Msg::SyncSince { .. });
                    let state = app.clone();
                    let reply = app.query(move |db| {
                        db::process(db, &state, peer, connection, request)
                    }).await?;
                    match &reply {
                        Msg::Welcome { .. } => ready = true,
                        Msg::Changes { events, has_more, .. } if replay => {
                            if let Some(last) = events.last() { cursor = last.event_seq; }
                            catching_up = *has_more;
                        }
                        _ => {}
                    }
                    Message::Binary(reply.encode()?.into())
                }
                Some(Ok(Message::Ping(_))) => continue, // tungstenite queues the Pong
                Some(Ok(Message::Pong(_))) => { waiting = false; continue; }
                _ => return Ok(()),
            },
            update = changes.recv(), if ready => {
                // A lagged receiver closes instead of skipping events.
                let (sid, source, seq, bytes) = update?;
                if sid != peer.space || source == connection || catching_up || seq <= cursor {
                    continue;
                }
                Message::Binary(bytes)
            }
            _ = ping.tick() => {
                ensure!(ready && !waiting, "idle peer");
                waiting = true;
                Message::Ping(Default::default())
            }
        };
        timeout(Duration::from_secs(5), socket.send(response)).await??;
    }
}
