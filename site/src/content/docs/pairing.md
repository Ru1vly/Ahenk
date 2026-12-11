---
title: Pairing devices
description: Add a new device to an account by scanning a QR code from one that is already signed in.
section: Concepts
order: 7
changing: true
---

A user's first device registers with a username, email and password. Every device after that joins by pairing: a device that is already trusted shows a QR code, the new device scans it and proves it holds a key, and the trusted device adds it to the account.

No server is involved. The two devices talk to each other directly.

## The handshake

<ol class="steps">
<li><span><strong>Authorizer shows a code.</strong> The trusted device creates a challenge: a random 32-byte nonce, its own peer ID and address, its public key, and an expiry five minutes out. The challenge is encoded as JSON for the QR code.</span></li>
<li><span><strong>New device scans and signs.</strong> It decodes the challenge, signs the nonce with its own Ed25519 key, and builds a response with its device type, a name the user chose, the signature and its public key.</span></li>
<li><span><strong>New device connects.</strong> It dials the authorizer at the address from the code and sends the response.</span></li>
<li><span><strong>Authorizer checks and adds.</strong> The challenge must exist, be unused and unexpired, and the signature must match the public key in the response. If all three hold, the challenge is marked used, the device is saved under the user's account, and the result carries the new device's ID.</span></li>
</ol>

## Authorizer side

```rust
use ahenk::{generate_device_id, AuthResult, AuthorizerWorkflow};

let (_peer_id, keypair) = generate_device_id();
let mut authorizer = AuthorizerWorkflow::new();

// Show this string as a QR code.
let qr = authorizer.generate_qr_code(
    user.user_id,
    this_device_id,
    &keypair,
    "/ip4/192.168.1.20/tcp/4001".to_string(),
)?;

// Later, when a response arrives over the network:
match authorizer.authorize_device(&conn, &response, &keypair)? {
    AuthResult::Success { device_id, .. } => println!("Added {device_id}"),
    AuthResult::Expired => println!("Code expired, show a new one"),
    AuthResult::InvalidSignature => println!("Signature did not match"),
    AuthResult::Failed { reason } => println!("Failed: {reason}"),
}

// Call now and then to drop old challenges.
authorizer.cleanup();
```

## New device side

```rust
use ahenk::{generate_device_id, NewDeviceWorkflow};

let (_peer_id, keypair) = generate_device_id();

let challenge = NewDeviceWorkflow::scan_qr_code(&qr_text)?;
let response = NewDeviceWorkflow::create_pairing_request(
    &challenge,
    "phone".to_string(),
    "Kerem's phone".to_string(),
    &keypair,
)?;
let addr = NewDeviceWorkflow::connect_to_authorizer(&challenge)?;
// addr is "<authorizer address>/p2p/<authorizer peer id>". Dial it and send `response`.
```

`connect_to_authorizer` only builds the address. Sending the response over the wire is up to your app in 0.1; the sync layer doesn't carry pairing messages yet.

## What a code is good for

| Property | Value |
| --- | --- |
| Lifetime | 5 minutes from creation |
| Uses | One. A second response to the same code fails |
| Proof | Ed25519 signature over the nonce |
| Contents | Public data only: no password, no key material that grants access |

Treat the QR code like a one-time invite: anyone who scans it within five minutes can try to pair, so show it only when the user asks to add a device.

<aside class="note" data-kind="fixing">
<p>Three gaps in 0.1 are being worked on. The authorizer doesn't yet check that the response's public key belongs to the peer it is talking to. The <code>sync_key</code> in <code>AuthResult::Success</code> is random bytes mixed with the two public keys, not a real key exchange, and isn't used anywhere yet. And sync messages aren't limited to paired devices, so pairing doesn't yet control who receives data. See <a href="/docs/sync#who-can-read-what">who can read what</a>.</p>
</aside>

## Lower level

`AuthorizerWorkflow` and `NewDeviceWorkflow` wrap `DeviceAuthManager` and `create_auth_response`. Use those directly if you want to pick the expiry, keep several challenges open, or cancel one with `cancel_challenge`. The [API reference](/docs/api#pairing) lists every type.
