//! Local control socket for the sync daemon.
//!
//! The daemon listens on a Unix socket in `~/.nexus` (mode 0600) and answers
//! one JSON request per line, so `ahenk-cli status` and `ahenk-cli sync` can
//! talk to the running sync manager. Only processes of the same user can
//! connect: the socket is owner-only and every connection's peer uid is
//! checked as well.

use crate::cli::errors::{CliError, CliResult};
use crate::logic::sync_manager::{SyncHandle, SyncStatus};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Duration;

/// Longest request line the daemon reads.
pub const MAX_REQUEST_BYTES: u64 = 4096;

/// A request to the daemon.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum ControlRequest {
    /// Current sync status
    Status,
    /// Pull from every connected device now
    Sync,
    /// Stop the daemon
    Shutdown,
}

/// The daemon's answer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum ControlResponse {
    Status { status: SyncStatus },
    Synced { peers: usize },
    ShuttingDown,
    Error { message: String },
}

async fn answer(handle: &SyncHandle, line: &str) -> ControlResponse {
    let request: ControlRequest = match serde_json::from_str(line.trim()) {
        Ok(r) => r,
        Err(e) => {
            return ControlResponse::Error {
                message: format!("Invalid request: {}", e),
            }
        }
    };
    let result = match request {
        ControlRequest::Status => handle
            .status()
            .await
            .map(|status| ControlResponse::Status { status }),
        ControlRequest::Sync => handle
            .sync_now()
            .await
            .map(|peers| ControlResponse::Synced { peers }),
        ControlRequest::Shutdown => handle
            .shutdown()
            .await
            .map(|_| ControlResponse::ShuttingDown),
    };
    result.unwrap_or_else(|message| ControlResponse::Error { message })
}

#[cfg(unix)]
mod imp {
    use super::*;
    use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio::net::{UnixListener, UnixStream};

    /// Bind the control socket at `path`. Fails if a daemon already answers
    /// there; a stale socket left by a crashed daemon is replaced.
    pub async fn bind(path: &Path) -> CliResult<UnixListener> {
        if let Ok(meta) = std::fs::symlink_metadata(path) {
            if !meta.file_type().is_socket() {
                return Err(CliError::DaemonError(format!(
                    "{} exists and is not a socket",
                    path.display()
                )));
            }
            if UnixStream::connect(path).await.is_ok() {
                return Err(CliError::DaemonError(
                    "Another daemon is already answering on the control socket".to_string(),
                ));
            }
            std::fs::remove_file(path)?;
        }
        let listener = UnixListener::bind(path)?;
        // Owner-only; connections are also checked by peer uid in `serve`,
        // which covers the moment between bind and chmod.
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        Ok(listener)
    }

    /// Answer requests from processes of the socket owner until the listener
    /// fails.
    pub async fn serve(listener: UnixListener, path: &Path, handle: SyncHandle) {
        let my_uid = match std::fs::metadata(path) {
            Ok(meta) => meta.uid(),
            Err(e) => {
                log::error!("Control socket is gone: {}", e);
                return;
            }
        };
        loop {
            let (stream, _) = match listener.accept().await {
                Ok(c) => c,
                Err(e) => {
                    log::error!("Control socket accept failed: {}", e);
                    return;
                }
            };
            match stream.peer_cred() {
                Ok(cred) if cred.uid() == my_uid => {}
                _ => {
                    log::warn!("Refused control connection from another user");
                    continue;
                }
            }
            let handle = handle.clone();
            tokio::spawn(async move {
                if let Err(e) = serve_one(stream, &handle).await {
                    log::debug!("Control connection ended: {}", e);
                }
            });
        }
    }

    async fn serve_one(stream: UnixStream, handle: &SyncHandle) -> std::io::Result<()> {
        let (read, mut write) = stream.into_split();
        let mut reader = BufReader::new(read.take(MAX_REQUEST_BYTES));
        let mut line = String::new();
        reader.read_line(&mut line).await?;
        let response = answer(handle, &line).await;
        let mut out = serde_json::to_vec(&response).map_err(std::io::Error::other)?;
        out.push(b'\n');
        write.write_all(&out).await?;
        write.shutdown().await
    }

