//! End-to-end sync between real `SyncManager`s talking libp2p over
//! 127.0.0.1, with mDNS and relays off.

use ahenk::auth::{AuthResult, AuthorizerWorkflow, NewDeviceWorkflow};
use ahenk::crdt::{current_winner, local_apply};
use ahenk::db::operations;
use ahenk::{build_oplog_entry, P2PConfig, SyncManager, TrustedDevice};
use libp2p::{identity, Multiaddr, PeerId};
use rusqlite::Connection;
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

type Db = Arc<Mutex<Connection>>;

struct Device {
    db: Db,
    user_id: Uuid,
    device_id: Uuid,
    key: identity::Keypair,
}

fn config() -> P2PConfig {
    P2PConfig {
        enable_mdns: false,
        enable_relay: false,
        heartbeat_interval: Duration::from_millis(200),
        ..P2PConfig::default()
    }
}

/// A user with one device (the authorizer).
fn new_user(name: &str) -> Device {
    let conn = ahenk::initialize_database(":memory:").unwrap();
    let user = ahenk::register_user(
        &conn,
        name.into(),
        format!("{}@example.com", name),
        "correct-horse-battery".into(),
    )
    .unwrap();
    let device = ahenk::add_device_to_user(&conn, user.user_id, "desktop".into(), None).unwrap();
    Device {
        db: Arc::new(Mutex::new(conn)),
        user_id: user.user_id,
        device_id: device.device_id,
        key: identity::Keypair::generate_ed25519(),
    }
}

/// Pair a brand-new device with `authorizer` through the QR workflow.
fn pair_new_device(authorizer: &Device) -> Device {
    let mut workflow = AuthorizerWorkflow::new();
    let qr = workflow
        .generate_qr_code(
            authorizer.user_id,
            authorizer.device_id,
            &authorizer.key,
            "/ip4/127.0.0.1/tcp/0".into(),
        )
        .unwrap();

    let key = identity::Keypair::generate_ed25519();
    let challenge = NewDeviceWorkflow::scan_qr_code(&qr).unwrap();
    let response =
        NewDeviceWorkflow::create_pairing_request(&challenge, "phone".into(), "Phone".into(), &key)
            .unwrap();
    let result = {
        let conn = authorizer.db.lock().unwrap();
        workflow.authorize_device(&conn, &response).unwrap()
    };
    let AuthResult::Success { device_id, user_id } = result.clone() else {
        panic!("pairing failed: {:?}", result);
    };

    let conn = ahenk::initialize_database(":memory:").unwrap();
    NewDeviceWorkflow::complete_pairing(&conn, &challenge, &response, &result).unwrap();
    Device {
        db: Arc::new(Mutex::new(conn)),
        user_id,
        device_id,
        key,
    }
}

fn manager(device: &Device) -> SyncManager {
    SyncManager::new(
        device.key.clone(),
        device.user_id,
        device.device_id,
        device.db.clone(),
        config(),
    )
    .unwrap()
}

fn write(device: &Device, id: &str, title: &str) -> ahenk::OplogEntry {
    let op = build_oplog_entry(
        device.device_id,
        "notes",
        "update",
        &json!({ "id": id, "title": title }),
    )
    .unwrap();
    let mut conn = device.db.lock().unwrap();
    local_apply(&mut conn, &op).unwrap();
    op
}

fn title(device: &Device, id: &str) -> Option<String> {
    let conn = device.db.lock().unwrap();
    current_winner(&conn, Some(device.user_id), "notes", id)
        .unwrap()
        .and_then(|op| op.data["title"].as_str().map(str::to_string))
}

fn oplog_len(db: &Db, user_id: Uuid) -> usize {
    let conn = db.lock().unwrap();
    let (entries, _) = operations::get_oplog_entries_for_user(&conn, user_id, &[], 10_000).unwrap();
    entries.len()
}

/// Drive both managers until `done` returns true or `timeout` passes.
async fn drive(
    a: &mut SyncManager,
    b: &mut SyncManager,
    timeout: Duration,
    mut done: impl FnMut(&SyncManager, &SyncManager) -> bool,
) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        if done(a, b) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::select! {
            _ = a.process_event() => {}
            _ = b.process_event() => {}
            _ = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
    }
}

/// Start `a` listening on localhost and return its address.
async fn listen(a: &mut SyncManager, b: &mut SyncManager) -> Multiaddr {
    a.listen_on("/ip4/127.0.0.1/tcp/0".parse().unwrap())
        .unwrap();
    assert!(
        drive(a, b, Duration::from_secs(5), |a, _| !a
            .listeners()
            .is_empty())
        .await,
        "listener did not start"
    );
    a.listeners()[0].clone()
}

