---
title: Command line
description: ahenk-cli runs a sync daemon and lets you inspect peers, devices, the log and the database. ahenk-tui shows the same in a terminal dashboard.
section: Tools
order: 13
---

Install both tools with the `cli` feature:

```sh
cargo install --git https://github.com/Ru1vly/ahenk --features cli
```

That gives you `ahenk-cli` and `ahenk-tui`. The tools still use the project's earlier name, Nexus, for their files: everything lives in `~/.nexus/`.

## First run

```sh
ahenk-cli init --user kerem --email kerem@example.com
ahenk-cli start --daemon
ahenk-cli status --watch
```

`init` creates the config, the database and, if you pass a user, the first account. Leave out `--password` and it asks for one, which keeps it out of your shell history.

## Global options

| Option | Effect |
| --- | --- |
| `-c, --config <FILE>` | Use another config file |
| `-v, --verbose` | More output |
| `--json` | Machine-readable output |

## Commands

| Command | What it does |
| --- | --- |
| `init` | Create config, database and first user. `-p` path, `-u` user, `-e` email, `-P` password |
| `start` | Start the sync daemon. `-d` runs it in the background, `-p` picks the port (0 is any free port) |
| `stop` | Stop the daemon |
| `restart` | Stop and start again. `-d` for background |
| `status` | Show sync state. `-w` keeps it on screen, `-i` sets the refresh in seconds (default 2) |
| `sync` | Sync now. `-f` asks for everything, not only what's new |
| `peer list` | Known peers |
| `peer add <multiaddr>` | Add a peer or bootstrap node |
| `peer remove <peer-id>` | Forget a peer |
| `peer info <peer-id>` | Details for one peer |
| `device list` | This user's devices |
| `device pair` | Show a pairing QR code. `-d` device type (default `mobile`), `-n` name |
| `device authorize <code>` | Accept a pairing code |
| `device remove <device-id>` | Remove a device |
| `config list` | Show the whole config |
| `config get <section.key>` | Show one value |
| `config set <section.key> <value>` | Change one value |
| `config edit` | Open the file in your editor |
| `logs` | Show the log. `-f` follows it, `-l` sets the line count (default 50), `-L` filters by level |
| `oplog` | Show log entries. `--since <clock>`, `--device <id>`, `-l` limit (default 50) |
| `query <sql>` | Run SQL against the database, for debugging |
| `info` | Versions, paths and counts |
| `doctor` | Check the setup and point out problems |
| `export <path>` | Copy the database out |
| `import <path>` | Copy a database in. `-f` overwrites the current one |

## Files

| Path | Holds |
| --- | --- |
| `~/.nexus/config.toml` | Configuration |
| `~/.nexus/nexus.db` | The database |
| `~/.nexus/nexus.log` | The log |
| `~/.nexus/nexus.pid` | The daemon's process ID while it runs |

## Configuration keys

Keys are `section.key`, as used by `config get` and `config set`.

| Key | Default |
| --- | --- |
| `database.path` | `~/.nexus/nexus.db` |
| `database.auto_migrate` | `true` |
| `sync.enabled` | `true` |
| `sync.auto_start` | `false` |
| `sync.enable_mdns` | `true` |
| `sync.enable_relay` | `true` |
| `sync.heartbeat_interval_secs` | `10` |
| `sync.max_message_size` | `65536` |
| `network.listen_port` | `0` |
| `network.listen_address` | `0.0.0.0` |
| `logging.level` | `info` |
| `logging.format` | `pretty` |
| `logging.file` | `~/.nexus/nexus.log` |
| `logging.max_size_mb` | `100` |
| `logging.max_files` | `5` |

Bootstrap nodes and relay servers are lists, so `config set` can't change them. Add them under `[network]` with `config edit`, or with `peer add`.

<aside class="note" data-kind="warning">
<p><code>query</code> runs any SQL you give it, including <code>DELETE</code> and <code>DROP</code>. Export the database first if you're poking around.</p>
</aside>

## Terminal dashboard

`ahenk-tui` opens a full-screen view with tabs for the dashboard, peers, devices, the operation log, a SQL query box, the log viewer and help. Use it to watch a sync happen while you test your app.
