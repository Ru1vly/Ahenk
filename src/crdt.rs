//! CRDT (Conflict-free Replicated Data Type) implementation.
//!
//! This module provides the foundation for distributed synchronization:
//! - A Hybrid Logical Clock (HLC) for causal ordering
//! - Operation log management
//! - Last-writer-wins (LWW) conflict resolution per record
//!
//! Every operation targets one record, identified by its table name and the
//! `id` field of its JSON payload. For each record Ahenk keeps the operation
//! that is currently winning in the `crdt_state` table. Operations are ordered
//! by `(timestamp, device_id, op_id)`, a total order that every device computes
//! the same way, so all devices converge on the same winner no matter in which
//! order they receive the operations. A `delete` is an ordinary write that
//! leaves a tombstone, so a stale `update` cannot resurrect a deleted record.
//!
//! [`merge`] and [`local_apply`] report the operations that won, so the app
//! knows exactly which rows to write into its own tables.

use crate::error::{AhenkError, Result};
use crate::OplogEntry;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::cmp::Ordering;
use std::sync::Mutex;
use uuid::Uuid;

/// Number of low bits used for the logical counter.
const COUNTER_BITS: u32 = 16;
/// Largest physical time (in milliseconds) that fits in the 47 bits left after
/// the counter while keeping the packed value a positive `i64`.
/// 2^47 ms is about 4,400 years after 1970.
const MAX_PHYSICAL_MS: u64 = (1u64 << 47) - 1;

/// How far ahead of the local wall clock a remote timestamp may be before it is
/// rejected. Without this bound a single peer could push every clock in the
/// network to the far future and win every later conflict.
pub const MAX_CLOCK_DRIFT_MS: u64 = 5 * 60 * 1000;

/// Allowed operation types.
pub const OP_TYPES: [&str; 3] = ["create", "update", "delete"];
/// Maximum length of a table name.
pub const MAX_TABLE_NAME_LEN: usize = 128;
/// Maximum length of a record id.
pub const MAX_RECORD_ID_LEN: usize = 256;
/// Maximum size of one operation's JSON payload, in bytes.
pub const MAX_OP_DATA_BYTES: usize = 64 * 1024;

/// Hybrid Logical Clock for maintaining causal ordering of operations.
///
/// HLC combines physical time (system clock) with a logical counter to ensure:
/// - Events on the same device are totally ordered
/// - Events across devices can be causally ordered
/// - Clock drift is bounded
///
/// Format: 48 bits physical time (milliseconds since the Unix epoch, top bit
/// always zero) + 16 bits logical counter. The packed value always fits in a
/// positive `i64`, which is how it is stored in SQLite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct HybridLogicalClock {
    timestamp: u64,
}

fn clamp_physical(ms: i64) -> u64 {
    if ms <= 0 {
        0
    } else {
        (ms as u64).min(MAX_PHYSICAL_MS)
    }
}

fn wall_clock_ms() -> u64 {
    clamp_physical(Utc::now().timestamp_millis())
}

impl HybridLogicalClock {
    fn pack(physical_ms: u64, counter: u16) -> Self {
        let physical_ms = physical_ms.min(MAX_PHYSICAL_MS);
        Self {
            timestamp: (physical_ms << COUNTER_BITS) | counter as u64,
        }
    }

    /// Create a new HLC from physical time and counter.
    ///
    /// Times before 1970 are clamped to the epoch.
    pub fn new(physical_time: DateTime<Utc>, counter: u16) -> Self {
        Self::pack(clamp_physical(physical_time.timestamp_millis()), counter)
    }

    /// Create HLC from a raw timestamp value. Negative values are clamped to 0.
    pub fn from_timestamp(timestamp: i64) -> Self {
        Self {
            timestamp: timestamp.max(0) as u64,
        }
    }

    /// Convert HLC to raw timestamp value (always non-negative).
    pub fn to_timestamp(&self) -> i64 {
        self.timestamp as i64
    }

    /// Extract physical time component (milliseconds since the Unix epoch).
    pub fn physical_time(&self) -> u64 {
        self.timestamp >> COUNTER_BITS
    }

    /// Extract logical counter component
    pub fn counter(&self) -> u16 {
        (self.timestamp & 0xFFFF) as u16
    }

