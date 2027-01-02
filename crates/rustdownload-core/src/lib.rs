use std::path::Path;
use std::time::Duration;

pub mod api;
pub mod config;
#[cfg(feature = "engine")]
pub mod engine;
pub mod error;
#[cfg(feature = "engine")]
pub mod probe;
#[cfg(feature = "engine")]
pub mod throttle;

pub const DEFAULT_PORT: u16 = 47291;

pub const BYTES_PER_KB: u64 = 1024;

pub const AUTH_TOKEN_FILENAME: &str = "auth.token";

pub const EXTENSION_TOKEN_FILENAME: &str = "extension.token";

pub use api::{
    sum_segment_bytes, CancelResponse, CreateDownloadRequest, DownloadItem, DownloadOptions,
    ErrorBody, HealthResponse, PairDecisionResponse, PairRequestBody, PairRequestResponse,
    PairStatusResponse, PairingOverviewResponse, PairingRequestedEvent, PendingPairingItem,
    PersistedStatus, ProgressFrame, SegmentSnapshot, UpdateCheckResponse, UpdateDownloadUrlRequest,
};
pub use config::{
    clamp_ui_scale_percent, default_config_dir, format_extensions_csv,
    is_auto_generated_default_ua, parse_extensions_csv, step_ui_scale_percent,
    try_default_config_dir, validate_save_dir, CategoryFolderRule, CategoryFolders,
    GeneralSettings, PasswordStore, ProxyAuth, ProxyMode, ProxySettings, Settings, SpawnMode,
    MAX_CONNECTIONS, MAX_UI_SCALE_PERCENT, MIN_CONNECTIONS, MIN_UI_SCALE_PERCENT, UI_SCALE_AUTO,
    UI_SCALE_STEPS,
};
#[cfg(feature = "engine")]
pub use engine::{
    CheckpointStore, CompletedDownload, DownloadEngine, DownloadHandle, DownloadOutcome,
    DownloadProgress, DownloadTaskSpec, PersistedDownload, StartAbort,
};
pub use error::CoreError;
#[cfg(feature = "engine")]
pub use probe::{
    build_http_client, is_ignored_custom_header, parse_content_disposition, probe_url,
    probe_url_with_cancel, same_origin, sanitize_filename, ProbeOptions,
};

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
    let parse_part = |s: &str| {
        (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            .then(|| s.parse().ok())
            .flatten()
    };
    Some((
        parse_part(major_str)?,
        parse_part(minor_str)?,
        parse_part(patch_str)?,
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
        err.kind() == std::io::ErrorKind::PermissionDenied
            || matches!(err.raw_os_error(), Some(5 | 32 | 33))
    }
    #[cfg(not(windows))]
    {
        let _ = err;
        false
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
