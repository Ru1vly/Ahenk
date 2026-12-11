//! P2P synchronization protocol.
//!
//! Devices talk over libp2p connections encrypted and authenticated with the
//! Noise protocol, so every connection is bound to the remote device's Ed25519
//! key. Sync uses a point-to-point request/response protocol
//! ([`SYNC_PROTOCOL`]): nothing is broadcast. A device answers a peer only if
//! that peer's libp2p peer id is in its `trusted_devices` table (added by
//! pairing, see [`crate::auth`]) for the user this device syncs, and it only
//! ever sends that user's operations.
//!
//! A pull carries a version vector (the newest timestamp this device has from
//! each authoring device), so the answer contains exactly the missing
//! operations, in bounded batches.

use crate::crdt::{self, MergeReport};
use crate::db::operations;
use crate::models::{OplogEntry, Peer, TrustedDevice};
use chrono::Utc;
use libp2p::{
    core::upgrade, dcutr, identity, mdns, multiaddr::Protocol, noise, relay, request_response,
    swarm::behaviour::toggle::Toggle, swarm::NetworkBehaviour, tcp, yamux, PeerId, StreamProtocol,
    Swarm, Transport,
};
use rusqlite::Connection;
use std::path::Path;
use std::time::Duration;
use uuid::Uuid;

/// The libp2p protocol name of Ahenk sync.
pub const SYNC_PROTOCOL: StreamProtocol = StreamProtocol::new("/ahenk/sync/1.0.0");
/// Most operations sent in one message.
pub const MAX_BATCH_ENTRIES: usize = 500;
/// Most entries accepted in a version vector.
pub const MAX_VERSION_VECTOR_LEN: usize = 10_000;
/// Largest sync response accepted, in bytes.
pub const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;

pub use behaviour::{AhenkBehaviour, AhenkBehaviourEvent};

mod behaviour {
    // The derive matches on behaviours whose events are uninhabited (mDNS),
    // which newer compilers report as unreachable code inside the macro output.
    #![allow(unreachable_code)]
    use super::*;

    /// Network behavior combining mDNS, request/response sync, Relay, and DCUtR
    #[derive(NetworkBehaviour)]
    pub struct AhenkBehaviour {
        /// mDNS for local network peer discovery (disabled when `enable_mdns` is false)
        pub mdns: Toggle<mdns::tokio::Behaviour>,
        /// Point-to-point sync protocol
        pub sync: request_response::json::Behaviour<SyncMessage, SyncMessage>,
        /// Relay client for NAT traversal (disabled when `enable_relay` is false)
        pub relay_client: Toggle<relay::client::Behaviour>,
        /// Direct Connection Upgrade through Relay (disabled with the relay)
        pub dcutr: Toggle<dcutr::Behaviour>,
    }
}

/// Configuration for P2P network
#[derive(Debug, Clone)]
pub struct P2PConfig {
    /// Enable mDNS for local discovery
    pub enable_mdns: bool,
    /// Enable relay for NAT traversal
    pub enable_relay: bool,
    /// Bootstrap nodes to connect to
    pub bootstrap_nodes: Vec<String>,
    /// Relay server addresses
    pub relay_servers: Vec<String>,
    /// How often the sync manager pulls from connected peers
    pub heartbeat_interval: Duration,
    /// Largest sync request accepted, in bytes. Pushes are split to fit.
    pub max_message_size: usize,
}

impl Default for P2PConfig {
    fn default() -> Self {
        Self {
            enable_mdns: true,
            enable_relay: true,
            bootstrap_nodes: vec![],
            relay_servers: vec![],
            heartbeat_interval: Duration::from_secs(10),
            max_message_size: 1024 * 1024, // 1 MiB
        }
    }
}

