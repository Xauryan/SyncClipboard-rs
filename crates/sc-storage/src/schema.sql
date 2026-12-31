CREATE TABLE IF NOT EXISTS blobs (
    blob_id BLOB PRIMARY KEY CHECK(typeof(blob_id)='blob' AND length(blob_id)=32),
    state INTEGER NOT NULL CHECK(state IN (0,1,2)),
    lease_expires_at INTEGER NOT NULL
) WITHOUT ROWID;

CREATE INDEX IF NOT EXISTS deleting_blobs ON blobs(blob_id) WHERE state=2;

CREATE TABLE IF NOT EXISTS blob_edges (
    parent_id BLOB NOT NULL REFERENCES blobs ON DELETE CASCADE,
    child_id BLOB NOT NULL REFERENCES blobs ON DELETE CASCADE,
    PRIMARY KEY (parent_id, child_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS edges_by_child ON blob_edges(child_id);

-- A detached root is still needed by snapshots cut before its removal.
CREATE TABLE IF NOT EXISTS blob_roots (
    owner BLOB NOT NULL,
    blob_id BLOB NOT NULL REFERENCES blobs,
    removed_seq INTEGER CHECK(removed_seq >= 0),
    PRIMARY KEY (owner, blob_id)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS roots_by_blob ON blob_roots(blob_id);

CREATE TABLE IF NOT EXISTS snapshot_leases (
    lease_id BLOB PRIMARY KEY DEFAULT (randomblob(16)),
    space_id BLOB CHECK(space_id IS NULL OR length(space_id)=16),
    cut_seq INTEGER NOT NULL CHECK(cut_seq >= 0),
    expires_at INTEGER NOT NULL
) WITHOUT ROWID;