    pub async fn request(path: &Path, request: &ControlRequest) -> CliResult<ControlResponse> {
        let exchange = async {
            let mut stream = UnixStream::connect(path).await?;
            let mut line = serde_json::to_vec(request).map_err(std::io::Error::other)?;
            line.push(b'\n');
            stream.write_all(&line).await?;
            let mut reply = String::new();
            BufReader::new(stream.take(1 << 20))
                .read_line(&mut reply)
                .await?;
            serde_json::from_str::<ControlResponse>(&reply).map_err(std::io::Error::other)
        };
        tokio::time::timeout(Duration::from_secs(10), exchange)
            .await
            .map_err(|_| CliError::DaemonError("The daemon did not answer in time".to_string()))?
            .map_err(|e| CliError::DaemonError(format!("Cannot reach the daemon: {}", e)))
    }
}

#[cfg(unix)]
pub use imp::{bind, request, serve};

/// Ask the daemon listening at `path`.
#[cfg(not(unix))]
pub async fn request(_path: &Path, _request: &ControlRequest) -> CliResult<ControlResponse> {
    Err(CliError::DaemonError(
        "Talking to the daemon is only supported on Unix-like systems".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_use_a_stable_wire_format() {
        assert_eq!(
            serde_json::to_string(&ControlRequest::Sync).unwrap(),
            r#"{"command":"sync"}"#
        );
        assert_eq!(
            serde_json::from_str::<ControlRequest>(r#"{"command":"status"}"#).unwrap(),
            ControlRequest::Status
        );
        assert_eq!(
            serde_json::to_string(&ControlResponse::Synced { peers: 2 }).unwrap(),
            r#"{"result":"synced","peers":2}"#
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn daemon_answers_over_the_socket() {
        use crate::logic::sync::P2PConfig;
        use crate::logic::sync_manager::SyncManager;
        use std::os::unix::fs::PermissionsExt;
        use std::sync::{Arc, Mutex};

        let conn = crate::initialize_database(":memory:").unwrap();
        let user = crate::register_user(
            &conn,
            "dana".into(),
            "dana@example.com".into(),
            "correct-horse-battery".into(),
        )
        .unwrap();
        let device = crate::add_device_to_user(&conn, user.user_id, "cli".into(), None).unwrap();
        let mut manager = SyncManager::new(
            libp2p::identity::Keypair::generate_ed25519(),
            user.user_id,
            device.device_id,
            Arc::new(Mutex::new(conn)),
            P2PConfig {
                enable_mdns: false,
                enable_relay: false,
                ..P2PConfig::default()
            },
        )
        .unwrap();

        let dir = std::env::temp_dir().join(format!("ahenk-ctl-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("d.sock");
        let listener = bind(&path).await.unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // A second daemon may not take over a live socket.
        assert!(bind(&path).await.is_err());

        let handle = manager.handle();
        let serve_path = path.clone();
        tokio::spawn(async move { serve(listener, &serve_path, handle).await });

        let client = async {
            let status = request(&path, &ControlRequest::Status).await.unwrap();
            let ControlResponse::Status { status } = status else {
                panic!("unexpected answer: {:?}", status);
            };
            assert_eq!(status.device_id, device.device_id);
            assert_eq!(
                request(&path, &ControlRequest::Sync).await.unwrap(),
                ControlResponse::Synced { peers: 0 }
            );
            assert_eq!(
                request(&path, &ControlRequest::Shutdown).await.unwrap(),
                ControlResponse::ShuttingDown
            );
        };
        let (ran, ()) = tokio::join!(manager.run(), client);
        assert!(ran.is_ok());
        std::fs::remove_dir_all(&dir).ok();
    }
}
