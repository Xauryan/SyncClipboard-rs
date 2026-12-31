-- Account 1 owns pre-upgrade spaces and the CLI's original pairing SID.
CREATE TABLE IF NOT EXISTS accounts (
    account_id INTEGER PRIMARY KEY AUTOINCREMENT,
    username TEXT NOT NULL UNIQUE,
    password_hash TEXT,
    role TEXT NOT NULL DEFAULT 'user' CHECK(role IN ('admin','user')),
    disabled INTEGER NOT NULL DEFAULT 0 CHECK(disabled IN (0,1)),
    quota_bytes INTEGER CHECK(quota_bytes>=0)
);
INSERT INTO accounts(account_id,username,role) SELECT 1,'admin','admin'
    WHERE NOT EXISTS(SELECT 1 FROM accounts);


CREATE TABLE IF NOT EXISTS spaces (
    space_id BLOB PRIMARY KEY CHECK(length(space_id)=16),
    account_id INTEGER NOT NULL DEFAULT 1 REFERENCES accounts,
    space_mode INTEGER NOT NULL DEFAULT 0 CHECK(space_mode IN (0,1)),
    space_epoch INTEGER NOT NULL DEFAULT 1,
    event_seq INTEGER NOT NULL DEFAULT 0,
    head_rev INTEGER NOT NULL DEFAULT 0,
    head_item_id BLOB,
    head_ts_ms INTEGER NOT NULL DEFAULT 0,
    head_seq INTEGER NOT NULL DEFAULT 0,
    key_epoch INTEGER NOT NULL DEFAULT 0,
    membership_rev INTEGER NOT NULL DEFAULT 0
);


CREATE TABLE IF NOT EXISTS devices (
    device_id BLOB PRIMARY KEY CHECK(length(device_id)=16),
    space_id BLOB NOT NULL REFERENCES spaces,
    name TEXT NOT NULL,
    token_hash BLOB NOT NULL UNIQUE CHECK(typeof(token_hash)='blob' AND length(token_hash)=32),
    revoked_at INTEGER
);
CREATE TABLE IF NOT EXISTS pairing_codes (
    code_hash BLOB PRIMARY KEY,
    space_id BLOB NOT NULL REFERENCES spaces,
    expires_at_ms INTEGER NOT NULL,
    invitation_id BLOB NOT NULL UNIQUE CHECK(length(invitation_id)=16),
    purpose TEXT NOT NULL CHECK(purpose IN ('bootstrap','join')),
    issued_by BLOB REFERENCES devices,
    created_at_ms INTEGER NOT NULL,
    consumed_at_ms INTEGER,
    revoked_at_ms INTEGER
);
CREATE INDEX IF NOT EXISTS active_invitations ON pairing_codes(space_id,expires_at_ms)
    WHERE consumed_at_ms IS NULL AND revoked_at_ms IS NULL;
