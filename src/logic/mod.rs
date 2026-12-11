//! Business logic for ahenk synchronization infrastructure.
//!
//! This module provides high-level functions for:
//! - User registration and authentication
//! - Device management and authorization
//! - P2P synchronization (see sync module)
//! - Sync orchestration (see sync_manager module)
//!
//! # TODO: Error Handling Migration
//! Currently this module uses `Result<T, String>` for error handling.
//! Should be migrated to `Result<T, AhenkError>` for better error categorization
//! and consistent error handling across the crate.

pub mod pairing;
pub mod sync;
pub mod sync_manager;

use crate::crdt;
use crate::db::operations;
use crate::models::{Device, OplogEntry, User};
use argon2::password_hash::{rand_core::OsRng, SaltString};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use chrono::Utc;
use rusqlite::Connection;
use serde::Serialize;
use uuid::Uuid;

/// Helper function to build an oplog entry for CRDT synchronization.
///
/// The timestamp comes from the process-wide hybrid logical clock, so entries
/// built on this device are strictly ordered. `value` must serialize to a JSON
/// object with an `id` field (see [`crate::crdt::validate_op`]).
pub fn build_oplog_entry<T: Serialize>(
    device_id: Uuid,
    table: &str,
    op_type: &str,
    value: &T,
) -> Result<OplogEntry, String> {
    let data = serde_json::to_value(value)
        .map_err(|e| format!("Failed to serialize {} payload: {}", table, e))?;

    Ok(OplogEntry {
        id: Uuid::new_v4(),
        device_id,
        timestamp: crdt::next_timestamp(),
        table: table.to_string(),
        op_type: op_type.to_string(),
        data,
    })
}

// ============================================================================
// User Management
// ============================================================================

/// Minimum password length in characters.
pub const MIN_PASSWORD_LEN: usize = 8;
/// Maximum password length in bytes (bounds the work Argon2 is asked to do).
pub const MAX_PASSWORD_LEN: usize = 1024;
/// Maximum username length in characters.
pub const MAX_USERNAME_LEN: usize = 64;
/// Maximum email length in bytes.
pub const MAX_EMAIL_LEN: usize = 254;
/// Maximum device type length in characters.
pub const MAX_DEVICE_TYPE_LEN: usize = 32;

fn validate_password(password: &str) -> Result<(), String> {
    if password.trim().is_empty() {
        return Err("Password cannot be empty".to_string());
    }
    if password.chars().count() < MIN_PASSWORD_LEN {
        return Err(format!(
            "Password must be at least {} characters",
            MIN_PASSWORD_LEN
        ));
    }
    if password.len() > MAX_PASSWORD_LEN {
        return Err(format!(
            "Password must be at most {} bytes",
            MAX_PASSWORD_LEN
        ));
    }
    Ok(())
}

/// A valid Argon2 hash of a random password, checked when a login names an
/// unknown user so that the response time does not reveal whether it exists.
fn dummy_password_hash() -> &'static str {
    use std::sync::OnceLock;
    static HASH: OnceLock<String> = OnceLock::new();
    HASH.get_or_init(|| {
        let salt = SaltString::generate(&mut OsRng);
        Argon2::default()
            .hash_password(Uuid::new_v4().as_bytes(), &salt)
            .map(|h| h.to_string())
            .unwrap_or_default()
    })
}

/// Registers a new user after validating uniqueness and hashing their password.
///
/// # Arguments
/// * `conn` - Database connection
/// * `user_name` - Username (must be unique)
/// * `user_mail` - Email address (must be unique)
/// * `password` - Plain text password (will be hashed with Argon2)
///
/// # Returns
/// * `Ok(User)` - The created user
/// * `Err(String)` - Validation or database error
pub fn register_user(
    conn: &Connection,
    user_name: String,
    user_mail: String,
    password: String,
) -> Result<User, String> {
    // Validate inputs
    let normalized_name = user_name.trim();
    if normalized_name.is_empty() {
        return Err("Username cannot be empty".to_string());
    }
    if normalized_name.chars().count() > MAX_USERNAME_LEN
        || normalized_name.chars().any(|c| c.is_control())
    {
        return Err(format!(
            "Username must be at most {} characters with no control characters",
            MAX_USERNAME_LEN
        ));
    }

    let normalized_mail = user_mail.trim().to_lowercase();
    if normalized_mail.is_empty() {
        return Err("Email cannot be empty".to_string());
    }
    if normalized_mail.len() > MAX_EMAIL_LEN
        || normalized_mail
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        || !matches!(normalized_mail.split_once('@'), Some((local, domain)) if !local.is_empty() && !domain.is_empty())
    {
        return Err("Email address is not valid".to_string());
    }

    validate_password(&password)?;

    // Check for existing user
    if operations::get_user_by_name(conn, normalized_name)
        .map_err(|e| format!("Database error: {}", e))?
        .is_some()
    {
        return Err("Username already exists".to_string());
    }

    if operations::get_user_by_mail(conn, &normalized_mail)
        .map_err(|e| format!("Database error: {}", e))?
        .is_some()
    {
        return Err("Email already registered".to_string());
    }

    // Hash password with Argon2
    let salt = SaltString::generate(&mut OsRng);
    let password_hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|e| format!("Password hashing failed: {}", e))?
        .to_string();

    // Create user
    let new_user = User {
        user_id: Uuid::new_v4(),
        user_name: normalized_name.to_string(),
        user_password_hash: password_hash,
        user_mail: normalized_mail,
        created_at: Utc::now(),
    };

    operations::create_user(conn, &new_user)
        .map_err(|e| format!("Failed to create user: {}", e))?;

    Ok(new_user)
}