    /// The physical part as a `DateTime`.
    pub fn to_datetime(&self) -> DateTime<Utc> {
        DateTime::from_timestamp_millis(self.physical_time() as i64).unwrap_or_default()
    }

    /// The smallest HLC value at the given wall-clock time, useful as a lower
    /// bound when filtering the oplog by time.
    pub fn lower_bound(time: DateTime<Utc>) -> Self {
        Self::new(time, 0)
    }

    /// Create HLC with current physical time and zero counter
    pub fn now() -> Self {
        Self::pack(wall_clock_ms(), 0)
    }

    /// Set this clock to `physical` with `counter + 1`, carrying into the
    /// physical part if the counter is exhausted so the clock never goes back.
    fn set_next(&mut self, physical: u64, counter: u16) {
        if counter == u16::MAX {
            *self = Self::pack(physical.saturating_add(1), 0);
        } else {
            *self = Self::pack(physical, counter + 1);
        }
    }

    /// Increment HLC, optionally synchronizing with remote time.
    ///
    /// This implements the HLC update rule:
    /// - Advance to max of local and remote physical time
    /// - Increment counter if physical times are equal
    ///
    /// The result is always strictly greater than the previous value and, when
    /// a remote time is given, strictly greater than the remote time too.
    /// This does not check clock drift; use [`HybridLogicalClock::receive`]
    /// for timestamps that come from other devices.
    pub fn increment(&mut self, remote_time: Option<Self>) {
        let physical_now = wall_clock_ms();
        let local_physical = self.physical_time();

        match remote_time {
            None => {
                let new_physical = physical_now.max(local_physical);
                if new_physical == local_physical {
                    self.set_next(new_physical, self.counter());
                } else {
                    *self = Self::pack(new_physical, 0);
                }
            }
            Some(remote) => {
                let remote_physical = remote.physical_time();
                let new_physical = physical_now.max(local_physical).max(remote_physical);

                if new_physical == local_physical && new_physical == remote_physical {
                    let counter = self.counter().max(remote.counter());
                    self.set_next(new_physical, counter);
                } else if new_physical == local_physical {
                    self.set_next(new_physical, self.counter());
                } else if new_physical == remote_physical {
                    self.set_next(new_physical, remote.counter());
                } else {
                    *self = Self::pack(new_physical, 0);
                }
            }
        }
    }

    /// Merge a timestamp received from another device into this clock.
    ///
    /// Fails, leaving the clock untouched, when the remote physical time is
    /// more than [`MAX_CLOCK_DRIFT_MS`] ahead of the local wall clock.
    pub fn receive(&mut self, remote: Self) -> Result<()> {
        check_drift(remote)?;
        self.increment(Some(remote));
        Ok(())
    }
}

impl PartialOrd for HybridLogicalClock {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HybridLogicalClock {
    fn cmp(&self, other: &Self) -> Ordering {
        self.timestamp.cmp(&other.timestamp)
    }
}

fn check_drift(remote: HybridLogicalClock) -> Result<()> {
    let now = wall_clock_ms();
    if remote.physical_time() > now.saturating_add(MAX_CLOCK_DRIFT_MS) {
        return Err(AhenkError::Validation(format!(
            "timestamp is {} ms ahead of the local clock (limit {} ms)",
            remote.physical_time() - now,
            MAX_CLOCK_DRIFT_MS
        )));
    }
    Ok(())
}

// ============================================================================
// Process-wide clock
// ============================================================================

static CLOCK: Mutex<HybridLogicalClock> = Mutex::new(HybridLogicalClock { timestamp: 0 });

fn with_clock<T>(f: impl FnOnce(&mut HybridLogicalClock) -> T) -> T {
    // A poisoned lock only means another thread panicked while holding it;
    // the clock value itself is always valid.
    let mut guard = CLOCK.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut guard)
}

/// Return a fresh timestamp from the process-wide clock.
///
/// Successive calls always return strictly increasing values, even when the
/// wall clock stands still or goes backwards, so operations created on this
/// device are totally ordered.
pub fn next_timestamp() -> i64 {
    with_clock(|clock| {
        clock.increment(None);
        clock.to_timestamp()
    })
}

