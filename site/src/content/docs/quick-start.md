---
title: Quick start
description: Open a database, register a user and a device, and record your first change in the log.
section: Start
order: 3
---

This page takes you from an empty folder to a database with one user, one device and one logged change. It needs only the core crate, no networking.

## 1. Set up a project

```bash
cargo new notes && cd notes
```

```toml
[dependencies]
ahenk = { git = "https://github.com/Ru1vly/ahenk" }
rusqlite = "0.37"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
uuid = { version = "1", features = ["v4", "serde"] }
```

Keep `rusqlite` on the same minor version as Ahenk, so both use the same `Connection` type.

## 2. Open the database

`initialize_database` opens (or creates) the file and runs Ahenk's migrations, which create its own tables. Calling it on an existing file only applies migrations it hasn't seen yet.

```rust
use ahenk::initialize_database;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut conn = initialize_database("notes.db")?;
    Ok(())
}
```

## 3. Register a user and a device

```rust
use ahenk::{add_device_to_user, register_user};

let user = register_user(
    &conn,
    "ece".to_string(),
    "ece@example.com".to_string(),
    "a long passphrase".to_string(),
)?;

let device = add_device_to_user(&conn, user.user_id, "desktop".to_string(), None)?;
```

The password is hashed with Argon2 before it is stored. Usernames are trimmed and emails are lowercased. Both must be unique.

Keep `device.device_id` somewhere that survives restarts (a settings file, the keychain). Every change this install makes is signed with it, and a new ID on each launch would look like a new device.

## 4. Create your own table

Ahenk leaves your schema to you:

```rust
conn.execute(
    "CREATE TABLE IF NOT EXISTS notes (
        id    TEXT PRIMARY KEY,
        title TEXT NOT NULL
    )",
    [],
)?;
```

## 5. Write, then log the write

Do the write, then record it. `build_oplog_entry` stamps the entry with the clock and serialises the value; `local_apply` stores it in the log, once.

```rust
use ahenk::{build_oplog_entry, local_apply};
use serde::Serialize;

#[derive(Serialize)]
struct Note { id: String, title: String }

let note = Note { id: uuid::Uuid::new_v4().to_string(), title: "Groceries".into() };

conn.execute(
    "INSERT INTO notes (id, title) VALUES (?1, ?2)",
    rusqlite::params![note.id, note.title],
)?;

let entry = build_oplog_entry(device.device_id, "notes", "create", &note)?;
local_apply(&mut conn, &entry)?;
```

<aside class="note" data-kind="tip">
<p>Put the whole row in the entry, not just the changed field. Other devices rebuild the row from it.</p>
</aside>

## 6. Read the log back

```rust
use ahenk::get_oplog_entries_since;

for e in get_oplog_entries_since(&conn, 0)? {
    println!("{} {} {} {}", e.timestamp, e.op_type, e.table, e.data);
}
```

That is the local half of Ahenk. Next, [the operation log](/docs/oplog) explains what you just wrote, and [peer-to-peer sync](/docs/sync) moves it to another device.
