use serde::{Deserialize, Serialize};

use crate::error::CoreError;

/// Current IPC and Native Messaging protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

/// Request payload to enqueue a new download.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadRequest {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referer: Option<String>,
}

/// Lifecycle state of a tracked download item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadStatus {
    Queued,
    Downloading,
    Completed,
    Failed,
}

/// Commands accepted by `lindm-daemon` from the UI or WebExtension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonCommand {
    Ping,
    Enqueue(DownloadRequest),
    Status { id: String },
}

/// Responses emitted by `lindm-daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonResponse {
    Pong { version: u32 },
    Accepted { id: String },
    Status { id: String, status: DownloadStatus },
    Error { message: String },
}

/// Serializes a daemon command to JSON.
pub fn encode_command(command: &DaemonCommand) -> Result<String, CoreError> {
    serde_json::to_string(command).map_err(CoreError::from)
}

/// Deserializes a daemon command from JSON.
pub fn decode_command(payload: &str) -> Result<DaemonCommand, CoreError> {
    serde_json::from_str(payload).map_err(CoreError::from)
}

/// Serializes a daemon response to JSON.
pub fn encode_response(response: &DaemonResponse) -> Result<String, CoreError> {
    serde_json::to_string(response).map_err(CoreError::from)
}

/// Deserializes a daemon response from JSON.
pub fn decode_response(payload: &str) -> Result<DaemonResponse, CoreError> {
    serde_json::from_str(payload).map_err(CoreError::from)
}