/// Message types for P2P communication. The same type is used for requests
/// and responses.
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone)]
pub enum SyncMessage {
    /// Request: send me the operations of `user_id` newer than `known`
    /// (device id, newest timestamp from that device).
    RequestSync {
        user_id: Uuid,
        known: Vec<(Uuid, i64)>,
    },
    /// Response to `RequestSync`, or a request that pushes new operations.
    /// `more` is true when the sender has further operations to send.
    SyncData {
        user_id: Uuid,
        entries: Vec<OplogEntry>,
        more: bool,
    },
    /// Request: announce presence with device info
    Announce {
        user_id: Uuid,
        device_id: Uuid,
        peer_id: String,
    },
    /// Response: request accepted; `applied` operations won, `rejected` were invalid
    Ack { applied: usize, rejected: usize },
    /// Response: request refused
    Denied { reason: String },
    /// Request: keepalive
    Ping { timestamp: i64 },
    /// Response to `Ping`
    Pong { timestamp: i64 },
}

/// What handling one inbound message produced.
#[derive(Debug, Default)]
pub struct SyncOutcome {
    /// The response to send back, if any.
    pub reply: Option<SyncMessage>,
    /// Operations merged into the database, if the message carried any.
    pub merged: Option<MergeReport>,
}

/// Bytes of operations put in one response, leaving room for the envelope.
const RESPONSE_BUDGET_BYTES: usize = MAX_RESPONSE_BYTES as usize - 64 * 1024;

/// The longest prefix of `entries` whose JSON encoding fits in `max_bytes`
/// (always at least one entry), and whether entries were left out.
///
/// The entries come oldest first per device, so a prefix never leaves a gap
/// in any device's history.
pub fn fit_batch(mut entries: Vec<OplogEntry>, max_bytes: usize) -> (Vec<OplogEntry>, bool) {
    let keep = batch_len(&entries, max_bytes);
    let trimmed = keep < entries.len();
    entries.truncate(keep);
    (entries, trimmed)
}

/// How many leading `entries` fit in `max_bytes` of JSON (at least one,
/// unless `entries` is empty).
pub fn batch_len(entries: &[OplogEntry], max_bytes: usize) -> usize {
    let mut used = 0usize;
    let mut keep = 0usize;
    for entry in entries {
        let size = serde_json::to_vec(entry)
            .map(|v| v.len() + 1)
            .unwrap_or(usize::MAX);
        if keep > 0 && used.saturating_add(size) > max_bytes {
            break;
        }
        used = used.saturating_add(size);
        keep += 1;
    }
    keep
}

fn denied(reason: &str) -> SyncOutcome {
    SyncOutcome {
        reply: Some(SyncMessage::Denied {
            reason: reason.to_string(),
        }),
        merged: None,
    }
}

