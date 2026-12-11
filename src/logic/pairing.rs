//! Device pairing over the network.
//!
//! The QR workflow in [`crate::auth`] produces a signed pairing request on
//! the new device and checks it on the authorizer, but leaves moving the
//! request between the two devices to the caller. This module does that
//! part over libp2p:
//!
//! * The authorizer starts a [`PairingHost`], which listens on its own port
//!   with the device's identity key, puts a reachable address in the QR code
//!   and waits for one valid pairing request.
//! * The new device calls [`pair_with_authorizer`] with the scanned
//!   challenge. It dials the authorizer by the peer id in the QR code, so
//!   Noise guarantees it is talking to the device that made the code, sends
//!   its signed request and stores the authorizer as trusted on success.
//!
//! The host only speaks the pairing protocol, answers only while a challenge
//! is open, and every request still goes through
//! [`AuthorizerWorkflow::authorize_device`], so a challenge can be used once.

use crate::auth::{AuthChallenge, AuthResponse, AuthResult, AuthorizerWorkflow, NewDeviceWorkflow};
use crate::models::TrustedDevice;
use futures::StreamExt;
use libp2p::{
    core::upgrade, identity, multiaddr::Protocol, noise, request_response, swarm::SwarmEvent, tcp,
    yamux, Multiaddr, PeerId, StreamProtocol, Swarm, Transport,
};
use rusqlite::Connection;
use std::net::IpAddr;
use std::time::Duration;
use tokio::time::{timeout_at, Instant};
use uuid::Uuid;

/// Protocol name for pairing requests.
pub const PAIRING_PROTOCOL: StreamProtocol = StreamProtocol::new("/ahenk/pair/1.0.0");

/// Largest pairing request or reply accepted. A request holds two short
/// labels, a key and a signature, so this is generous.
pub const MAX_PAIRING_MESSAGE_BYTES: u64 = 16 * 1024;

type PairingBehaviour = request_response::json::Behaviour<AuthResponse, AuthResult>;

/// What the authorizer learns when a device pairs successfully.
#[derive(Debug, Clone)]
pub struct PairedDevice {
    /// The new device's id, now registered for the user.
    pub device_id: Uuid,
    /// The new device's libp2p peer id, now trusted for sync.
    pub peer_id: PeerId,
    /// Device type the new device reported (for example "phone").
    pub device_type: String,
    /// Device name the new device reported.
    pub device_name: String,
}

fn build_swarm(keypair: &identity::Keypair) -> Result<Swarm<PairingBehaviour>, String> {
    let peer_id = PeerId::from(keypair.public());
    let codec = request_response::json::codec::Codec::<AuthResponse, AuthResult>::default()
        .set_request_size_maximum(MAX_PAIRING_MESSAGE_BYTES)
        .set_response_size_maximum(MAX_PAIRING_MESSAGE_BYTES);
    let behaviour = request_response::Behaviour::with_codec(
        codec,
        [(PAIRING_PROTOCOL, request_response::ProtocolSupport::Full)],
        request_response::Config::default().with_request_timeout(Duration::from_secs(30)),
    );
    let transport = tcp::tokio::Transport::new(tcp::Config::default().nodelay(true))
        .upgrade(upgrade::Version::V1)
        .authenticate(noise::Config::new(keypair).map_err(|e| e.to_string())?)
        .multiplex(yamux::Config::default())
        .boxed();
    Ok(Swarm::new(
        transport,
        behaviour,
        peer_id,
        libp2p::swarm::Config::with_tokio_executor()
            .with_idle_connection_timeout(Duration::from_secs(30)),
    ))
}

/// Pick the address to put in a QR code from the addresses a host listens
/// on: a private or public IP address before a loopback one, never an
/// unspecified (`0.0.0.0`) one.
pub fn shareable_address(addrs: &[Multiaddr]) -> Option<Multiaddr> {
    let ip = |addr: &Multiaddr| {
        addr.iter().find_map(|p| match p {
            Protocol::Ip4(ip) => Some(IpAddr::V4(ip)),
            Protocol::Ip6(ip) => Some(IpAddr::V6(ip)),
            _ => None,
        })
    };
    let usable = addrs
        .iter()
        .filter(|a| ip(a).is_some_and(|ip| !ip.is_unspecified()));
    usable
        .clone()
        .find(|a| ip(a).is_some_and(|ip| ip.is_ipv4() && !ip.is_loopback()))
        .or_else(|| {
            usable
                .clone()
                .find(|a| ip(a).is_some_and(|ip| !ip.is_loopback()))
        })
        .or_else(|| usable.clone().next())
        .cloned()
}

