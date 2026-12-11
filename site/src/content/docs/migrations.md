---
title: Schema and migrations
description: The tables Ahenk creates, how its migrations run, and how to manage your own tables next to them.
section: Guides
order: 12
---

`initialize_database` opens the file and brings Ahenk's own schema up to date. Your app's tables are yours to create and migrate.

## Ahenk's tables

| Table | Holds |
| --- | --- |
| `users` | Accounts: ID, name, Argon2 password hash, email, created time |
| `devices` | Each device of a user: type, push token, last seen |
| `oplog` | Every change, as described in [The operation log](/docs/oplog) |
| `peers` | Known peers: peer ID, user, device, last address, last sync time |
| `schema_version` | Which of Ahenk's migrations have run, and when |

Avoid these names for your own tables.

## How migrations run

Migrations are numbered SQL files compiled into the library. On every `initialize_database` call, Ahenk reads the highest version in `schema_version` and runs each newer migration in order, recording it as it goes. Version 1 creates the tables above.

```rust
use ahenk::{get_current_version, get_migration_history};

let version = get_current_version(&conn)?;           // 1 today
for (v, applied_at, description) in get_migration_history(&conn)? {
    println!("{v}  {applied_at}  {description}");
}
```

You can call `apply_migrations(&conn)` yourself if you open the connection another way.

## Your own tables

Keep your migrations separate from Ahenk's, with your own version table, and run them right after `initialize_database`:

```rust
const APP_MIGRATIONS: &[&str] = &[
    "CREATE TABLE notes (id TEXT PRIMARY KEY, title TEXT NOT NULL);",
    "ALTER TABLE notes ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0;",
];

fn migrate_app(conn: &mut rusqlite::Connection) -> rusqlite::Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS app_schema_version (version INTEGER PRIMARY KEY);")?;
    let current: i64 = conn.query_row(
        "SELECT COALESCE(MAX(version), 0) FROM app_schema_version", [], |r| r.get(0))?;

    for (i, sql) in APP_MIGRATIONS.iter().enumerate().skip(current as usize) {
        let tx = conn.transaction()?;
        tx.execute_batch(sql)?;
        tx.execute("INSERT INTO app_schema_version (version) VALUES (?1)", [i as i64 + 1])?;
        tx.commit()?;
    }
    Ok(())
}
```

## Migrating synced data

Devices update at different times, so a phone on the old version may send entries in the old shape to a laptop on the new one. Two habits help:

- **Only add.** Add columns with defaults; don't rename or drop them while older versions are in use.
- **Read entries leniently.** When applying an entry, use a default for any field that's missing from its `data`.

SQLite foreign keys are off unless you enable them with `PRAGMA foreign_keys = ON`. Ahenk doesn't turn them on.