/// Advance the process-wide clock past a timestamp seen on another device,
/// after checking it against [`MAX_CLOCK_DRIFT_MS`].
pub fn observe_remote_timestamp(timestamp: i64) -> Result<()> {
    let remote = HybridLogicalClock::from_timestamp(timestamp);
    with_clock(|clock| clock.receive(remote))
}

/// Advance the process-wide clock past every timestamp already stored in the
/// oplog, so a restarted process (or a wall clock that moved backwards) never
/// produces a timestamp lower than one it produced before.
pub fn seed_clock_from_db(conn: &Connection) -> rusqlite::Result<()> {
    let max: Option<i64> =
        conn.query_row("SELECT MAX(timestamp) FROM oplog", [], |row| row.get(0))?;
    if let Some(max) = max {
        let stored = HybridLogicalClock::from_timestamp(max);
        with_clock(|clock| {
            if stored > *clock {
                *clock = stored;
            }
        });
    }
    Ok(())
}

// ============================================================================
// Validation
// ============================================================================

/// Extract the record id an operation targets: the `id` field of its payload,
/// as a non-empty string or an integer.
pub fn record_id(op: &OplogEntry) -> Option<String> {
    match op.data.get("id")? {
        serde_json::Value::String(s) if !s.is_empty() && s.len() <= MAX_RECORD_ID_LEN => {
            Some(s.clone())
        }
        serde_json::Value::Number(n) if n.is_i64() || n.is_u64() => Some(n.to_string()),
        _ => None,
    }
}

/// Check that an operation is well formed. Returns the record id it targets.
///
/// Rules: the device id is not nil; the timestamp is positive; the table name
/// is 1 to 128 ASCII letters, digits or underscores; the op type is `create`,
/// `update` or `delete`; the payload is a JSON object of at most 64 KiB with
/// an `id` field (non-empty string of at most 256 bytes, or an integer).
pub fn validate_op(op: &OplogEntry) -> Result<String> {
    if op.device_id.is_nil() {
        return Err(AhenkError::Validation("device_id is nil".into()));
    }
    if op.timestamp <= 0 {
        return Err(AhenkError::Validation("timestamp must be positive".into()));
    }
    if op.table.is_empty()
        || op.table.len() > MAX_TABLE_NAME_LEN
        || !op
            .table
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(AhenkError::Validation(format!(
            "invalid table name {:?}",
            op.table
        )));
    }
    if !OP_TYPES.contains(&op.op_type.as_str()) {
        return Err(AhenkError::Validation(format!(
            "invalid op type {:?}",
            op.op_type
        )));
    }
    if !op.data.is_object() {
        return Err(AhenkError::Validation("data must be a JSON object".into()));
    }
    let size = serde_json::to_vec(&op.data)
        .map_err(|e| AhenkError::Serialization(e.to_string()))?
        .len();
    if size > MAX_OP_DATA_BYTES {
        return Err(AhenkError::Validation(format!(
            "data is {} bytes, limit is {}",
            size, MAX_OP_DATA_BYTES
        )));
    }
    record_id(op).ok_or_else(|| {
        AhenkError::Validation("data needs an \"id\" field (string or integer)".into())
    })
}

// ============================================================================
// Operation Application
// ============================================================================

/// The ordering key of an operation: a total order shared by all devices.
fn order_key<'a>(timestamp: i64, device_id: &'a str, op_id: &'a str) -> (i64, &'a str, &'a str) {
    (timestamp, device_id, op_id)
}

/// Look up the user a local device belongs to.
fn user_of_device(conn: &Connection, device_id: Uuid) -> rusqlite::Result<Option<String>> {
    conn.query_row(
        "SELECT user_id FROM devices WHERE device_id = ?1",
        [device_id.to_string()],
        |row| row.get(0),
    )
    .optional()
}