/// Handle a message received from `peer`, an authenticated device found in
/// the trusted-device store, on a device that syncs `local_user`.
///
/// The caller must have looked `peer` up by the libp2p peer id of the
/// connection the message arrived on. Every message is checked against that
/// identity: a peer can only read and write the data of the user it was
/// paired for, and only if that is the user this device syncs.
pub fn handle_sync_message(
    conn: &mut Connection,
    peer: &TrustedDevice,
    local_user: Uuid,
    msg: SyncMessage,
) -> Result<SyncOutcome, String> {
    if peer.user_id != local_user {
        return Ok(denied("peer is not paired with this user"));
    }

    match msg {
        SyncMessage::RequestSync { user_id, known } => {
            if user_id != peer.user_id {
                return Ok(denied("peer may only sync its own user"));
            }
            if known.len() > MAX_VERSION_VECTOR_LEN {
                return Ok(denied("version vector too large"));
            }
            let (entries, more) =
                operations::get_oplog_entries_for_user(conn, user_id, &known, MAX_BATCH_ENTRIES)
                    .map_err(|e| e.to_string())?;
            let (entries, trimmed) = fit_batch(entries, RESPONSE_BUDGET_BYTES);
            let more = more || trimmed;
            Ok(SyncOutcome {
                reply: Some(SyncMessage::SyncData {
                    user_id,
                    entries,
                    more,
                }),
                merged: None,
            })
        }
        SyncMessage::SyncData {
            user_id, entries, ..
        } => {
            if user_id != peer.user_id {
                return Ok(denied("peer may only sync its own user"));
            }
            if entries.len() > MAX_BATCH_ENTRIES {
                return Ok(denied("too many entries in one message"));
            }
            let report =
                crdt::merge_for_user(conn, user_id, &entries).map_err(|e| e.to_string())?;
            Ok(SyncOutcome {
                reply: Some(SyncMessage::Ack {
                    applied: report.applied.len(),
                    rejected: report.rejected,
                }),
                merged: Some(report),
            })
        }
        SyncMessage::Announce {
            user_id,
            device_id,
            peer_id,
        } => {
            if user_id != peer.user_id
                || device_id != peer.device_id
                || peer_id != peer.libp2p_peer_id
            {
                return Ok(denied("announce does not match the paired device"));
            }
            update_peer_info(conn, user_id, device_id, peer_id, None)?;
            Ok(SyncOutcome {
                reply: Some(SyncMessage::Ack {
                    applied: 0,
                    rejected: 0,
                }),
                merged: None,
            })
        }
        SyncMessage::Ping { timestamp } => Ok(SyncOutcome {
            reply: Some(SyncMessage::Pong { timestamp }),
            merged: None,
        }),
        SyncMessage::Ack { .. } | SyncMessage::Denied { .. } | SyncMessage::Pong { .. } => {
            Ok(denied("not a request"))
        }
    }
}

/// Generate a unique device ID and keypair for P2P communication
pub fn generate_device_id() -> (PeerId, identity::Keypair) {
    let local_key = identity::Keypair::generate_ed25519();
    let local_peer_id = PeerId::from(local_key.public());
    (local_peer_id, local_key)
}

/// Load this device's Ed25519 key from `path`, or create it there.
///
/// The device's identity on the network (and therefore its trust with paired
/// devices) is this key, so it must survive restarts. A new key file is
/// created with owner-only permissions (0600 on Unix).
pub fn load_or_create_keypair(path: &Path) -> std::io::Result<identity::Keypair> {
    if path.exists() {
        let bytes = std::fs::read(path)?;
        let keypair = identity::Keypair::from_protobuf_encoding(&bytes)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        if keypair.clone().try_into_ed25519().is_err() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "device key is not Ed25519",
            ));
        }
        return Ok(keypair);
    }

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let keypair = identity::Keypair::generate_ed25519();
    let bytes = keypair
        .to_protobuf_encoding()
        .map_err(|e| std::io::Error::other(e.to_string()))?;

    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    use std::io::Write;
    let mut file = options.open(path)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    Ok(keypair)
}

