---
title: Merging and conflicts
description: What happens when entries from another device arrive, and how to pick a winner when two devices changed the same row.
section: Concepts
order: 6
changing: true
---

Merging has two steps: put the remote entries into the local log, then bring your tables up to date with them.

## Step 1: into the log

```rust
use ahenk::merge;

merge(&mut conn, &remote_entries)?;
```

`merge` runs in one transaction. For each entry it checks the `id`; entries it already has are skipped, new ones are stored. Receiving the same batch twice changes nothing.

## Step 2: into your tables

Two devices edited the same note while offline. Both edits are now in both logs. Which title should the note have?

The usual answer is **last write wins**: for each row, the entry with the highest clock value decides the row. It's simple, it needs no extra data, and every device reaches the same result because every device sees the same order.

<aside class="note" data-kind="fixing">
<p>In 0.1, <code>merge</code> only stores entries. It does not touch your tables, so your app has to apply them as shown below. The fix branch adds built-in application with last-write-wins ordering. Check <a href="/docs/status">project status</a> for which version of <code>merge</code> you have before relying on it.</p>
</aside>

## Last write wins, by hand

For each incoming entry, compare it with the newest entry the log already holds for the same row. Apply it only if it is newer.

```rust
use ahenk::{merge, HybridLogicalClock, OplogEntry};
use rusqlite::{params, Connection, OptionalExtension};

fn apply_remote(conn: &mut Connection, remote: &[OplogEntry]) -> rusqlite::Result<()> {
    merge(conn, remote)?;

    for op in remote {
        let row_id = op.data["id"].as_str().unwrap_or_default();

        // The newest entry for this row, from any device.
        let newest: Option<(String, i64, String)> = conn
            .query_row(
                "SELECT id, timestamp, device_id FROM oplog
                 WHERE table_name = ?1 AND json_extract(data, '$.id') = ?2
                 ORDER BY timestamp DESC, device_id DESC LIMIT 1",
                params![op.table, row_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;

        // Only the winner touches the table.
        if newest.map(|(id, ..)| id) != Some(op.id.to_string()) {
            continue;
        }

        match (op.table.as_str(), op.op_type.as_str()) {
            ("notes", "create" | "update") => {
                conn.execute(
                    "INSERT INTO notes (id, title) VALUES (?1, ?2)
                     ON CONFLICT(id) DO UPDATE SET title = excluded.title",
                    params![row_id, op.data["title"].as_str()],
                )?;
            }
            ("notes", "delete") => {
                conn.execute("DELETE FROM notes WHERE id = ?1", params![row_id])?;
            }
            _ => {}
        }
    }
    Ok(())
}
```

A few things make this safe:

- The `ORDER BY timestamp DESC, device_id DESC` matches the clock's tie-break, so every device picks the same winner.
- An older entry that arrives late is still stored in the log, but it never overwrites a newer row.
- Writing with `INSERT … ON CONFLICT` means `create` and `update` behave the same, which helps when entries arrive out of order.

## When last write wins isn't enough

| Data | Better rule |
| --- | --- |
| Counters (likes, stock) | Store each device's increments and sum them |
| Sets (tags, members) | Add-wins: keep both adds, remove only what was seen |
| Long text | Merge per field, or keep both versions and ask |
| Money | Don't merge silently. Keep both and flag it |

Ahenk gives you ordered, deduplicated entries for all of these. The rule per table is your choice.

## Deletes and late edits

If device A deletes a note and device B edits it a moment later, last write wins brings the note back with B's edit. If you would rather a delete always stick, check for a delete entry for that row before applying any `update`.