/// Record one already-validated operation. Returns `Some(true)` if it is the
/// new winner for its record, `Some(false)` if it lost, `None` if it was a
/// duplicate.
fn record_op(
    conn: &Connection,
    user_id: Option<&str>,
    record: &str,
    op: &OplogEntry,
) -> Result<Option<bool>> {
    let op_id = op.id.to_string();
    let exists = conn
        .prepare_cached("SELECT 1 FROM oplog WHERE id = ?1")?
        .exists([&op_id])?;
    if exists {
        return Ok(None);
    }

    let data =
        serde_json::to_string(&op.data).map_err(|e| AhenkError::Serialization(e.to_string()))?;
    let device_id = op.device_id.to_string();
    conn.execute(
        "INSERT INTO oplog (id, device_id, timestamp, table_name, op_type, data, user_id)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            op_id,
            device_id,
            op.timestamp,
            op.table,
            op.op_type,
            data,
            user_id
        ],
    )?;

    let scope = user_id.unwrap_or("");
    let current: Option<(i64, String, String)> = conn
        .query_row(
            "SELECT timestamp, device_id, op_id FROM crdt_state
             WHERE user_id = ?1 AND table_name = ?2 AND record_id = ?3",
            params![scope, op.table, record],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;

    let wins = match &current {
        None => true,
        Some((ts, dev, id)) => {
            order_key(op.timestamp, &device_id, &op_id) > order_key(*ts, dev, id)
        }
    };

    if wins {
        conn.execute(
            "INSERT INTO crdt_state (user_id, table_name, record_id, timestamp, device_id, op_id, op_type)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(user_id, table_name, record_id) DO UPDATE SET
                timestamp = excluded.timestamp,
                device_id = excluded.device_id,
                op_id = excluded.op_id,
                op_type = excluded.op_type",
            params![scope, op.table, record, op.timestamp, device_id, op_id, op.op_type],
        )?;
    }
    Ok(Some(wins))
}

/// Apply a local operation and record it in the oplog.
///
/// The operation is validated (see [`validate_op`]), stored in the oplog and
/// checked against the current winner for its record. Returns `true` if it is
/// now the winning version of the record (the normal case for a fresh local
/// write), `false` if it lost or was already recorded.
///
/// The operation is attributed to the user that owns `op.device_id` in the
/// `devices` table. Operations from a device that is not registered locally
/// are stored without a user and are never sent to any peer.
///
/// # Example
/// ```rust,no_run
/// use ahenk::{local_apply, build_oplog_entry};
/// # use rusqlite::Connection;
/// # use uuid::Uuid;
///
/// # fn example(mut conn: Connection, user_id: Uuid, device_id: Uuid) -> Result<(), Box<dyn std::error::Error>> {
/// // App creates a record in their table
/// conn.execute(
///     "INSERT INTO my_app_data (id, value) VALUES (?1, ?2)",
///     rusqlite::params!["id1", "value1"],
/// )?;
///
/// // Record operation in oplog for sync
/// let entry = build_oplog_entry(
///     device_id,
///     "my_app_data",
///     "create",
///     &serde_json::json!({"id": "id1", "value": "value1"}),
/// )?;
/// local_apply(&mut conn, &entry)?;
/// # Ok(())
/// # }
/// ```
pub fn local_apply(conn: &mut Connection, op: &OplogEntry) -> Result<bool> {
    let record = validate_op(op)?;
    let tx = conn.transaction()?;
    let user = user_of_device(&tx, op.device_id)?;
    let outcome = record_op(&tx, user.as_deref(), &record, op)?;
    tx.commit()?;
    Ok(outcome == Some(true))
}

/// Outcome of merging a batch of remote operations.
#[derive(Debug, Default, Clone)]
pub struct MergeReport {
    /// Operations that are now the winning version of their record, in the
    /// order they were merged. The app should write these into its tables
    /// (a `delete` winner means the record should be removed).
    pub applied: Vec<OplogEntry>,
    /// Operations that were already in the oplog.
    pub duplicates: usize,
    /// Operations that were stored but lost to a newer version of the record.
    pub superseded: usize,
    /// Operations rejected as malformed or too far in the future.
    pub rejected: usize,
}