/// The authorizer's side of network pairing.
pub struct PairingHost {
    swarm: Swarm<PairingBehaviour>,
    keypair: identity::Keypair,
    workflow: AuthorizerWorkflow,
    listen_addrs: Vec<Multiaddr>,
    challenge_open: bool,
}

impl PairingHost {
    /// Start listening for pairing requests on `listen` (use port 0 for any
    /// free port). `keypair` must be the device's long-term sync identity,
    /// because the new device will trust exactly that key.
    pub async fn start(keypair: identity::Keypair, listen: Multiaddr) -> Result<Self, String> {
        if keypair.clone().try_into_ed25519().is_err() {
            return Err("Pairing requires an Ed25519 device key".to_string());
        }
        let mut swarm = build_swarm(&keypair)?;
        swarm
            .listen_on(listen.clone())
            .map_err(|e| format!("Cannot listen on {}: {}", listen, e))?;

        // Collect the listen addresses; an unspecified address expands to
        // one per interface, so take everything reported in a short window.
        let mut listen_addrs = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let wait = if listen_addrs.is_empty() {
                deadline
            } else {
                Instant::now() + Duration::from_millis(100)
            };
            match timeout_at(wait, swarm.select_next_some()).await {
                Ok(SwarmEvent::NewListenAddr { address, .. }) => listen_addrs.push(address),
                Ok(SwarmEvent::ListenerError { error, .. }) => {
                    return Err(format!("Listener failed: {}", error))
                }
                Ok(SwarmEvent::ListenerClosed { reason, .. }) => {
                    return Err(format!("Listener closed: {:?}", reason))
                }
                Ok(_) => {}
                Err(_) if listen_addrs.is_empty() => {
                    return Err(format!("No listen address on {}", listen))
                }
                Err(_) => break,
            }
        }

        Ok(Self {
            swarm,
            keypair,
            workflow: AuthorizerWorkflow::new(),
            listen_addrs,
            challenge_open: false,
        })
    }

    /// This device's peer id.
    pub fn peer_id(&self) -> PeerId {
        *self.swarm.local_peer_id()
    }

    /// Addresses the host is listening on.
    pub fn listen_addrs(&self) -> &[Multiaddr] {
        &self.listen_addrs
    }

    /// Create the QR code data for one new device. `address` defaults to
    /// [`shareable_address`] of the listen addresses; pass one to override
    /// it, for example with a hostname the new device can resolve.
    pub fn create_qr_code(
        &mut self,
        user_id: Uuid,
        device_id: Uuid,
        address: Option<Multiaddr>,
    ) -> Result<String, String> {
        let address = match address {
            Some(a) => a,
            None => shareable_address(&self.listen_addrs)
                .ok_or("No address to put in the pairing code")?,
        };
        let qr = self.workflow.generate_qr_code(
            user_id,
            device_id,
            &self.keypair,
            address.to_string(),
        )?;
        self.challenge_open = true;
        Ok(qr)
    }

    /// Wait until a device completes pairing with the open QR code, or
    /// until `timeout` passes.
    ///
    /// Every request is checked with the QR workflow and answered with its
    /// result. A failed request does not end the wait, but a QR code is
    /// used up by the first device that presents a valid request for it.
    pub async fn wait_for_device(
        &mut self,
        conn: &Connection,
        timeout: Duration,
    ) -> Result<PairedDevice, String> {
        if !self.challenge_open {
            return Err("Create a pairing code first".to_string());
        }
        let deadline = Instant::now() + timeout;
        loop {
            let event = match timeout_at(deadline, self.swarm.select_next_some()).await {
                Ok(event) => event,
                Err(_) => {
                    self.challenge_open = false;
                    return Err("No device paired before the code expired".to_string());
                }
            };
            let SwarmEvent::Behaviour(request_response::Event::Message {
                peer,
                message:
                    request_response::Message::Request {
                        request, channel, ..
                    },
                ..
            }) = event
            else {
                continue;
            };

            // The request must come from the key it claims to be from;
            // Noise authenticated `peer`, the signature covers the rest.
            let result = if request.requesting_peer_id != peer.to_string() {
                AuthResult::Failed {
                    reason: "Request does not come from the device it names".to_string(),
                }
            } else {
                self.workflow.cleanup();
                self.workflow.authorize_device(conn, &request)?
            };
            let _ = self
                .swarm
                .behaviour_mut()
                .send_response(channel, result.clone());

            if let AuthResult::Success { device_id, .. } = result {
                self.challenge_open = false;
                // Let the reply reach the new device before returning.
                let flush = Instant::now() + Duration::from_secs(2);
                while let Ok(event) = timeout_at(flush, self.swarm.select_next_some()).await {
                    if matches!(
                        event,
                        SwarmEvent::Behaviour(request_response::Event::ResponseSent { .. })
                    ) {
                        break;
                    }
                }
                return Ok(PairedDevice {
                    device_id,
                    peer_id: peer,
                    device_type: request.device_type,
                    device_name: request.device_name,
                });
            }
        }
    }
}

