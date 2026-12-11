# Security model

This page describes what Ahenk protects, how, and what it does not protect
yet. It covers the sync engine (`ahenk` library) and the `ahenk-cli` daemon.

## Identities

- **User**: an account in the local database (`users`). Passwords are hashed
  with Argon2. Login runs Argon2 even for unknown usernames, so response time
  does not reveal which accounts exist.
- **Device**: one installation, with a long-term Ed25519 key. Its libp2p
  peer id is derived from that key and is its network identity. The CLI keeps
  the key in `~/.nexus/device.key` (created with mode 0600); apps should load
  theirs with `load_or_create_keypair`.

## Pairing

1. The existing device (authorizer) creates a challenge: user id, its own
   device id, peer id, public key, a random nonce, and an expiry of 1 to 15
   minutes (5 by default). It is shown as a QR code.
2. The new device signs a domain-separated payload (`ahenk-pairing-v1`,
   length-prefixed fields: challenge id, nonce, user id, its device id, type,
   name, peer id and public key) with its own key.
3. The authorizer checks that the challenge is known and unexpired, that the
   peer id matches the public key, that the signature is valid, and that the
   device id is new. The challenge is consumed (single use), and the device
   is stored in `devices` and `trusted_devices`.
4. The new device checks the authorizer's peer id against its public key and
   stores it as trusted (`complete_pairing`).

Anyone who sees the QR code before it is used or expires can pair a device
in place of the intended one. Keep it on screen only while pairing.

## Transport and access control

- Every connection is encrypted and mutually authenticated with Noise, so the
  remote peer id is proven by its key.
- Sync uses the request/response protocol `/ahenk/sync/1.0.0`. Nothing is
  broadcast.
- A device keeps a connection only if the remote peer id is in its
  `trusted_devices` table **for the user it syncs**. Relay and bootstrap
  nodes from the configuration are kept connected but never receive data.
- Every request is checked again against the trusted-device record of the
  connection it arrived on: a device can only read and write the operations
  of its own user, and only if that is the user this device syncs.
- mDNS discovery only leads to dials of trusted devices.

## Data integrity

- Each operation must have a valid table name (`[A-Za-z0-9_]`, at most 128
  characters), a known operation type, a JSON object payload of at most
  64 KiB with an `id`, a non-nil device id and a positive timestamp.
- Operations more than 5 minutes ahead of the local clock are rejected, so a
  peer cannot pin a record with a far-future timestamp.
- Conflicts resolve with last-writer-wins per record, ordered by
  `(timestamp, device id, operation id)`, which gives the same result on
  every device regardless of arrival order. Deletes are kept as tombstones.
- Message sizes are bounded (1 MiB requests by default, 16 MiB responses,
  500 operations per batch).

## Local storage

- The SQLite database, its WAL/SHM files and the device key are created
  readable only by their owner on Unix.
- The CLI daemon's control socket (`~/.nexus/daemon.sock`) is created
  owner-only, and the daemon also refuses connections whose peer uid is not
  the socket owner's. It can report status, trigger a pull or stop the
  daemon; it cannot read or write data.
- The database is **not encrypted at rest**. Anyone who can read the files as
  that user can read the data.

## Not protected yet

- **A paired device is fully trusted.** Operations are not signed end to end,
  so a compromised paired device can write any record of that user, and the
  change spreads to the other devices. Removing a device from
  `trusted_devices` stops it from syncing, but there is no revocation
  message to other devices yet.
- **At-rest encryption** (for example SQLCipher) is not implemented.
- **The CLI cannot complete pairing over the network yet.** `device pair`
  shows the challenge and `device authorize` builds the signed response, but
  the response has to be carried to the authorizer by the app.
- **Windows**: the CLI daemon mode is Unix only.