/// Merge remote operations into the local database.
///
/// Each operation is validated, recorded in the oplog and resolved against the
/// current winner for its record with last-writer-wins on
/// `(timestamp, device_id, op_id)`. Malformed operations and operations more
/// than [`MAX_CLOCK_DRIFT_MS`] in the future are skipped and counted in
/// [`MergeReport::rejected`]. The whole batch is written in one transaction.
///
/// Operations are attributed to the user that owns their device locally. To
/// merge operations received from an authenticated peer, use
/// [`merge_for_user`], which attributes them to that peer's user.
///
/// # Example
/// ```rust,no_run
/// use ahenk::{merge, OplogEntry};
/// # use rusqlite::Connection;
///
/// # fn example(mut conn: Connection, remote_ops: Vec<OplogEntry>) -> Result<(), Box<dyn std::error::Error>> {
/// let report = merge(&mut conn, &remote_ops)?;
///
/// // Write only the winning versions into the app's tables
/// for op in report.applied {
///     // App-specific logic here based on op.table, op.op_type, and op.data
/// }
/// # Ok(())
/// # }
/// ```
pub fn merge(conn: &mut Connection, remote_ops: &[OplogEntry]) -> Result<MergeReport> {
    merge_inner(conn, None, remote_ops)
}

/// Merge remote operations that were received from a peer authenticated as
/// belonging to `user_id`. Every operation is stored under that user, so a
/// peer can never write into another user's data.
pub fn merge_for_user(
    conn: &mut Connection,
    user_id: Uuid,
    remote_ops: &[OplogEntry],
) -> Result<MergeReport> {
    merge_inner(conn, Some(user_id), remote_ops)
}

fn merge_inner(
    conn: &mut Connection,
    user_id: Option<Uuid>,
    remote_ops: &[OplogEntry],
) -> Result<MergeReport> {
    let mut report = MergeReport::default();
    let tx = conn.transaction()?;
    let fixed_user = user_id.map(|u| u.to_string());

    for op in remote_ops {
        let record = match validate_op(op) {
            Ok(r) => r,
            Err(_) => {
                report.rejected += 1;
                continue;
            }
        };
        if observe_remote_timestamp(op.timestamp).is_err() {
            report.rejected += 1;
            continue;
        }

        let user = match &fixed_user {
            Some(u) => Some(u.clone()),
            None => user_of_device(&tx, op.device_id)?,
        };

        match record_op(&tx, user.as_deref(), &record, op)? {
            None => report.duplicates += 1,
            Some(true) => report.applied.push(op.clone()),
            Some(false) => report.superseded += 1,
        }
    }

    tx.commit()?;
    Ok(report)
}

