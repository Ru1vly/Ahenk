---
title: Errors
description: What each kind of function returns when something goes wrong, and the messages you can match on.
section: Reference
order: 15
---

Ahenk 0.1 uses three error types depending on the layer. A single `AhenkError` everywhere is planned.

| Layer | Returns |
| --- | --- |
| Database functions (`initialize_database`, `create_*`, `get_*`, `merge`, `local_apply`) | `rusqlite::Error` |
| Account functions (`register_user`, `login_user`, `add_device_to_user`, `get_user_devices`, `build_oplog_entry`) and pairing | `String` |
| Sync functions | `String`, or `Box<dyn Error>` on `SyncManager` |

## Messages from account functions

| Message | When |
| --- | --- |
| `Username cannot be empty` | Name is empty after trimming |
| `Email cannot be empty` | Email is empty after trimming |
| `Password cannot be empty` | Password is empty or only spaces |
| `Username already exists` | Another user has this name |
| `Email already registered` | Another user has this email, compared lowercase |
| `Identifier cannot be empty` | `login_user` got an empty name or email |
| `Invalid credentials` | No such user, or the password is wrong. The two cases are deliberately the same |
| `User not found` | `add_device_to_user` got an unknown user ID |
| `Device type cannot be empty` | `add_device_to_user` got an empty type |
| `Database error: …` | Any database failure underneath, with SQLite's message |

Show your own wording to users rather than these strings; they may change.

## AhenkError

```rust
pub enum AhenkError {
    Database(rusqlite::Error),
    Validation(String),
    Auth(String),
    NotFound(String),
    Serialization(String),
    Sync(String),
    Io(std::io::Error),
    Other(String),
}

pub type Result<T> = std::result::Result<T, AhenkError>;
```

It converts from `rusqlite::Error`, `std::io::Error`, `String` and `&str`, so you can use it as your own error type and `?` the calls above into it:

```rust
fn sign_in(conn: &Connection, name: &str, pw: &str) -> ahenk::Result<User> {
    let user = ahenk::login_user(conn, name, pw)?;  // String -> AhenkError::Other
    Ok(user)
}
```

## Across the C boundary

The C functions return `NULL` on any error and don't say which. See [Mobile and FFI](/docs/ffi).
