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
    PairingRequestedEvent, ProgressFrame, SegmentProgress, SegmentState, UpdateCheckResponse,
    UpdateDownloadUrlRequest,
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

pub fn parse_semver(raw: &str) -> Option<(u64, u64, u64)> {
    let trimmed = raw.trim();
    let without_v = trimmed.strip_prefix('v').unwrap_or(trimmed);
    if without_v.contains('-') || without_v.contains('+') {
        return None;
    }
    let mut parts = without_v.split('.');
    let major_str = parts.next()?;
    let minor_str = parts.next()?;
    let patch_str = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if major_str.is_empty()
        || minor_str.is_empty()
        || patch_str.is_empty()
        || !major_str.bytes().all(|b| b.is_ascii_digit())
        || !minor_str.bytes().all(|b| b.is_ascii_digit())
        || !patch_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    Some((
        major_str.parse().ok()?,
        minor_str.parse().ok()?,
        patch_str.parse().ok()?,
    ))
}

pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (parse_semver(current), parse_semver(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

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

#[cfg(test)]
mod semver_tests {
    use super::*;

    #[test]
    fn parse_semver_handles_valid_and_rejects_prerelease_or_malformed() {
        assert_eq!(parse_semver("0.1.0"), Some((0, 1, 0)));
        assert_eq!(parse_semver("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_semver("  v10.20.30  "), Some((10, 20, 30)));
        assert_eq!(parse_semver("v1.2.3-beta.1"), None);
        assert_eq!(parse_semver("1.2.3-rc.1"), None);
        assert_eq!(parse_semver("1.2.3+build.5"), None);
        assert_eq!(parse_semver("1.2"), None);
        assert_eq!(parse_semver("1.2.3.4"), None);
        assert_eq!(parse_semver("v1.a.3"), None);
        assert_eq!(parse_semver(""), None);
    }

    #[test]
    fn is_newer_version_compares_older_equal_newer_and_prerelease() {
        assert!(is_newer_version("0.1.0", "0.1.1"));
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("v0.9.9", "1.0.0"));
        assert!(!is_newer_version("0.2.0", "0.2.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(!is_newer_version("0.1.0", "v0.2.0-rc.1"));
        assert!(!is_newer_version("0.1.0", "invalid"));
    }
}
