use crate::*;
use anyhow::Context;
use rusqlite::types::Value;
use sc_protocol::Change;

const DROP_STAGING: &str = "DROP TABLE IF EXISTS items_staging;
    DROP TABLE IF EXISTS tags_staging;
    DROP TABLE IF EXISTS fts_staging;";

fn staging(sql: &str) -> String {
    sql.replace("client_items", "items_staging")
        .replace("client_tags", "tags_staging")
        .replace("history_fts", "fts_staging")
}

pub(super) fn initialize(db: &mut Connection, cas: &Cas) -> Result<()> {
    let tx = db.transaction()?;
    let legacy = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('client_items') WHERE name='item_cbor')
        AND NOT EXISTS(SELECT 1 FROM pragma_table_info('client_items') WHERE name='starred')",
        [],
        |r| r.get::<_, bool>(0),
    )?;
    if legacy {
        tx.execute_batch(
            "ALTER TABLE client_space_state ADD COLUMN history_revision INTEGER NOT NULL DEFAULT 0;
            UPDATE client_space_state SET space_epoch=0;
            ALTER TABLE client_items RENAME TO old_items;
            DROP INDEX IF EXISTS pending_by_space;
            ALTER TABLE pending_ops RENAME TO old_ops;",
        )?;
    }
    tx.execute_batch(include_str!("schema.sql"))?;
    tx.execute_batch(include_str!("history.sql"))?;
    if !tx.column_exists(None, "client_items", "is_link")? {
        tx.execute_batch(
            "ALTER TABLE client_items ADD COLUMN is_link INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE client_items ADD COLUMN is_tree INTEGER NOT NULL DEFAULT 0;
            ALTER TABLE client_items ADD COLUMN size_bytes INTEGER NOT NULL DEFAULT 0;",
        )?;
        let mut rows = tx.prepare("SELECT rowid,item_cbor FROM client_items ORDER BY rowid")?;
        let mut update =
            tx.prepare("UPDATE client_items SET is_link=?,is_tree=?,size_bytes=? WHERE rowid=?")?;
        for row in rows.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))? {
            let (rowid, bytes) = row?;
            let item = decode_item(&bytes)?;
            let (link, tree, size) = derived(&item, &text(&item, cas));
            update.execute(params![link, tree, size as i64, rowid])?;
        }
    }
    if legacy {
        tx.execute_batch(
            "INSERT INTO pending_ops(rowid,space_id,op_id,item_id,captured_ms,is_live,item_cbor)
            SELECT p.rowid,p.space_id,p.op_id,p.item_id,p.captured_ms,p.is_live,i.item_cbor
            FROM old_ops p JOIN old_items i USING(space_id,item_id);",
        )?;
        {
            let mut stmt = tx.prepare("SELECT space_id,record_rev,item_cbor FROM old_items")?;
            let mut rows = stmt.query([])?;
            while let Some(r) = rows.next()? {
                let item = decode_item(r.get_ref(2)?.as_blob()?)?;
                let rev = r.get::<_, i64>(1)?;
                put(
                    &tx,
                    cas,
                    SpaceId(r.get(0)?),
                    &Change {
                        encrypted: None,
                        item_id: item.item_id(),
                        item: Some(item),
                        op_id: None,
                        event_seq: EventSeq::try_from(rev)?,
                        meta: RecordMeta {
                            accessed_at_ms: rev,
                            ..Default::default()
                        },
                    },
                    false,
                )?;
            }
        }
        tx.execute_batch("DROP TABLE old_ops; DROP TABLE old_items;")?;
    }
    tx.commit()?;
    Ok(())
}

fn is_link(text: &str) -> bool {
    let Some((scheme, rest)) = text.split_once("://") else {
        return false;
    };
    if !(scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        || text.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit('@').next().unwrap_or_default();
    if let Some(ip) = host.strip_prefix('[') {
        return ip.split_once(']').is_some_and(|(addr, port)| {
            addr.parse::<std::net::Ipv6Addr>().is_ok()
                && (port.is_empty()
                    || port
                        .strip_prefix(':')
                        .is_some_and(|s| s.parse::<u16>().is_ok()))
        });
    }
    let name = match host.split_once(':') {
        Some((name, port)) if port.parse::<u16>().is_ok() => name,
        Some(_) => return false,
        None => host,
    };
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || ".-_".contains(c))
}

