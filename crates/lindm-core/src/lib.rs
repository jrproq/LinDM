use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

pub mod api;
pub mod config;
pub mod engine;
pub mod error;
pub mod probe;
pub mod throttle;

pub use api::{
    CancelResponse, CreateDownloadRequest, DownloadItem, ErrorBody, HealthResponse,
    PairDecisionResponse, PairRequestBody, PairRequestResponse, PairStatusResponse,
    PairingRequestedEvent, ProgressFrame, SegmentProgress, SegmentState, UpdateDownloadUrlRequest,
};
pub use config::{
    default_config_dir, try_default_config_dir, DomainCredential, GeneralSettings, PasswordStore,
    ProxyAuth, ProxyMode, ProxySettings, Settings, SpawnMode, DEFAULT_MAX_CONNECTIONS,
    DEFAULT_USER_AGENT, MAX_CONNECTIONS, MIN_CONNECTIONS,
};
pub use engine::{
    CheckpointStore, CompletedDownload, DownloadEngine, DownloadHandle, DownloadOutcome,
    DownloadProgress, DownloadTaskSpec, PersistedDownload, PersistedStatus, SegmentSnapshot,
};
pub use error::CoreError;
pub use probe::{
    build_http_client, is_ignored_custom_header, parse_content_disposition,
    parse_content_range_total, probe_url, sanitize_filename, ProbeOptions, ProbeResult,
};
pub use throttle::{BandwidthThrottle, BYTES_PER_KB};

pub fn validate_download_url(raw_url: &str) -> Result<(), CoreError> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(CoreError::InvalidUrl(raw_url.to_string()));
    }

    let parsed =
        url::Url::parse(trimmed).map_err(|_| CoreError::InvalidUrl(raw_url.to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host().is_none() {
        return Err(CoreError::InvalidUrl(raw_url.to_string()));
    }

    Ok(())
}

pub fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(path)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(path)?;
    }
    Ok(())
}

fn is_transient_fs_lock_error(err: &std::io::Error) -> bool {
    #[cfg(windows)]
    {
        err.kind() == ErrorKind::PermissionDenied || matches!(err.raw_os_error(), Some(5 | 32 | 33))
    }
    #[cfg(not(windows))]
    {
        err.kind() == ErrorKind::PermissionDenied
    }
}

pub fn retry_transient_fs<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    const BACKOFF_MS: [u64; 5] = [25, 50, 100, 200, 400];
    let mut attempt = 0usize;
    loop {
        match op() {
            Ok(val) => return Ok(val),
            Err(err) if is_transient_fs_lock_error(&err) && attempt < BACKOFF_MS.len() => {
                std::thread::sleep(Duration::from_millis(BACKOFF_MS[attempt]));
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
}
