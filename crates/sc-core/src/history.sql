CREATE TABLE IF NOT EXISTS client_items (
    space_id BLOB NOT NULL REFERENCES client_space_state,
    item_id BLOB NOT NULL,
    record_rev INTEGER NOT NULL,
    item_cbor BLOB NOT NULL,
    title TEXT,
    starred INTEGER NOT NULL,
    pinned INTEGER NOT NULL,
    deleted INTEGER NOT NULL,
    accessed_at_ms INTEGER NOT NULL,
    kind INTEGER NOT NULL,
    preview TEXT NOT NULL,
    is_link INTEGER NOT NULL DEFAULT 0,
    is_tree INTEGER NOT NULL DEFAULT 0,
    size_bytes INTEGER NOT NULL DEFAULT 0,
    file_name TEXT,
    PRIMARY KEY(space_id,item_id),
    UNIQUE(space_id,deleted,pinned,accessed_at_ms,item_id)
);
CREATE TABLE IF NOT EXISTS client_tags (
    space_id BLOB NOT NULL,
    item_id BLOB NOT NULL,
    tag TEXT NOT NULL,
    PRIMARY KEY(space_id,item_id,tag),
    UNIQUE(space_id,tag,item_id)
) WITHOUT ROWID;
CREATE VIRTUAL TABLE IF NOT EXISTS history_fts USING fts5(body, tokenize='trigram');
