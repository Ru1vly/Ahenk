use crate::cli::config::Config;
use crate::cli::control::{self, ControlRequest, ControlResponse};
use crate::cli::daemon as daemon_utils;
use crate::cli::errors::{CliError, CliResult};
use crate::cli::output;

/// Ask the running daemon to pull from every connected paired device now.
pub async fn sync(_force: bool, _config: &Config) -> CliResult<()> {
    if !daemon_utils::is_running(&Config::pid_file()) {
        return Err(CliError::DaemonError(
            "The sync daemon is not running. Start it with: ahenk-cli start --daemon".to_string(),
        ));
    }

    output::step("Asking the daemon to sync now");
    match control::request(&Config::control_socket_path(), &ControlRequest::Sync).await? {
        ControlResponse::Synced { peers: 0 } => {
            output::warning("No paired device is connected right now");
            output::info("The daemon syncs as soon as one comes online");
        }
        ControlResponse::Synced { peers } => {
            output::success(&format!(
                "Syncing with {} paired device{}",
                peers,
                if peers == 1 { "" } else { "s" }
            ));
        }
        ControlResponse::Error { message } => return Err(CliError::SyncError(message)),
        other => {
            return Err(CliError::SyncError(format!(
                "Unexpected answer from the daemon: {:?}",
                other
            )))
        }
    }
    Ok(())
}
