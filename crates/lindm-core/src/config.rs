use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::CoreError;

pub const DEFAULT_MAX_CONNECTIONS: u8 = 8;

pub const MIN_CONNECTIONS: u8 = 1;

pub const MAX_CONNECTIONS: u8 = 32;

pub const DEFAULT_MAX_CONCURRENT_DOWNLOADS: u8 = 3;

pub const MIN_CONCURRENT_DOWNLOADS: u8 = 1;

pub const MAX_CONCURRENT_DOWNLOADS: u8 = 16;

const fn default_max_concurrent_downloads() -> u8 {
    DEFAULT_MAX_CONCURRENT_DOWNLOADS
}

const fn default_close_to_tray() -> bool {
    true
}

const fn default_show_progress_window() -> bool {
    true
}

const fn default_check_updates_on_startup() -> bool {
    true
}

pub const DEFAULT_USER_AGENT: &str = "lindm/0.1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SpawnMode {
    #[default]
    AllAtOnce,

    OneByOne,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneralSettings {
    pub max_connections: u8,
    #[serde(default = "default_max_concurrent_downloads")]
    pub max_concurrent_downloads: u8,
    pub spawn_mode: SpawnMode,

    pub bandwidth_limit_kbps: u64,
    pub default_ua: String,
    pub force_default_ua: bool,
    pub download_dir: PathBuf,
    pub create_category_folders: bool,
    pub temp_dir: PathBuf,
    pub preserve_server_mtime: bool,
    pub show_completion_dialog: bool,
    #[serde(default = "default_show_progress_window")]
    pub show_progress_window: bool,
    pub autostart: bool,
    #[serde(default = "default_close_to_tray")]
    pub close_to_tray: bool,
    #[serde(default = "default_check_updates_on_startup")]
    pub check_updates_on_startup: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update_check_ts: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_update_etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_known_latest_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_known_release_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dismissed_update_version: Option<String>,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            max_connections: DEFAULT_MAX_CONNECTIONS,
            max_concurrent_downloads: DEFAULT_MAX_CONCURRENT_DOWNLOADS,
            spawn_mode: SpawnMode::AllAtOnce,
            bandwidth_limit_kbps: 0,
            default_ua: DEFAULT_USER_AGENT.to_string(),
            force_default_ua: false,
            download_dir: default_download_dir(),
            create_category_folders: false,
            temp_dir: default_temp_dir(),
            preserve_server_mtime: true,
            show_completion_dialog: true,
            show_progress_window: true,
            autostart: false,
            close_to_tray: true,
            check_updates_on_startup: true,
            last_update_check_ts: None,
            last_update_etag: None,
            last_known_latest_version: None,
            last_known_release_url: None,
            dismissed_update_version: None,
        }
    }
}

impl GeneralSettings {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.max_connections < MIN_CONNECTIONS || self.max_connections > MAX_CONNECTIONS {
            return Err(CoreError::InvalidConfig {
                field: "general.max_connections",
                reason: format!("must be between {MIN_CONNECTIONS} and {MAX_CONNECTIONS}"),
            });
        }

        if self.max_concurrent_downloads < MIN_CONCURRENT_DOWNLOADS
            || self.max_concurrent_downloads > MAX_CONCURRENT_DOWNLOADS
        {
            return Err(CoreError::InvalidConfig {
                field: "general.max_concurrent_downloads",
                reason: format!(
                    "must be between {MIN_CONCURRENT_DOWNLOADS} and {MAX_CONCURRENT_DOWNLOADS}"
                ),
            });
        }

        if self.default_ua.trim().is_empty() {
            return Err(CoreError::InvalidConfig {
                field: "general.default_ua",
                reason: "must not be empty".to_string(),
            });
        }

        if self.download_dir.as_os_str().is_empty() {
            return Err(CoreError::InvalidConfig {
                field: "general.download_dir",
                reason: "must not be empty".to_string(),
            });
        }

        if self.temp_dir.as_os_str().is_empty() {
            return Err(CoreError::InvalidConfig {
                field: "general.temp_dir",
                reason: "must not be empty".to_string(),
            });
        }

