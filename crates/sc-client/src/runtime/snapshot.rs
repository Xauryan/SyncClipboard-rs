use super::*;
use sc_protocol::Snapshot;

async fn receive(socket: &mut Socket) -> Result<Msg> {
    loop {
        match socket.next().await.context("snapshot socket closed")?? {
            Message::Binary(bytes) => return Ok(Msg::decode(&bytes)?),
            Message::Ping(_) => socket.flush().await?,
            Message::Pong(_) => (),
            _ => anyhow::bail!("unexpected snapshot packet"),
        }
    }
}

impl Actor {
    /// The live tables and outbox stay usable between pages.
    async fn wait_io<T>(&mut self, io: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::pin!(io);
        loop {
            tokio::select! {
                result=&mut io=>return result,
                request=self.next_request()=>{
                    let req=request.context("client stopped")?;
                    let moved=matches!(req.command,Command::Endpoint(_));
                    self.command(req).await;
                    ensure!((self.network || self.once.is_some()) && !moved,"network changed");
                }
            }
        }
    }

    pub(super) async fn restore(&mut self) -> Result<()> {
        self.status.send_modify(|s| s.online = false);
        let data = self.transport.clone();
        if let Some(v) = &mut self.core.vault {
            let target = data.roster().await?.epoch;
            data.catch_up(v, target, None).await?;
        }
        let snapshot = self.wait_io(data.snapshot()).await?;
        let result = self.restore_pages(&data, snapshot).await;
        if result.is_err() {
            let _ = self.core.abort_snapshot();
        }
        // The lease can expire on its own. Its release must neither block local
        // requests nor turn an already committed snapshot into a failed restore.
        let _ = self
            .wait_io(async {
                timeout(
                    Duration::from_secs(5),
                    data.release_snapshot(snapshot.snapshot_id),
                )
                .await?
            })
            .await;
        result?;
        self.update()
    }

    async fn restore_pages(&mut self, data: &Transport, snapshot: Snapshot) -> Result<()> {
        self.core.begin_snapshot()?;
        let mut after = None;
        let (end, rev, head) = loop {
            let page = self
                .wait_io(data.snapshot_page(snapshot.snapshot_id, after, 500))
                .await?;
            ensure!(
                page.snapshot_end_seq.is_some() || !page.rows.is_empty(),
                "empty intermediate page"
            );
            for row in &page.rows {
                ensure!(
                    after.is_none_or(|a| row.item_id > a) && row.event_seq > EventSeq::ZERO,
                    "unordered snapshot"
                );
                after = Some(row.item_id);
            }
            self.core.stage(&page.rows)?;
            if let Some(end) = page.snapshot_end_seq {
                ensure!(end >= snapshot.cut_seq, "invalid snapshot boundary");
                break (end, page.head_rev, page.head_item_id);
            }
        };
        let mut state = self.core.state()?;
        state.space_epoch = snapshot.space_epoch;
        state.event_seq = snapshot.cut_seq;
        let mut socket = self
            .wait_io(async { timeout(Duration::from_secs(8), data.connect()).await? })
            .await?;
        send(
            &mut socket,
            Msg::Hello {
                space_id: self.core.space,
                device_id: data.credentials.device,
                state,
            },
        )
        .await?;
        ensure!(
            matches!(timeout(Duration::from_secs(8),receive(&mut socket)).await??,Msg::Welcome{state:current,..}
            if current.space_epoch==state.space_epoch && current.event_seq>=end),
            "snapshot invalidated"
        );
        // Newer broadcasts may arrive before the replay. The last HTTPS page,
        // not a later replay header, defines the Head and inclusive upper bound.
        let mut cursor = snapshot.cut_seq;
        loop {
            send(
                &mut socket,
                Msg::SyncSince {
                    space_epoch: snapshot.space_epoch,
                    event_seq: cursor,
                },
            )
            .await?;
            let events = self
                .wait_io(async {
                    timeout(Duration::from_secs(15), async {
                        loop {
                            let Msg::Changes { events, .. } = receive(&mut socket).await? else {
                                anyhow::bail!("snapshot replay rejected")
                            };
                            if cursor == end
                                || events
                                    .first()
                                    .is_some_and(|c| c.event_seq.get() == cursor.get() + 1)
                            {
                                return Ok::<_, anyhow::Error>(events);
                            }
                            ensure!(!events.is_empty(), "incomplete snapshot replay");
                        }
                    })
                    .await?
                })
                .await?;
            let n = events.partition_point(|event| event.event_seq <= end);
            for event in &events[..n] {
                ensure!(
                    event.event_seq.get() == cursor.get() + 1,
                    "non-contiguous replay"
                );
                cursor = event.event_seq;
            }
            self.core.stage(&events[..n])?;
            if cursor == end {
                break;
            }
            ensure!(n > 0, "snapshot stalled");
        }
        self.core
            .install_snapshot(snapshot.space_epoch, end, rev, head)
    }
}
