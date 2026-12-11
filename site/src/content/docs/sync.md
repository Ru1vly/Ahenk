---
title: Sync over the network
description: How devices find each other and exchange log entries over libp2p, on the same Wi-Fi or across the internet.
section: Concepts
order: 8
changing: true
---

Ahenk's network layer is built on libp2p. Devices find each other, open encrypted connections, and pass messages that request and carry log entries.

## Finding each other

| Where | How |
| --- | --- |
| Same network | mDNS. Devices announce themselves on the local network and connect with no setup. |
| Across the internet | Bootstrap nodes you run or choose, given as multiaddrs with a `/p2p/` peer ID. |
| Behind NAT | A circuit relay to get a first connection, then DCUtR to try a direct one. |

Connections use TCP with Noise encryption and yamux. Each device's identity is an Ed25519 key; its peer ID is derived from it.

## Messages

Messages are JSON, broadcast with gossipsub on the topic `nexus-sync`:

```rust
pub enum SyncMessage {
    RequestSync { user_id: Uuid, since_timestamp: i64 },
    SyncData { user_id: Uuid, entries: Vec<OplogEntry> },
    Announce { user_id: Uuid, device_id: Uuid, peer_id: String },
    Ping { timestamp: i64 },
    Pong { timestamp: i64 },
}
```

A device that comes online sends `Announce`, then `RequestSync` with the newest clock value it has seen. Peers answer with `SyncData` holding the entries after that value. `handle_sync_message` does the database side of each message: it reads entries for a request, merges entries from `SyncData`, and records peers from `Announce`.

## Running a sync manager

`SyncManager` owns the swarm and the state around it.

```rust
use std::sync::{Arc, Mutex};
use ahenk::{generate_device_id, initialize_database, P2PConfig, SyncManager};

let conn = Arc::new(Mutex::new(initialize_database("app.db")?));
let (_peer_id, keypair) = generate_device_id();

let mut sync = SyncManager::new(keypair, user_id, device_id, conn, P2PConfig::default())?;
sync.listen(0)?;                       // 0 picks a free port
sync.connect_to_network(&[], &[])?;    // bootstrap nodes, relay servers
sync.announce_presence()?;

loop {
    sync.process_event().await?;       // or sync.run().await
}
```

Keep the device's keypair. If you call `generate_device_id` on every start, the device gets a new peer ID each time and other devices see it as a stranger. Store the key bytes somewhere private, such as the platform keychain.

## Working offline

While offline, queue entries instead of sending them:

```rust
sync.set_online_status(false)?;
sync.add_pending_change(entry);
// ...
sync.set_online_status(true)?;   // sends the queue
```

`get_pending_changes_count()` tells you how many are waiting. If no peer is connected when you come back online, the queue stays put until you call `sync_pending_changes()` again with a peer connected. The queue lives in memory, so entries not yet sent are lost if the app quits. They are still in the oplog, so the next `RequestSync` from a peer picks them up.

## Configuration

| `P2PConfig` field | Default |
| --- | --- |
| `enable_mdns` | `true` |
| `enable_relay` | `true` |
| `bootstrap_nodes` | empty |
| `relay_servers` | empty |
| `heartbeat_interval` | 10 seconds |
| `max_message_size` | 65,536 bytes |

A `SyncData` message larger than `max_message_size` is dropped. Send entries in batches if you write a lot at once.

## Who can read what

<aside class="note" data-kind="fixing">
<p>In 0.1, any peer on the <code>nexus-sync</code> topic can send <code>RequestSync</code> and get back every entry in the log, whichever user it belongs to, and nothing checks that the peer was paired. On a shared network that means a stranger can read your data. The fix branch limits answers to paired devices of the same user. Until it lands, only run sync on networks you trust.</p>
</aside>

<aside class="note" data-kind="fixing">
<p>Two more fixes are coming here. <code>request_sync</code> sends the time in seconds while the log stores clock values, so requests ask for the wrong range. And <code>SyncManager</code> doesn't yet answer <code>RequestSync</code> or merge incoming <code>SyncData</code>; it only notes the time. So in 0.1 two devices connect but don't exchange entries on their own. Until the fix lands, decode messages and pass them to <code>handle_sync_message</code> yourself.</p>
</aside>
