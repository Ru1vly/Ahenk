-- Migration 002: Sync security and conflict resolution
-- Description: Scopes the oplog by user, adds last-writer-wins state per record
-- and a store of paired devices that are allowed to sync.

-- Which user an operation belongs to. Sync only ever serves a peer the
-- operations of the user it was paired for.
ALTER TABLE oplog ADD COLUMN user_id TEXT;

UPDATE oplog
SET user_id = (SELECT devices.user_id FROM devices WHERE devices.device_id = oplog.device_id)
WHERE user_id IS NULL;

CREATE INDEX IF NOT EXISTS idx_oplog_timestamp ON oplog(timestamp);
CREATE INDEX IF NOT EXISTS idx_oplog_user_device_ts ON oplog(user_id, device_id, timestamp);

-- The operation currently winning for each record (last-writer-wins on
-- timestamp, then device_id, then op_id). user_id is '' for operations
-- stored without a user.
CREATE TABLE IF NOT EXISTS crdt_state (
    user_id TEXT NOT NULL DEFAULT '',
    table_name TEXT NOT NULL,
    record_id TEXT NOT NULL,
    timestamp INTEGER NOT NULL,
    device_id TEXT NOT NULL,
    op_id TEXT NOT NULL,
    op_type TEXT NOT NULL,
    PRIMARY KEY (user_id, table_name, record_id)
);

-- Devices this device has paired with. A remote peer may sync only if its
-- libp2p peer id (bound to its Ed25519 key by the Noise handshake) is here.
CREATE TABLE IF NOT EXISTS trusted_devices (
    libp2p_peer_id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    device_id TEXT NOT NULL,
    public_key BLOB NOT NULL,
    device_type TEXT NOT NULL DEFAULT '',
    device_name TEXT NOT NULL DEFAULT '',
    added_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_trusted_devices_user ON trusted_devices(user_id);
