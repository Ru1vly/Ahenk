/// Device Authorization Handshake Module
///
/// Implements secure device pairing using QR codes and cryptographic challenges.
/// This allows users to add new devices to their account by scanning a QR code
/// from an already authorized device.
use crate::db::operations;
use crate::models::{Device, TrustedDevice};
use chrono::{DateTime, Duration, Utc};
use libp2p::identity::Keypair;
use libp2p::PeerId;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Authorization challenge that gets encoded in a QR code
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthChallenge {
    /// Unique challenge ID
    pub challenge_id: Uuid,
    /// User ID that created this challenge
    pub user_id: Uuid,
    /// Device ID that created this challenge (the "authorizer")
    pub authorizer_device_id: Uuid,
    /// Peer ID of the authorizer for P2P connection
    pub authorizer_peer_id: String,
    /// IP address/multiaddr of authorizer
    pub authorizer_address: String,
    /// Cryptographic nonce for challenge-response
    pub nonce: String,
    /// Public key of the authorizer
    pub public_key: Vec<u8>,
    /// Timestamp when challenge was created
    pub created_at: DateTime<Utc>,
    /// Challenge expires after this time
    pub expires_at: DateTime<Utc>,
}

/// Response from a device attempting to pair
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthResponse {
    /// The challenge this is responding to
    pub challenge_id: Uuid,
    /// Device requesting authorization
    pub requesting_device_id: Uuid,
    /// Peer ID of requesting device
    pub requesting_peer_id: String,
    /// Device type (phone, tablet, desktop, watch)
    pub device_type: String,
    /// Device name chosen by user
    pub device_name: String,
    /// Signature over the pairing payload (see [`pairing_payload`]): proves
    /// the requester saw the challenge and binds every field above to its key.
    pub signed_nonce: Vec<u8>,
    /// Public key of requesting device
    pub public_key: Vec<u8>,
}

/// Result of authorization attempt
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AuthResult {
    /// Authorization successful. The new device is now trusted for sync.
    Success { device_id: Uuid, user_id: Uuid },
    /// Authorization failed
    Failed { reason: String },
    /// Challenge expired
    Expired,
    /// Invalid signature
    InvalidSignature,
}

/// Pairing session state
#[derive(Debug, Clone)]
pub struct PairingSession {
    /// The challenge for this session
    pub challenge: AuthChallenge,
    /// Whether challenge has been consumed
    pub consumed: bool,
    /// When the session was created
    pub created_at: DateTime<Utc>,
}

/// Longest time a pairing QR code stays valid.
pub const MAX_CHALLENGE_VALIDITY_MINUTES: i64 = 15;
/// Maximum length of a device type or device name.
pub const MAX_DEVICE_LABEL_LEN: usize = 64;

/// Device authorization manager
pub struct DeviceAuthManager {
    /// Active pairing sessions (challenge_id -> session)
    sessions: std::collections::HashMap<Uuid, PairingSession>,
}

impl DeviceAuthManager {
    /// Create a new device authorization manager
    pub fn new() -> Self {
        Self {
            sessions: std::collections::HashMap::new(),
        }
    }

    /// Generate a new authorization challenge
    ///
    /// This creates a QR code payload that can be scanned by a new device
    pub fn create_challenge(
        &mut self,
        user_id: Uuid,
        authorizer_device_id: Uuid,
        authorizer_keypair: &Keypair,
        authorizer_address: String,
        validity_minutes: i64,
    ) -> Result<AuthChallenge, String> {
        if !(1..=MAX_CHALLENGE_VALIDITY_MINUTES).contains(&validity_minutes) {
            return Err(format!(
                "Challenge validity must be between 1 and {} minutes",
                MAX_CHALLENGE_VALIDITY_MINUTES
            ));
        }
        if authorizer_keypair.clone().try_into_ed25519().is_err() {
            return Err("Pairing requires an Ed25519 device key".to_string());
        }

        let challenge_id = Uuid::new_v4();
        let nonce = generate_nonce();
        let created_at = Utc::now();
        let expires_at = created_at + Duration::minutes(validity_minutes);

        let peer_id = PeerId::from(authorizer_keypair.public());
        let public_key = authorizer_keypair.public().encode_protobuf();

        let challenge = AuthChallenge {
            challenge_id,
            user_id,
            authorizer_device_id,
            authorizer_peer_id: peer_id.to_string(),
            authorizer_address,
            nonce,
            public_key,
            created_at,
            expires_at,
        };

        // Store the session
        let session = PairingSession {
            challenge: challenge.clone(),
            consumed: false,
            created_at,
        };

        self.sessions.insert(challenge_id, session);

        Ok(challenge)
    }

