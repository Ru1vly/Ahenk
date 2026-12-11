use crate::cli::config::Config;
use crate::cli::control::{self, ControlRequest, ControlResponse};
use crate::cli::daemon as daemon_utils;
use crate::cli::errors::{CliError, CliResult};
use crate::cli::output;
use crate::db::operations::initialize_database;
use crate::logic::sync::{load_or_create_keypair, P2PConfig};
use crate::logic::sync_manager::SyncManager;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub async fn start(
    daemon: bool,
    port: u16,
    config_path: Option<&str>,
    config: &Config,
) -> CliResult<()> {
    let pid_file = Config::pid_file();

    // Check if already running
    if daemon_utils::is_running(&pid_file) {
        return Err(CliError::DaemonError(
            "Daemon is already running".to_string(),
        ));
    }

    // Check if user is configured
    let _user_config = config.user.as_ref().ok_or_else(|| {
        CliError::ConfigError("User not configured. Run 'ahenk-cli init' first.".to_string())
    })?;

    let _device_config = config.device.as_ref().ok_or_else(|| {
        CliError::ConfigError("Device not configured. Run 'ahenk-cli init' first.".to_string())
    })?;

    if daemon {
        output::step("Starting daemon in background mode");

        #[cfg(unix)]
        {
            let pid = daemon_utils::daemonize(&pid_file, port, config_path)?;
            output::success(&format!("Daemon started (PID: {})", pid));
        }

        #[cfg(not(unix))]
        {
            return Err(CliError::DaemonError(
                "Daemon mode is only supported on Unix-like systems. Run in foreground mode."
                    .to_string(),
            ));
        }
    } else {
        output::step("Starting sync in foreground mode");

        // Write PID file
        let pid = std::process::id() as i32;
        daemon_utils::write_pid(&pid_file, pid)?;

        // Setup Ctrl+C handler
        let pid_file_clone = pid_file.clone();
        ctrlc::set_handler(move || {
            output::info("Received shutdown signal, cleaning up...");
            daemon_utils::remove_pid_file(&pid_file_clone).ok();
            std::process::exit(0);
        })
        .map_err(|e| CliError::DaemonError(format!("Failed to set Ctrl+C handler: {}", e)))?;

        output::success("Sync started (press Ctrl+C to stop)");

        // Run sync loop
        run_sync_loop(port, config).await?;
    }

    Ok(())
}

async fn run_sync_loop(port: u16, config: &Config) -> CliResult<()> {
    let user_config = config.user.as_ref().unwrap();
    let device_config = config.device.as_ref().unwrap();

    // Parse UUIDs
    let user_id = uuid::Uuid::parse_str(&user_config.id)
        .map_err(|_| CliError::ConfigError("Invalid user ID".to_string()))?;
    let device_id = uuid::Uuid::parse_str(&device_config.id)
        .map_err(|_| CliError::ConfigError("Invalid device ID".to_string()))?;

    // Initialize database connection
    let db_path = config.db_path();
    let conn = initialize_database(&db_path).map_err(|e| CliError::DatabaseError(e.to_string()))?;
    let conn = Arc::new(Mutex::new(conn));

    // Load this device's long-term identity key (created on first start)
    let keypair = load_or_create_keypair(&Config::device_key_path())
        .map_err(|e| CliError::ConfigError(format!("Failed to load device key: {}", e)))?;
    log::info!("Peer ID: {}", libp2p::PeerId::from(keypair.public()));

    // Create P2P config
    let p2p_config = P2PConfig {
        enable_mdns: config.sync.enable_mdns,
        enable_relay: config.sync.enable_relay,
        bootstrap_nodes: config.network.bootstrap_nodes.clone(),
        relay_servers: config.network.relay_servers.clone(),
        heartbeat_interval: Duration::from_secs(config.sync.heartbeat_interval_secs),
        max_message_size: config.sync.max_message_size,
    };

    // Create sync manager
    let mut sync_manager = SyncManager::new(keypair, user_id, device_id, conn.clone(), p2p_config)
        .map_err(|e| CliError::SyncError(format!("Failed to create sync manager: {}", e)))?;

    // Start listening
    let listen_addr = format!("/ip4/{}/tcp/{}", config.network.listen_address, port);
    let multiaddr = listen_addr
        .parse()
        .map_err(|e| CliError::ConfigError(format!("Invalid listen address: {}", e)))?;
    sync_manager
        .listen_on(multiaddr)
        .map_err(|e| CliError::SyncError(format!("Failed to start listening: {}", e)))?;

    log::info!("Listening on {}", listen_addr);

    // Connect to bootstrap nodes and relay servers
    if !config.network.bootstrap_nodes.is_empty() || !config.network.relay_servers.is_empty() {
        sync_manager
            .connect_to_network(
                &config.network.bootstrap_nodes,
                &config.network.relay_servers,
            )
            .map_err(|e| CliError::SyncError(format!("Failed to connect to network: {}", e)))?;
    }

    // Local control socket for `ahenk-cli status` and `ahenk-cli sync`
    #[cfg(unix)]
    let socket = {
        let path = Config::control_socket_path();
        let listener = control::bind(&path).await?;
        let handle = sync_manager.handle();
        let serve_path = path.clone();
        tokio::spawn(async move { control::serve(listener, &serve_path, handle).await });
        path
    };

    log::info!("Sync manager initialized and running");

    // Main event loop: handles network events and pulls from paired devices
    // every heartbeat, until a shutdown request arrives.
    let result = sync_manager
        .run()
        .await
        .map_err(|e| CliError::SyncError(e.to_string()));

    #[cfg(unix)]
    let _ = std::fs::remove_file(&socket);
    daemon_utils::remove_pid_file(&Config::pid_file()).ok();
    result
}

