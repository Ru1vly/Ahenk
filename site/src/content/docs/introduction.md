---
title: Introduction
description: What Ahenk is, what it does for your app, and what it leaves to you.
section: Start
order: 1
---

Ahenk is a Rust library for apps that keep their data in SQLite and want that data on every device a person owns, without running a sync server. The word is Turkish for harmony: many copies of one database, in agreement.

It gives your app four things:

<ol class="steps">
<li><span><strong>An operation log.</strong> Every change your app makes is recorded as an entry with a table name, an operation type and the row as JSON.</span></li>
<li><span><strong>A clock.</strong> Each entry is stamped by a hybrid logical clock, so entries from different devices fall into one order even when their wall clocks disagree a little.</span></li>
<li><span><strong>Pairing.</strong> A device that already belongs to a user shows a QR code; a new device scans it, signs a challenge with its key and joins.</span></li>
<li><span><strong>Peer-to-peer sync.</strong> Devices find each other with mDNS on the same network, or through a relay, and swap the entries the other one is missing.</span></li>
</ol>

## What stays with your app

Ahenk does not reach into your tables. It creates and manages its own (`users`, `devices`, `oplog`, `peers`, `schema_version`) and leaves the rest alone. Your app:

- writes to its own tables as usual,
- records each write in the log with [`build_oplog_entry`](/docs/api#logging-and-merging) and [`local_apply`](/docs/api#logging-and-merging),
- applies operations that arrive from other devices to its own tables.

That split keeps Ahenk small and lets each table pick its own rule for conflicts. [Merging](/docs/merging) shows the usual rule, last write wins, in a few lines.

## Where it runs

Ahenk builds as a normal Rust crate (`rlib`) and also as a static and dynamic library for other languages. The repository has build scripts for iOS, Android, macOS, Windows, Linux, watchOS and Wear OS, a small C interface, Tauri commands behind a feature flag, and a command-line tool with a terminal UI.

| Use it from | How |
| --- | --- |
| A Rust app or service | Add the crate. See [Installation](/docs/installation). |
| A Tauri desktop app | Turn on the `tauri-api` feature. See [Tauri apps](/docs/tauri). |
| Swift, Kotlin or C | Link the static or dynamic library. See [Mobile and FFI](/docs/ffi). |
| A terminal | Install `ahenk-cli`. See [CLI](/docs/cli). |

## Built on

[rusqlite](https://github.com/rusqlite/rusqlite) for SQLite, [libp2p](https://libp2p.io/) for networking (mDNS, gossipsub, relay, hole punching, Noise encryption), [Argon2](https://github.com/RustCrypto/password-hashes) for passwords, and `chrono`, `uuid` and `serde` for the rest.

<aside class="note" data-kind="fixing">
<p>Version 0.1 has three known bugs in its sync core: the clock's packing, who may ask for the log, and how incoming entries are applied. They are being fixed on an open branch. Pages that describe changed behaviour say so at the top. <a href="/docs/status">Project status</a> has the details.</p>
</aside>
