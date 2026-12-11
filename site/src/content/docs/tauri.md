---
title: Tauri apps
description: Ready-made Tauri commands and events for sign-up, sign-in and sync status.
section: Guides
order: 10
changing: true
---

With the `tauri-api` feature, Ahenk ships Tauri commands you can register directly, and `SyncManager` emits events your frontend can listen to.

```toml
[dependencies]
ahenk = { git = "https://github.com/Ru1vly/ahenk", features = ["tauri-api"] }
```

<aside class="note" data-kind="fixing">
<p>The <code>tauri-api</code> feature doesn't build in 0.1: the commands reach into private fields and miss an import for emitting events. The fix branch makes it compile. The shape below is what the feature is meant to provide.</p>
</aside>

## Register the commands

```rust
use std::sync::{Arc, Mutex};
use ahenk::tauri_api::*;  // DbConnection and the ahenk_* commands

fn main() {
    tauri::Builder::default()
        .setup(|app| {
            let conn = ahenk::initialize_database("app.db")?;
            app.manage(DbConnection(Mutex::new(conn)));

            // Build a SyncManager with app.handle().clone() and manage it too:
            // app.manage(Arc::new(Mutex::new(sync_manager)));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            ahenk_register_user,
            ahenk_login_user,
            ahenk_get_sync_status,
            ahenk_request_sync,
            ahenk_set_online_status,
            ahenk_sync_pending_changes,
        ])
        .run(tauri::generate_context!())
        .expect("error while running app");
}
```

## Commands

| Command | Arguments | Returns |
| --- | --- | --- |
| `ahenk_register_user` | `username`, `email`, `password` | The new `User` |
| `ahenk_login_user` | `username` (or email), `password` | The `User` |
| `ahenk_get_sync_status` | none | `[isSyncing, lastSyncTime, peers, pendingCount, isOnline]` |
| `ahenk_request_sync` | `userId` | nothing; asks peers for new entries |
| `ahenk_set_online_status` | `isOnline` | nothing; going online sends the queue |
| `ahenk_sync_pending_changes` | none | nothing; sends the queue now |

From the frontend:

```ts
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

const user = await invoke("ahenk_login_user", { username: "kerem", password });

await listen("sync-status-update", (e) => {
  // { is_syncing, last_sync_time, connected_peers }
  console.log(e.payload);
});

await listen("pending-changes-update", (e) => {
  // { pendingCount }
  console.log(e.payload);
});
```

## Things to know

- The returned `User` includes `user_password_hash`. Drop it before storing the user in frontend state.
- `SyncManager` sits behind a `std::sync::Mutex`. Run its event loop on its own task and keep each lock short; don't hold the lock across an `await`.
- Give the app a stable device ID. The integration leaves this as a TODO, so store the device's ID and keypair on first launch and load them after.