#[tokio::test]
async fn paired_devices_sync_and_resolve_conflicts() {
    let laptop = new_user("alice");
    let phone = pair_new_device(&laptop);

    // Offline edits on both devices, including a conflict on "shared".
    write(&laptop, "only-laptop", "written on the laptop");
    write(&laptop, "shared", "laptop version");
    write(&phone, "only-phone", "written on the phone");
    write(&phone, "shared", "phone version (newer)");

    let mut a = manager(&laptop);
    let mut b = manager(&phone);
    let addr = listen(&mut a, &mut b).await;
    b.dial(addr).unwrap();

    let converged = drive(&mut a, &mut b, Duration::from_secs(20), |_, _| {
        title(&laptop, "only-phone").is_some()
            && title(&phone, "only-laptop").is_some()
            && title(&laptop, "shared") == title(&phone, "shared")
    })
    .await;
    assert!(converged, "devices did not converge");

    // Last writer wins on both sides.
    assert_eq!(
        title(&laptop, "shared").as_deref(),
        Some("phone version (newer)")
    );
    assert_eq!(
        title(&phone, "shared").as_deref(),
        Some("phone version (newer)")
    );
    assert_eq!(oplog_len(&laptop.db, laptop.user_id), 4);
    assert_eq!(oplog_len(&phone.db, phone.user_id), 4);

    // The app is told about the changes that won.
    let on_laptop = a.drain_remote_changes();
    assert!(on_laptop.iter().any(|op| op.data["id"] == "only-phone"));
    assert!(on_laptop.iter().any(|op| op.data["id"] == "shared"));
    let on_phone = b.drain_remote_changes();
    assert!(on_phone.iter().any(|op| op.data["id"] == "only-laptop"));
    // The phone's own "shared" edit already won there, so it is not re-applied.
    assert!(!on_phone.iter().any(|op| op.data["id"] == "shared"));

    assert_eq!(
        a.get_connected_peers(),
        vec![PeerId::from(phone.key.public()).to_string()]
    );
}

#[tokio::test]
async fn live_changes_are_pushed_to_connected_device() {
    let laptop = new_user("bob");
    let phone = pair_new_device(&laptop);

    let mut a = manager(&laptop);
    let mut b = manager(&phone);
    let addr = listen(&mut a, &mut b).await;
    b.dial(addr).unwrap();
    assert!(
        drive(&mut a, &mut b, Duration::from_secs(10), |a, b| {
            !a.get_connected_peers().is_empty() && !b.get_connected_peers().is_empty()
        })
        .await
    );

    // A change made while offline is queued, then pushed on reconnecting.
    b.set_online_status(false).unwrap();
    let op = write(&phone, "draft", "typed offline");
    b.add_pending_change(op);
    assert_eq!(b.get_pending_changes_count(), 1);
    b.set_online_status(true).unwrap();
    assert_eq!(b.get_pending_changes_count(), 0);

    let delivered = drive(&mut a, &mut b, Duration::from_secs(10), |_, _| {
        title(&laptop, "draft").is_some()
    })
    .await;
    assert!(delivered, "pushed change never arrived");
    assert_eq!(title(&laptop, "draft").as_deref(), Some("typed offline"));
}

#[tokio::test]
async fn unpaired_device_gets_nothing() {
    let laptop = new_user("carol");
    write(&laptop, "secret", "carol's private note");

    // Mallory knows the address but was never paired.
    let mallory = new_user("mallory");
    let mut a = manager(&laptop);
    let mut m = manager(&mallory);
    let addr = listen(&mut a, &mut m).await;
    m.dial(addr).unwrap();

    drive(&mut a, &mut m, Duration::from_secs(3), |_, _| false).await;

    assert!(a.get_connected_peers().is_empty());
    assert!(m.get_connected_peers().is_empty());
    assert_eq!(oplog_len(&mallory.db, laptop.user_id), 0);
    assert_eq!(title(&mallory, "secret"), None);
}