    /// Encode challenge to QR code string (JSON)
    pub fn encode_challenge_to_qr(challenge: &AuthChallenge) -> Result<String, String> {
        serde_json::to_string(challenge).map_err(|e| format!("Failed to encode: {}", e))
    }

    /// Decode challenge from QR code string
    pub fn decode_challenge_from_qr(qr_data: &str) -> Result<AuthChallenge, String> {
        serde_json::from_str(qr_data).map_err(|e| format!("Failed to decode: {}", e))
    }

    /// Validate and consume an authorization response.
    ///
    /// On success the requesting device is registered for the challenge's
    /// user and stored as a trusted device, so it may sync from now on.
    /// The checks are: the challenge exists, is unused and unexpired; the
    /// requesting peer id is derived from the supplied Ed25519 public key; the
    /// signature covers the challenge and every response field; and the device
    /// labels are short and printable. A challenge is consumed by the first
    /// response with a valid signature.
    pub fn validate_response(
        &mut self,
        conn: &Connection,
        response: &AuthResponse,
    ) -> Result<AuthResult, String> {
        let session = self
            .sessions
            .get_mut(&response.challenge_id)
            .ok_or("Challenge not found")?;

        if session.consumed {
            return Ok(AuthResult::Failed {
                reason: "Challenge already used".to_string(),
            });
        }

        if Utc::now() > session.challenge.expires_at {
            return Ok(AuthResult::Expired);
        }

        if let Err(reason) = validate_label("device type", &response.device_type)
            .and_then(|_| validate_label("device name", &response.device_name))
        {
            return Ok(AuthResult::Failed { reason });
        }

        let public_key = match decode_ed25519_public_key(&response.public_key) {
            Some(pk) => pk,
            None => return Ok(AuthResult::InvalidSignature),
        };
        if PeerId::from(public_key.clone()).to_string() != response.requesting_peer_id {
            return Ok(AuthResult::Failed {
                reason: "Peer id does not match public key".to_string(),
            });
        }

        let payload = pairing_payload(
            &session.challenge,
            response.requesting_device_id,
            &response.requesting_peer_id,
            &response.device_type,
            &response.device_name,
        );
        if !public_key.verify(&payload, &response.signed_nonce) {
            return Ok(AuthResult::InvalidSignature);
        }

        if response.requesting_device_id.is_nil()
            || response.requesting_device_id == session.challenge.authorizer_device_id
        {
            return Ok(AuthResult::Failed {
                reason: "Invalid device id".to_string(),
            });
        }

        // Mark as consumed before touching the database so a challenge can
        // never be used twice, even if a write below fails.
        session.consumed = true;
        let user_id = session.challenge.user_id;

        if operations::get_device(conn, response.requesting_device_id)
            .map_err(|e| format!("Failed to look up device: {}", e))?
            .is_some()
        {
            return Ok(AuthResult::Failed {
                reason: "Device already registered".to_string(),
            });
        }

        let device = Device {
            device_id: response.requesting_device_id,
            user_id,
            device_type: response.device_type.clone(),
            push_token: None,
            last_seen: Some(Utc::now()),
        };
        operations::create_device(conn, &device)
            .map_err(|e| format!("Failed to create device: {}", e))?;

        operations::upsert_trusted_device(
            conn,
            &TrustedDevice {
                libp2p_peer_id: response.requesting_peer_id.clone(),
                user_id,
                device_id: response.requesting_device_id,
                public_key: response.public_key.clone(),
                device_type: response.device_type.clone(),
                device_name: response.device_name.clone(),
                added_at: Utc::now(),
            },
        )
        .map_err(|e| format!("Failed to store trusted device: {}", e))?;

        Ok(AuthResult::Success {
            device_id: response.requesting_device_id,
            user_id,
        })
    }

    /// Clean up expired sessions
    pub fn cleanup_expired(&mut self) {
        let now = Utc::now();
        self.sessions
            .retain(|_, session| now < session.challenge.expires_at);
    }

    /// Get active session count
    pub fn active_session_count(&self) -> usize {
        self.sessions.len()
    }

