---
title: Installation
description: Add Ahenk to a Rust project, pick its features, and install the command-line tool.
section: Start
order: 2
---

## Requirements

- **Rust 1.82 or newer.** The crate uses the 2021 edition; its C interface uses `#[unsafe(no_mangle)]`, which needs 1.82. The project README still mentions nightly; stable 1.82 or newer should be enough.
- **SQLite 3 on the system.** Ahenk uses `rusqlite` without the `bundled` feature, so it links the system's SQLite library.
- **A Tokio runtime** if you use the networking layer. The swarm is built on libp2p's Tokio transport.

Installing SQLite's development files:

```bash
# Debian, Ubuntu
sudo apt install libsqlite3-dev

# Fedora
sudo dnf install sqlite-devel

# macOS ships SQLite. With Homebrew:
brew install sqlite
```

## Add the crate

Ahenk is not on crates.io yet. Add it from GitHub:

```toml
[dependencies]
ahenk = { git = "https://github.com/Ru1vly/ahenk" }
```

Pin it to a commit while the 0.1 fixes are landing, so a push to `main` doesn't change your build:

```toml
[dependencies]
ahenk = { git = "https://github.com/Ru1vly/ahenk", rev = "<commit>" }
```

You will usually also want `uuid`, `serde_json` and `rusqlite` in your own `Cargo.toml`, since Ahenk's functions take and return their types.

## Features

| Feature | Adds | Turn on when |
| --- | --- | --- |
| *(none)* | The library: database, users, devices, log, clock, pairing, sync | Always |
| `cli` | The `ahenk-cli` and `ahenk-tui` binaries and their dependencies | You want the command-line tool |
| `tauri-api` | Tauri command handlers and sync events | You are building a Tauri app |

```toml
ahenk = { git = "https://github.com/Ru1vly/ahenk", features = ["tauri-api"] }
```

## Install the command-line tool

```bash
cargo install --git https://github.com/Ru1vly/ahenk --features cli
```

This installs two binaries: `ahenk-cli` for scripting and `ahenk-tui` for an interactive terminal view. Check it worked:

```bash
ahenk-cli --version
ahenk-cli doctor
```

## Build from source

```bash
git clone https://github.com/Ru1vly/ahenk
cd ahenk
cargo test
cargo doc --open   # API docs for your local copy
```

Cross-compiling for phones, watches and desktops has its own page: [Mobile and FFI](/docs/ffi).
