//! Toolkit-independent history state. No UI handles or frame clocks cross IPC.
mod height;
mod session;
pub use height::HeightIndex;
use sc_ipc::serde::{Deserialize, Serialize};
pub use sc_model::{HistoryFilter, HistoryKind, HistoryRow, ItemId};
pub use session::{Session, UiRequest};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(crate = "sc_ipc::serde")]
pub struct Activation {
    pub item_id: ItemId,
    pub plain_text_only: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(crate = "sc_ipc::serde")]
pub enum UiAction {
    SetQuery {
        query_id: u64,
        text: String,
    },
    SetFilter(HistoryFilter),
    ViewportChanged {
        first_index: usize,
        visible_count: usize,
    },
    Select(ItemId),
    Activate {
        item_id: ItemId,
        plain_text_only: bool,
    },
    BatchStar(Vec<ItemId>, bool),
    BatchPin(Vec<ItemId>, bool),
    BatchDelete(Vec<ItemId>, bool),
    BatchPurge(Vec<ItemId>),
    ToggleStar(ItemId),
    TogglePin(ItemId),
    SetTitle {
        item_id: ItemId,
        title: String,
    },
    SetTags {
        item_id: ItemId,
        tags: Vec<String>,
    },
    Delete(ItemId),
    Restore(ItemId),
    RequestThumbnails(Vec<ItemId>),
    ThumbnailUnavailable {
        item_id: ItemId,
        content_rev: i64,
    },
    RevisionMismatch,
    WindowShown,
    WindowHidden,
    MemoryPressure,
    CloseRequested {
        handoff_paste: Option<Activation>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(crate = "sc_ipc::serde")]
pub enum RowOp {
    Append {
        rows: Vec<HistoryRow>,
        has_more: bool,
    },
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(crate = "sc_ipc::serde")]
pub struct Status {
    pub online: bool,
    pub pending: i64,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(crate = "sc_ipc::serde")]
pub struct CommandResult {
    pub item_id: Option<ItemId>,
    pub error: Option<String>,
    pub handoff: bool,
    /// Set only on an acknowledged activation, never on a metadata edit.
    #[serde(default)]
    pub copied: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(crate = "sc_ipc::serde")]
pub enum UiPatch {
    ResetSnapshot {
        revision: u64,
        rows: Vec<HistoryRow>,
        has_more: bool,
    },
    ApplyPatch {
        base_revision: u64,
        new_revision: u64,
        ops: Vec<RowOp>,
    },
    ThumbnailReady {
        item_id: ItemId,
        content_rev: i64,
        path: std::path::PathBuf,
    },
    ThumbnailFailed {
        item_id: ItemId,
        content_rev: i64,
        error: String,
    },
    RosterChanged {
        pending: u32,
    },
    StatusUpdated(Status),
    CommandResult(CommandResult),
    ShouldExit,
}

/// Native mirrors use this check before mutating their toolkit's list model.
#[derive(Default)]
pub struct Rows {
    pub revision: u64,
    pub items: Vec<HistoryRow>,
    pub has_more: bool,
}

impl Rows {
    pub fn apply(&mut self, patch: UiPatch, session: &Session) -> bool {
        match patch {
            UiPatch::ResetSnapshot {
                revision,
                rows,
                has_more,
            } => {
                self.revision = revision;
                self.items = rows;
                self.has_more = has_more;
            }
            UiPatch::ApplyPatch {
                base_revision,
                new_revision,
                ops,
            } => {
                if base_revision != self.revision {
                    let _ = session.send(UiAction::RevisionMismatch);
                    return false;
                }
                for RowOp::Append { rows, has_more } in ops {
                    self.items.extend(rows);
                    self.has_more = has_more;
                }
                self.revision = new_revision;
            }
            _ => return false,
        }
        true
    }
}

pub fn label(row: &HistoryRow) -> String {
    let mut label = String::new();
    if row.pinned {
        label.push_str("↑ ");
    }
    if row.starred {
        label.push_str("★ ");
    }
    if let Some(title) = &row.title {
        label.push_str(title);
        label.push('\n');
    }
    label.push_str(&row.preview);
    for tag in &row.tags {
        label.push_str("  #");
        label.push_str(tag);
    }
    label
}

pub fn default_ttl() -> u32 {
    std::env::var("SC_UI_TTL")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(12)
        .min(30)
}

mod control;
pub use control::*;

/// Checked IDs are independent of the visible page, sort order and focus row.
#[derive(Default)]
pub struct SelectionSet(std::collections::HashSet<ItemId>);

impl SelectionSet {
    pub fn toggle(&mut self, id: ItemId) {
        if !self.0.remove(&id) {
            self.0.insert(id);
        }
    }
    pub fn contains(&self, id: &ItemId) -> bool {
        self.0.contains(id)
    }
    pub fn ids(&self) -> Vec<ItemId> {
        self.0.iter().copied().collect()
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn clear(&mut self) {
        self.0.clear();
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub mod desktop;

/// Limit a display name by Unicode scalar count, including the ellipsis.
/// Keep a short extension intact when the budget allows it.
pub fn trim_middle(name: &str, max_chars: usize) -> String {
    if name.chars().count() <= max_chars {
        return name.to_owned();
    }
    if max_chars == 0 {
        return String::new();
    }
    let budget = max_chars - 1;
    let extension = name
        .rsplit_once('.')
        .map_or(0, |(_, ext)| ext.chars().count() + 1);
    let tail = (budget / 2).max(extension.min(budget.saturating_sub(1)));
    let end = name
        .char_indices()
        .rev()
        .nth(tail.saturating_sub(1))
        .filter(|_| tail != 0)
        .map_or(name.len(), |(i, _)| i);
    let mut text: String = name.chars().take(budget - tail).collect();
    text.push('…');
    text.push_str(&name[end..]);
    text
}

#[test]
fn middle_trimming_preserves_utf8_and_extensions() {
    assert_eq!(trim_middle("", 0), "");
    assert_eq!(trim_middle("a", 0), "");
    assert_eq!(trim_middle("中文", 1), "…");
    assert_eq!(trim_middle("照片.png", 6), "照片.png");
    assert_eq!(trim_middle("报告📎第一版终稿.pdf", 10), "报告📎第一….pdf");
    assert_eq!(
        trim_middle("2027-01-01_product_screenshot_final.png", 19),
        "2027-01-0…final.png"
    );
    assert_eq!(trim_middle("abcdef.jpeg", 7), "a….jpeg");
    assert_eq!(trim_middle("一二三四五", 4), "一二…五");
    for n in 0..=10 {
        assert_eq!(trim_middle("你📂好abc.png", n).chars().count(), n);
    }
}