/// Create a new P2P network swarm for local network synchronization with relay support
pub fn create_swarm(
    keypair: identity::Keypair,
    config: P2PConfig,
) -> Result<Swarm<AhenkBehaviour>, Box<dyn std::error::Error>> {
    let peer_id = PeerId::from(keypair.public());

    let mdns = if config.enable_mdns {
        Some(mdns::tokio::Behaviour::new(
            mdns::Config {
                ttl: Duration::from_secs(60 * 6), // 6 minutes
                query_interval: Duration::from_secs(60),
                ..Default::default()
            },
            peer_id,
        )?)
    } else {
        None
    };

    let codec = request_response::json::codec::Codec::<SyncMessage, SyncMessage>::default()
        .set_request_size_maximum(config.max_message_size as u64)
        .set_response_size_maximum(MAX_RESPONSE_BYTES);
    let sync = request_response::Behaviour::with_codec(
        codec,
        [(SYNC_PROTOCOL, request_response::ProtocolSupport::Full)],
        request_response::Config::default().with_request_timeout(Duration::from_secs(30)),
    );

    // TCP (and, through relays, circuit) connections, all encrypted and
    // authenticated with Noise and multiplexed with Yamux. The relay client
    // behaviour must only exist together with its transport: it panics if
    // polled after the transport is dropped.
    let tcp_transport = tcp::tokio::Transport::new(tcp::Config::default().nodelay(true));
    let (base, relay_client, dcutr) = if config.enable_relay {
        let (relay_transport, relay_client) = relay::client::new(peer_id);
        (
            relay_transport.or_transport(tcp_transport).boxed(),
            Some(relay_client),
            Some(dcutr::Behaviour::new(peer_id)),
        )
    } else {
        (
            tcp_transport
                .map(|stream, _| futures::future::Either::Right(stream))
                .boxed(),
            None,
            None,
        )
    };

    let behaviour = AhenkBehaviour {
        mdns: Toggle::from(mdns),
        sync,
        relay_client: Toggle::from(relay_client),
        dcutr: Toggle::from(dcutr),
    };
    let transport = base
        .upgrade(upgrade::Version::V1)
        .authenticate(noise::Config::new(&keypair)?)
        .multiplex(yamux::Config::default())
        .boxed();

    let swarm = Swarm::new(
        transport,
        behaviour,
        peer_id,
        libp2p::swarm::Config::with_tokio_executor()
            .with_idle_connection_timeout(Duration::from_secs(120)),
    );

    Ok(swarm)
}

/// Create a swarm with default configuration
pub fn create_swarm_default(
    keypair: identity::Keypair,
) -> Result<Swarm<AhenkBehaviour>, Box<dyn std::error::Error>> {
    create_swarm(keypair, P2PConfig::default())
}

/// Parse a multiaddr string and return the PeerId if present
pub fn parse_multiaddr_peer_id(addr: &str) -> Option<PeerId> {
    use libp2p::multiaddr::Multiaddr;

    let multiaddr: Multiaddr = addr.parse().ok()?;

    for protocol in multiaddr.iter() {
        if let Protocol::P2p(peer_id) = protocol {
            return Some(peer_id);
        }
    }
    None
}

fn dial_all(swarm: &mut Swarm<AhenkBehaviour>, addrs: &[String], what: &str) -> usize {
    use libp2p::multiaddr::Multiaddr;

    let mut dialed = 0;
    for addr in addrs {
        match addr.parse::<Multiaddr>() {
            Ok(multiaddr) => match swarm.dial(multiaddr) {
                Ok(_) => {
                    dialed += 1;
                    log::info!("Dialing {}: {}", what, addr);
                }
                Err(e) => log::warn!("Failed to dial {} {}: {}", what, addr, e),
            },
            Err(e) => log::warn!("Invalid {} multiaddr {}: {}", what, addr, e),
        }
    }
    dialed
}

/// Connect to bootstrap nodes
pub fn connect_to_bootstrap_nodes(
    swarm: &mut Swarm<AhenkBehaviour>,
    bootstrap_nodes: &[String],
) -> Result<usize, String> {
    Ok(dial_all(swarm, bootstrap_nodes, "bootstrap node"))
}

/// Connect to relay servers for NAT traversal
pub fn connect_to_relay_servers(
    swarm: &mut Swarm<AhenkBehaviour>,
    relay_servers: &[String],
) -> Result<usize, String> {
    Ok(dial_all(swarm, relay_servers, "relay server"))
}

/// Update peer information in the database
pub fn update_peer_info(
    conn: &Connection,
    user_id: Uuid,
    device_id: Uuid,
    _peer_id: String,
    ip_address: Option<String>,
) -> Result<(), String> {
    let peers = operations::get_peers_by_user_id(conn, user_id)
        .map_err(|e| format!("Failed to get peers: {}", e))?;

    let peer_exists = peers.iter().any(|p| p.device_id == device_id);

    if !peer_exists {
        let new_peer = Peer {
            peer_id: Uuid::new_v4(),
            user_id,
            device_id,
            last_known_ip: ip_address,
            last_sync_time: Some(Utc::now().timestamp()),
        };
        operations::create_peer(conn, &new_peer)
            .map_err(|e| format!("Failed to create peer: {}", e))?;
    }

    Ok(())
}

