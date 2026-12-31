CREATE TABLE IF NOT EXISTS client_space_state (
    space_id BLOB PRIMARY KEY,
    space_epoch INTEGER NOT NULL DEFAULT 1,
    event_seq INTEGER NOT NULL DEFAULT 0,
    head_rev INTEGER NOT NULL DEFAULT 0,
    head_item_id BLOB,
    key_epoch INTEGER NOT NULL DEFAULT 0,
    membership_rev INTEGER NOT NULL DEFAULT 0,
    history_revision INTEGER NOT NULL DEFAULT 0,
    needs_write INTEGER NOT NULL DEFAULT 0
);
-- rowid is local capture order. Multiple copies of the same item have different op_ids.
CREATE TABLE IF NOT EXISTS pending_ops (
    space_id BLOB NOT NULL,
    op_id BLOB NOT NULL UNIQUE,
    item_id BLOB NOT NULL,
    captured_ms INTEGER NOT NULL,
    is_live INTEGER NOT NULL,
    item_cbor BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS pending_by_space ON pending_ops(space_id);
