use super::*;
use crate::{
    SyncCoordinator,
    history::{document, kind, preview},
};
use std::{collections::VecDeque, sync::Mutex};

const MAX_ROWS: usize = 512;
const MAX_BYTES: usize = 2 * 1024 * 1024;
#[derive(Default)]
pub(super) struct Index(Mutex<Cache>);
#[derive(Default)]
struct Cache {
    rows: VecDeque<(ItemId, Zeroizing<String>)>,
    bytes: usize,
}

impl Index {
    fn lookup(&self, id: ItemId, term: &str) -> Option<bool> {
        if term.is_empty() {
            return Some(true);
        }
        self.0
            .lock()
            .expect("search cache")
            .rows
            .iter()
            .find(|(key, _)| *key == id)
            .map(|(_, body)| body.contains(term))
    }
    fn matches(&self, id: ItemId, item: &ClipItem, text: &str, term: &str) -> bool {
        if term.is_empty() {
            return true;
        }
        let mut cache = self.0.lock().expect("search cache");
        if let Some((_, s)) = cache.rows.iter().find(|(k, _)| *k == id) {
            return s.contains(term);
        }
        let body = Zeroizing::new(document(item, text));
        let hit = body.contains(term);
        if body.len() <= MAX_BYTES {
            while cache.rows.len() >= MAX_ROWS || cache.bytes + body.len() > MAX_BYTES {
                if let Some((_, old)) = cache.rows.pop_front() {
                    cache.bytes -= old.len();
                }
            }
            cache.bytes += body.len();
            cache.rows.push_back((id, body));
        }
        hit
    }
}

