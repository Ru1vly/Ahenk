---
title: "Guide: a notes app that syncs"
description: Put the pieces together. Two devices, one notes table, edits on both sides while offline, the same notes on both afterwards.
section: Guides
order: 9
---

This guide builds the data layer of a small notes app. It runs two devices in one process so you can see a merge happen without a network. The same functions work across real devices once [sync](/docs/sync) carries the entries.

## 1. A store per device

```rust
use ahenk::{initialize_database, register_user, add_device_to_user};
use rusqlite::Connection;

fn open_device(path: &str) -> anyhow::Result<Connection> {
    let conn = initialize_database(path)?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS notes (
            id    TEXT PRIMARY KEY,
            title TEXT NOT NULL
        );",
    )?;
    Ok(conn)
}

let mut laptop = open_device("laptop.db")?;
let mut phone = open_device("phone.db")?;
```

Each device has its own SQLite file. Ahenk's tables (`users`, `devices`, `oplog`, `peers`) live next to yours.

## 2. One user, two devices

```rust
let user = register_user(&laptop, "kerem".into(), "kerem@example.com".into(), "a long passphrase".into())
    .map_err(anyhow::Error::msg)?;
let laptop_device = add_device_to_user(&laptop, user.user_id, "desktop".into(), None)
    .map_err(anyhow::Error::msg)?;
```

In a real app the phone joins by [pairing](/docs/pairing). Here, register the same user on the phone's store by hand so both sides know it:

```rust
ahenk::create_user(&phone, &user)?;
let phone_device = add_device_to_user(&phone, user.user_id, "mobile".into(), None)
    .map_err(anyhow::Error::msg)?;
```

## 3. Write through one function

Every change goes through one helper that updates the table and logs the entry in a single transaction.

```rust
use ahenk::{build_oplog_entry, local_apply};
use rusqlite::params;
use serde::Serialize;
use uuid::Uuid;

#[derive(Serialize)]
struct Note { id: String, title: String }

fn save_note(conn: &mut Connection, device: Uuid, note: &Note) -> anyhow::Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO notes (id, title) VALUES (?1, ?2)
         ON CONFLICT(id) DO UPDATE SET title = excluded.title",
        params![note.id, note.title],
    )?;
    let entry = build_oplog_entry(device, "notes", "update", note).map_err(anyhow::Error::msg)?;
    ahenk::create_oplog_entry(&tx, &entry)?;
    tx.commit()?;
    Ok(())
}
```

`create_oplog_entry` is the plain insert behind `local_apply`; using it inside your own transaction keeps the row and its entry together.

## 4. Edit on both sides, offline

```rust
let id = Uuid::new_v4().to_string();

save_note(&mut laptop, laptop_device.device_id, &Note { id: id.clone(), title: "Groceries".into() })?;
save_note(&mut phone,  phone_device.device_id,  &Note { id: id.clone(), title: "Groceries, Saturday".into() })?;
```

Both devices now hold a different title for the same note.

## 5. Exchange and merge

```rust
let from_laptop = ahenk::get_oplog_entries_since(&laptop, 0)?;
let from_phone  = ahenk::get_oplog_entries_since(&phone, 0)?;

apply_remote(&mut phone,  &from_laptop)?;
apply_remote(&mut laptop, &from_phone)?;
```

`apply_remote` is the last-write-wins function from [Merging and conflicts](/docs/merging#last-write-wins-by-hand). After both calls, both devices show the title that was written later: "Groceries, Saturday".

## 6. Remember where you are

Over a network you don't send the whole log each time. Keep the highest clock value you have received from each peer and pass it as `since` next time. The `peers` table has a `last_sync_time` column for this.

## What to add next

- **Deletes.** Write a `delete` entry with the note's `id` and handle it in `apply_remote`.
- **A real network.** Replace step 5 with a `SyncManager`; see [Sync over the network](/docs/sync).
- **A UI.** If your app is built with Tauri, the [Tauri guide](/docs/tauri) shows the commands and events.