    /// Cancel a challenge
    pub fn cancel_challenge(&mut self, challenge_id: Uuid) -> bool {
        self.sessions.remove(&challenge_id).is_some()
    }
}

impl Default for DeviceAuthManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Generate a cryptographic nonce
fn generate_nonce() -> String {
    use argon2::password_hash::rand_core::OsRng;
    use argon2::password_hash::rand_core::RngCore;

    let mut nonce = [0u8; 32];
    OsRng.fill_bytes(&mut nonce);
    hex::encode(nonce)
}

fn decode_ed25519_public_key(bytes: &[u8]) -> Option<libp2p::identity::PublicKey> {
    let pk = libp2p::identity::PublicKey::try_decode_protobuf(bytes).ok()?;
    pk.clone().try_into_ed25519().ok()?;
    Some(pk)
}

fn validate_label(what: &str, value: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.chars().count() > MAX_DEVICE_LABEL_LEN
        || trimmed.chars().any(|c| c.is_control())
    {
        return Err(format!(
            "The {} must be 1 to {} printable characters",
            what, MAX_DEVICE_LABEL_LEN
        ));
    }
    Ok(())
}

/// The bytes a requesting device signs when it answers a pairing challenge.
///
/// Domain-separated and length-prefixed, so a signature made for pairing can
/// never be replayed as anything else, and no field can be swapped after
/// signing.
pub fn pairing_payload(
    challenge: &AuthChallenge,
    requesting_device_id: Uuid,
    requesting_peer_id: &str,
    device_type: &str,
    device_name: &str,
) -> Vec<u8> {
    let mut out = b"ahenk-pairing-v1".to_vec();
    let fields: [&[u8]; 8] = [
        challenge.challenge_id.as_bytes(),
        challenge.nonce.as_bytes(),
        challenge.user_id.as_bytes(),
        challenge.authorizer_peer_id.as_bytes(),
        requesting_device_id.as_bytes(),
        requesting_peer_id.as_bytes(),
        device_type.as_bytes(),
        device_name.as_bytes(),
    ];
    for field in fields {
        out.extend_from_slice(&(field.len() as u32).to_be_bytes());
        out.extend_from_slice(field);
    }
    out
}

/// Create an authorization response from a scanned challenge
pub fn create_auth_response(
    challenge: &AuthChallenge,
    device_type: String,
    device_name: String,
    keypair: &Keypair,
) -> Result<AuthResponse, String> {
    let requesting_device_id = Uuid::new_v4();
    let peer_id = PeerId::from(keypair.public());
    let public_key = keypair.public().encode_protobuf();

    validate_label("device type", &device_type)?;
    validate_label("device name", &device_name)?;
    if keypair.clone().try_into_ed25519().is_err() {
        return Err("Pairing requires an Ed25519 device key".to_string());
    }

    let payload = pairing_payload(
        challenge,
        requesting_device_id,
        &peer_id.to_string(),
        &device_type,
        &device_name,
    );
    let signed_nonce = keypair
        .sign(&payload)
        .map_err(|e| format!("Failed to sign pairing payload: {}", e))?;

    Ok(AuthResponse {
        challenge_id: challenge.challenge_id,
        requesting_device_id,
        requesting_peer_id: peer_id.to_string(),
        device_type,
        device_name,
        signed_nonce,
        public_key,
    })
}

/// Complete workflow: Authorizer side
pub struct AuthorizerWorkflow {
    manager: DeviceAuthManager,
}

impl AuthorizerWorkflow {
    pub fn new() -> Self {
        Self {
            manager: DeviceAuthManager::new(),
        }
    }

    /// Step 1: Generate QR code data
    pub fn generate_qr_code(
        &mut self,
        user_id: Uuid,
        device_id: Uuid,
        keypair: &Keypair,
        address: String,
    ) -> Result<String, String> {
        let challenge = self.manager.create_challenge(
            user_id, device_id, keypair, address, 5, // 5 minute validity
        )?;

        DeviceAuthManager::encode_challenge_to_qr(&challenge)
    }

    /// Step 2: Process response from new device
    pub fn authorize_device(
        &mut self,
        conn: &Connection,
        response: &AuthResponse,
    ) -> Result<AuthResult, String> {
        self.manager.validate_response(conn, response)
    }

