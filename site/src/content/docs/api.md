---
title: API reference
description: Every public function and type in the ahenk crate, grouped by what you use it for.
section: Reference
order: 14
---

Everything below is exported from the crate root (`use ahenk::…`) unless noted. Functions that touch the database take a `rusqlite::Connection`.

## Setup

| Item | Signature | Notes |
| --- | --- | --- |
| `initialize_database` | `(path: &str) -> rusqlite::Result<Connection>` | Opens the file and runs Ahenk's migrations |
| `apply_migrations` | `(&Connection) -> rusqlite::Result<()>` | Runs any migrations not yet applied |
| `get_current_version` | `(&Connection) -> rusqlite::Result<i32>` | Highest applied migration, 0 if none |
| `get_migration_history` | `(&Connection) -> rusqlite::Result<Vec<(i32, String, String)>>` | Version, applied time, description |

## Users and devices

| Item | Signature | Notes |
| --- | --- | --- |
| `register_user` | `(&Connection, name: String, mail: String, password: String) -> Result<User, String>` | Trims the name, lowercases the email, rejects duplicates, hashes with Argon2 |
| `login_user` | `(&Connection, identifier: &str, password: &str) -> Result<User, String>` | Identifier is a username or an email |
| `add_device_to_user` | `(&Connection, user_id: Uuid, device_type: String, push_token: Option<String>) -> Result<Device, String>` | |
| `get_user_devices` | `(&Connection, user_id: Uuid) -> Result<Vec<Device>, String>` | |
| `create_user` | `(&Connection, &User) -> rusqlite::Result<()>` | Plain insert, no checks |
| `get_user` | `(&Connection, Uuid) -> rusqlite::Result<Option<User>>` | |
| `get_user_by_name` / `get_user_by_mail` | `(&Connection, &str) -> rusqlite::Result<Option<User>>` | |
| `create_device` / `get_device` | `(&Connection, &Device)` / `(&Connection, Uuid)` | |
| `get_devices_by_user_id` | `(&Connection, Uuid) -> rusqlite::Result<Vec<Device>>` | |
| `update_device_last_seen` | `(&Connection, Uuid, DateTime<Utc>) -> rusqlite::Result<usize>` | |

```rust
pub struct User {
    pub user_id: Uuid,
    pub user_name: String,
    pub user_password_hash: String,
    pub user_mail: String,
    pub created_at: DateTime<Utc>,
}

pub struct Device {
    pub device_id: Uuid,
    pub user_id: Uuid,
    pub device_type: String,
    pub push_token: Option<String>,
    pub last_seen: Option<DateTime<Utc>>,
}
```

## Logging and merging

| Item | Signature | Notes |
| --- | --- | --- |
| `build_oplog_entry` | `<T: Serialize>(device_id: Uuid, table: &str, op_type: &str, value: &T) -> Result<OplogEntry, String>` | New ID, current clock reading |
| `local_apply` | `(&mut Connection, &OplogEntry) -> rusqlite::Result<()>` | Stores the entry unless its ID is already there |
| `merge` | `(&mut Connection, &[OplogEntry]) -> rusqlite::Result<()>` | Stores remote entries in one transaction, skipping known IDs. See [Merging](/docs/merging) |
| `create_oplog_entry` | `(&Connection, &OplogEntry) -> rusqlite::Result<()>` | Plain insert, no ID check |
| `get_oplog_entries_since` | `(&Connection, since: i64) -> rusqlite::Result<Vec<OplogEntry>>` | Entries with a clock value above `since`, oldest first |

