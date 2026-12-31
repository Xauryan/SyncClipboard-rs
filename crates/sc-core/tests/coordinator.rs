use anyhow::Result;
use sc_core::{Capture, ContentPolicy, Notice, SyncCoordinator};
use sc_model::*;
use sc_protocol::{Change, WireMessage as Msg};

fn event(n: i64, text: &str) -> Result<Msg> {
    let item = ClipItem {
        representations: vec![Representation {
            mime: Mime::Text,
            payload: Payload::Inline(text.as_bytes().to_vec()),
        }],
        title: None,
        tags: vec![],
    };
    let id = item.item_id();
    Ok(Msg::Changes {
        events: vec![Change {
            encrypted: None,
            meta: Default::default(),
            event_seq: EventSeq::try_from(n)?,
            item_id: id,
            item: Some(item),
            op_id: None,
        }],
        head_rev: HeadRev(n as u64),
        head_item_id: Some(id),
        has_more: false,
        mutation_ack: false,
    })
}

#[test]
fn one_shot_echo_and_policy_do_not_suppress_real_copies() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut c = SyncCoordinator::open(
        &dir.path().join("client"),
        SpaceId([1; 16]),
        ContentPolicy { max_bytes: 8 },
        0,
    )?;
    for (text, sensitive) in [
        ("", false),
        ("sensitive", true),
        ("secret", true),
        ("123456789", false),
    ] {
        assert_eq!(c.capture(text, sensitive, None, 0)?, Capture::Ignored);
    }
    let receipt = Some(c.write("A".into()).receipt);
    assert_eq!(c.capture("A", false, receipt, 1)?, Capture::Echo);
    for (text, token) in [("A", receipt), ("B", None), ("A", None)] {
        assert!(matches!(
            c.capture(text, false, token, 2)?,
            Capture::Queued(_)
        ));
    }
    assert_eq!(c.pending_count()?, 3);
    Ok(())
}

#[test]
fn latest_fence_survives_older_ack_and_lost_head() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut c = SyncCoordinator::open(
        &dir.path().join("client"),
        SpaceId([1; 16]),
        ContentPolicy::default(),
        0,
    )?;
    let Capture::Queued(first) = c.capture("one", false, None, 1)? else {
        panic!("queued")
    };
    let Capture::Queued(second) = c.capture("two", false, None, 2)? else {
        panic!("queued")
    };
    let remote = event(1, "remote")?;
    c.changes(&remote)?;
    assert!(c.wanted()?.is_none());
    let ack = Msg::AppendAck {
        op_id: first,
        event_seq: EventSeq::try_from(2i64)?,
        head_rev: HeadRev(1),
        became_head: false,
        head_item_id: c.head()?,
    };
    assert_eq!(c.acknowledge(&ack)?, Some(Notice::LostHead));
    c.changes(&event(2, "newer")?)?;
    assert!(c.wanted()?.is_none());
    let ack = Msg::AppendAck {
        op_id: second,
        event_seq: EventSeq::try_from(3i64)?,
        head_rev: HeadRev(2),
        became_head: false,
        head_item_id: c.head()?,
    };
    assert_eq!(c.acknowledge(&ack)?, Some(Notice::LostHead));
    c.changes(&event(2, "newer")?)?;
    assert!(c.history()?.contains(&"remote".to_owned()));
    assert!(c.wanted()?.is_none());
    c.changes(&event(3, "after")?)?;
    let id = c.wanted()?.expect("later head");
    c.capture("raced a download", false, None, 3)?;
    assert!(c.take_write(id)?.is_none());
    Ok(())
}

#[test]
fn trigram_literal_search_and_bounded_short_cursor() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut c = SyncCoordinator::open(
        &dir.path().join("client"),
        SpaceId([1; 16]),
        ContentPolicy::default(),
        0,
    )?;
    for n in 1..=540i64 {
        let text = if n == 1 {
            "中文剪贴板 Test \"AND\" 日本語 한국어".to_owned()
        } else {
            format!("row {n}")
        };
        let mut msg = event(n, &text)?;
        let Msg::Changes { events, .. } = &mut msg else {
            unreachable!()
        };
        let row = &mut events[0];
        row.meta.accessed_at_ms = n / 2;
        if n == 2 {
            row.meta.pinned = true;
            row.meta.starred = true;
            let item = row.item.as_mut().expect("event");
            item.title = Some("收藏夹".into());
            item.tags = vec!["本地标签".into()];
        }
        c.changes(&msg)?;
    }
    let mut q = HistoryQuery::default();
    for word in [
        "中文剪贴板",
        "tEsT",
        "日本語",
        "한국어",
        "\"AND\"",
        "中",
        "剪贴",
    ] {
        q.text = word.into();
        q.after = None;
        let mut ids = Vec::new();
        loop {
            let page = c.query(&q)?;
            ids.extend(page.rows.iter().map(|r| r.record_rev));
            q.after = page.next;
            if q.after.is_none() {
                break;
            }
        }
        assert_eq!(ids, [1]);
    }
    for word in ["收藏夹", "本地标签"] {
        let q = HistoryQuery {
            text: word.into(),
            filter: HistoryFilter {
                kind: Some(HistoryKind::Text),
                tag: Some("本地标签".into()),
                starred: Some(true),
                pinned: Some(true),
                deleted: false,
            },
            ..Default::default()
        };
        assert_eq!(c.query(&q)?.rows[0].record_rev, 2);
    }
    let mut q = HistoryQuery {
        limit: 17,
        ..Default::default()
    };
    let mut ordered = vec![];
    loop {
        let page = c.query(&q)?;
        ordered.extend(
            page.rows
                .into_iter()
                .map(|r| (r.pinned, r.accessed_at_ms, r.item_id)),
        );
        q.after = page.next;
        if q.after.is_none() {
            break;
        }
    }
    assert_eq!(ordered.len(), 540);
    assert!(ordered[0].0 && ordered.windows(2).all(|pair| pair[0] > pair[1]));
    Ok(())
}

#[test]
fn snapshot_rollback_and_replay_never_replace_the_outbox() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut c = SyncCoordinator::open(
        &dir.path().join("client"),
        SpaceId([1; 16]),
        ContentPolicy::default(),
        0,
    )?;
    c.capture("pending", false, None, 1)?;
    let pending = c.next_append()?;
    c.changes(&event(1, "old")?)?;
    c.begin_snapshot()?;
    let Msg::Changes {
        mut events,
        head_item_id,
        ..
    } = event(3, "fresh")?
    else {
        unreachable!()
    };
    assert_eq!(c.stage(&events)?, 1);
    assert_eq!(c.stage(&events)?, 0);
    events[0].event_seq = EventSeq::try_from(2i64)?;
    events[0].meta.deleted = true;
    assert_eq!(c.stage(&events)?, 0);
    let install = |c: &mut SyncCoordinator, head| {
        c.install_snapshot(SpaceEpoch(1), EventSeq::try_from(3i64)?, HeadRev(3), head)
    };
    assert!(install(&mut c, Some(ItemId([0; 32]))).is_err());
    assert_eq!(c.state()?.event_seq.get(), 1);
    assert!(c.history()?.contains(&"old".to_owned()));
    install(&mut c, head_item_id)?;
    assert_eq!(c.next_append()?, pending);
    assert!(c.wanted()?.is_none());
    assert_eq!(c.history()?, ["pending", "fresh"]);
    Ok(())
}