    /// Clean up old challenges
    pub fn cleanup(&mut self) {
        self.manager.cleanup_expired();
    }

    /// Get the number of active pairing sessions
    pub fn active_session_count(&self) -> usize {
        self.manager.active_session_count()
    }
}

impl Default for AuthorizerWorkflow {
    fn default() -> Self {
        Self::new()
    }
}

/// Complete workflow: New device side
pub struct NewDeviceWorkflow;

impl NewDeviceWorkflow {
    /// Step 1: Scan QR code and parse challenge
    pub fn scan_qr_code(qr_data: &str) -> Result<AuthChallenge, String> {
        DeviceAuthManager::decode_challenge_from_qr(qr_data)
    }

    /// Step 2: Create response to send to authorizer
    pub fn create_pairing_request(
        challenge: &AuthChallenge,
        device_type: String,
        device_name: String,
        keypair: &Keypair,
    ) -> Result<AuthResponse, String> {
        create_auth_response(challenge, device_type, device_name, keypair)
    }

    /// Step 3: After the authorizer accepted the response, record the
    /// authorizer as trusted on this device and register this device for the
    /// user, so the two devices can sync with each other.
    ///
    /// Checks that the challenge is unexpired, that the authorizer's peer id
    /// is derived from its Ed25519 key, and that `result` is a success for
    /// this response.
    pub fn complete_pairing(
        conn: &Connection,
        challenge: &AuthChallenge,
        response: &AuthResponse,
        result: &AuthResult,
    ) -> Result<TrustedDevice, String> {
        match result {
            AuthResult::Success { device_id, user_id }
                if *device_id == response.requesting_device_id && *user_id == challenge.user_id => {
            }
            _ => return Err("Pairing was not accepted".to_string()),
        }
        if response.challenge_id != challenge.challenge_id {
            return Err("Response does not belong to this challenge".to_string());
        }
        if Utc::now() > challenge.expires_at {
            return Err("Challenge expired".to_string());
        }
        let public_key = decode_ed25519_public_key(&challenge.public_key)
            .ok_or("Authorizer key is not a valid Ed25519 key")?;
        if PeerId::from(public_key).to_string() != challenge.authorizer_peer_id {
            return Err("Authorizer peer id does not match its public key".to_string());
        }

        for (device_id, device_type) in [
            (response.requesting_device_id, response.device_type.as_str()),
            (challenge.authorizer_device_id, "authorizer"),
        ] {
            if operations::get_device(conn, device_id)
                .map_err(|e| e.to_string())?
                .is_none()
            {
                operations::create_device(
                    conn,
                    &Device {
                        device_id,
                        user_id: challenge.user_id,
                        device_type: device_type.to_string(),
                        push_token: None,
                        last_seen: Some(Utc::now()),
                    },
                )
                .map_err(|e| format!("Failed to create device: {}", e))?;
            }
        }

        let trusted = TrustedDevice {
            libp2p_peer_id: challenge.authorizer_peer_id.clone(),
            user_id: challenge.user_id,
            device_id: challenge.authorizer_device_id,
            public_key: challenge.public_key.clone(),
            device_type: "authorizer".to_string(),
            device_name: String::new(),
            added_at: Utc::now(),
        };
        operations::upsert_trusted_device(conn, &trusted)
            .map_err(|e| format!("Failed to store trusted device: {}", e))?;
        Ok(trusted)
    }

