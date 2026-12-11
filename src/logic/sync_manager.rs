//! Drives the sync protocol of [`crate::logic::sync`] over a libp2p swarm.
//!
//! The manager keeps connections only with devices in the trusted-device
//! store for its user (plus configured relay and bootstrap nodes, which never
//! get any data). When a trusted device connects it pulls what it is missing
//! and pushes changes that were queued while offline; after that it pulls
//! from every connected device on each heartbeat. Operations received from
//! peers are merged with last-writer-wins and the winning ones are queued for
//! the app, see [`SyncManager::drain_remote_changes`].

use crate::crdt::MergeReport;
use crate::db::operations;
use crate::logic::sync::{
    batch_len, connect_to_bootstrap_nodes, connect_to_relay_servers, create_swarm,
    handle_sync_message, parse_multiaddr_peer_id, AhenkBehaviour, AhenkBehaviourEvent, P2PConfig,
    SyncMessage, SyncOutcome, MAX_BATCH_ENTRIES,
};
use crate::models::{OplogEntry, TrustedDevice};
use chrono::{DateTime, Utc};
use futures::StreamExt;
use libp2p::request_response::{self, OutboundRequestId};
use libp2p::swarm::dial_opts::DialOpts;
use libp2p::swarm::SwarmEvent;
use libp2p::{identity, mdns, Multiaddr, PeerId, Swarm};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(feature = "tauri-api")]
use tauri::{AppHandle, Emitter};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

/// A snapshot of what a running [`SyncManager`] is doing.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SyncStatus {
    /// This device's libp2p peer id
    pub peer_id: String,
    /// User this manager syncs for
    pub user_id: Uuid,
    /// This device's id
    pub device_id: Uuid,
    /// Addresses the manager listens on
    pub listen_addrs: Vec<String>,
    /// Trusted devices that are connected right now
    pub connected_peers: Vec<String>,
    /// Whether the device is set to sync actively
    pub is_online: bool,
    /// Whether at least one trusted device is connected
    pub is_syncing: bool,
    /// When data was last received from a peer
    pub last_sync_time: Option<DateTime<Utc>>,
    /// Local changes waiting for a peer
    pub pending_changes: usize,
}

enum Command {
    SyncNow(oneshot::Sender<usize>),
    Status(oneshot::Sender<SyncStatus>),
    Shutdown,
}

/// Controls a [`SyncManager`] while its [`SyncManager::run`] loop owns it,
/// for example from another task or a local control socket. Cheap to clone.
#[derive(Clone)]
pub struct SyncHandle {
    tx: mpsc::Sender<Command>,
}

impl SyncHandle {
    async fn ask<T>(&self, make: impl FnOnce(oneshot::Sender<T>) -> Command) -> Result<T, String> {
        let (reply, rx) = oneshot::channel();
        self.tx
            .send(make(reply))
            .await
            .map_err(|_| "The sync manager is not running".to_string())?;
        rx.await
            .map_err(|_| "The sync manager stopped before answering".to_string())
    }

    /// Pull from every connected trusted device now. Returns how many
    /// devices were asked.
    pub async fn sync_now(&self) -> Result<usize, String> {
        self.ask(Command::SyncNow).await
    }

    /// Current status of the manager.
    pub async fn status(&self) -> Result<SyncStatus, String> {
        self.ask(Command::Status).await
    }

    /// Make [`SyncManager::run`] return. After that, requests through any
    /// handle of this manager fail.
    pub async fn shutdown(&self) -> Result<(), String> {
        self.tx
            .send(Command::Shutdown)
            .await
            .map_err(|_| "The sync manager is not running".to_string())
    }
}

/// Most remote changes kept for [`SyncManager::drain_remote_changes`].
pub const MAX_QUEUED_REMOTE_CHANGES: usize = 10_000;

/// What an outbound request was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outbound {
    Pull,
    Push,
    Other,
}