/// Validates credentials using Argon2 and returns the matching user record.
///
/// # Arguments
/// * `conn` - Database connection
/// * `identifier` - Username or email
/// * `password` - Plain text password
///
/// # Returns
/// * `Ok(User)` - The authenticated user
/// * `Err(String)` - Authentication failed or database error
pub fn login_user(conn: &Connection, identifier: &str, password: &str) -> Result<User, String> {
    let trimmed_identifier = identifier.trim();
    if trimmed_identifier.is_empty() {
        return Err("Identifier cannot be empty".to_string());
    }

    if password.is_empty() {
        return Err("Password cannot be empty".to_string());
    }
    if password.len() > MAX_PASSWORD_LEN {
        return Err("Invalid credentials".to_string());
    }

    // Try username first, then email
    let user = match operations::get_user_by_name(conn, trimmed_identifier)
        .map_err(|e| format!("Database error: {}", e))?
    {
        Some(user) => Some(user),
        None => operations::get_user_by_mail(conn, &trimmed_identifier.to_lowercase())
            .map_err(|e| format!("Database error: {}", e))?,
    };

    // Always run one Argon2 verification, against a dummy hash when the user
    // does not exist, so timing does not reveal which accounts exist.
    let stored_hash = user
        .as_ref()
        .map(|u| u.user_password_hash.as_str())
        .unwrap_or_else(|| dummy_password_hash());
    let verified = PasswordHash::new(stored_hash)
        .map(|parsed| {
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        })
        .unwrap_or(false);

    match user {
        Some(user) if verified => Ok(user),
        _ => Err("Invalid credentials".to_string()),
    }
}

// ============================================================================
// Device Management
// ============================================================================

/// Associates a new device with an existing user.
///
/// # Arguments
/// * `conn` - Database connection
/// * `user_id` - User UUID
/// * `device_type` - Device type (e.g., "ios", "android", "desktop")
/// * `push_token` - Optional push notification token
///
/// # Returns
/// * `Ok(Device)` - The created device
/// * `Err(String)` - Validation or database error
pub fn add_device_to_user(
    conn: &Connection,
    user_id: Uuid,
    device_type: String,
    push_token: Option<String>,
) -> Result<Device, String> {
    // Verify user exists
    operations::get_user(conn, user_id)
        .map_err(|e| format!("Database error: {}", e))?
        .ok_or_else(|| "User not found".to_string())?;

    // Validate device type
    let trimmed_type = device_type.trim();
    if trimmed_type.is_empty() {
        return Err("Device type cannot be empty".to_string());
    }
    if trimmed_type.chars().count() > MAX_DEVICE_TYPE_LEN
        || trimmed_type.chars().any(|c| c.is_control())
    {
        return Err(format!(
            "Device type must be at most {} characters",
            MAX_DEVICE_TYPE_LEN
        ));
    }

    // Normalize push token
    let normalized_push_token = push_token.and_then(|token| {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });

    // Create device
    let new_device = Device {
        device_id: Uuid::new_v4(),
        user_id,
        device_type: trimmed_type.to_string(),
        push_token: normalized_push_token,
        last_seen: Some(Utc::now()),
    };

    operations::create_device(conn, &new_device)
        .map_err(|e| format!("Failed to create device: {}", e))?;

    Ok(new_device)
}

/// Retrieves all devices currently associated with the user.
///
/// # Arguments
/// * `conn` - Database connection
/// * `user_id` - User UUID
///
/// # Returns
/// * `Ok(Vec<Device>)` - List of devices
/// * `Err(String)` - Database error
pub fn get_user_devices(conn: &Connection, user_id: Uuid) -> Result<Vec<Device>, String> {
    operations::get_devices_by_user_id(conn, user_id).map_err(|e| format!("Database error: {}", e))
}