/// The new device's side of network pairing.
///
/// Dials the authorizer named in `challenge`, sends a signed pairing request
/// for this device and, if the authorizer accepts it, records the
/// authorizer as trusted with [`NewDeviceWorkflow::complete_pairing`].
/// Returns the request (its `requesting_device_id` is this device's new id)
/// and the trusted authorizer.
pub async fn pair_with_authorizer(
    conn: &Connection,
    keypair: &identity::Keypair,
    challenge: &AuthChallenge,
    device_type: String,
    device_name: String,
    timeout: Duration,
) -> Result<(AuthResponse, TrustedDevice), String> {
    let authorizer: PeerId = challenge
        .authorizer_peer_id
        .parse()
        .map_err(|_| "The pairing code has an invalid peer id".to_string())?;
    let mut address: Multiaddr = challenge
        .authorizer_address
        .parse()
        .map_err(|_| "The pairing code has an invalid address".to_string())?;
    // Dial by peer id, so the connection fails unless the other side holds
    // the key from the QR code.
    if !address.iter().any(|p| matches!(p, Protocol::P2p(_))) {
        address.push(Protocol::P2p(authorizer));
    }

    let response =
        NewDeviceWorkflow::create_pairing_request(challenge, device_type, device_name, keypair)?;

    let mut swarm = build_swarm(keypair)?;
    swarm
        .dial(address.clone())
        .map_err(|e| format!("Cannot reach {}: {}", address, e))?;
    let request_id = swarm
        .behaviour_mut()
        .send_request(&authorizer, response.clone());

    let deadline = Instant::now() + timeout;
    let result = loop {
        let event = timeout_at(deadline, swarm.select_next_some())
            .await
            .map_err(|_| "The authorizer did not answer in time".to_string())?;
        match event {
            SwarmEvent::Behaviour(request_response::Event::Message {
                peer,
                message:
                    request_response::Message::Response {
                        request_id: id,
                        response,
                    },
                ..
            }) if id == request_id && peer == authorizer => break response,
            SwarmEvent::Behaviour(request_response::Event::OutboundFailure {
                request_id: id,
                error,
                ..
            }) if id == request_id => {
                return Err(format!("Pairing request failed: {}", error));
            }
            SwarmEvent::OutgoingConnectionError {
                peer_id: Some(p),
                error,
                ..
            } if p == authorizer => {
                return Err(format!("Cannot reach the authorizer: {}", error));
            }
            _ => {}
        }
    };

    match &result {
        AuthResult::Success { .. } => {}
        AuthResult::Failed { reason } => return Err(format!("Pairing refused: {}", reason)),
        AuthResult::Expired => return Err("The pairing code has expired".to_string()),
        AuthResult::InvalidSignature => {
            return Err("The authorizer rejected this device's signature".to_string())
        }
    }
    let trusted = NewDeviceWorkflow::complete_pairing(conn, challenge, &response, &result)?;
    Ok((response, trusted))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shareable_address_prefers_lan_ipv4() {
        let addrs: Vec<Multiaddr> = [
            "/ip4/0.0.0.0/tcp/1",
            "/ip4/127.0.0.1/tcp/1",
            "/ip6/::1/tcp/1",
            "/ip4/192.168.1.20/tcp/1",
        ]
        .iter()
        .map(|a| a.parse().unwrap())
        .collect();
        assert_eq!(
            shareable_address(&addrs).unwrap().to_string(),
            "/ip4/192.168.1.20/tcp/1"
        );
    }

    #[test]
    fn shareable_address_falls_back_to_loopback() {
        let addrs: Vec<Multiaddr> = ["/ip4/0.0.0.0/tcp/1", "/ip4/127.0.0.1/tcp/1"]
            .iter()
            .map(|a| a.parse().unwrap())
            .collect();
        assert_eq!(
            shareable_address(&addrs).unwrap().to_string(),
            "/ip4/127.0.0.1/tcp/1"
        );
        assert!(shareable_address(&["/ip4/0.0.0.0/tcp/1".parse().unwrap()]).is_none());
    }
}
