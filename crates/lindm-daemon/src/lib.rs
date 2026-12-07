pub mod auth;
pub mod autostart;
pub mod server;

use std::collections::BTreeMap;

use anyhow::Context;
use lindm_core::{
    decode_command, encode_response, validate_download_url, CoreError, DaemonCommand,
    DaemonResponse, DownloadConfig, DownloadRequest, DownloadStatus, PROTOCOL_VERSION,
};
use thiserror::Error;

pub use auth::{
    default_config_dir, default_token_path, load_or_create_token, AUTH_TOKEN_FILENAME,
};
pub use autostart::{
    default_autostart_path, is_autostart_enabled_at, set_autostart, set_autostart_at,
    AUTOSTART_FILENAME,
};
pub use server::{
    start_server, start_server_with_pairing_ttl, CancelResponse, CreateDownloadRequest,
    DownloadItem, HealthResponse, PairDecisionResponse, PairRequestBody, PairRequestResponse,
    PairStatusResponse, PairingRequestedEvent, ProgressFrame, RunningDaemon, ServerConfig,
    DEFAULT_PORT, PAIRING_TTL, PROGRESS_INTERVAL,
};

/// Structured domain errors for `lindm-daemon`.
#[derive(Debug, Error)]
pub enum DaemonError {
    #[error(transparent)]
    Core(#[from] CoreError),

    #[error("download `{0}` was not found")]
    DownloadNotFound(String),

    #[error("download identifier sequence exhausted")]
    IdOverflow,
}

/// Internal record for an accepted download in the native-messaging runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackedDownload {
    pub id: String,
    pub request: DownloadRequest,
    pub status: DownloadStatus,
}

/// Pure-Rust native-messaging command coordinator for `lindm-daemon`.
#[derive(Debug)]
pub struct DaemonRuntime {
    config: DownloadConfig,
    next_id: u64,
    downloads: BTreeMap<String, TrackedDownload>,
}

impl DaemonRuntime {
    /// Constructs a validated daemon runtime.
    pub fn new(config: DownloadConfig) -> anyhow::Result<Self> {
        config
            .validate()
            .context("invalid lindm-daemon configuration")?;

        Ok(Self {
            config,
            next_id: 1,
            downloads: BTreeMap::new(),
        })
    }

    /// Returns the active immutable daemon configuration.
    pub fn config(&self) -> &DownloadConfig {
        &self.config
    }

    /// Returns the number of tracked downloads.
    pub fn download_count(&self) -> usize {
        self.downloads.len()
    }

    /// Dispatches a typed IPC/native-messaging command without panicking.
    pub fn handle_command(&mut self, command: DaemonCommand) -> Result<DaemonResponse, DaemonError> {
        match command {
            DaemonCommand::Ping => Ok(DaemonResponse::Pong {
                version: PROTOCOL_VERSION,
            }),
            DaemonCommand::Enqueue(request) => {
                validate_download_url(&request.url)?;
                let numeric_id = self.next_id;
                self.next_id = self.next_id.checked_add(1).ok_or(DaemonError::IdOverflow)?;
                let id = format!("dl-{numeric_id}");

                self.downloads.insert(
                    id.clone(),
                    TrackedDownload {
                        id: id.clone(),
                        request,
                        status: DownloadStatus::Queued,
                    },
                );

                Ok(DaemonResponse::Accepted { id })
            }
            DaemonCommand::Status { id } => {
                let tracked = self
                    .downloads
                    .get(&id)
                    .ok_or_else(|| DaemonError::DownloadNotFound(id.clone()))?;

                Ok(DaemonResponse::Status {
                    id,
                    status: tracked.status,
                })
            }
        }
    }

    /// Handles a raw JSON protocol payload and returns the serialized JSON response.
    pub fn handle_json_message(&mut self, payload: &str) -> anyhow::Result<String> {
        let command =
            decode_command(payload).context("failed to decode incoming daemon command JSON")?;
        let response = match self.handle_command(command) {
            Ok(ok) => ok,
            Err(err) => DaemonResponse::Error {
                message: err.to_string(),
            },
        };
        encode_response(&response).context("failed to serialize daemon response JSON")
    }

    /// Executes an internal health check against the command dispatcher.
    pub fn health_check(&mut self) -> anyhow::Result<DaemonResponse> {
        self.handle_command(DaemonCommand::Ping)
            .context("daemon startup health check failed")
    }
}
