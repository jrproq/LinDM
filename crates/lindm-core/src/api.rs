use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::engine::{PersistedStatus, SegmentSnapshot};

/// Response from `GET /health`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
}

/// Request payload for `POST /api/v1/downloads`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateDownloadRequest {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookies: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
}

/// Download item returned by `lindm-daemon` REST endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadItem {
    pub id: String,
    pub url: String,
    pub filename: String,
    pub dest_path: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    pub status: PersistedStatus,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    #[serde(default)]
    pub speed_bps: u64,
    pub active_workers: usize,
    pub segments: Vec<SegmentSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Request body for `POST /api/v1/downloads/:id/cancel`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelDownloadRequest {
    #[serde(default)]
    pub delete_file: bool,
}

/// Response from `POST /api/v1/downloads/:id/cancel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelResponse {
    pub id: String,
    pub status: String,
    #[serde(default)]
    pub deleted_from_disk: bool,
}

/// Live progress frame pushed over `WS /api/v1/events`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgressFrame {
    pub download_id: String,
    pub status: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub total_speed_bps: u64,
    pub eta_seconds: Option<u64>,
    pub segments: Vec<SegmentSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// Request body for `POST /api/v1/pair/request`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequestBody {
    #[serde(default)]
    pub client_name: Option<String>,
}

/// Response from `POST /api/v1/pair/request`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequestResponse {
    pub request_id: String,
    pub code: String,
}

/// Response from `GET /api/v1/pair/status/:request_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairStatusResponse {
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// Response from `POST /api/v1/pair/approve/:request_id` or `deny`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairDecisionResponse {
    pub request_id: String,
    pub status: String,
}

/// WebSocket event emitted when an extension initiates browser pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingRequestedEvent {
    #[serde(rename = "type")]
    pub kind: String,
    pub request_id: String,
    pub code: String,
    pub client_name: String,
    #[serde(default)]
    pub origin: String,
}

/// JSON error envelope returned by `lindm-daemon` HTTP error responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
}