`OplogEntry` is described on [The operation log](/docs/oplog#an-entry).

## Clock

`HybridLogicalClock` is `Copy`, `Eq` and `Ord`. See [Hybrid logical clocks](/docs/clock).

| Method | Signature |
| --- | --- |
| `new` | `(DateTime<Utc>, counter: u16) -> Self` |
| `now` | `() -> Self` |
| `from_timestamp` / `to_timestamp` | `(i64) -> Self` / `(&self) -> i64` |
| `physical_time` | `(&self) -> u64` |
| `counter` | `(&self) -> u16` |
| `increment` | `(&mut self, remote: Option<Self>)` |

## Sync

| Item | Signature | Notes |
| --- | --- | --- |
| `generate_device_id` | `() -> (PeerId, Keypair)` | New Ed25519 identity |
| `create_swarm` | `(Keypair, P2PConfig) -> Result<Swarm<AhenkBehaviour>, _>` | |
| `create_swarm_default` | `(Keypair) -> Result<Swarm<AhenkBehaviour>, _>` | With `P2PConfig::default()` |
| `connect_to_bootstrap_nodes` / `connect_to_relay_servers` | `(&mut Swarm<AhenkBehaviour>, &[String]) -> Result<usize, String>` | Multiaddrs with `/p2p/`; returns how many were dialed |
| `parse_multiaddr_peer_id` | `(&str) -> Option<PeerId>` | |
| `handle_sync_message` | `(&mut Connection, SyncMessage) -> Result<Option<SyncMessage>, String>` | Returns the reply to send, if any |
| `encode_sync_message` / `decode_sync_message` | `(&SyncMessage) -> Result<Vec<u8>, String>` / `(&[u8]) -> Result<SyncMessage, String>` | JSON |
| `update_peer_info` | `(&Connection, user_id: Uuid, device_id: Uuid, peer_id: String, ip: Option<String>) -> Result<(), String>` | |
| `create_peer`, `get_peer`, `get_all_peers`, `get_peers_by_user_id` | | The `peers` table |

`SyncManager` methods:

| Method | Notes |
| --- | --- |
| `new(keypair, user_id, device_id, Arc<Mutex<Connection>>, P2PConfig)` | Adds an `AppHandle` argument with `tauri-api` |
| `listen(port: u16)` | All interfaces; 0 picks a port |
| `connect_to_network(bootstrap: &[String], relays: &[String])` | |
| `announce_presence()` | Broadcasts `Announce` |
| `request_sync(since: DateTime<Utc>)` | Broadcasts `RequestSync` |
| `send_sync_data(Vec<OplogEntry>)` | Broadcasts `SyncData` |
| `add_pending_change(OplogEntry)` / `sync_pending_changes()` / `get_pending_changes_count()` | Offline queue |
| `set_online_status(bool)` | Going online sends the queue |
| `get_is_syncing()` / `get_last_sync_time()` / `get_connected_peers()` | State |
| `process_event().await` / `run().await` | Drive the network |

## Pairing

| Item | Notes |
| --- | --- |
| `AuthorizerWorkflow` | `generate_qr_code(user_id, device_id, &Keypair, address) -> Result<String, String>`, `authorize_device(&Connection, &AuthResponse, &Keypair) -> Result<AuthResult, String>`, `cleanup()`, `active_session_count()` |
| `NewDeviceWorkflow` | `scan_qr_code(&str)`, `create_pairing_request(&AuthChallenge, device_type, device_name, &Keypair)`, `connect_to_authorizer(&AuthChallenge) -> Result<String, String>` |
| `DeviceAuthManager` | `create_challenge`, `encode_challenge_to_qr`, `decode_challenge_from_qr`, `validate_response`, `cleanup_expired`, `active_session_count`, `cancel_challenge` |
| `create_auth_response` | Signs a challenge's nonce |
| `AuthChallenge`, `AuthResponse`, `PairingSession` | Serializable data types |
| `AuthResult` | `Success { device_id, user_id, sync_key }`, `Failed { reason }`, `Expired`, `InvalidSignature` |

## Errors

`AhenkError` and `ahenk::Result<T>` are defined but most functions still return `String` or `rusqlite::Error`. See [Errors](/docs/errors).

## Feature-gated modules

| Module | Feature | Contents |
| --- | --- | --- |
| `ahenk::tauri_api` | `tauri-api` | `DbConnection` and the `ahenk_*` commands. See [Tauri](/docs/tauri) |
| `ahenk::ffi` | always | The C functions. See [Mobile and FFI](/docs/ffi) |
| `ahenk::cli` | `cli` | What the command-line tools are built from |
