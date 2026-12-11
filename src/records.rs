//! Reading and writing synced records without handling oplog entries.
//!
//! Ahenk stores every change as an operation and keeps, per record, the
//! operation that currently wins (last writer wins). This module gives apps
//! the records themselves:
//!
//! * [`put_record`] and [`delete_record`] write a change on this device and
//!   return the operation to hand to [`crate::SyncManager::add_pending_change`].
//! * [`get_record`] and [`list_records`] read the current value of records,
//!   whether the last change came from this device or a paired one.
//! * [`RemoteChange`] turns an operation received from a peer into an upsert
//!   or a delete, which is what [`crate::SyncManager::subscribe`] delivers.
//!
//! A record is a JSON object with an `id` field (a non-empty string or an
//! integer); `table` names the collection it belongs to.

use crate::crdt::{self, local_apply, validate_op};
use crate::db::operations;
use crate::error::{AhenkError, Result};
use crate::logic::build_oplog_entry;
use crate::models::OplogEntry;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

/// The current version of a synced record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Collection the record belongs to
    pub table: String,
    /// The record's `id`, as a string
    pub id: String,
    /// The whole record, including its `id` field
    pub data: Value,
    /// Hybrid logical clock timestamp of the change that wrote this version
    pub updated_at: i64,
    /// Device that wrote this version
    pub updated_by: Uuid,
}

/// A change made on another device that is now the current version of a
/// record. Apply it to the app's own state or UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RemoteChange {
    /// The record was created or replaced
    Upsert(Record),
    /// The record was deleted
    Delete {
        table: String,
        id: String,
        deleted_at: i64,
        deleted_by: Uuid,
    },
}

impl RemoteChange {
    /// Turn a winning operation into a change. Returns `None` for an
    /// operation without a valid record id (such operations are never
    /// merged, so this only happens for hand-built entries).
    pub fn from_op(op: &OplogEntry) -> Option<Self> {
        let id = crdt::record_id(op)?;
        Some(if op.op_type == "delete" {
            RemoteChange::Delete {
                table: op.table.clone(),
                id,
                deleted_at: op.timestamp,
                deleted_by: op.device_id,
            }
        } else {
            RemoteChange::Upsert(record_from_op(id, op))
        })
    }

    /// Collection of the changed record
    pub fn table(&self) -> &str {
        match self {
            RemoteChange::Upsert(r) => &r.table,
            RemoteChange::Delete { table, .. } => table,
        }
    }

    /// Id of the changed record
    pub fn id(&self) -> &str {
        match self {
            RemoteChange::Upsert(r) => &r.id,
            RemoteChange::Delete { id, .. } => id,
        }
    }
}

fn record_from_op(id: String, op: &OplogEntry) -> Record {
    Record {
        table: op.table.clone(),
        id,
        data: op.data.clone(),
        updated_at: op.timestamp,
        updated_by: op.device_id,
    }
}

fn write(
    conn: &mut Connection,
    device_id: Uuid,
    table: &str,
    op_type: &str,
    data: &Value,
) -> Result<OplogEntry> {
    let op = build_oplog_entry(device_id, table, op_type, data).map_err(AhenkError::Validation)?;
    validate_op(&op)?;
    if operations::get_device(conn, device_id)?.is_none() {
        return Err(AhenkError::NotFound(format!("device {}", device_id)));
    }
    local_apply(conn, &op)?;
    Ok(op)
}

/// Create or replace a record on this device. `data` must be a JSON object
/// with an `id` field. Returns the operation, which the caller passes to
/// [`crate::SyncManager::add_pending_change`] to push it right away (paired
/// devices also pull it later on their own).
pub fn put_record(
    conn: &mut Connection,
    device_id: Uuid,
    table: &str,
    data: &Value,
) -> Result<OplogEntry> {
    write(conn, device_id, table, "update", data)
}

/// Delete a record on this device. Returns the operation, as for
/// [`put_record`].
pub fn delete_record(
    conn: &mut Connection,
    device_id: Uuid,
    table: &str,
    id: &str,
) -> Result<OplogEntry> {
    write(
        conn,
        device_id,
        table,
        "delete",
        &serde_json::json!({ "id": id }),
    )
}

/// The current version of a record of `user_id`, or `None` if it was never
/// written or its last change is a delete.
pub fn get_record(
    conn: &Connection,
    user_id: Uuid,
    table: &str,
    id: &str,
) -> Result<Option<Record>> {
    Ok(crdt::current_winner(conn, Some(user_id), table, id)?
        .filter(|op| op.op_type != "delete")
        .map(|op| record_from_op(id.to_string(), &op)))
}