/// Sync manager for handling P2P network events and synchronization
pub struct SyncManager {
    /// The libp2p swarm
    swarm: Swarm<AhenkBehaviour>,
    /// User ID for this device
    user_id: Uuid,
    /// Device ID for this device
    device_id: Uuid,
    /// Database connection (thread-safe)
    conn: Arc<Mutex<Connection>>,
    /// How often to pull from connected peers in [`SyncManager::run`]
    heartbeat_interval: Duration,
    /// Largest request a push may produce, in bytes
    max_message_size: usize,
    /// Relay and bootstrap nodes: connections are kept, but they get no data
    infrastructure_peers: HashSet<PeerId>,
    /// Is the manager currently connected to at least one trusted peer
    is_syncing: bool,
    /// Timestamp of the last successful sync operation
    last_sync_time: Option<DateTime<Utc>>,
    /// Currently connected trusted peers
    connected_peers: HashSet<PeerId>,
    /// Requests waiting for an answer
    in_flight: HashMap<OutboundRequestId, (PeerId, Outbound)>,
    /// Tauri AppHandle to emit events to the frontend (only when compiled with `tauri-api`)
    #[cfg(feature = "tauri-api")]
    app_handle: AppHandle,
    /// Queue of local oplog entries to push when a peer is reachable
    pending_changes: VecDeque<OplogEntry>,
    /// Operations from peers that won and still need to reach the app
    remote_changes: VecDeque<OplogEntry>,
    /// Is the device currently online
    is_online: bool,
    /// Commands from [`SyncHandle`]s
    commands: mpsc::Receiver<Command>,
    /// Kept so [`SyncManager::handle`] can hand out senders
    command_tx: mpsc::Sender<Command>,
}

impl SyncManager {
    /// Create a new sync manager.
    ///
    /// `keypair` is this device's identity; load it with
    /// [`crate::logic::sync::load_or_create_keypair`] so it is the same on
    /// every start, or paired devices will no longer recognise this one.
    #[cfg(feature = "tauri-api")]
    pub fn new(
        keypair: identity::Keypair,
        user_id: Uuid,
        device_id: Uuid,
        conn: Arc<Mutex<Connection>>,
        config: P2PConfig,
        app_handle: AppHandle,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::build(keypair, user_id, device_id, conn, config, app_handle)
    }

    /// Create a new sync manager.
    ///
    /// `keypair` is this device's identity; load it with
    /// [`crate::logic::sync::load_or_create_keypair`] so it is the same on
    /// every start, or paired devices will no longer recognise this one.
    #[cfg(not(feature = "tauri-api"))]
    pub fn new(
        keypair: identity::Keypair,
        user_id: Uuid,
        device_id: Uuid,
        conn: Arc<Mutex<Connection>>,
        config: P2PConfig,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        Self::build(keypair, user_id, device_id, conn, config)
    }

    fn build(
        keypair: identity::Keypair,
        user_id: Uuid,
        device_id: Uuid,
        conn: Arc<Mutex<Connection>>,
        config: P2PConfig,
        #[cfg(feature = "tauri-api")] app_handle: AppHandle,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let infrastructure_peers = config
            .relay_servers
            .iter()
            .chain(config.bootstrap_nodes.iter())
            .filter_map(|addr| parse_multiaddr_peer_id(addr))
            .collect();
        let heartbeat_interval = config.heartbeat_interval;
        let max_message_size = config.max_message_size;
        let swarm = create_swarm(keypair, config)?;
        let (command_tx, commands) = mpsc::channel(32);

        Ok(Self {
            swarm,
            user_id,
            device_id,
            conn,
            heartbeat_interval,
            max_message_size,
            infrastructure_peers,
            is_syncing: false,
            last_sync_time: None,
            connected_peers: HashSet::new(),
            in_flight: HashMap::new(),
            #[cfg(feature = "tauri-api")]
            app_handle,
            pending_changes: VecDeque::new(),
            remote_changes: VecDeque::new(),
            is_online: true,
            commands,
            command_tx,
        })
    }

    /// A handle to control this manager while [`SyncManager::run`] owns it.
    pub fn handle(&self) -> SyncHandle {
        SyncHandle {
            tx: self.command_tx.clone(),
        }
    }

    /// A snapshot of the manager's state.
    pub fn status(&self) -> SyncStatus {
        let mut connected_peers = self.get_connected_peers();
        connected_peers.sort();
        SyncStatus {
            peer_id: self.local_peer_id().to_string(),
            user_id: self.user_id,
            device_id: self.device_id,
            listen_addrs: self.listeners().iter().map(|a| a.to_string()).collect(),
            connected_peers,
            is_online: self.is_online,
            is_syncing: self.is_syncing,
            last_sync_time: self.last_sync_time,
            pending_changes: self.pending_changes.len(),
        }
    }

    /// This device's libp2p peer id (derived from its keypair)
    pub fn local_peer_id(&self) -> PeerId {
        *self.swarm.local_peer_id()
    }