#[tokio::test]
async fn device_paired_for_another_user_gets_nothing() {
    let laptop = new_user("dave");
    write(&laptop, "secret", "dave's private note");

    // Erin's device is in the laptop's trust store, but for Erin's account
    // (for example a second account on the same laptop). It must not read
    // Dave's data, and Dave's sync manager must not keep the connection.
    let erin = new_user("erin");
    {
        let conn = laptop.db.lock().unwrap();
        operations::upsert_trusted_device(
            &conn,
            &TrustedDevice {
                libp2p_peer_id: PeerId::from(erin.key.public()).to_string(),
                user_id: erin.user_id,
                device_id: erin.device_id,
                public_key: erin.key.public().encode_protobuf(),
                device_type: "desktop".into(),
                device_name: "Erin".into(),
                added_at: chrono::Utc::now(),
            },
        )
        .unwrap();
    }
    // And Erin trusts the laptop as one of her devices.
    {
        let conn = erin.db.lock().unwrap();
        operations::upsert_trusted_device(
            &conn,
            &TrustedDevice {
                libp2p_peer_id: PeerId::from(laptop.key.public()).to_string(),
                user_id: erin.user_id,
                device_id: laptop.device_id,
                public_key: laptop.key.public().encode_protobuf(),
                device_type: "desktop".into(),
                device_name: "Laptop".into(),
                added_at: chrono::Utc::now(),
            },
        )
        .unwrap();
    }

    let mut a = manager(&laptop);
    let mut e = manager(&erin);
    let addr = listen(&mut a, &mut e).await;
    e.dial(addr).unwrap();

    drive(&mut a, &mut e, Duration::from_secs(3), |_, _| false).await;

    assert!(a.get_connected_peers().is_empty());
    assert_eq!(oplog_len(&erin.db, laptop.user_id), 0);
    assert_eq!(oplog_len(&erin.db, erin.user_id), 0);
}

#[tokio::test]
async fn removed_device_can_no_longer_sync() {
    let laptop = new_user("frank");
    let phone = pair_new_device(&laptop);
    {
        let conn = laptop.db.lock().unwrap();
        assert_eq!(
            operations::delete_device(&conn, phone.device_id).unwrap(),
            1
        );
        assert!(operations::get_trusted_device(
            &conn,
            &PeerId::from(phone.key.public()).to_string()
        )
        .unwrap()
        .is_none());
    }
    write(&laptop, "after-removal", "phone must not see this");

    let mut a = manager(&laptop);
    let mut b = manager(&phone);
    let addr = listen(&mut a, &mut b).await;
    b.dial(addr).unwrap();
    drive(&mut a, &mut b, Duration::from_secs(3), |_, _| false).await;

    assert!(a.get_connected_peers().is_empty());
    assert_eq!(title(&phone, "after-removal"), None);
}

/// Keep `b` answering until `done` holds or `timeout` passes.
async fn drive_one(b: &mut SyncManager, timeout: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::select! {
            _ = b.process_event() => {}
            _ = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
    }
    true
}

#[tokio::test]
async fn a_running_manager_is_controlled_through_its_handle() {
    let laptop = new_user("alice");
    let phone = pair_new_device(&laptop);

    // The laptop never pulls on its own during the test.
    let mut a = SyncManager::new(
        laptop.key.clone(),
        laptop.user_id,
        laptop.device_id,
        laptop.db.clone(),
        P2PConfig {
            heartbeat_interval: Duration::from_secs(3600),
            ..config()
        },
    )
    .unwrap();
    let mut b = manager(&phone);
    let addr = listen(&mut a, &mut b).await;
    let handle = a.handle();

    let driver = async {
        b.dial(addr).unwrap();
        let mut connected = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while !connected && Instant::now() < deadline {
            tokio::select! {
                _ = b.process_event() => {}
                _ = tokio::time::sleep(Duration::from_millis(50)) => {
                    let status = handle.status().await.unwrap();
                    connected = status.connected_peers.len() == 1;
                }
            }
        }
        assert!(connected, "phone did not connect");

        let status = handle.status().await.unwrap();
        assert_eq!(status.device_id, laptop.device_id);
        assert_eq!(
            status.connected_peers,
            vec![PeerId::from(phone.key.public()).to_string()]
        );
        assert!(!status.listen_addrs.is_empty());

        // A change made on the phone after connecting reaches the laptop
        // only because of the explicit sync request.
        write(&phone, "late", "made after connecting");
        assert!(
            !drive_one(&mut b, Duration::from_millis(500), || title(
                &laptop, "late"
            )
            .is_some())
            .await
        );
        assert_eq!(handle.sync_now().await.unwrap(), 1);
        assert!(
            drive_one(&mut b, Duration::from_secs(10), || title(&laptop, "late")
                .is_some())
            .await,
            "sync request did not pull the change"
        );

        handle.shutdown().await.unwrap();
    };

    let (ran, ()) = tokio::join!(a.run(), driver);
    assert!(ran.is_ok());
    // Once the manager has stopped, the handle says so instead of waiting.
    assert!(handle.status().await.is_err());
}
