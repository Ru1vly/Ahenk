---
title: The operation log
description: Every change your app makes, as one row with a clock time, a table, an operation and the data.
section: Concepts
order: 4
---

Sync in Ahenk is the exchange of log entries. Devices never compare whole tables; they send each other the entries the other side doesn't have, and each side rebuilds its tables from them.

## An entry

```rust
pub struct OplogEntry {
    pub id: Uuid,                 // unique ID of this operation
    pub device_id: Uuid,          // the device that made it
    pub timestamp: i64,           // hybrid logical clock value
    pub table: String,            // e.g. "notes"
    pub op_type: String,          // e.g. "create", "update", "delete"
    pub data: serde_json::Value,  // the row, as JSON
}
```

| Field | Meaning |
| --- | --- |
| `id` | A fresh UUID per operation. Merging uses it to skip entries it already has, so the same entry can arrive twice safely. |
| `device_id` | Which device wrote it. Also breaks ties when two clock values are equal. |
| `timestamp` | The [clock](/docs/clock) value. This is what orders entries across devices. |
| `table` | Your table's name. Ahenk doesn't check that it exists. |
| `op_type` | Free text. Stick to `create`, `update` and `delete` unless you need more. |
| `data` | The row as JSON. Include its primary key. |

## Where it lives

Entries are stored in the `oplog` table that the first migration creates:

```sql
CREATE TABLE oplog (
    id         TEXT PRIMARY KEY,  -- UUID
    device_id  TEXT NOT NULL,
    timestamp  INTEGER NOT NULL,  -- clock value
    table_name TEXT NOT NULL,
    op_type    TEXT NOT NULL,
    data       TEXT NOT NULL,     -- JSON
    FOREIGN KEY (device_id) REFERENCES devices(device_id)
);
```

## Writing entries

Build an entry with `build_oplog_entry`, which takes the clock reading for you, and store it with `local_apply`:

```rust
let entry = build_oplog_entry(device_id, "notes", "update", &note)?;
local_apply(&mut conn, &entry)?;
```

`local_apply` only writes the log. Do your table write first, in your own code.

<aside class="note" data-kind="warning">
<p>The table write and the log write are two statements. If the app can crash between them, wrap both in one transaction so a row never exists without its entry.</p>
</aside>

## Reading entries

```rust
let recent = get_oplog_entries_since(&conn, last_seen_timestamp)?;
```

This returns entries with a clock value greater than the one you pass, oldest first. Store the highest value you have sent or received from each peer and use it as the starting point next time.

## Conventions that keep merges simple

- **One entry per row change.** Don't batch several rows into one entry's `data`.
- **Whole rows, not diffs.** The receiver can then apply an entry without reading anything else.
- **Deletes keep the key.** A `delete` entry's `data` should still hold the primary key, so other devices know which row to remove.
- **Never edit an entry.** Write a new one. The log only grows.

Logs grow without bound in 0.1. Compacting old entries is a planned improvement; until then, plan for the table to keep every change.
