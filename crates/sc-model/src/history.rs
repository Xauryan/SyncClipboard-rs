use super::ItemId;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordMeta {
    pub starred: bool,
    pub pinned: bool,
    pub deleted: bool,
    pub accessed_at_ms: i64,
    /// The file's safe materialization name is independent of its display title.
    pub file_name: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordPatch {
    pub title: Option<String>,
    pub tags: Option<Vec<String>>,
    pub starred: Option<bool>,
    pub pinned: Option<bool>,
    pub deleted: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HistoryKind {
    Text,
    Image,
    File,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HistoryFilter {
    pub link_only: bool,
    pub kind: Option<HistoryKind>,
    pub starred: Option<bool>,
    pub pinned: Option<bool>,
    pub tag: Option<String>,
    pub deleted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryCursor {
    pub pinned: bool,
    pub accessed_at_ms: i64,
    pub item_id: ItemId,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryQuery {
    pub text: String,
    pub filter: HistoryFilter,
    pub after: Option<HistoryCursor>,
    pub limit: u16,
    /// Ignore pin priority, including when resuming from a cursor.
    #[serde(default)]
    pub recent_first: bool,
}

impl Default for HistoryQuery {
    fn default() -> Self {
        Self {
            text: String::new(),
            filter: HistoryFilter::default(),
            after: None,
            limit: 50,
            recent_first: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryRow {
    pub item_id: ItemId,
    pub record_rev: i64,
    pub is_link: bool,
    pub is_tree: bool,
    pub size_bytes: u64,
    pub kind: HistoryKind,
    pub preview: String,
    pub title: Option<String>,
    pub tags: Vec<String>,
    pub starred: bool,
    pub pinned: bool,
    pub deleted: bool,
    pub accessed_at_ms: i64,
}

impl HistoryRow {
    pub fn cursor(&self) -> HistoryCursor {
        HistoryCursor {
            pinned: self.pinned,
            accessed_at_ms: self.accessed_at_ms,
            item_id: self.item_id,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryPage {
    pub rows: Vec<HistoryRow>,
    pub next: Option<HistoryCursor>,
    pub revision: i64,
    pub head_rev: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpacePolicy {
    pub enabled: bool,
    pub max_items: u32,
    pub retention_days: u32,
    pub trash_days: u32,
    pub protect_starred: bool,
    pub protect_pinned: bool,
    pub policy_rev: i64,
}