/// All current records of `user_id` in `table`, ordered by id. Deleted
/// records are left out.
pub fn list_records(conn: &Connection, user_id: Uuid, table: &str) -> Result<Vec<Record>> {
    let mut stmt = conn.prepare(
        "SELECT record_id, op_id FROM crdt_state
         WHERE user_id = ?1 AND table_name = ?2 AND op_type != 'delete'
         ORDER BY record_id",
    )?;
    let rows = stmt
        .query_map(params![user_id.to_string(), table], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut records = Vec::with_capacity(rows.len());
    for (id, op_id) in rows {
        if let Some(op) = operations::get_oplog_entry(conn, &op_id)? {
            records.push(record_from_op(id, &op));
        }
    }
    Ok(records)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn setup() -> (Connection, Uuid, Uuid) {
        let conn = crate::initialize_database(":memory:").unwrap();
        let user = crate::register_user(
            &conn,
            "erin".into(),
            "erin@example.com".into(),
            "correct-horse-battery".into(),
        )
        .unwrap();
        let device = crate::add_device_to_user(&conn, user.user_id, "cli".into(), None).unwrap();
        (conn, user.user_id, device.device_id)
    }

    #[test]
    fn put_get_list_and_delete() {
        let (mut conn, user, device) = setup();
        put_record(
            &mut conn,
            device,
            "notes",
            &json!({"id": "b", "title": "two"}),
        )
        .unwrap();
        put_record(
            &mut conn,
            device,
            "notes",
            &json!({"id": "a", "title": "one"}),
        )
        .unwrap();
        put_record(
            &mut conn,
            device,
            "notes",
            &json!({"id": "a", "title": "uno"}),
        )
        .unwrap();
        put_record(&mut conn, device, "todos", &json!({"id": 7, "done": false})).unwrap();

        let a = get_record(&conn, user, "notes", "a").unwrap().unwrap();
        assert_eq!(a.data["title"], "uno");
        assert_eq!(a.updated_by, device);
        assert_eq!(
            get_record(&conn, user, "todos", "7").unwrap().unwrap().id,
            "7"
        );

        let ids: Vec<String> = list_records(&conn, user, "notes")
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect();
        assert_eq!(ids, ["a", "b"]);

        let op = delete_record(&mut conn, device, "notes", "a").unwrap();
        assert_eq!(op.op_type, "delete");
        assert!(get_record(&conn, user, "notes", "a").unwrap().is_none());
        assert_eq!(list_records(&conn, user, "notes").unwrap().len(), 1);
    }

    #[test]
    fn records_are_scoped_to_their_user() {
        let (mut conn, user, device) = setup();
        put_record(&mut conn, device, "notes", &json!({"id": "a"})).unwrap();
        let other = Uuid::new_v4();
        assert!(get_record(&conn, other, "notes", "a").unwrap().is_none());
        assert!(list_records(&conn, other, "notes").unwrap().is_empty());
        assert_eq!(list_records(&conn, user, "notes").unwrap().len(), 1);
    }

    #[test]
    fn bad_writes_are_refused() {
        let (mut conn, _, device) = setup();
        assert!(put_record(&mut conn, device, "notes", &json!({"title": "no id"})).is_err());
        assert!(put_record(&mut conn, device, "bad table!", &json!({"id": "a"})).is_err());
        assert!(put_record(&mut conn, device, "notes", &json!(["not", "an", "object"])).is_err());
        assert!(put_record(&mut conn, Uuid::new_v4(), "notes", &json!({"id": "a"})).is_err());
    }

    #[test]
    fn remote_change_from_op() {
        let device = Uuid::new_v4();
        let put =
            build_oplog_entry(device, "notes", "create", &json!({"id": "a", "x": 1})).unwrap();
        let RemoteChange::Upsert(record) = RemoteChange::from_op(&put).unwrap() else {
            panic!("expected upsert");
        };
        assert_eq!(record.data["x"], 1);
        let del = build_oplog_entry(device, "notes", "delete", &json!({"id": "a"})).unwrap();
        let change = RemoteChange::from_op(&del).unwrap();
        assert!(matches!(change, RemoteChange::Delete { .. }));
        assert_eq!((change.table(), change.id()), ("notes", "a"));
    }
}
