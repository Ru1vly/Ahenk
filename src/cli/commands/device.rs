use crate::cli::config::{Config, DeviceConfig, UserConfig};
use crate::cli::errors::{CliError, CliResult};
use crate::cli::output;
use crate::db::operations::{delete_device, get_devices_by_user_id, initialize_database};
use crate::logic::pairing::{pair_with_authorizer, PairingHost};
use crate::logic::sync::load_or_create_keypair;
use crate::NewDeviceWorkflow;

/// How long a pairing code made by the CLI stays valid.
const PAIRING_CODE_MINUTES: u64 = 5;

/// Detect the current device type based on platform
fn detect_device_type() -> String {
    #[cfg(target_os = "android")]
    return "phone".to_string();

    #[cfg(target_os = "ios")]
    return "phone".to_string();

    #[cfg(target_os = "macos")]
    return "desktop".to_string();

    #[cfg(target_os = "windows")]
    return "desktop".to_string();

    #[cfg(target_os = "linux")]
    return "desktop".to_string();

    #[cfg(not(any(
        target_os = "android",
        target_os = "ios",
        target_os = "macos",
        target_os = "windows",
        target_os = "linux"
    )))]
    return "unknown".to_string();
}

pub async fn list(json: bool, config: &Config) -> CliResult<()> {
    let user_config = config
        .user
        .as_ref()
        .ok_or_else(|| CliError::ConfigError("User not configured".to_string()))?;

    let user_id = uuid::Uuid::parse_str(&user_config.id)
        .map_err(|_| CliError::ConfigError("Invalid user ID".to_string()))?;

    let db_path = config.db_path();
    let conn = initialize_database(&db_path).map_err(|e| CliError::DatabaseError(e.to_string()))?;

    let devices = get_devices_by_user_id(&conn, user_id)
        .map_err(|e| CliError::DatabaseError(e.to_string()))?;

    if json {
        let devices_json: Vec<_> = devices
            .iter()
            .map(|d| {
                serde_json::json!({
                    "device_id": d.device_id.to_string(),
                    "device_type": d.device_type,
                    "last_seen": d.last_seen,
                })
            })
            .collect();
        output::json(&serde_json::json!(devices_json));
    } else {
        if devices.is_empty() {
            output::info("No devices found");
            return Ok(());
        }

        let mut table = output::create_table(vec!["Device ID", "Type", "Last Seen"]);

        for device in devices {
            table.add_row(prettytable::Row::new(vec![
                prettytable::Cell::new(&device.device_id.to_string()),
                prettytable::Cell::new(&device.device_type),
                prettytable::Cell::new(
                    &device
                        .last_seen
                        .map(|t| t.to_string())
                        .unwrap_or_else(|| "Never".to_string()),
                ),
            ]));
        }

        table.printstd();
    }

    Ok(())
}

pub async fn pair(address: Option<&str>, timeout_secs: u64, config: &Config) -> CliResult<()> {
    let user_config = config.user.as_ref().ok_or_else(|| {
        CliError::ConfigError("User not configured. Run 'ahenk-cli init' first".to_string())
    })?;
    let user_id = uuid::Uuid::parse_str(&user_config.id)
        .map_err(|_| CliError::ConfigError("Invalid user ID".to_string()))?;
    let device_id = config
        .device
        .as_ref()
        .and_then(|d| uuid::Uuid::parse_str(&d.id).ok())
        .ok_or_else(|| CliError::ConfigError("Device ID not configured".to_string()))?;
    let address = address
        .map(|a| {
            a.parse::<libp2p::Multiaddr>()
                .map_err(|_| CliError::ValidationError(format!("Invalid address: {}", a)))
        })
        .transpose()?;

    // This device's long-term identity key; the new device will trust it
    let keypair = load_or_create_keypair(&Config::device_key_path())
        .map_err(|e| CliError::ConfigError(format!("Failed to load device key: {}", e)))?;

    let db_path = config.db_path();
    let conn = initialize_database(&db_path).map_err(|e| CliError::DatabaseError(e.to_string()))?;

    // Listen on a free port so pairing works while the sync daemon runs
    let listen = format!("/ip4/{}/tcp/0", config.network.listen_address)
        .parse()
        .map_err(|_| {
            CliError::ConfigError(format!(
                "Invalid listen address: {}",
                config.network.listen_address
            ))
        })?;
    output::step("Waiting for a device to pair");
    let mut host = PairingHost::start(keypair, listen)
        .await
        .map_err(CliError::SyncError)?;
    let qr_data = host
        .create_qr_code(user_id, device_id, address)
        .map_err(|e| CliError::AuthError(format!("Failed to create pairing code: {}", e)))?;

    #[cfg(feature = "cli")]
    {
        output::info("Scan this code on the new device, or copy the text below it:\n");
        if let Err(e) = qr2term::print_qr(&qr_data) {
            output::warning(&format!("Could not display QR code: {}", e));
        }
    }
    println!("{}", qr_data);
    println!();
    output::info("On the new device run: ahenk-cli device authorize '<code>'");
    output::info(&format!(
        "The code works once and expires in {} minutes",
        PAIRING_CODE_MINUTES
    ));

    let wait = std::time::Duration::from_secs(timeout_secs.min(PAIRING_CODE_MINUTES * 60));
    let paired = host
        .wait_for_device(&conn, wait)
        .await
        .map_err(CliError::AuthError)?;

    output::success(&format!(
        "Paired {} ({}), device {}",
        paired.device_name, paired.device_type, paired.device_id
    ));
    output::info("The two devices sync with each other whenever both run the sync daemon");
    Ok(())
}

