pub mod api;
pub mod config;
pub mod engine;
pub mod error;
pub mod probe;
pub mod throttle;

pub use api::{
    CancelResponse, CreateDownloadRequest, DownloadItem, ErrorBody, HealthResponse,
    PairDecisionResponse, PairRequestBody, PairRequestResponse, PairStatusResponse,
    PairingRequestedEvent, ProgressFrame,
};
pub use config::{
    DomainCredential, GeneralSettings, PasswordStore, ProxyAuth, ProxyMode, ProxySettings,
    Settings, SpawnMode, TlsBackend, DEFAULT_MAX_CONNECTIONS, DEFAULT_USER_AGENT, MAX_CONNECTIONS,
    MIN_CONNECTIONS,
};
pub use engine::{
    CheckpointStore, CompletedDownload, DownloadEngine, DownloadHandle, DownloadOutcome,
    DownloadProgress, DownloadTaskSpec, PersistedDownload, PersistedStatus, SegmentSnapshot,
    MIN_SPLIT_REMAINING_BYTES,
};
pub use error::CoreError;
pub use probe::{
    build_http_client, parse_content_disposition, parse_content_range_total, probe_url,
    ProbeOptions, ProbeResult,
};
pub use throttle::{BandwidthThrottle, BYTES_PER_KB};

/// Validates that a download URL uses HTTP(S), contains a host, and has no whitespace.
pub fn validate_download_url(raw_url: &str) -> Result<(), CoreError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return Err(CoreError::InvalidUrl(raw_url.to_string()));
    }

    let remainder = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .ok_or_else(|| CoreError::InvalidUrl(raw_url.to_string()))?;

    let host = remainder
        .split('/')
        .next()
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default();

    if host.is_empty() || host.starts_with('.') || host.ends_with('.') {
        return Err(CoreError::InvalidUrl(raw_url.to_string()));
    }

    Ok(())
}