pub(crate) fn derived(item: &ClipItem, text: &str) -> (bool, bool, u64) {
    let tree = item.representations.iter().any(|r| r.mime == Mime::Tree);
    let size = item.representations.iter().fold(0_u64, |sum, r| {
        sum.saturating_add(match &r.payload {
            Payload::Inline(bytes) => bytes.len() as u64,
            Payload::BlobRef { size, .. } => *size,
        })
    });
    (is_link(text), tree, size.min(i64::MAX as u64))
}

pub(crate) fn kind(item: &ClipItem) -> HistoryKind {
    if item.representations.iter().any(|r| r.mime == Mime::Text) {
        HistoryKind::Text
    } else if item
        .representations
        .iter()
        .any(|r| r.mime.compressed_media())
    {
        HistoryKind::Image
    } else {
        HistoryKind::File
    }
}

pub(crate) fn text(item: &ClipItem, cas: &Cas) -> String {
    for rep in &item.representations {
        if rep.mime != Mime::Text {
            continue;
        }
        match &rep.payload {
            Payload::Inline(bytes) => return String::from_utf8_lossy(bytes).into_owned(),
            Payload::BlobRef { id, size } if *size <= BLOB_LIMIT as u64 => {
                if let Ok(s) = std::fs::read_to_string(cas.path(*id)) {
                    return s;
                }
            }
            _ => {}
        }
    }
    String::new()
}

pub(crate) fn document(item: &ClipItem, text: &str) -> String {
    format!(
        "{}\n{}\n{}",
        item.title.as_deref().unwrap_or_default(),
        item.tags.join("\n"),
        text
    )
    .to_lowercase()
}

pub(crate) fn preview(item: &ClipItem, text: &str) -> String {
    if !text.is_empty() {
        return text.chars().take(160).collect();
    }
    match item.representations.first() {
        Some(Representation {
            mime: Mime::Text,
            payload: Payload::BlobRef { size, .. },
        }) => format!("[text {size} bytes]"),
        Some(rep) => format!(
            "[{}] {}",
            rep.mime.as_str(),
            item.title.as_deref().unwrap_or_default()
        ),
        None => String::new(),
    }
}

