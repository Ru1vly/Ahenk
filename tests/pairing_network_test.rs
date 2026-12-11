//! Pairing two devices over a real libp2p connection on 127.0.0.1.

use ahenk::auth::NewDeviceWorkflow;
use ahenk::db::operations;
use ahenk::{pair_with_authorizer, PairingHost};
use libp2p::{identity, PeerId};
use rusqlite::Connection;
use std::time::Duration;
use uuid::Uuid;

struct Authorizer {
    conn: Connection,
    user_id: Uuid,
    device_id: Uuid,
    key: identity::Keypair,
}

fn authorizer() -> Authorizer {
    let conn = ahenk::initialize_database(":memory:").unwrap();
    let user = ahenk::register_user(
        &conn,
        "alice".into(),
        "alice@example.com".into(),
        "correct-horse-battery".into(),
    )
    .unwrap();
    let device = ahenk::add_device_to_user(&conn, user.user_id, "desktop".into(), None).unwrap();
    Authorizer {
        conn,
        user_id: user.user_id,
        device_id: device.device_id,
        key: identity::Keypair::generate_ed25519(),
    }
}

async fn host(a: &Authorizer) -> PairingHost {
    PairingHost::start(a.key.clone(), "/ip4/127.0.0.1/tcp/0".parse().unwrap())
        .await
        .unwrap()
}

#[tokio::test]
async fn devices_pair_over_the_network_and_trust_each_other() {
    let a = authorizer();
    let mut host = host(&a).await;
    let qr = host.create_qr_code(a.user_id, a.device_id, None).unwrap();
    let challenge = NewDeviceWorkflow::scan_qr_code(&qr).unwrap();
    assert!(challenge
        .authorizer_address
        .starts_with("/ip4/127.0.0.1/tcp/"));

    let new_conn = ahenk::initialize_database(":memory:").unwrap();
    let new_key = identity::Keypair::generate_ed25519();

    let (hosted, joined) = tokio::join!(
        host.wait_for_device(&a.conn, Duration::from_secs(10)),
        pair_with_authorizer(
            &new_conn,
            &new_key,
            &challenge,
            "phone".into(),
            "Alice's phone".into(),
            Duration::from_secs(10),
        )
    );
    let paired = hosted.unwrap();
    let (response, trusted_authorizer) = joined.unwrap();

    // The authorizer trusts the new device's key for this user.
    assert_eq!(paired.peer_id, PeerId::from(new_key.public()));
    assert_eq!(paired.device_id, response.requesting_device_id);
    assert_eq!(paired.device_name, "Alice's phone");
    let on_authorizer = operations::get_trusted_device(&a.conn, &paired.peer_id.to_string())
        .unwrap()
        .expect("new device trusted on authorizer");
    assert_eq!(on_authorizer.user_id, a.user_id);

    // The new device trusts the authorizer's key for the same user.
    assert_eq!(
        trusted_authorizer.libp2p_peer_id,
        PeerId::from(a.key.public()).to_string()
    );
    let on_new = operations::get_trusted_devices_by_user(&new_conn, a.user_id).unwrap();
    assert_eq!(on_new.len(), 1);
    assert_eq!(on_new[0].device_id, a.device_id);
}

#[tokio::test]
async fn a_pairing_code_works_only_once() {
    let a = authorizer();
    let mut host = host(&a).await;
    let qr = host.create_qr_code(a.user_id, a.device_id, None).unwrap();
    let challenge = NewDeviceWorkflow::scan_qr_code(&qr).unwrap();

    let first_conn = ahenk::initialize_database(":memory:").unwrap();
    let first_key = identity::Keypair::generate_ed25519();
    let (hosted, joined) = tokio::join!(
        host.wait_for_device(&a.conn, Duration::from_secs(10)),
        pair_with_authorizer(
            &first_conn,
            &first_key,
            &challenge,
            "phone".into(),
            "Phone".into(),
            Duration::from_secs(10),
        )
    );
    hosted.unwrap();
    joined.unwrap();

    // Without a new code the host does not accept anyone.
    assert!(host
        .wait_for_device(&a.conn, Duration::from_millis(100))
        .await
        .is_err());

    // A second device replaying the used code is refused, even while the
    // host is waiting for a fresh code to be used.
    host.create_qr_code(a.user_id, a.device_id, None).unwrap();
    let second_conn = ahenk::initialize_database(":memory:").unwrap();
    let second_key = identity::Keypair::generate_ed25519();
    let (hosted, joined) = tokio::join!(
        host.wait_for_device(&a.conn, Duration::from_secs(3)),
        pair_with_authorizer(
            &second_conn,
            &second_key,
            &challenge,
            "laptop".into(),
            "Laptop".into(),
            Duration::from_secs(10),
        )
    );
    assert!(joined.unwrap_err().contains("refused"));
    assert!(hosted.is_err(), "host timed out without pairing anyone");
    assert!(operations::get_trusted_device(
        &a.conn,
        &PeerId::from(second_key.public()).to_string()
    )
    .unwrap()
    .is_none());
}

#[tokio::test]
async fn a_forged_code_does_not_reach_an_impostor() {
    let a = authorizer();
    let mut host = host(&a).await;
    let qr = host.create_qr_code(a.user_id, a.device_id, None).unwrap();
    let mut challenge = NewDeviceWorkflow::scan_qr_code(&qr).unwrap();

    // Someone edits the code to claim a different authorizer key while
    // pointing at the real host. Noise refuses the connection.
    let impostor = identity::Keypair::generate_ed25519();
    challenge.authorizer_peer_id = PeerId::from(impostor.public()).to_string();
    challenge.public_key = impostor.public().encode_protobuf();

    let new_conn = ahenk::initialize_database(":memory:").unwrap();
    let new_key = identity::Keypair::generate_ed25519();
    let (hosted, joined) = tokio::join!(
        host.wait_for_device(&a.conn, Duration::from_secs(3)),
        pair_with_authorizer(
            &new_conn,
            &new_key,
            &challenge,
            "phone".into(),
            "Phone".into(),
            Duration::from_secs(5),
        )
    );
    assert!(joined.is_err());
    assert!(hosted.is_err());
    assert!(
        operations::get_trusted_devices_by_user(&new_conn, a.user_id)
            .unwrap()
            .is_empty()
    );
}
