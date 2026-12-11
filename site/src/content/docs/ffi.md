---
title: Mobile and FFI
description: Call Ahenk from Swift, Kotlin or C through its C interface, and build it for iOS, Android and watches.
section: Guides
order: 11
changing: true
---

Ahenk builds as a static library and a shared library alongside the Rust crate, so native apps can link it directly.

## Build for a platform

The repository's Makefile wraps the cross-compiles:

```sh
make setup-targets     # rustup targets for every platform below
make build-ios         # device and simulator
make build-android     # all Android ABIs
make build-macos
make build-linux
make build-windows
make build-watchos
make build-wearos
make build-all
```

The iOS and Android targets need Xcode and the Android NDK. The libraries land under `target/<triple>/release/`.

## The C interface

```c
typedef struct DbConnection DbConnection;   // opaque

DbConnection *ahenk_initialize_database(const char *db_path);
void          ahenk_close_database(DbConnection *conn);

char *ahenk_register_user(DbConnection *conn,
                          const char *username,
                          const char *email,
                          const char *password);
char *ahenk_login_user(DbConnection *conn,
                       const char *username,
                       const char *password);

void  ahenk_free_string(char *s);
```

The repository doesn't ship a header yet; the declarations above match the exported symbols.

**Ownership.** Every `char *` Ahenk returns is a JSON string that you own. Free it with `ahenk_free_string`, never with `free`. Close each connection once with `ahenk_close_database`.

**Errors.** A `NULL` return means the call failed: a null argument, a database error, a taken username, or a wrong password. The C interface doesn't say which yet.

## From Swift

```swift
let db = ahenk_initialize_database(path)
defer { ahenk_close_database(db) }

if let raw = ahenk_login_user(db, username, password) {
    let json = String(cString: raw)
    ahenk_free_string(raw)
    let user = try JSONDecoder().decode(User.self, from: Data(json.utf8))
}
```

## From Kotlin

Load the library with JNA or write a small JNI shim. With JNA:

```kotlin
interface Ahenk : Library {
    fun ahenk_initialize_database(path: String): Pointer?
    fun ahenk_login_user(db: Pointer, username: String, password: String): Pointer?
    fun ahenk_free_string(s: Pointer)
    fun ahenk_close_database(db: Pointer)
}
val ahenk = Native.load("ahenk", Ahenk::class.java)
```

<aside class="note" data-kind="fixing">
<p>In 0.1, a string that isn't valid UTF-8 makes the call panic, and the release build aborts on panic, which closes your app. Pass only UTF-8 until the fix branch returns <code>NULL</code> instead. The returned user JSON also includes the password hash; don't log it or keep it.</p>
</aside>

## What isn't exposed yet

Only database setup, sign-up and sign-in cross the C boundary today. Logging changes, merging, pairing and sync are Rust-only. For a mobile app that needs them now, write a thin Rust wrapper in your own crate that exposes the calls you use, with UniFFI or by hand.