    /// Start listening on all network interfaces
    pub fn listen(&mut self, port: u16) -> Result<(), Box<dyn std::error::Error>> {
        let listen_addr = format!("/ip4/0.0.0.0/tcp/{}", port);
        self.swarm.listen_on(listen_addr.parse()?)?;
        Ok(())
    }

    /// Start listening on a specific address, for example `/ip4/127.0.0.1/tcp/0`
    pub fn listen_on(&mut self, addr: Multiaddr) -> Result<(), Box<dyn std::error::Error>> {
        self.swarm.listen_on(addr)?;
        Ok(())
    }

    /// The addresses this device is listening on
    pub fn listeners(&self) -> Vec<Multiaddr> {
        self.swarm.listeners().cloned().collect()
    }

    /// Dial a device at a known address. The connection is kept only if the
    /// remote turns out to be a trusted device of this user.
    pub fn dial(&mut self, addr: Multiaddr) -> Result<(), Box<dyn std::error::Error>> {
        self.swarm.dial(addr)?;
        Ok(())
    }

    /// Connect to bootstrap and relay nodes
    pub fn connect_to_network(
        &mut self,
        bootstrap_nodes: &[String],
        relay_servers: &[String],
    ) -> Result<(), String> {
        for addr in bootstrap_nodes.iter().chain(relay_servers.iter()) {
            if let Some(peer) = parse_multiaddr_peer_id(addr) {
                self.infrastructure_peers.insert(peer);
            }
        }
        if !bootstrap_nodes.is_empty() {
            connect_to_bootstrap_nodes(&mut self.swarm, bootstrap_nodes)?;
        }
        if !relay_servers.is_empty() {
            connect_to_relay_servers(&mut self.swarm, relay_servers)?;
        }
        Ok(())
    }

    /// Tell every connected trusted device which device this is
    pub fn announce_presence(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let message = SyncMessage::Announce {
            user_id: self.user_id,
            device_id: self.device_id,
            peer_id: self.local_peer_id().to_string(),
        };
        let peers: Vec<PeerId> = self.connected_peers.iter().copied().collect();
        for peer in peers {
            self.send(peer, message.clone(), Outbound::Other);
        }
        Ok(())
    }

    /// Pull missing operations from every connected trusted device
    pub fn request_sync(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if !self.is_online {
            return Ok(());
        }
        let peers: Vec<PeerId> = self.connected_peers.iter().copied().collect();
        for peer in peers {
            self.pull_from(peer)?;
        }
        Ok(())
    }

    /// Push operations to every connected trusted device, split into
    /// messages that fit the configured message size.
    pub fn send_sync_data(
        &mut self,
        entries: Vec<OplogEntry>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let peers: Vec<PeerId> = self.connected_peers.iter().copied().collect();
        if peers.is_empty() || entries.is_empty() {
            return Ok(());
        }
        // Leave room for the message envelope.
        let budget = self.max_message_size.saturating_sub(1024).max(1);
        let mut rest = entries;
        while !rest.is_empty() {
            let window = rest.len().min(MAX_BATCH_ENTRIES);
            let n = batch_len(&rest[..window], budget);
            let remaining = rest.split_off(n);
            let batch = std::mem::replace(&mut rest, remaining);
            for peer in &peers {
                self.send(
                    *peer,
                    SyncMessage::SyncData {
                        user_id: self.user_id,
                        entries: batch.clone(),
                        more: false,
                    },
                    Outbound::Push,
                );
            }
        }
        Ok(())
    }

    /// Get the current syncing status
    pub fn get_is_syncing(&self) -> bool {
        self.is_syncing
    }

    /// Get the last sync time
    pub fn get_last_sync_time(&self) -> Option<DateTime<Utc>> {
        self.last_sync_time
    }

    /// Get the list of connected trusted peers
    pub fn get_connected_peers(&self) -> Vec<String> {
        self.connected_peers.iter().map(|p| p.to_string()).collect()
    }

    /// Whether the device is set to sync actively
    pub fn is_online(&self) -> bool {
        self.is_online
    }

    /// Take the operations received from peers that won their merge since
    /// the last call. The app should apply them to its own tables (a
    /// `delete` means the record should be removed).
    ///
    /// At most [`MAX_QUEUED_REMOTE_CHANGES`] are kept between calls; older
    /// ones are dropped from the queue (they are still in the database).
    pub fn drain_remote_changes(&mut self) -> Vec<OplogEntry> {
        self.remote_changes.drain(..).collect()
    }

