use std::time::Duration;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CoreError {
    #[error("invalid download URL: {0}")]
    InvalidUrl(String),

    #[error("invalid configuration for `{field}`: {reason}")]
    InvalidConfig { field: &'static str, reason: String },

    #[cfg(feature = "engine")]
    #[error("HTTP transport error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("unexpected HTTP status {status} for {url}")]
    HttpStatus { url: String, status: u16 },

    #[error("rate limited for {url}: {reason}")]
    RateLimited {
        url: String,
        retry_after: Option<Duration>,
        reason: String,
    },

    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[cfg(feature = "engine")]
    #[error("SQLite persistence error: {0}")]
    Database(#[from] rusqlite::Error),

    #[error("download `{0}` not found in checkpoint store")]
    DownloadNotFound(String),

    #[error("remote resource validator changed (expected {expected}, got {actual:?})")]
    ValidatorMismatch {
        expected: String,
        actual: Option<String>,
    },

    #[error("checksum mismatch (expected {expected}, got {actual})")]
    ChecksumMismatch { expected: String, actual: String },

    #[error("invalid download state: {0}")]
    InvalidState(String),

    #[error("worker task failed: {0}")]
    WorkerJoin(String),
}
