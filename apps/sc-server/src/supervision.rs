use crate::Server;
use anyhow::{Result, ensure};
use sc_model::SpaceMode;
use sc_protocol::supervisor::{LIMIT, Message};
use std::io::{Read, Write};

fn send(msg: Message) -> Result<()> {
    let mut out = std::io::stdout().lock();
    out.write_all(&msg.frame()?)?;
    out.flush()?;
    Ok(())
}

fn receive() -> Result<Option<Message>> {
    let mut input = std::io::stdin().lock();
    let mut prefix = [0; 4];
    if input.read(&mut prefix[..1])? == 0 {
        return Ok(None);
    }
    input.read_exact(&mut prefix[1..])?;
    let len = u32::from_le_bytes(prefix) as usize;
    ensure!(len <= LIMIT, "control frame too large");
    let mut bytes = vec![0; len];
    input.read_exact(&mut bytes)?;
    Ok(Some(Message::decode(&bytes)?))
}

impl Server {
    pub async fn supervise(&self) -> Result<()> {
        let mode = if self.app.encrypted {
            SpaceMode::Encrypted
        } else {
            SpaceMode::Plain
        };
        send(Message::Ready {
            address: self.address.to_string(),
            space_id: self.app.space,
            spki_pin: self.spki_sha256,
            mode,
        })?;
        // A dedicated reader exits at EOF even if the parent dies. A blocking
        // stdin task in Tokio's pool would hold runtime shutdown open on Ctrl-C.
        let (tx, mut requests) = tokio::sync::mpsc::channel(1);
        std::thread::spawn(move || {
            while let Ok(Some(request)) = receive() {
                if tx.blocking_send(request).is_err() {
                    break;
                }
            }
        });
        while let Some(request) = requests.recv().await {
            let code = match request {
                Message::BootstrapLocalDevice => {
                    self.local_code(&self.address.to_string(), 60, true).await
                }
                Message::IssueInvitation { endpoint, ttl_secs } => {
                    self.local_code(&endpoint, ttl_secs, false).await
                }
                _ => anyhow::bail!("unexpected supervisor request"),
            };
            send(match code {
                Ok(c) => Message::LocalInvitation {
                    invitation_id: c.id,
                    token: c.token,
                    expires_at_ms: c.expires,
                    admin: c.admin,
                },
                Err(status) => Message::Rejected {
                    code: status.as_u16(),
                },
            })?;
        }
        Ok(())
    }
}