CREATE TABLE IF NOT EXISTS server_items (
    space_id BLOB NOT NULL REFERENCES spaces,
    item_id BLOB NOT NULL,
    record_rev INTEGER NOT NULL,
    deleted INTEGER NOT NULL DEFAULT 0,
    item_cbor BLOB NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    accessed_at_ms INTEGER NOT NULL,
    starred INTEGER NOT NULL DEFAULT 0,
    pinned INTEGER NOT NULL DEFAULT 0,
    file_name TEXT,
    PRIMARY KEY(space_id,item_id)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS server_events (
    space_id BLOB NOT NULL REFERENCES spaces,
    event_seq INTEGER NOT NULL,
    op_id BLOB,
    device_id BLOB REFERENCES devices, -- NULL for system retention
    item_id BLOB NOT NULL,
    event_cbor BLOB NOT NULL,
    PRIMARY KEY(space_id,event_seq)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS op_receipts (
    space_id BLOB NOT NULL REFERENCES spaces,
    device_id BLOB NOT NULL REFERENCES devices,
    op_id BLOB NOT NULL,
    ack_cbor BLOB NOT NULL,
    PRIMARY KEY(space_id,device_id,op_id)
) WITHOUT ROWID;


CREATE TABLE IF NOT EXISTS bridge_devices (
    device_id BLOB PRIMARY KEY REFERENCES devices ON DELETE CASCADE
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS uploads (
    upload_id BLOB PRIMARY KEY DEFAULT (randomblob(16)),
    device_id BLOB NOT NULL REFERENCES devices,
    blob_id BLOB NOT NULL,
    manifest BLOB NOT NULL,
    expires_at INTEGER NOT NULL,
    completed INTEGER NOT NULL DEFAULT 0 CHECK(completed IN (0,1)),
    UNIQUE(device_id,blob_id)
);
CREATE TABLE IF NOT EXISTS chunk_manifests (
    blob_id BLOB PRIMARY KEY REFERENCES blobs ON DELETE CASCADE,
    total_size INTEGER NOT NULL,
    manifest BLOB NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS snapshots (
    lease_id BLOB PRIMARY KEY REFERENCES snapshot_leases ON DELETE CASCADE,
    device_id BLOB NOT NULL REFERENCES devices,
    space_id BLOB NOT NULL REFERENCES spaces,
    space_epoch INTEGER NOT NULL
) WITHOUT ROWID;

-- The CAS and GC deduplicate bytes globally. Only a successful upload or
-- validated seal makes those bytes usable from the corresponding space.
CREATE TABLE IF NOT EXISTS blob_spaces (
    blob_id BLOB NOT NULL REFERENCES blobs ON DELETE CASCADE,
    space_id BLOB NOT NULL REFERENCES spaces,
    expires_at INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(blob_id, space_id)
) WITHOUT ROWID;

-- Directory and chunk manifest IDs hash the encoded manifest, unlike
-- chunk_manifests.blob_id which hashes a complete standalone file.
CREATE TABLE IF NOT EXISTS tree_nodes (
    space_id BLOB NOT NULL REFERENCES spaces,
    blob_id BLOB NOT NULL,
    directory INTEGER NOT NULL,
    logical_bytes INTEGER NOT NULL,
    entries INTEGER NOT NULL,
    depth INTEGER NOT NULL,
    PRIMARY KEY(space_id, blob_id),
    FOREIGN KEY(blob_id, space_id) REFERENCES blob_spaces ON DELETE CASCADE
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS device_keys (
    device_id BLOB PRIMARY KEY REFERENCES devices,
    signing BLOB NOT NULL CHECK(length(signing)=32),
    exchange BLOB NOT NULL CHECK(length(exchange)=32),
    approved INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS space_admin (
    space_id BLOB PRIMARY KEY REFERENCES spaces,
    owner BLOB NOT NULL REFERENCES device_keys,
    recovery BLOB NOT NULL CHECK(length(recovery)=32)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS epochs (
    space_id BLOB NOT NULL REFERENCES spaces,
    epoch INTEGER NOT NULL,
    transition BLOB NOT NULL,
    PRIMARY KEY(space_id,epoch)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS grants (
    space_id BLOB NOT NULL,
    epoch INTEGER NOT NULL,
    device_id BLOB NOT NULL REFERENCES device_keys,
    supplement BLOB NOT NULL,
    PRIMARY KEY(space_id,epoch,device_id),
    FOREIGN KEY(space_id,epoch) REFERENCES epochs
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS space_policies (
    space_id BLOB PRIMARY KEY REFERENCES spaces ON DELETE CASCADE,
    enabled INTEGER NOT NULL DEFAULT 0,
    max_items INTEGER NOT NULL DEFAULT 5000,
    retention_days INTEGER NOT NULL DEFAULT 90,
    trash_days INTEGER NOT NULL DEFAULT 7,
    protect_starred INTEGER NOT NULL DEFAULT 1,
    protect_pinned INTEGER NOT NULL DEFAULT 1,
    policy_rev INTEGER NOT NULL DEFAULT 1
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS default_policy (
    singleton INTEGER PRIMARY KEY CHECK(singleton=1),
    enabled INTEGER NOT NULL,
    max_items INTEGER NOT NULL,
    retention_days INTEGER NOT NULL,
    trash_days INTEGER NOT NULL,
    protect_starred INTEGER NOT NULL,
    protect_pinned INTEGER NOT NULL,
    policy_rev INTEGER NOT NULL
);
INSERT OR IGNORE INTO default_policy VALUES(1,1,5000,90,7,1,1,1);
DROP TRIGGER IF EXISTS new_space_policy;
CREATE TRIGGER new_space_policy AFTER INSERT ON spaces
BEGIN
    INSERT INTO space_policies SELECT NEW.space_id,enabled,max_items,retention_days,trash_days,
        protect_starred,protect_pinned,1 FROM default_policy;
END;

-- sc-storage owns blobs (including positional INSERTs). Virtual chunked
-- parents have no CAS file. Their children carry the stored bytes.
CREATE TABLE IF NOT EXISTS blob_sizes (
    blob_id BLOB PRIMARY KEY REFERENCES blobs ON DELETE CASCADE,
    bytes INTEGER NOT NULL CHECK(bytes>=0)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS grants_by_space ON blob_spaces(space_id,blob_id);

-- A resumable manifest owns one hold per distinct missing chunk. Other
-- requests have a short, independent lifetime, even after a lost connection.
CREATE TABLE IF NOT EXISTS reservations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    device_id BLOB NOT NULL REFERENCES devices ON DELETE CASCADE,
    upload_id BLOB REFERENCES uploads ON DELETE CASCADE,
    blob_id BLOB,
    bytes INTEGER NOT NULL CHECK(bytes>=0),
    expires_at INTEGER,
    UNIQUE(upload_id,blob_id)
);
CREATE INDEX IF NOT EXISTS uploads_by_expiry ON uploads(expires_at);
CREATE INDEX IF NOT EXISTS holds_by_expiry ON reservations(expires_at) WHERE expires_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS holds_by_device ON reservations(device_id);
CREATE INDEX IF NOT EXISTS holds_by_blob ON reservations(blob_id) WHERE upload_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS push_tokens (
    device_id BLOB PRIMARY KEY REFERENCES devices ON DELETE CASCADE,
    token TEXT NOT NULL,
    fid TEXT
) WITHOUT ROWID;
CREATE TRIGGER IF NOT EXISTS revoke_access AFTER UPDATE OF revoked_at ON devices
WHEN NEW.revoked_at IS NOT NULL
BEGIN
    DELETE FROM push_tokens WHERE device_id=NEW.device_id;
    DELETE FROM uploads WHERE device_id=NEW.device_id;
    DELETE FROM reservations WHERE device_id=NEW.device_id;
    DELETE FROM snapshot_leases WHERE lease_id IN
        (SELECT lease_id FROM snapshots WHERE device_id=NEW.device_id);
    UPDATE pairing_codes SET revoked_at_ms=NEW.revoked_at WHERE issued_by=NEW.device_id
        AND consumed_at_ms IS NULL AND revoked_at_ms IS NULL;
END;