/// Encode a sync message to bytes for transmission
pub fn encode_sync_message(message: &SyncMessage) -> Result<Vec<u8>, String> {
    serde_json::to_vec(message).map_err(|e| format!("Failed to encode message: {}", e))
}

/// Decode a sync message from bytes
pub fn decode_sync_message(bytes: &[u8]) -> Result<SyncMessage, String> {
    serde_json::from_slice(bytes).map_err(|e| format!("Failed to decode message: {}", e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generate_device_id() {
        let (peer_id, keypair) = generate_device_id();
        let derived_peer_id = PeerId::from(keypair.public());
        assert_eq!(peer_id, derived_peer_id);
    }

    #[test]
    fn test_p2p_config_default() {
        let config = P2PConfig::default();
        assert!(config.enable_mdns);
        assert!(config.enable_relay);
        assert_eq!(config.heartbeat_interval, Duration::from_secs(10));
    }

    #[test]
    fn test_encode_decode_sync_message() {
        let msg = SyncMessage::Ping {
            timestamp: Utc::now().timestamp(),
        };
        let encoded = encode_sync_message(&msg).unwrap();
        let decoded = decode_sync_message(&encoded).unwrap();

        match (msg, decoded) {
            (SyncMessage::Ping { .. }, SyncMessage::Ping { .. }) => (),
            _ => panic!("Message type mismatch"),
        }
    }

    #[test]
    fn test_parse_multiaddr_peer_id() {
        let addr =
            "/ip4/127.0.0.1/tcp/4001/p2p/12D3KooWDpJ7As7BWAwRMfu1VU2WCqNjvq387JEYKDBj4kx6nXTN";
        let peer_id = parse_multiaddr_peer_id(addr);
        assert!(peer_id.is_some());
    }

    #[test]
    fn test_keypair_persists() {
        let dir = std::env::temp_dir().join(format!("ahenk-key-{}", Uuid::new_v4()));
        let path = dir.join("device.key");
        let first = load_or_create_keypair(&path).unwrap();
        let second = load_or_create_keypair(&path).unwrap();
        assert_eq!(first.public(), second.public());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn trusted(user_id: Uuid) -> TrustedDevice {
        let key = identity::Keypair::generate_ed25519();
        TrustedDevice {
            libp2p_peer_id: PeerId::from(key.public()).to_string(),
            user_id,
            device_id: Uuid::new_v4(),
            public_key: key.public().encode_protobuf(),
            device_type: "phone".into(),
            device_name: "phone".into(),
            added_at: Utc::now(),
        }
    }

    #[test]
    fn test_peer_of_other_user_is_denied() {
        let mut conn = crate::initialize_database(":memory:").unwrap();
        let local_user = Uuid::new_v4();
        let peer = trusted(Uuid::new_v4());
        let out = handle_sync_message(
            &mut conn,
            &peer,
            local_user,
            SyncMessage::RequestSync {
                user_id: peer.user_id,
                known: vec![],
            },
        )
        .unwrap();
        assert!(matches!(out.reply, Some(SyncMessage::Denied { .. })));
    }

    #[test]
    fn test_peer_cannot_request_another_user() {
        let mut conn = crate::initialize_database(":memory:").unwrap();
        let local_user = Uuid::new_v4();
        let peer = trusted(local_user);
        let out = handle_sync_message(
            &mut conn,
            &peer,
            local_user,
            SyncMessage::RequestSync {
                user_id: Uuid::new_v4(),
                known: vec![],
            },
        )
        .unwrap();
        assert!(matches!(out.reply, Some(SyncMessage::Denied { .. })));
    }
}