/// The operation currently winning for a record, if any. `user_id` is the
/// user the record belongs to (`None` for operations stored without a user).
pub fn current_winner(
    conn: &Connection,
    user_id: Option<Uuid>,
    table: &str,
    record_id: &str,
) -> Result<Option<OplogEntry>> {
    let scope = user_id.map(|u| u.to_string()).unwrap_or_default();
    let op_id: Option<String> = conn
        .query_row(
            "SELECT op_id FROM crdt_state WHERE user_id = ?1 AND table_name = ?2 AND record_id = ?3",
            params![scope, table, record_id],
            |row| row.get(0),
        )
        .optional()?;
    match op_id {
        None => Ok(None),
        Some(id) => Ok(crate::db::operations::get_oplog_entry(conn, &id)?),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn test_hlc_ordering() {
        let hlc1 = HybridLogicalClock::new(Utc::now(), 0);
        std::thread::sleep(std::time::Duration::from_millis(10));
        let hlc2 = HybridLogicalClock::now();

        assert!(hlc1 < hlc2);
    }

    #[test]
    fn test_hlc_increment() {
        let mut hlc = HybridLogicalClock::now();
        let initial = hlc.to_timestamp();

        hlc.increment(None);
        assert!(hlc.to_timestamp() > initial, "HLC must strictly advance");

        for _ in 0..5 {
            let before = hlc.to_timestamp();
            hlc.increment(None);
            assert!(hlc.to_timestamp() > before, "HLC must strictly advance");
        }

        let mut hlc1 = HybridLogicalClock::now();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let hlc2 = HybridLogicalClock::now();
        hlc1.increment(Some(hlc2));
        assert!(hlc1 > hlc2, "After sync, local HLC must be > remote");
    }

    #[test]
    fn test_hlc_roundtrip() {
        let hlc = HybridLogicalClock::now();
        let timestamp = hlc.to_timestamp();
        let hlc2 = HybridLogicalClock::from_timestamp(timestamp);

        assert_eq!(hlc, hlc2);
    }

    #[test]
    fn test_hlc_physical_time_is_preserved() {
        // The old layout truncated microseconds into 48 bits, which corrupted
        // the physical time for every current date.
        let t = Utc.with_ymd_and_hms(2026, 12, 11, 2, 0, 0).unwrap();
        let hlc = HybridLogicalClock::new(t, 7);
        assert_eq!(hlc.physical_time(), t.timestamp_millis() as u64);
        assert_eq!(hlc.counter(), 7);
        assert_eq!(hlc.to_datetime(), t);
    }

    #[test]
    fn test_hlc_stays_positive_and_monotonic_far_into_the_future() {
        // The old layout went negative in December 2027 and wrapped in 2032.
        let dates = [
            Utc.with_ymd_and_hms(2027, 12, 31, 0, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2032, 6, 9, 0, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(2100, 1, 1, 0, 0, 0).unwrap(),
            Utc.with_ymd_and_hms(3000, 1, 1, 0, 0, 0).unwrap(),
        ];
        let mut previous = HybridLogicalClock::now();
        for date in dates {
            let hlc = HybridLogicalClock::new(date, 0);
            assert!(hlc.to_timestamp() > 0, "{} must be positive", date);
            assert!(hlc > previous, "{} must sort after earlier dates", date);
            assert_eq!(hlc.to_datetime(), date);
            previous = hlc;
        }
    }

    #[test]
    fn test_hlc_counter_overflow_carries() {
        let t = Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0).unwrap();
        // A clock far in the future stands still relative to the wall clock.
        let mut hlc = HybridLogicalClock::new(t, u16::MAX);
        let before = hlc;
        hlc.increment(None);
        assert!(hlc > before);
        assert_eq!(hlc.counter(), 0);
        assert_eq!(hlc.physical_time(), before.physical_time() + 1);
    }

    #[test]
    fn test_hlc_negative_inputs_clamp() {
        assert_eq!(HybridLogicalClock::from_timestamp(-5).to_timestamp(), 0);
        let before_epoch = Utc.with_ymd_and_hms(1960, 1, 1, 0, 0, 0).unwrap();
        assert_eq!(HybridLogicalClock::new(before_epoch, 0).to_timestamp(), 0);
    }

    #[test]
    fn test_receive_rejects_far_future() {
        let mut hlc = HybridLogicalClock::now();
        let before = hlc;
        let future = HybridLogicalClock::new(Utc::now() + chrono::Duration::hours(1), 0);
        assert!(hlc.receive(future).is_err());
        assert_eq!(hlc, before, "clock must not move on rejection");

        let near = HybridLogicalClock::new(Utc::now() + chrono::Duration::seconds(30), 0);
        assert!(hlc.receive(near).is_ok());
        assert!(hlc > near);
    }

    #[test]
    fn test_next_timestamp_strictly_increases() {
        let mut last = next_timestamp();
        for _ in 0..10_000 {
            let t = next_timestamp();
            assert!(t > last);
            last = t;
        }
    }

    #[test]
    fn test_validate_op() {
        let good = OplogEntry {
            id: Uuid::new_v4(),
            device_id: Uuid::new_v4(),
            timestamp: next_timestamp(),
            table: "notes".into(),
            op_type: "update".into(),
            data: serde_json::json!({"id": "n1", "text": "hi"}),
        };
        assert_eq!(validate_op(&good).unwrap(), "n1");

        let mut bad = good.clone();
        bad.table = "notes; DROP TABLE users".into();
        assert!(validate_op(&bad).is_err());

        let mut bad = good.clone();
        bad.op_type = "truncate".into();
        assert!(validate_op(&bad).is_err());

        let mut bad = good.clone();
        bad.data = serde_json::json!({"text": "no id"});
        assert!(validate_op(&bad).is_err());

        let mut bad = good.clone();
        bad.data = serde_json::json!({"id": "x", "blob": "a".repeat(MAX_OP_DATA_BYTES)});
        assert!(validate_op(&bad).is_err());

        let mut bad = good.clone();
        bad.timestamp = -1;
        assert!(validate_op(&bad).is_err());

        let mut bad = good;
        bad.device_id = Uuid::nil();
        assert!(validate_op(&bad).is_err());
    }
}
