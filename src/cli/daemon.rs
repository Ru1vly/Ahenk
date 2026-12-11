use crate::cli::errors::{CliError, CliResult};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

/// Check if the daemon is running
pub fn is_running(pid_file: &Path) -> bool {
    if !pid_file.exists() {
        return false;
    }

    // Read PID from file
    let pid_str = match fs::read_to_string(pid_file) {
        Ok(s) => s.trim().to_string(),
        Err(_) => return false,
    };

    let pid: i32 = match parse_pid(&pid_str) {
        Some(p) => p,
        None => return false,
    };

    // Check if process with PID is running
    #[cfg(unix)]
    {
        // Send signal 0 to check if process exists. `pid` is > 1 (see
        // `parse_pid`), so this never addresses a process group.
        let result = unsafe { libc::kill(pid, 0) };
        if result == 0 {
            return true;
        }
        // Process doesn't exist, clean up PID file
        fs::remove_file(pid_file).ok();
        false
    }

    #[cfg(windows)]
    {
        // Ask the system whether a process with this PID exists.
        let running = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {}", pid), "/NH"])
            .output()
            .map(|out| String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()))
            .unwrap_or(false);
        if running {
            return true;
        }
        // Process doesn't exist, clean up PID file
        fs::remove_file(pid_file).ok();
        false
    }

    #[cfg(not(any(unix, windows)))]
    {
        // Fallback: assume running if PID file exists
        true
    }
}

/// Get the PID from the PID file
pub fn get_pid(pid_file: &Path) -> CliResult<i32> {
    if !pid_file.exists() {
        return Err(CliError::DaemonError("Daemon is not running".to_string()));
    }

    let pid_str = fs::read_to_string(pid_file)?;
    parse_pid(&pid_str).ok_or_else(|| CliError::DaemonError("Invalid PID file".to_string()))
}

/// Parse a PID from a PID file. Only values above 1 are accepted: `kill(0)`
/// and `kill(-1)` signal whole process groups (or every process the user
/// owns), and PID 1 is init, so a corrupted or tampered PID file must never
/// produce one of them.
pub fn parse_pid(contents: &str) -> Option<i32> {
    match contents.trim().parse::<i32>() {
        Ok(pid) if pid > 1 => Some(pid),
        _ => None,
    }
}

/// Write PID to file
pub fn write_pid(pid_file: &Path, pid: i32) -> CliResult<()> {
    // Create parent directory if needed
    if let Some(parent) = pid_file.parent() {
        fs::create_dir_all(parent)?;
    }

    fs::write(pid_file, pid.to_string())?;
    Ok(())
}

/// Remove PID file
pub fn remove_pid_file(pid_file: &Path) -> CliResult<()> {
    if pid_file.exists() {
        fs::remove_file(pid_file)?;
    }
    Ok(())
}

/// Stop the daemon process
pub fn stop_daemon(pid_file: &Path) -> CliResult<()> {
    if !is_running(pid_file) {
        return Err(CliError::DaemonError("Daemon is not running".to_string()));
    }

    let pid = get_pid(pid_file)?;

    #[cfg(unix)]
    {
        // Send SIGTERM to gracefully stop the process
        unsafe {
            if libc::kill(pid, libc::SIGTERM) != 0 {
                return Err(CliError::DaemonError(format!(
                    "Failed to stop daemon (PID: {})",
                    pid
                )));
            }
        }
    }

    #[cfg(windows)]
    {
        // On Windows, use taskkill
        let output = Command::new("taskkill")
            .args(&["/PID", &pid.to_string(), "/F"])
            .output()?;

        if !output.status.success() {
            return Err(CliError::DaemonError(format!(
                "Failed to stop daemon (PID: {})",
                pid
            )));
        }
    }

    // Wait a moment for the process to stop
    std::thread::sleep(std::time::Duration::from_millis(500));

    // Remove PID file
    remove_pid_file(pid_file)?;

    Ok(())
}

/// Start the daemon in the background.
///
/// Forking a process that already runs a multi-threaded async runtime leaves
/// the child without its worker threads, so instead this starts a new copy
/// of the CLI in foreground mode, detached into its own process group, with
/// its output going to `nexus-daemon.log` next to the PID file. The child
/// writes its own PID file.
#[cfg(unix)]
pub fn daemonize(pid_file: &Path, port: u16, config_path: Option<&str>) -> CliResult<u32> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::process::CommandExt;

    let dir = pid_file.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let log_file = dir.join("nexus-daemon.log");
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_file)
        .map_err(|e| CliError::DaemonError(format!("Failed to open log file: {}", e)))?;
    let log_err = log
        .try_clone()
        .map_err(|e| CliError::DaemonError(format!("Failed to open log file: {}", e)))?;

    let exe = std::env::current_exe()
        .map_err(|e| CliError::DaemonError(format!("Cannot find own executable: {}", e)))?;
    let mut command = Command::new(exe);
    if let Some(path) = config_path {
        command.arg("--config").arg(path);
    }
    command
        .arg("start")
        .arg("--port")
        .arg(port.to_string())
        .stdin(Stdio::null())
        .stdout(log)
        .stderr(log_err)
        .process_group(0);

    let child = command
        .spawn()
        .map_err(|e| CliError::DaemonError(format!("Failed to start daemon: {}", e)))?;
    Ok(child.id())
}

/// Start the daemon in the background (Windows fallback)
#[cfg(windows)]
pub fn daemonize(_pid_file: &Path, _port: u16, _config_path: Option<&str>) -> CliResult<u32> {
    // On Windows, we'll just spawn a detached process
    // The actual implementation would use Windows services, but for simplicity
    // we'll just note that full daemon support requires more work on Windows
    Err(CliError::DaemonError(
        "Daemon mode is not fully supported on Windows. Run in foreground mode.".to_string(),
    ))
}

/// Get daemon uptime in seconds
pub fn get_uptime(pid_file: &Path) -> CliResult<u64> {
    if !is_running(pid_file) {
        return Err(CliError::DaemonError("Daemon is not running".to_string()));
    }

    // Get file modification time as proxy for start time
    let metadata = fs::metadata(pid_file)?;
    let modified = metadata.modified()?;
    let now = std::time::SystemTime::now();

    let duration = now
        .duration_since(modified)
        .map_err(|_| CliError::DaemonError("Failed to calculate uptime".to_string()))?;

    Ok(duration.as_secs())
}

/// Format uptime duration
pub fn format_uptime(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;

    if hours > 0 {
        format!("{}h {}m", hours, minutes)
    } else if minutes > 0 {
        format!("{}m {}s", minutes, secs)
    } else {
        format!("{}s", secs)
    }
}