/// All derived data follows the same row revision, including fuzzy page replay.
pub(super) fn put(
    db: &Connection,
    cas: &Cas,
    space: SpaceId,
    change: &Change,
    stage: bool,
) -> Result<bool> {
    let sql = |s: &str| if stage { staging(s) } else { s.to_owned() };
    let id = change.item_id.0;
    let meta = &change.meta;
    let Some(item) = &change.item else {
        let row=db.prepare_cached(&sql("DELETE FROM client_items WHERE space_id=? AND item_id=? AND record_rev<? RETURNING rowid"))?
            .query_row(params![space.0,id,change.event_seq.get()],|r|r.get::<_,i64>(0)).optional()?;
        if let Some(row) = row {
            db.execute(&sql("DELETE FROM history_fts WHERE rowid=?"), [row])?;
            db.execute(
                &sql("DELETE FROM client_tags WHERE space_id=? AND item_id=?"),
                params![space.0, id],
            )?;
        }
        if !stage
            && !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM client_items WHERE item_id=?1
            UNION ALL SELECT 1 FROM pending_ops WHERE item_id=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            )?
        {
            sc_storage::remove_roots(db, &id, change.event_seq)?;
        }
        return Ok(row.is_some());
    };
    ensure!(item.item_id() == change.item_id, "item digest mismatch");
    let text = text(item, cas);
    let (link, tree, size) = derived(item, &text);
    let row=db.prepare_cached(&sql("INSERT INTO client_items(space_id,item_id,record_rev,item_cbor,title,starred,pinned,deleted,accessed_at_ms,kind,preview,file_name,is_link,is_tree,size_bytes)
        VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(space_id,item_id) DO UPDATE SET
        record_rev=excluded.record_rev,item_cbor=excluded.item_cbor,title=excluded.title,
        starred=excluded.starred,pinned=excluded.pinned,deleted=excluded.deleted,
        accessed_at_ms=excluded.accessed_at_ms,kind=excluded.kind,preview=excluded.preview,file_name=excluded.file_name,
        is_link=excluded.is_link,is_tree=excluded.is_tree,size_bytes=excluded.size_bytes
        WHERE excluded.record_rev>client_items.record_rev RETURNING rowid"))?
        .query_row(params![space.0,id,change.event_seq.get(),encode_item(item)?,item.title,meta.starred,meta.pinned,meta.deleted,
            meta.accessed_at_ms,kind(item) as i64,preview(item,&text),meta.file_name,link,tree,size as i64],|r|r.get::<_,i64>(0)).optional()?;
    let Some(row) = row else { return Ok(false) };
    db.prepare_cached(&sql(
        "DELETE FROM client_tags WHERE space_id=? AND item_id=?",
    ))?
    .execute(params![space.0, id])?;
    if !item.tags.is_empty() {
        let mut add =
            db.prepare_cached(&sql("INSERT OR IGNORE INTO client_tags VALUES (?,?,?)"))?;
        for tag in &item.tags {
            add.execute(params![space.0, id, tag])?;
        }
    }
    db.prepare_cached(&sql(
        "INSERT OR REPLACE INTO history_fts(rowid,body) VALUES(?,?)",
    ))?
    .execute(params![row, document(item, &text)])?;
    Ok(true)
}

impl SyncCoordinator {
    pub fn history_revision(&self) -> Result<i64> {
        Ok(self.db.query_row(
            "SELECT history_revision FROM client_space_state WHERE space_id=?",
            [self.space.0],
            |r| r.get(0),
        )?)
    }

    pub fn query(&self, q: &HistoryQuery) -> Result<HistoryPage> {
        ensure!(
            (1..=200).contains(&q.limit) && q.text.len() <= 4096 && !q.text.contains('\0'),
            "invalid history query"
        );
        if let Some(v) = &self.vault {
            return v.query(self, q);
        }
        let filter = &q.filter;
        let term = q.text.to_lowercase();
        let short = !term.is_empty() && term.chars().count() < 3;
        let mut args = vec![
            Value::Blob(self.space.0.to_vec()),
            Value::Integer(filter.deleted.into()),
        ];
        let mut sql=String::from("SELECT i.item_id,i.record_rev,i.kind,i.preview,i.title,i.starred,i.pinned,i.deleted,i.accessed_at_ms,i.rowid,i.is_link,i.is_tree,i.size_bytes
            FROM client_items i WHERE i.space_id=? AND i.deleted=?");
        if let Some(c) = q.after {
            if q.recent_first {
                sql.push_str(" AND (i.accessed_at_ms,i.item_id)<(?,?)");
            } else {
                sql.push_str(" AND (i.pinned,i.accessed_at_ms,i.item_id)<(?,?,?)");
                args.push(Value::Integer(c.pinned.into()));
            }
            args.extend([
                Value::Integer(c.accessed_at_ms),
                Value::Blob(c.item_id.0.to_vec()),
            ]);
        }
        for (column, value) in [
            ("is_link", filter.link_only.then_some(1)),
            ("kind", filter.kind.map(|k| k as i64)),
            ("starred", filter.starred.map(i64::from)),
            ("pinned", filter.pinned.map(i64::from)),
        ] {
            if let Some(value) = value {
                sql.push_str(&format!(" AND i.{column}=?"));
                args.push(Value::Integer(value));
            }
        }
        if let Some(tag) = &filter.tag {
            sql.push_str(" AND EXISTS(SELECT 1 FROM client_tags t WHERE t.space_id=i.space_id AND t.item_id=i.item_id AND t.tag=?)");
            args.push(Value::Text(tag.clone()));
        }
        if !term.is_empty() && !short {
            sql.push_str(" AND i.rowid IN (SELECT rowid FROM history_fts WHERE history_fts MATCH ? AND instr(body,?)>0)");
            args.push(Value::Text(format!("\"{}\"", term.replace('"', "\"\""))));
            args.push(Value::Text(term.clone()));
        }
        sql.push_str(if q.recent_first {
            " ORDER BY i.accessed_at_ms DESC,i.item_id DESC LIMIT ?"
        } else {
            " ORDER BY i.pinned DESC,i.accessed_at_ms DESC,i.item_id DESC LIMIT ?"
        });
        let budget = if short { 512 } else { usize::from(q.limit) };
        args.push(Value::Integer(budget as i64 + 1));
        let mut stmt = self.db.prepare_cached(&sql)?;
        let mut hits = stmt.query(rusqlite::params_from_iter(args))?;
        let mut match_short = self
            .db
            .prepare_cached("SELECT instr(body,?)>0 FROM history_fts WHERE rowid=?")?;
        let mut tags = self.db.prepare_cached(
            "SELECT tag FROM client_tags WHERE space_id=? AND item_id=? ORDER BY tag",
        )?;
        let mut page = HistoryPage {
            rows: vec![],
            next: None,
            revision: self.history_revision()?,
            head_rev: self.state()?.head_rev.0,
        };
        let mut cursor = None;
        let mut scanned = 0;
        while let Some(row) = hits.next()? {
            if scanned == budget || page.rows.len() == usize::from(q.limit) {
                page.next = cursor;
                break;
            }
            scanned += 1;
            let item_id = ItemId(row.get(0)?);
            let pinned = row.get(6)?;
            let accessed_at_ms = row.get(8)?;
            cursor = Some(HistoryCursor {
                pinned,
                accessed_at_ms,
                item_id,
            });
            if short
                && !match_short.query_row(params![term, row.get::<_, i64>(9)?], |r| {
                    r.get::<_, bool>(0)
                })?
            {
                continue;
            }
            let kind = match row.get::<_, i64>(2)? {
                0 => HistoryKind::Text,
                1 => HistoryKind::Image,
                _ => HistoryKind::File,
            };
            page.rows.push(HistoryRow {
                item_id,
                record_rev: row.get(1)?,
                kind,
                is_link: row.get(10)?,
                is_tree: row.get(11)?,
                size_bytes: u64::try_from(row.get::<_, i64>(12)?)?,
                preview: row.get(3)?,
                title: row.get(4)?,
                tags: tags
                    .query_map(params![self.space.0, item_id.0], |r| r.get(0))?
                    .collect::<rusqlite::Result<_>>()?,
                starred: row.get(5)?,
                pinned,
                deleted: row.get(7)?,
                accessed_at_ms,
            });
        }
        Ok(page)
    }

    pub fn record_rev(&self, id: ItemId) -> Result<EventSeq> {
        if self.vault.is_some() {
            return Ok(EventSeq::try_from(self.db.query_row(
                "SELECT record_rev FROM client_items WHERE item_id=?",
                [id.0],
                |r| r.get::<_, i64>(0),
            )?)?);
        }
        let rev = self.db.query_row(
            "SELECT record_rev FROM client_items WHERE space_id=? AND item_id=?",
            params![self.space.0, id.0],
            |r| r.get::<_, i64>(0),
        )?;
        Ok(EventSeq::try_from(rev)?)
    }

    pub(super) fn index_download(&self, owner: ItemId, blob: BlobId) -> Result<()> {
        if let Some(v) = &self.vault {
            v.invalidate();
            self.db.execute("UPDATE client_space_state SET history_revision=history_revision+1 WHERE space_id=?",[self.space.0])?;
            return Ok(());
        }
        let item = self.item(owner)?;
        if !matches!(text_blob(&item),Some((id,_)) if id==blob) {
            self.db.execute("UPDATE client_space_state SET history_revision=history_revision+1 WHERE space_id=?",[self.space.0])?;
            return Ok(());
        }
        let text = text(&item, &self.cas);
        let tx = self.db.unchecked_transaction()?;
        let row = tx.query_row(
            "UPDATE client_items SET preview=?,is_link=? WHERE space_id=? AND item_id=? RETURNING rowid",
            params![preview(&item, &text),is_link(&text), self.space.0, owner.0],
            |r| r.get::<_, i64>(0),
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO history_fts(rowid,body) VALUES(?,?)",
            params![row, document(&item, &text)],
        )?;
        tx.execute(
            "UPDATE client_space_state SET history_revision=history_revision+1 WHERE space_id=?",
            [self.space.0],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn begin_snapshot(&mut self) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute_batch(DROP_STAGING)?;
        if self.vault.is_some() {
            tx.execute_batch("CREATE TABLE items_staging(item_id BLOB PRIMARY KEY,record_rev INTEGER NOT NULL,item_cbor BLOB NOT NULL,accessed_at_ms INTEGER NOT NULL) WITHOUT ROWID;")?;
        } else {
            tx.execute_batch(&staging(include_str!("history.sql")))?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn abort_snapshot(&mut self) -> Result<()> {
        let tx = self.db.transaction()?;
        tx.execute_batch(DROP_STAGING)?;
        tx.commit()?;
        Ok(())
    }

    pub fn stage(&mut self, rows: &[Change]) -> Result<usize> {
        let tx = self.db.transaction()?;
        let mut applied = 0;
        for row in rows {
            if let Some(v) = &self.vault {
                v.apply(&tx, row, true)?;
                applied += 1;
            } else {
                applied += usize::from(put(&tx, &self.cas, self.space, row, true)?);
            }
        }
        tx.commit()?;
        Ok(applied)
    }

    pub fn install_snapshot(
        &mut self,
        epoch: SpaceEpoch,
        end: EventSeq,
        head_rev: HeadRev,
        head: Option<ItemId>,
    ) -> Result<()> {
        let tx = self.db.transaction()?;
        if let Some(v) = &self.vault {
            tx.execute_batch("INSERT OR IGNORE INTO items_staging SELECT * FROM client_items WHERE item_id IN (SELECT item_id FROM pending_ops);
               DROP TABLE client_items; ALTER TABLE items_staging RENAME TO client_items;
               CREATE INDEX vault_recent ON client_items(accessed_at_ms,item_id);")?;
            if let Some(id) = head {
                tx.query_row("SELECT 1 FROM client_items WHERE item_id=?", [id.0], |_| {
                    Ok(())
                })?;
            }
            v.invalidate();
        } else {
            // Keep the other spaces and local, unacknowledged copies. Their outbox
            // owns the exact capture bytes even when the server has this same ID.
            {
                let mut stmt=tx.prepare("SELECT space_id,item_id,record_rev,item_cbor,starred,pinned,deleted,accessed_at_ms,file_name FROM client_items i
                WHERE space_id<>? OR EXISTS(SELECT 1 FROM pending_ops p WHERE p.space_id=i.space_id AND p.item_id=i.item_id)")?;
                let mut rows = stmt.query([self.space.0])?;
                while let Some(row) = rows.next()? {
                    let space = SpaceId(row.get(0)?);
                    let rev = if space == self.space {
                        EventSeq::ZERO
                    } else {
                        EventSeq::try_from(row.get::<_, i64>(2)?)?
                    };
                    put(
                        &tx,
                        &self.cas,
                        space,
                        &Change {
                            encrypted: None,
                            event_seq: rev,
                            item_id: ItemId(row.get(1)?),
                            item: Some(decode_item(row.get_ref(3)?.as_blob()?)?),
                            op_id: None,
                            meta: RecordMeta {
                                starred: row.get(4)?,
                                pinned: row.get(5)?,
                                deleted: row.get(6)?,
                                accessed_at_ms: row.get(7)?,
                                file_name: row.get(8)?,
                            },
                        },
                        true,
                    )?;
                }
            }
            if let Some(id) = head {
                tx.query_row(
                    "SELECT 1 FROM items_staging WHERE space_id=? AND item_id=? AND deleted=0",
                    params![self.space.0, id.0],
                    |_| Ok(()),
                )
                .context("snapshot missing head")?;
            }
            tx.execute_batch(
                "DROP TABLE client_items; DROP TABLE client_tags; DROP TABLE history_fts;
            ALTER TABLE items_staging RENAME TO client_items;
            ALTER TABLE tags_staging RENAME TO client_tags;
            ALTER TABLE fts_staging RENAME TO history_fts;",
            )?;
        }
        tx.execute("UPDATE client_space_state SET space_epoch=?1,event_seq=?2,head_rev=?3,head_item_id=?4,
            needs_write=?5 AND ?4 IS NOT NULL AND (needs_write OR head_rev<>?3 OR head_item_id IS NOT ?4),
            history_revision=history_revision+1 WHERE space_id=?6",
            params![i64::try_from(epoch.0)?,end.get(),i64::try_from(head_rev.0)?,head.map(|id|id.0),self.local_fence.is_none(),self.space.0])?;
        tx.commit()?;
        Ok(())
    }
}