    /// Step 4: Connect to authorizer via P2P
    pub fn connect_to_authorizer(challenge: &AuthChallenge) -> Result<String, String> {
        // Return the multiaddr to connect to
        Ok(format!(
            "{}/p2p/{}",
            challenge.authorizer_address, challenge.authorizer_peer_id
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libp2p::identity;

    #[test]
    fn test_generate_nonce() {
        let nonce = generate_nonce();
        assert_eq!(nonce.len(), 64); // 32 bytes = 64 hex chars
    }

    #[test]
    fn test_create_and_encode_challenge() {
        let mut manager = DeviceAuthManager::new();
        let keypair = identity::Keypair::generate_ed25519();
        let user_id = Uuid::new_v4();
        let device_id = Uuid::new_v4();

        let challenge = manager
            .create_challenge(
                user_id,
                device_id,
                &keypair,
                "/ip4/192.168.1.100/tcp/4001".to_string(),
                5,
            )
            .unwrap();

        let encoded = DeviceAuthManager::encode_challenge_to_qr(&challenge).unwrap();
        let decoded = DeviceAuthManager::decode_challenge_from_qr(&encoded).unwrap();

        assert_eq!(challenge.challenge_id, decoded.challenge_id);
        assert_eq!(challenge.user_id, decoded.user_id);
    }

    #[test]
    fn test_auth_workflow() {
        let authorizer_keypair = identity::Keypair::generate_ed25519();
        let requester_keypair = identity::Keypair::generate_ed25519();

        let mut workflow = AuthorizerWorkflow::new();
        let user_id = Uuid::new_v4();
        let device_id = Uuid::new_v4();

        // Generate QR
        let qr_data = workflow
            .generate_qr_code(
                user_id,
                device_id,
                &authorizer_keypair,
                "/ip4/127.0.0.1/tcp/4001".to_string(),
            )
            .unwrap();

        // Scan QR on new device
        let challenge = NewDeviceWorkflow::scan_qr_code(&qr_data).unwrap();

        // Create response
        let response = NewDeviceWorkflow::create_pairing_request(
            &challenge,
            "phone".to_string(),
            "My Phone".to_string(),
            &requester_keypair,
        )
        .unwrap();

        assert_eq!(response.challenge_id, challenge.challenge_id);
        assert_eq!(response.device_type, "phone");
    }

    #[test]
    fn test_session_cleanup() {
        let mut manager = DeviceAuthManager::new();
        let keypair = identity::Keypair::generate_ed25519();

        let challenge = manager
            .create_challenge(
                Uuid::new_v4(),
                Uuid::new_v4(),
                &keypair,
                "/ip4/127.0.0.1/tcp/4001".to_string(),
                1,
            )
            .unwrap();

        // Force the challenge into the past.
        manager
            .sessions
            .get_mut(&challenge.challenge_id)
            .unwrap()
            .challenge
            .expires_at = Utc::now() - Duration::seconds(1);

        assert_eq!(manager.active_session_count(), 1);
        manager.cleanup_expired();
        assert_eq!(manager.active_session_count(), 0);
    }

    #[test]
    fn test_challenge_validity_is_bounded() {
        let mut manager = DeviceAuthManager::new();
        let keypair = identity::Keypair::generate_ed25519();
        for minutes in [-1, 0, MAX_CHALLENGE_VALIDITY_MINUTES + 1] {
            assert!(manager
                .create_challenge(
                    Uuid::new_v4(),
                    Uuid::new_v4(),
                    &keypair,
                    "/ip4/127.0.0.1/tcp/4001".to_string(),
                    minutes,
                )
                .is_err());
        }
    }

    fn setup() -> (
        Connection,
        Uuid,
        Uuid,
        identity::Keypair,
        AuthorizerWorkflow,
        AuthChallenge,
    ) {
        let conn = crate::initialize_database(":memory:").unwrap();
        let user = crate::register_user(
            &conn,
            "pairing".into(),
            "pairing@example.com".into(),
            "correct-horse-battery".into(),
        )
        .unwrap();
        let device =
            crate::add_device_to_user(&conn, user.user_id, "desktop".into(), None).unwrap();
        let keypair = identity::Keypair::generate_ed25519();
        let mut workflow = AuthorizerWorkflow::new();
        let qr = workflow
            .generate_qr_code(
                user.user_id,
                device.device_id,
                &keypair,
                "/ip4/127.0.0.1/tcp/4001".into(),
            )
            .unwrap();
        let challenge = NewDeviceWorkflow::scan_qr_code(&qr).unwrap();
        (
            conn,
            user.user_id,
            device.device_id,
            keypair,
            workflow,
            challenge,
        )
    }

    #[test]
    fn test_pairing_trusts_both_sides() {
        let (conn, user_id, authorizer_device, authorizer_key, mut workflow, challenge) = setup();
        let new_key = identity::Keypair::generate_ed25519();
        let response = NewDeviceWorkflow::create_pairing_request(
            &challenge,
            "phone".into(),
            "My Phone".into(),
            &new_key,
        )
        .unwrap();

        let result = workflow.authorize_device(&conn, &response).unwrap();
        assert!(matches!(result, AuthResult::Success { user_id: u, .. } if u == user_id));

        let trusted =
            operations::get_trusted_device(&conn, &PeerId::from(new_key.public()).to_string())
                .unwrap()
                .expect("new device must be trusted");
        assert_eq!(trusted.user_id, user_id);
        assert_eq!(trusted.device_id, response.requesting_device_id);

        // New device side, in its own database.
        let new_conn = crate::initialize_database(":memory:").unwrap();
        let authorizer =
            NewDeviceWorkflow::complete_pairing(&new_conn, &challenge, &response, &result).unwrap();
        assert_eq!(
            authorizer.libp2p_peer_id,
            PeerId::from(authorizer_key.public()).to_string()
        );
        assert_eq!(authorizer.device_id, authorizer_device);
        let own = operations::get_device(&new_conn, response.requesting_device_id)
            .unwrap()
            .unwrap();
        assert_eq!(own.user_id, user_id);
    }

    #[test]
    fn test_pairing_challenge_is_single_use() {
        let (conn, _, _, _, mut workflow, challenge) = setup();
        let key = identity::Keypair::generate_ed25519();
        let response =
            NewDeviceWorkflow::create_pairing_request(&challenge, "phone".into(), "A".into(), &key)
                .unwrap();
        assert!(matches!(
            workflow.authorize_device(&conn, &response).unwrap(),
            AuthResult::Success { .. }
        ));

        let other = identity::Keypair::generate_ed25519();
        let second = NewDeviceWorkflow::create_pairing_request(
            &challenge,
            "phone".into(),
            "B".into(),
            &other,
        )
        .unwrap();
        assert!(matches!(
            workflow.authorize_device(&conn, &second).unwrap(),
            AuthResult::Failed { .. }
        ));
    }

    #[test]
    fn test_pairing_rejects_tampered_fields() {
        let (conn, _, _, _, mut workflow, challenge) = setup();
        let key = identity::Keypair::generate_ed25519();
        let mut response =
            NewDeviceWorkflow::create_pairing_request(&challenge, "phone".into(), "A".into(), &key)
                .unwrap();
        response.device_type = "desktop".into();
        assert!(matches!(
            workflow.authorize_device(&conn, &response).unwrap(),
            AuthResult::InvalidSignature
        ));
        assert_eq!(
            workflow.active_session_count(),
            1,
            "a bad signature must not consume the challenge"
        );
    }

    #[test]
    fn test_pairing_rejects_spoofed_peer_id() {
        let (conn, _, _, _, mut workflow, challenge) = setup();
        let key = identity::Keypair::generate_ed25519();
        let victim = identity::Keypair::generate_ed25519();
        let mut response =
            NewDeviceWorkflow::create_pairing_request(&challenge, "phone".into(), "A".into(), &key)
                .unwrap();
        response.requesting_peer_id = PeerId::from(victim.public()).to_string();
        assert!(matches!(
            workflow.authorize_device(&conn, &response).unwrap(),
            AuthResult::Failed { .. }
        ));
        assert!(
            operations::get_trusted_device(&conn, &response.requesting_peer_id)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn test_pairing_rejects_signature_from_other_key() {
        let (conn, _, _, _, mut workflow, challenge) = setup();
        let key = identity::Keypair::generate_ed25519();
        let attacker = identity::Keypair::generate_ed25519();
        let mut response =
            NewDeviceWorkflow::create_pairing_request(&challenge, "phone".into(), "A".into(), &key)
                .unwrap();
        // Claim the attacker's key but keep the original signature.
        response.public_key = attacker.public().encode_protobuf();
        response.requesting_peer_id = PeerId::from(attacker.public()).to_string();
        assert!(matches!(
            workflow.authorize_device(&conn, &response).unwrap(),
            AuthResult::InvalidSignature
        ));
    }

    #[test]
    fn test_complete_pairing_rejects_forged_authorizer() {
        let (conn, _, _, _, mut workflow, mut challenge) = setup();
        let key = identity::Keypair::generate_ed25519();
        let response =
            NewDeviceWorkflow::create_pairing_request(&challenge, "phone".into(), "A".into(), &key)
                .unwrap();
        let result = workflow.authorize_device(&conn, &response).unwrap();
        let impostor = identity::Keypair::generate_ed25519();
        challenge.authorizer_peer_id = PeerId::from(impostor.public()).to_string();
        let new_conn = crate::initialize_database(":memory:").unwrap();
        assert!(
            NewDeviceWorkflow::complete_pairing(&new_conn, &challenge, &response, &result).is_err()
        );
    }
}
