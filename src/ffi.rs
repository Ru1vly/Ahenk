//! C ABI for mobile and desktop hosts.
//!
//! Every function checks its pointers for null, never panics across the FFI
//! boundary (a panic there aborts the host process), and returns JSON that
//! never includes a password hash. Strings returned by this module must be
//! freed with [`ahenk_free_string`].

use std::ffi::{CStr, CString};
use std::os::raw::c_char;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr;

use rusqlite::Connection;

use crate::initialize_database;
use crate::models::{PublicUser, User};

/// Opaque pointer to a rusqlite Connection.
pub type DbConnection = Connection;

/// Borrow a C string as UTF-8, or `None` if it is null or not UTF-8.
///
/// # Safety
/// `s` must be null or point to a valid, null-terminated C string that
/// outlives the returned reference.
unsafe fn c_str<'a>(s: *const c_char) -> Option<&'a str> {
    if s.is_null() {
        return None;
    }
    // SAFETY: checked for null above; validity is the caller's contract.
    unsafe { CStr::from_ptr(s) }.to_str().ok()
}

/// The user as JSON for the host, without the password hash.
fn user_json(user: &User) -> *mut c_char {
    let Ok(json) = serde_json::to_string(&PublicUser::from(user)) else {
        return ptr::null_mut();
    };
    match CString::new(json) {
        Ok(s) => s.into_raw(),
        Err(_) => ptr::null_mut(),
    }
}

/// Run `f`, turning a panic into a null result instead of unwinding into C.
fn guard<T>(f: impl FnOnce() -> *mut T) -> *mut T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(ptr::null_mut())
}

/// Initializes the database and returns a pointer to the connection.
///
/// Returns null on any error.
///
/// # Safety
///
/// The caller is responsible for calling `ahenk_close_database` to free the connection.
/// The `db_path` must be null or a valid, null-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ahenk_initialize_database(db_path: *const c_char) -> *mut DbConnection {
    // SAFETY: forwarded caller contract.
    let Some(path) = (unsafe { c_str(db_path) }) else {
        return ptr::null_mut();
    };
    guard(|| match initialize_database(path) {
        Ok(conn) => Box::into_raw(Box::new(conn)),
        Err(_) => ptr::null_mut(),
    })
}

/// Closes the database connection and frees the memory.
///
/// # Safety
///
/// The `conn_ptr` must be null or a pointer returned by
/// `ahenk_initialize_database` that has not been closed yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ahenk_close_database(conn_ptr: *mut DbConnection) {
    if !conn_ptr.is_null() {
        // SAFETY: the pointer came from Box::into_raw (caller contract).
        drop(unsafe { Box::from_raw(conn_ptr) });
    }
}

/// Registers a new user. Returns the user as JSON (without the password
/// hash), or null on error.
///
/// # Safety
///
/// The `conn_ptr` must be null or a valid pointer to a `DbConnection`.
/// The `username`, `email`, and `password` must be null or valid,
/// null-terminated C strings.
/// The caller is responsible for calling `ahenk_free_string` on the returned pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ahenk_register_user(
    conn_ptr: *mut DbConnection,
    username: *const c_char,
    email: *const c_char,
    password: *const c_char,
) -> *mut c_char {
    if conn_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: non-null and valid per the caller contract.
    let conn = unsafe { &*conn_ptr };
    // SAFETY: forwarded caller contract.
    let (Some(username), Some(email), Some(password)) =
        (unsafe { (c_str(username), c_str(email), c_str(password)) })
    else {
        return ptr::null_mut();
    };

    guard(|| {
        match crate::logic::register_user(
            conn,
            username.to_string(),
            email.to_string(),
            password.to_string(),
        ) {
            Ok(user) => user_json(&user),
            Err(_) => ptr::null_mut(),
        }
    })
}

/// Frees a string that was allocated by Rust.
///
/// # Safety
///
/// The `s_ptr` must be null or a pointer returned by this library that has
/// not been freed yet.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ahenk_free_string(s_ptr: *mut c_char) {
    if !s_ptr.is_null() {
        // SAFETY: the pointer came from CString::into_raw (caller contract).
        drop(unsafe { CString::from_raw(s_ptr) });
    }
}

/// Logs in a user. Returns the user as JSON (without the password hash), or
/// null if the credentials are wrong or on error.
///
/// # Safety
///
/// The `conn_ptr` must be null or a valid pointer to a `DbConnection`.
/// The `username` and `password` must be null or valid, null-terminated C strings.
/// The caller is responsible for calling `ahenk_free_string` on the returned pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ahenk_login_user(
    conn_ptr: *mut DbConnection,
    username: *const c_char,
    password: *const c_char,
) -> *mut c_char {
    if conn_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: non-null and valid per the caller contract.
    let conn = unsafe { &*conn_ptr };
    // SAFETY: forwarded caller contract.
    let (Some(username), Some(password)) = (unsafe { (c_str(username), c_str(password)) }) else {
        return ptr::null_mut();
    };

    guard(
        || match crate::logic::login_user(conn, username, password) {
            Ok(user) => user_json(&user),
            Err(_) => ptr::null_mut(),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn null_arguments_return_null() {
        unsafe {
            assert!(ahenk_initialize_database(ptr::null()).is_null());
            let path = CString::new(":memory:").unwrap();
            let conn = ahenk_initialize_database(path.as_ptr());
            assert!(!conn.is_null());
            assert!(ahenk_register_user(conn, ptr::null(), ptr::null(), ptr::null()).is_null());
            assert!(ahenk_login_user(conn, ptr::null(), ptr::null()).is_null());
            ahenk_close_database(conn);
        }
    }

    #[test]
    fn returned_user_has_no_password_hash() {
        unsafe {
            let path = CString::new(":memory:").unwrap();
            let conn = ahenk_initialize_database(path.as_ptr());
            let name = CString::new("alice").unwrap();
            let mail = CString::new("alice@example.com").unwrap();
            let pass = CString::new("correct-horse-battery").unwrap();
            let out = ahenk_register_user(conn, name.as_ptr(), mail.as_ptr(), pass.as_ptr());
            assert!(!out.is_null());
            let json = CStr::from_ptr(out).to_str().unwrap().to_string();
            ahenk_free_string(out);
            assert!(json.contains("alice"));
            assert!(!json.contains("password"));
            assert!(!json.contains("argon2"));

            let out = ahenk_login_user(conn, name.as_ptr(), pass.as_ptr());
            assert!(!out.is_null());
            ahenk_free_string(out);
            let wrong = CString::new("wrong-password").unwrap();
            assert!(ahenk_login_user(conn, name.as_ptr(), wrong.as_ptr()).is_null());
            ahenk_close_database(conn);
        }
    }
}
