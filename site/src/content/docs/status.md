---
title: Project status
description: What works in 0.1, what is being fixed, and what isn't there yet. Read this before you build on Ahenk.
section: Reference
order: 16
---

Ahenk is at 0.1. The local parts are solid enough to build on; the network parts are early. This page is kept honest so you can decide.

<aside class="note" data-kind="tip">
<p>Last reviewed on 11 December 2026, against the <code>main</code> branch.</p>
</aside>

## Works today

| Area | State |
| --- | --- |
| Local store | Opening, migrating, and reading and writing every table |
| Accounts | Sign-up and sign-in with Argon2, by name or email |
| Operation log | Building, storing and reading entries; duplicate IDs are skipped |
| Pairing handshake | Challenge, signature check, expiry and single use |
| Command line | `ahenk-cli` and `ahenk-tui` |
| Cross-compiling | Makefile targets for iOS, Android, desktop and watches |

## Being fixed

These are known and a fix is in progress. Pages that describe them carry a **Being fixed** mark.

| Problem | Effect | Page |
| --- | --- | --- |
| Clock values overflow | Order of entries is wrong today; values go negative around December 2027 | [Clock](/docs/clock) |
| `merge` doesn't apply entries | Your tables don't change on merge; apply entries yourself | [Merging](/docs/merging) |
| Any peer can request the whole log | A stranger on the same network can read every user's entries | [Sync](/docs/sync#who-can-read-what) |
| Sync requests use seconds | Peers are asked for the wrong range | [Sync](/docs/sync) |
| `SyncManager` doesn't answer or merge | Devices connect but don't exchange entries on their own | [Sync](/docs/sync) |
| Pairing doesn't bind the key to the peer | The handshake proves the code was scanned, not who scanned it | [Pairing](/docs/pairing) |
| C functions panic on bad text | Invalid UTF-8 closes the app | [Mobile and FFI](/docs/ffi) |
| `tauri-api` doesn't compile | The Tauri commands can't be used yet | [Tauri](/docs/tauri) |

## Not there yet

- Encryption of the database file. Data is plain SQLite on disk.
- Compaction of the operation log.
- A published crate. Install from git for now.
- Logging, merging, pairing and sync through the C interface.
- A C header file.

## Versioning

Until 1.0, any release may change the API. Pin a commit with `rev = "…"` in your `Cargo.toml`, as shown in [Installation](/docs/installation).

Found something else? [Open an issue](https://github.com/Ru1vly/ahenk/issues).