        Ok(())
    }

    pub fn effective_user_agent<'a>(&'a self, override_ua: Option<&'a str>) -> &'a str {
        if self.force_default_ua {
            return self.default_ua.as_str();
        }
        match override_ua {
            Some(ua) if !ua.trim().is_empty() => ua,
            _ => self.default_ua.as_str(),
        }
    }

    pub fn target_directory_for(&self, filename: &str) -> PathBuf {
        if !self.create_category_folders {
            return self.download_dir.clone();
        }
        self.download_dir.join(category_folder_for(filename))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    #[default]
    None,
    Http,
    Socks5,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyAuth {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProxySettings {
    pub mode: ProxyMode,
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<ProxyAuth>,
}

impl ProxySettings {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.mode == ProxyMode::None {
            return Ok(());
        }

        if self.host.trim().is_empty() {
            return Err(CoreError::InvalidConfig {
                field: "proxy.host",
                reason: "must not be empty when proxy mode is enabled".to_string(),
            });
        }

        if self.port == 0 {
            return Err(CoreError::InvalidConfig {
                field: "proxy.port",
                reason: "must be between 1 and 65535 when proxy mode is enabled".to_string(),
            });
        }

        Ok(())
    }

    pub fn proxy_url(&self) -> Option<String> {
        let host = self.host.trim();
        match self.mode {
            ProxyMode::None => None,
            ProxyMode::Http => Some(format!("http://{host}:{}", self.port)),
            ProxyMode::Socks5 => Some(format!("socks5h://{host}:{}", self.port)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainCredential {
    pub domain: String,
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PasswordStore {
    #[serde(default)]
    pub entries: Vec<DomainCredential>,
}

impl PasswordStore {
    pub fn upsert(
        &mut self,
        domain: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) {
        let normalized = normalize_domain(&domain.into());
        let username = username.into();
        let password = password.into();

        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|entry| normalize_domain(&entry.domain) == normalized)
        {
            existing.domain = normalized;
            existing.username = username;
            existing.password = password;
        } else {
            self.entries.push(DomainCredential {
                domain: normalized,
                username,
                password,
            });
        }
    }

    pub fn remove(&mut self, domain: &str) -> bool {
        let normalized = normalize_domain(domain);
        let before = self.entries.len();
        self.entries
            .retain(|entry| normalize_domain(&entry.domain) != normalized);
        self.entries.len() < before
    }

    pub fn get_for_host(&self, host: &str) -> Option<&DomainCredential> {
        let normalized_host = normalize_domain(host);
        if normalized_host.is_empty() {
            return None;
        }

        self.entries
            .iter()
            .filter_map(|entry| {
                let candidate = normalize_domain(&entry.domain);
                if candidate.is_empty() {
                    return None;
                }
                if let Some(suffix) = candidate.strip_prefix("*.") {
                    if !suffix.is_empty()
                        && !suffix.starts_with('.')
                        && normalized_host.ends_with(&format!(".{suffix}"))
                    {
                        return Some((suffix.len(), entry));
                    }
                    return None;
                }
                if normalized_host == candidate {
                    return Some((usize::MAX, entry));
                }
                None
            })
            .max_by_key(|(specificity, _)| *specificity)
            .map(|(_, entry)| entry)
    }

    pub fn get_for_url(&self, raw_url: &str) -> Option<&DomainCredential> {
        let parsed = Url::parse(raw_url).ok()?;
        if parsed.scheme() != "https" {
            return None;
        }
        let host = parsed.host_str()?;
        self.get_for_host(host)
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        for entry in &self.entries {
            let norm = normalize_domain(&entry.domain);
            if norm.is_empty()
                || norm == "*"
                || norm
                    .strip_prefix("*.")
                    .is_some_and(|s| s.trim_start_matches('.').is_empty())
            {
                return Err(CoreError::InvalidConfig {
                    field: "passwords.entries",
                    reason: "domain must not be empty".to_string(),
                });
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Settings {
    #[serde(default)]
    pub general: GeneralSettings,
    #[serde(default)]
    pub proxy: ProxySettings,
    #[serde(default)]
    pub passwords: PasswordStore,
}

impl Settings {
    pub fn validate(&self) -> Result<(), CoreError> {
        self.general.validate()?;
        self.proxy.validate()?;
        self.passwords.validate()?;
        Ok(())
    }
}

#[cfg(any(windows, test))]
fn resolve_windows_config_dir(
    local_app_data: Option<&str>,
    user_profile: Option<&str>,
) -> Option<PathBuf> {
    if let Some(dir) = local_app_data.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(dir).join("lindm"));
    }
    if let Some(profile) = user_profile.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(
            PathBuf::from(profile)
                .join("AppData")
                .join("Local")
                .join("lindm"),
        );
    }
    None
}

#[cfg(any(not(windows), test))]
fn resolve_unix_config_dir(xdg_config_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    if let Some(xdg) = xdg_config_home.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(xdg).join("lindm"));
    }
    if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(h).join(".config").join("lindm"));
    }
    None
}

#[cfg(any(windows, test))]
fn resolve_windows_download_dir(
    known_downloads: Option<PathBuf>,
    user_profile: Option<&str>,
    home: Option<&str>,
) -> PathBuf {
    if let Some(dir) = known_downloads.filter(|p| !p.as_os_str().is_empty()) {
        return dir;
    }
    if let Some(profile) = user_profile.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(profile).join("Downloads");
    }
    if let Some(h) = home.map(str::trim).filter(|s| !s.is_empty()) {
        return PathBuf::from(h).join("Downloads");
    }
    PathBuf::from("Downloads")
}

pub fn try_default_config_dir() -> Result<PathBuf, CoreError> {
    #[cfg(windows)]
    {
        resolve_windows_config_dir(
            std::env::var("LOCALAPPDATA").ok().as_deref(),
            std::env::var("USERPROFILE").ok().as_deref(),
        )
        .ok_or_else(|| CoreError::InvalidConfig {
            field: "config_dir",
            reason: "LOCALAPPDATA and USERPROFILE environment variables are not set".to_string(),
        })
    }
    #[cfg(not(windows))]
    {
        resolve_unix_config_dir(
            std::env::var("XDG_CONFIG_HOME").ok().as_deref(),
            std::env::var("HOME").ok().as_deref(),
        )
        .ok_or_else(|| CoreError::InvalidConfig {
            field: "config_dir",
            reason: "XDG_CONFIG_HOME and HOME environment variables are not set".to_string(),
        })
    }
}

pub fn default_config_dir() -> PathBuf {
    try_default_config_dir().unwrap_or_else(|_| PathBuf::from("lindm"))
}

fn default_download_dir() -> PathBuf {
    #[cfg(windows)]
    {
        resolve_windows_download_dir(
            dirs::download_dir(),
            std::env::var("USERPROFILE").ok().as_deref(),
            std::env::var("HOME").ok().as_deref(),
        )
    }
    #[cfg(not(windows))]
    {
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("Downloads");
            }
        }
        PathBuf::from("Downloads")
    }
}

