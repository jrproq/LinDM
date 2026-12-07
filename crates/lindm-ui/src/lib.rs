pub mod client;
pub mod settings_dialog;
pub mod tray;
pub mod window;

use std::collections::BTreeMap;

use anyhow::Context;
use lindm_core::{CoreError, DaemonResponse, DownloadConfig, DownloadStatus};
use thiserror::Error;

pub use client::{
    default_config_dir, format_bytes, format_eta, format_speed, format_status_label,
    segment_fraction, CancelResponse, CreateDownloadRequest, DaemonClient, DaemonEndpoint,
    DaemonEvent, DownloadItem, DownloadTableModel, DownloadView, HealthResponse, PairingRequest,
    ProgressFrame, AUTH_TOKEN_FILENAME, DAEMON_HOST, DEFAULT_DAEMON_PORT,
};
pub use window::run_ui;

/// Structured errors for the pure-Rust desktop UI state layer.
#[derive(Debug, Error)]
pub enum UiError {
    #[error(transparent)]
    Core(#[from] CoreError),

    #[error("daemon reported error: {0}")]
    Daemon(String),
}

/// View model entry for a single download displayed in the native UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadRow {
    pub id: String,
    pub status: DownloadStatus,
}

/// Pure-Rust UI application state independent of Electron or Node.js.
#[derive(Debug)]
pub struct UiAppState {
    config: DownloadConfig,
    connected_protocol_version: Option<u32>,
    rows: BTreeMap<String, DownloadRow>,
}

impl UiAppState {
    /// Initializes UI state after validating shared core configuration.
    pub fn new(config: DownloadConfig) -> anyhow::Result<Self> {
        config
            .validate()
            .context("invalid lindm-ui configuration")?;

        Ok(Self {
            config,
            connected_protocol_version: None,
            rows: BTreeMap::new(),
        })
    }

    /// Returns the validated configuration held by the UI.
    pub fn config(&self) -> &DownloadConfig {
        &self.config
    }

    /// Returns the daemon protocol version discovered via `Pong`, if connected.
    pub fn connected_protocol_version(&self) -> Option<u32> {
        self.connected_protocol_version
    }

    /// Returns the tracked download rows in deterministic ID order.
    pub fn rows(&self) -> Vec<&DownloadRow> {
        self.rows.values().collect()
    }

    /// Applies an incoming `DaemonResponse` to update the UI model.
    pub fn apply_response(&mut self, response: DaemonResponse) -> Result<(), UiError> {
        match response {
            DaemonResponse::Pong { version } => {
                self.connected_protocol_version = Some(version);
                Ok(())
            }
            DaemonResponse::Accepted { id } => {
                self.rows.insert(
                    id.clone(),
                    DownloadRow {
                        id,
                        status: DownloadStatus::Queued,
                    },
                );
                Ok(())
            }
            DaemonResponse::Status { id, status } => {
                self.rows.insert(id.clone(), DownloadRow { id, status });
                Ok(())
            }
            DaemonResponse::Error { message } => Err(UiError::Daemon(message)),
        }
    }

    /// Formats a human-readable startup/status summary for the native UI shell.
    pub fn summary(&self) -> String {
        format!(
            "lindm-ui ready (max_concurrent={}, segments={}, tracked={})",
            self.config.max_concurrent_downloads,
            self.config.segments_per_download,
            self.rows.len()
        )
    }
}