    #[cfg(feature = "tauri-api")]
    fn emit_sync_status(&self) {
        let status = serde_json::json!({
            "is_syncing": self.is_syncing,
            "last_sync_time": self.last_sync_time.map(|dt| dt.to_rfc3339()),
            "connected_peers": self.get_connected_peers(),
        });
        let _ = self.app_handle.emit("sync-status-update", status);
        self.emit_pending_changes();
    }

    #[cfg(not(feature = "tauri-api"))]
    fn emit_sync_status(&self) {}

    #[cfg(feature = "tauri-api")]
    fn emit_pending_changes(&self) {
        let pending_status = serde_json::json!({
            "pendingCount": self.pending_changes.len(),
        });
        let _ = self
            .app_handle
            .emit("pending-changes-update", pending_status);
    }

    #[cfg(not(feature = "tauri-api"))]
    fn emit_pending_changes(&self) {}

    #[cfg(feature = "tauri-api")]
    fn emit_remote_changes(&self, report: &MergeReport) {
        let _ = self.app_handle.emit(
            "remote-changes",
            serde_json::json!({ "applied": report.applied.len() }),
        );
    }

    #[cfg(not(feature = "tauri-api"))]
    fn emit_remote_changes(&self, _report: &MergeReport) {}

    /// Queue a local change to push to peers. It is sent right away when the
    /// device is online and a trusted peer is connected. Peers that are not
    /// connected get it later by pulling, since it is in the local oplog.
    pub fn add_pending_change(&mut self, entry: OplogEntry) {
        self.pending_changes.push_back(entry);
        if let Err(e) = self.sync_pending_changes() {
            log::warn!("Failed to push pending changes: {}", e);
        }
        self.emit_pending_changes();
    }

    /// Set the online status of the sync manager
    pub fn set_online_status(&mut self, is_online: bool) -> Result<(), Box<dyn std::error::Error>> {
        let was_offline = !self.is_online;
        self.is_online = is_online;

        if is_online && was_offline {
            self.sync_pending_changes()?;
            self.request_sync()?;
        }

        self.emit_sync_status();
        Ok(())
    }

    /// Push changes that accumulated while offline or with no peer connected
    pub fn sync_pending_changes(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        if !self.is_online || self.pending_changes.is_empty() || self.connected_peers.is_empty() {
            return Ok(());
        }
        let pending_entries: Vec<OplogEntry> = self.pending_changes.drain(..).collect();
        self.send_sync_data(pending_entries)?;
        self.emit_pending_changes();
        Ok(())
    }

    /// Get the number of pending changes
    pub fn get_pending_changes_count(&self) -> usize {
        self.pending_changes.len()
    }

    /// Wait for and handle one network event
    pub async fn process_event(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let event = self.swarm.select_next_some().await;
        self.handle_swarm_event(event);
        Ok(())
    }