impl Vault {
    pub(crate) fn initialize(db: &Connection) -> Result<()> {
        db.execute_batch(include_str!("../schema.sql"))?;
        // Title, tags, filename, text and preview source live only in the sealed
        // record. No external-content tables, tokenizers or plaintext sort keys.
        db.execute_batch(
            "PRAGMA temp_store=MEMORY;
            CREATE TABLE IF NOT EXISTS client_items(
                item_id BLOB PRIMARY KEY, record_rev INTEGER NOT NULL,
                item_cbor BLOB NOT NULL, accessed_at_ms INTEGER NOT NULL
            ) WITHOUT ROWID;
            CREATE INDEX IF NOT EXISTS vault_recent ON client_items(accessed_at_ms,item_id);",
        )?;
        Ok(())
    }
    fn context(&self, id: ItemId) -> Vec<u8> {
        [b"SyncClip local item v1".as_slice(), &self.space.0, &id.0].concat()
    }
    pub(crate) fn save(
        &self,
        db: &Connection,
        e: &Envelope,
        rev: i64,
        time: i64,
        stage: bool,
    ) -> Result<Vec<u8>> {
        let id = e.item_id();
        let data = self.local.seal(&self.context(id), &e.encode()?)?;
        let table = if stage {
            "items_staging"
        } else {
            "client_items"
        };
        db.execute(&format!("INSERT INTO {table} VALUES(?,?,?,?) ON CONFLICT(item_id) DO UPDATE SET
            record_rev=excluded.record_rev,item_cbor=excluded.item_cbor,accessed_at_ms=excluded.accessed_at_ms
            WHERE excluded.record_rev>{table}.record_rev"),params![id.0,rev,data,time])?;
        Ok(data)
    }
    pub(crate) fn apply(
        &self,
        db: &Connection,
        event: &sc_protocol::Change,
        stage: bool,
    ) -> Result<()> {
        let e = event
            .encrypted
            .as_ref()
            .context("plaintext change in vault")?;
        ensure!(
            event.item.is_none() && e.item_id() == event.item_id && event.op_id == Some(e.op),
            "invalid encrypted change"
        );
        self.decrypt(e)?;
        self.save(
            db,
            e,
            event.event_seq.get(),
            event.meta.accessed_at_ms,
            stage,
        )?;
        Ok(())
    }
    pub(crate) fn load(&self, id: ItemId, data: &[u8]) -> Result<Envelope> {
        let e = Envelope::decode(&self.local.open(&self.context(id), data)?)?;
        ensure!(e.item_id() == id, "wrong record");
        Ok(e)
    }
    pub(crate) fn read(
        &self,
        db: &Connection,
        id: ItemId,
    ) -> Result<(ClipItem, Option<StreamKey>)> {
        let data = db.query_row(
            "SELECT item_cbor FROM client_items WHERE item_id=?",
            [id.0],
            |r| r.get::<_, Vec<u8>>(0),
        )?;
        self.decrypt(&self.load(id, &data)?)
    }
    pub(crate) fn invalidate(&self) {
        *self.index.0.lock().expect("search cache") = Cache::default();
    }
    pub(crate) fn query(&self, core: &SyncCoordinator, q: &HistoryQuery) -> Result<HistoryPage> {
        let mut page = HistoryPage {
            rows: vec![],
            next: None,
            revision: core.history_revision()?,
            head_rev: core.state()?.head_rev.0,
        };
        let filter = &q.filter;
        if filter.deleted || filter.pinned == Some(true) || filter.starred == Some(true) {
            return Ok(page);
        }
        let term = q.text.to_lowercase();
        let mut stmt=core.db.prepare_cached("SELECT item_id,record_rev,accessed_at_ms,item_cbor FROM client_items
            WHERE (?1 IS NULL OR (accessed_at_ms,item_id)<(?1,?2)) ORDER BY accessed_at_ms DESC,item_id DESC LIMIT 513")?;
        let mut rows = stmt.query(params![
            q.after.map(|c| c.accessed_at_ms),
            q.after.map(|c| c.item_id.0)
        ])?;
        let mut cursor = None;
        let (mut count, mut scanned) = (0, 0);
        while let Some(r) = rows.next()? {
            if count == MAX_ROWS || scanned >= MAX_BYTES || page.rows.len() == q.limit as usize {
                page.next = cursor;
                break;
            }
            count += 1;
            let item_id = ItemId(r.get(0)?);
            let accessed_at_ms = r.get(2)?;
            cursor = Some(HistoryCursor {
                item_id,
                accessed_at_ms,
                pinned: false,
            });
            if self.index.lookup(item_id, &term) == Some(false) {
                continue;
            }
            let record = r.get_ref(3)?.as_blob()?;
            scanned += record.len();
            let e = self.load(item_id, record)?;
            let (item, key) = self.decrypt(&e)?;
            let kind = kind(&item);
            if filter.kind.is_some_and(|k| k != kind)
                || filter.tag.as_ref().is_some_and(|s| !item.tags.contains(s))
            {
                continue;
            }
            let text = match (crate::text_blob(&item), key) {
                (Some((id, size)), Some(key))
                    if size <= sc_protocol::BLOB_LIMIT as u64 && core.cas.path(id).is_file() =>
                {
                    scanned += size as usize;
                    let mut bytes = Vec::new();
                    key.decrypt(core.cas.open(id)?, &mut bytes, size)?;
                    String::from_utf8(bytes)?
                }
                (None, _) => crate::history::text(&item, &core.cas),
                _ => String::new(),
            };
            if !self.index.matches(item_id, &item, &text, &term) {
                continue;
            }
            let (is_link, is_tree, size_bytes) = crate::history::derived(&item, &text);
            if filter.link_only && !is_link {
                continue;
            }
            page.rows.push(HistoryRow {
                item_id,
                record_rev: r.get(1)?,
                accessed_at_ms,
                kind,
                is_link,
                is_tree,
                size_bytes,
                preview: preview(&item, &text),
                title: item.title,
                tags: item.tags,
                starred: false,
                pinned: false,
                deleted: false,
            });
        }
        Ok(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ContentPolicy;

    #[test]
    fn bounded_chinese_search_pages_past_cache_and_survives_reopen() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().join("profile");
        let keys = DeviceKeys::owner()?;
        let identity = keys.public();
        let encoded = keys.encode();
        let space = SpaceId([33; 16]);
        let reopen = || {
            Vault::unlock(
                &root,
                space,
                DeviceKeys::decode(&encoded)?,
                LocalVaultKey([7; 32]),
            )
        };
        let mut vault = reopen()?;
        let roster = Roster {
            epoch: 0,
            revision: 1,
            members: vec![(identity, true)],
        };
        let first = vault.rotate(&roster, None)?;
        vault.install(&first, None, None)?;
        let mut core = SyncCoordinator::open_vault(&root, vault, ContentPolicy::default(), 0)?;
        core.capture("唯一海棠", false, None, 1)?;
        for n in 0..MAX_ROWS {
            core.capture("其他数据", false, None, n as i64 + 2)?;
        }
        drop(core);
        let core = SyncCoordinator::open_vault(&root, reopen()?, ContentPolicy::default(), 0)?;
        let mut q = HistoryQuery {
            text: "海棠".into(),
            ..Default::default()
        };
        let first = core.query(&q)?;
        assert!(first.rows.is_empty() && first.next.is_some());
        q.after = first.next;
        assert_eq!(core.query(&q)?.rows[0].preview, "唯一海棠");
        let cache = core
            .vault
            .as_ref()
            .context("vault")?
            .index
            .0
            .lock()
            .expect("cache");
        assert_eq!(cache.rows.len(), MAX_ROWS);
        assert!(cache.bytes <= MAX_BYTES);
        Ok(())
    }
}