pub async fn stop(_config: &Config) -> CliResult<()> {
    let pid_file = Config::pid_file();

    output::step("Stopping daemon");

    // Ask the daemon to stop cleanly; fall back to a signal.
    let asked = matches!(
        control::request(&Config::control_socket_path(), &ControlRequest::Shutdown).await,
        Ok(ControlResponse::ShuttingDown)
    );
    if asked {
        for _ in 0..50 {
            if !daemon_utils::is_running(&pid_file) {
                output::success("Daemon stopped");
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    daemon_utils::stop_daemon(&pid_file)?;

    output::success("Daemon stopped");

    Ok(())
}

pub async fn restart(daemon: bool, config: &Config) -> CliResult<()> {
    let pid_file = Config::pid_file();

    // Stop if running
    if daemon_utils::is_running(&pid_file) {
        output::step("Stopping existing daemon");
        daemon_utils::stop_daemon(&pid_file)?;
        output::success("Daemon stopped");
    }

    // Wait a moment
    tokio::time::sleep(Duration::from_secs(1)).await;

    // Start again
    start(daemon, config.network.listen_port, None, config).await?;

    Ok(())
}

pub async fn status(watch: bool, interval: u64, json: bool, config: &Config) -> CliResult<()> {
    let pid_file = Config::pid_file();

    if watch {
        // Watch mode - continuous monitoring
        loop {
            print_status(json, config, &pid_file).await?;

            if !json {
                // Clear screen on next iteration
                print!("\x1B[2J\x1B[1;1H");
            }

            tokio::time::sleep(Duration::from_secs(interval)).await;
        }
    } else {
        // Single status check
        print_status(json, config, &pid_file).await?;
    }

    Ok(())
}

/// Live status from the running daemon, if it answers.
async fn live_status() -> Option<crate::logic::sync_manager::SyncStatus> {
    match control::request(&Config::control_socket_path(), &ControlRequest::Status).await {
        Ok(ControlResponse::Status { status }) => Some(status),
        _ => None,
    }
}

async fn print_status(json: bool, config: &Config, pid_file: &std::path::Path) -> CliResult<()> {
    let is_running = daemon_utils::is_running(pid_file);
    let live = if is_running {
        live_status().await
    } else {
        None
    };

    if json {
        let status = serde_json::json!({
            "status": if is_running { "running" } else { "stopped" },
            "pid": if is_running { daemon_utils::get_pid(pid_file).ok() } else { None },
            "uptime_seconds": if is_running { daemon_utils::get_uptime(pid_file).ok() } else { None },
            "database": config.db_path(),
            "sync_enabled": config.sync.enabled,
            "sync": live,
        });
        output::json(&status);
    } else {
        let status_text = if is_running { "Running" } else { "Stopped" };
        let uptime_text = if is_running {
            daemon_utils::get_uptime(pid_file)
                .map(daemon_utils::format_uptime)
                .unwrap_or_else(|_| "Unknown".to_string())
        } else {
            "N/A".to_string()
        };

        let pid_text = if is_running {
            daemon_utils::get_pid(pid_file)
                .map(|p| p.to_string())
                .unwrap_or_else(|_| "Unknown".to_string())
        } else {
            "N/A".to_string()
        };

        let db_path = config.db_path();
        let mut rows = vec![
            ("Status", status_text.to_string()),
            ("PID", pid_text),
            ("Uptime", uptime_text),
            ("Database", db_path),
            (
                "Sync Enabled",
                if config.sync.enabled { "Yes" } else { "No" }.to_string(),
            ),
        ];
        if let Some(live) = &live {
            rows.push(("Peer ID", live.peer_id.clone()));
            rows.push(("Listening", live.listen_addrs.join(", ")));
            rows.push((
                "Paired devices online",
                live.connected_peers.len().to_string(),
            ));
            rows.push((
                "Last sync",
                live.last_sync_time
                    .map(|t| {
                        t.with_timezone(&chrono::Local)
                            .format("%Y-%m-%d %H:%M:%S")
                            .to_string()
                    })
                    .unwrap_or_else(|| "Never".to_string()),
            ));
            rows.push(("Pending changes", live.pending_changes.to_string()));
        } else if is_running {
            rows.push(("Live status", "Daemon did not answer".to_string()));
        }
        let rows: Vec<(&str, &str)> = rows.iter().map(|(k, v)| (*k, v.as_str())).collect();
        output::print_box("Nexus Sync Status", rows);
    }

    Ok(())
}