    /// Run the event loop, pulling from peers every heartbeat, until a
    /// [`SyncHandle::shutdown`] arrives.
    pub async fn run(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let mut heartbeat = tokio::time::interval(self.heartbeat_interval);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                event = self.swarm.select_next_some() => self.handle_swarm_event(event),
                _ = heartbeat.tick() => {
                    if let Err(e) = self.request_sync() {
                        log::warn!("Periodic sync failed: {}", e);
                    }
                }
                Some(command) = self.commands.recv() => match command {
                    Command::SyncNow(reply) => {
                        let peers = if self.is_online { self.connected_peers.len() } else { 0 };
                        if let Err(e) = self.request_sync() {
                            log::warn!("Requested sync failed: {}", e);
                        }
                        let _ = reply.send(peers);
                    }
                    Command::Status(reply) => {
                        let _ = reply.send(self.status());
                    }
                    Command::Shutdown => {
                        // Later requests fail instead of waiting forever.
                        self.commands.close();
                        while let Ok(command) = self.commands.try_recv() {
                            drop(command);
                        }
                        return Ok(());
                    }
                },
            }
        }
    }

    // ----- internals -----

    /// The trusted-device record of `peer`, if it is a device of this user.
    fn trusted(&self, peer: &PeerId) -> Option<TrustedDevice> {
        let conn = self.conn.lock().ok()?;
        match operations::get_trusted_device(&conn, &peer.to_string()) {
            Ok(Some(device)) if device.user_id == self.user_id => Some(device),
            Ok(_) => None,
            Err(e) => {
                log::error!("Trusted device lookup failed: {}", e);
                None
            }
        }
    }

    fn send(&mut self, peer: PeerId, message: SyncMessage, kind: Outbound) {
        let id = self.swarm.behaviour_mut().sync.send_request(&peer, message);
        self.in_flight.insert(id, (peer, kind));
    }

    fn pull_from(&mut self, peer: PeerId) -> Result<(), Box<dyn std::error::Error>> {
        let already = self
            .in_flight
            .values()
            .any(|(p, kind)| *p == peer && *kind == Outbound::Pull);
        if already {
            return Ok(());
        }
        let known = {
            let conn = self
                .conn
                .lock()
                .map_err(|_| std::io::Error::other("database lock poisoned"))?;
            operations::get_version_vector(&conn, self.user_id)?
        };
        self.send(
            peer,
            SyncMessage::RequestSync {
                user_id: self.user_id,
                known,
            },
            Outbound::Pull,
        );
        Ok(())
    }

    fn reject_peer(&mut self, peer: PeerId) {
        if self.infrastructure_peers.contains(&peer) {
            return;
        }
        log::warn!("Disconnecting untrusted peer {}", peer);
        let _ = self.swarm.disconnect_peer_id(peer);
    }

    fn record_merge(&mut self, report: &MergeReport) {
        if !report.applied.is_empty() {
            self.remote_changes.extend(report.applied.iter().cloned());
            let overflow = self
                .remote_changes
                .len()
                .saturating_sub(MAX_QUEUED_REMOTE_CHANGES);
            if overflow > 0 {
                // Nobody is draining: keep memory bounded. The changes are
                // merged into the database either way.
                self.remote_changes.drain(..overflow);
                log::warn!(
                    "Dropped {} undrained remote changes; call drain_remote_changes",
                    overflow
                );
            }
            self.emit_remote_changes(report);
        }
        self.last_sync_time = Some(Utc::now());
        self.emit_sync_status();
    }

    fn handle_swarm_event(&mut self, event: SwarmEvent<AhenkBehaviourEvent>) {
        match event {
            SwarmEvent::NewListenAddr { address, .. } => {
                log::info!("Listening on: {}", address);
            }
            SwarmEvent::ConnectionEstablished {
                peer_id,
                num_established,
                ..
            } => {
                if self.trusted(&peer_id).is_none() {
                    self.reject_peer(peer_id);
                    return;
                }
                if num_established.get() == 1 {
                    log::info!("Connected to trusted device {}", peer_id);
                }
                self.connected_peers.insert(peer_id);
                self.is_syncing = true;
                if self.is_online {
                    if let Err(e) = self.pull_from(peer_id) {
                        log::warn!("Failed to pull from {}: {}", peer_id, e);
                    }
                    if let Err(e) = self.sync_pending_changes() {
                        log::warn!("Failed to push pending changes: {}", e);
                    }
                }
                self.emit_sync_status();
            }
            SwarmEvent::ConnectionClosed {
                peer_id,
                num_established,
                cause,
                ..
            } => {
                if num_established == 0 && self.connected_peers.remove(&peer_id) {
                    log::info!("Disconnected from {}: {:?}", peer_id, cause);
                    self.is_syncing = !self.connected_peers.is_empty();
                    self.emit_sync_status();
                }
            }
            SwarmEvent::Behaviour(event) => self.handle_behaviour_event(event),
            _ => {}
        }
    }

    fn handle_behaviour_event(&mut self, event: AhenkBehaviourEvent) {
        match event {
            AhenkBehaviourEvent::Mdns(mdns::Event::Discovered(peers)) => {
                // Only dial devices this user has paired with.
                let mut by_peer: HashMap<PeerId, Vec<Multiaddr>> = HashMap::new();
                for (peer_id, addr) in peers {
                    by_peer.entry(peer_id).or_default().push(addr);
                }
                for (peer_id, addrs) in by_peer {
                    if self.connected_peers.contains(&peer_id) || self.trusted(&peer_id).is_none() {
                        continue;
                    }
                    log::info!("Discovered trusted device {}", peer_id);
                    let opts = DialOpts::peer_id(peer_id).addresses(addrs).build();
                    if let Err(e) = self.swarm.dial(opts) {
                        log::debug!("Dial to {} failed: {}", peer_id, e);
                    }
                }
            }
            AhenkBehaviourEvent::Sync(event) => self.handle_sync_event(event),
            _ => {}
        }
    }

    fn handle_sync_event(&mut self, event: request_response::Event<SyncMessage, SyncMessage>) {
        match event {
            request_response::Event::Message { peer, message, .. } => match message {
                request_response::Message::Request {
                    request, channel, ..
                } => {
                    let reply = self.handle_request(peer, request);
                    if self
                        .swarm
                        .behaviour_mut()
                        .sync
                        .send_response(channel, reply)
                        .is_err()
                    {
                        log::debug!("Peer {} went away before the response", peer);
                    }
                }
                request_response::Message::Response {
                    request_id,
                    response,
                } => {
                    let kind = self.in_flight.remove(&request_id).map(|(_, k)| k);
                    self.handle_response(peer, kind, response);
                }
            },
            request_response::Event::OutboundFailure {
                peer,
                request_id,
                error,
                ..
            } => {
                self.in_flight.remove(&request_id);
                log::warn!("Request to {} failed: {}", peer, error);
            }
            request_response::Event::InboundFailure { peer, error, .. } => {
                log::warn!("Request from {} failed: {}", peer, error);
            }
            request_response::Event::ResponseSent { .. } => {}
        }
    }

    fn handle_request(&mut self, peer: PeerId, request: SyncMessage) -> SyncMessage {
        let Some(device) = self.trusted(&peer) else {
            self.reject_peer(peer);
            return SyncMessage::Denied {
                reason: "unknown device".into(),
            };
        };
        let outcome = {
            let Ok(mut conn) = self.conn.lock() else {
                return SyncMessage::Denied {
                    reason: "internal error".into(),
                };
            };
            handle_sync_message(&mut conn, &device, self.user_id, request)
        };
        match outcome {
            Ok(outcome) => {
                if let Some(report) = &outcome.merged {
                    self.record_merge(report);
                }
                outcome.reply.unwrap_or(SyncMessage::Denied {
                    reason: "no reply".into(),
                })
            }
            Err(e) => {
                log::error!("Failed to handle request from {}: {}", peer, e);
                SyncMessage::Denied {
                    reason: "internal error".into(),
                }
            }
        }
    }

    fn handle_response(&mut self, peer: PeerId, kind: Option<Outbound>, response: SyncMessage) {
        match response {
            SyncMessage::SyncData {
                user_id,
                entries,
                more,
            } if kind == Some(Outbound::Pull) => {
                let Some(device) = self.trusted(&peer) else {
                    self.reject_peer(peer);
                    return;
                };
                let outcome = {
                    let Ok(mut conn) = self.conn.lock() else {
                        return;
                    };
                    let message = SyncMessage::SyncData {
                        user_id,
                        entries,
                        more,
                    };
                    handle_sync_message(&mut conn, &device, self.user_id, message)
                };
                let report = match outcome {
                    Ok(SyncOutcome {
                        merged: Some(report),
                        ..
                    }) => report,
                    Ok(_) => {
                        log::warn!("Refused sync data from {}", peer);
                        return;
                    }
                    Err(e) => {
                        log::error!("Failed to merge data from {}: {}", peer, e);
                        return;
                    }
                };
                self.record_merge(&report);
                let progressed =
                    !report.applied.is_empty() || report.duplicates > 0 || report.superseded > 0;
                if more && progressed {
                    if let Err(e) = self.pull_from(peer) {
                        log::warn!("Failed to continue pulling from {}: {}", peer, e);
                    }
                } else if more {
                    log::warn!("Stopped pulling from {}: no valid operations", peer);
                }
            }
            SyncMessage::Denied { reason } => {
                log::warn!("Peer {} refused a request: {}", peer, reason);
            }
            SyncMessage::Ack { rejected, .. } if rejected > 0 => {
                log::warn!("Peer {} rejected {} operations", peer, rejected);
            }
            _ => {}
        }
    }
}

#[cfg(all(test, not(feature = "tauri-api")))]
mod tests {
    use super::*;
    use crate::logic::sync::generate_device_id;

    #[tokio::test]
    async fn test_sync_manager_creation() {
        let conn = crate::initialize_database(":memory:").unwrap();
        let conn = Arc::new(Mutex::new(conn));
        let (_, keypair) = generate_device_id();
        let config = P2PConfig {
            enable_mdns: false,
            ..P2PConfig::default()
        };

        let manager = SyncManager::new(keypair, Uuid::new_v4(), Uuid::new_v4(), conn, config);
        assert!(manager.is_ok());
    }
}