pub async fn authorize(
    code: &str,
    name: Option<&str>,
    device_type: Option<&str>,
    config_path: Option<&str>,
    config: &Config,
) -> CliResult<()> {
    let code = if code == "-" {
        let mut buf = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)?;
        buf
    } else {
        code.to_string()
    };
    let challenge = NewDeviceWorkflow::scan_qr_code(code.trim())
        .map_err(|e| CliError::AuthError(format!("This is not a valid pairing code: {}", e)))?;

    if let Some(user) = &config.user {
        if user.id != challenge.user_id.to_string() {
            return Err(CliError::ConfigError(format!(
                "This device is already set up for another account ({}). \
                 Use a separate config with --config to join a different one",
                user.id
            )));
        }
    }

    let device_type = device_type
        .map(str::to_string)
        .unwrap_or_else(detect_device_type);
    let device_name = name.map(str::to_string).unwrap_or_else(|| {
        hostname::get()
            .ok()
            .and_then(|h| h.into_string().ok())
            .unwrap_or_else(|| "ahenk-device".to_string())
    });

    let keypair = load_or_create_keypair(&Config::device_key_path())
        .map_err(|e| CliError::ConfigError(format!("Failed to load device key: {}", e)))?;
    let db_path = config.db_path();
    if let Some(parent) = std::path::Path::new(&db_path).parent() {
        std::fs::create_dir_all(parent)?;
    }
    let conn = initialize_database(&db_path).map_err(|e| CliError::DatabaseError(e.to_string()))?;

    output::step(&format!(
        "Contacting {} at {}",
        challenge.authorizer_peer_id, challenge.authorizer_address
    ));
    let (response, _authorizer) = pair_with_authorizer(
        &conn,
        &keypair,
        &challenge,
        device_type.clone(),
        device_name.clone(),
        std::time::Duration::from_secs(60),
    )
    .await
    .map_err(CliError::AuthError)?;

    let mut config = config.clone();
    if config.user.is_none() {
        config.user = Some(UserConfig {
            id: challenge.user_id.to_string(),
            name: String::new(),
            email: String::new(),
        });
    }
    config.device = Some(DeviceConfig {
        id: response.requesting_device_id.to_string(),
        device_type,
        name: device_name.clone(),
    });
    config.save(config_path)?;

    output::success(&format!(
        "{} joined the account as device {}",
        device_name, response.requesting_device_id
    ));
    output::info("Start syncing with: ahenk-cli start --daemon");
    Ok(())
}

pub async fn remove(device_id: &str, config: &Config) -> CliResult<()> {
    output::step(&format!("Removing device: {}", device_id));

    let device_uuid = uuid::Uuid::parse_str(device_id)
        .map_err(|_| CliError::ValidationError("Invalid device ID format".to_string()))?;

    let db_path = config.db_path();
    let conn = initialize_database(&db_path).map_err(|e| CliError::DatabaseError(e.to_string()))?;

    // Remove the device
    let rows_affected =
        delete_device(&conn, device_uuid).map_err(|e| CliError::DatabaseError(e.to_string()))?;

    if rows_affected > 0 {
        output::success(&format!("Device {} removed successfully", device_id));
    } else {
        output::warning(&format!("Device {} not found", device_id));
    }

    Ok(())
}