fn default_temp_dir() -> PathBuf {
    #[cfg(windows)]
    {
        default_config_dir().join("parts")
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_CACHE_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("lindm").join("parts");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join(".cache")
                    .join("lindm")
                    .join("parts");
            }
        }
        PathBuf::from("lindm").join("parts")
    }
}

fn normalize_domain(domain: &str) -> String {
    domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

fn category_folder_for(filename: &str) -> &'static str {
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase());

    match ext.as_deref() {
        Some("zip" | "tar" | "gz" | "xz" | "zst" | "bz2" | "7z" | "rar") => "Compressed",
        Some("pdf" | "doc" | "docx" | "txt" | "md" | "odt" | "csv" | "xlsx" | "pptx") => {
            "Documents"
        }
        Some("mp3" | "flac" | "ogg" | "wav" | "aac" | "m4a" | "opus") => "Music",
        Some("mp4" | "mkv" | "webm" | "avi" | "mov" | "flv") => "Video",
        Some("png" | "jpg" | "jpeg" | "gif" | "webp" | "svg" | "bmp") => "Images",
        Some("deb" | "rpm" | "appimage" | "iso" | "bin" | "exe" | "msi" | "sh") => "Programs",
        _ => "Other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_config_and_download_dir_resolution_and_fallbacks() {
        assert_eq!(
            resolve_windows_config_dir(
                Some(r"C:\Users\alice\AppData\Local"),
                Some(r"C:\Users\alice"),
            ),
            Some(PathBuf::from(r"C:\Users\alice\AppData\Local").join("lindm"))
        );
        assert_eq!(
            resolve_windows_config_dir(Some("  "), Some(r"C:\Users\alice")),
            Some(
                PathBuf::from(r"C:\Users\alice")
                    .join("AppData")
                    .join("Local")
                    .join("lindm")
            )
        );
        assert_eq!(resolve_windows_config_dir(None, None), None);
        assert_eq!(
            resolve_unix_config_dir(Some("/xdg"), Some("/home/alice")),
            Some(PathBuf::from("/xdg/lindm"))
        );
        assert_eq!(
            resolve_unix_config_dir(Some("  "), Some("/home/alice")),
            Some(PathBuf::from("/home/alice/.config/lindm"))
        );
        assert_eq!(resolve_unix_config_dir(None, None), None);
        assert_eq!(
            resolve_windows_download_dir(
                Some(PathBuf::from(r"D:\Downloads")),
                Some(r"C:\Users\alice"),
                None,
            ),
            PathBuf::from(r"D:\Downloads")
        );
        assert_eq!(
            resolve_windows_download_dir(Some(PathBuf::new()), Some(r"C:\Users\alice"), None),
            PathBuf::from(r"C:\Users\alice").join("Downloads")
        );
        assert_eq!(
            resolve_windows_download_dir(None, Some(r"C:\Users\alice"), None),
            PathBuf::from(r"C:\Users\alice").join("Downloads")
        );
        assert_eq!(
            resolve_windows_download_dir(None, None, None),
            PathBuf::from("Downloads")
        );
    }

    #[test]
    fn close_to_tray_and_progress_window_default_to_true() {
        let defaults = Settings::default();
        assert!(defaults.general.close_to_tray);
        assert!(defaults.general.show_progress_window);
        assert!(defaults.general.check_updates_on_startup);
        assert_eq!(defaults.general.last_update_check_ts, None);
        assert_eq!(defaults.general.last_update_etag, None);
        assert_eq!(defaults.general.last_known_latest_version, None);
        assert_eq!(defaults.general.last_known_release_url, None);
        assert_eq!(defaults.general.dismissed_update_version, None);
    }
}
