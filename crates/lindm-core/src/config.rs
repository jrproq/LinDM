use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::CoreError;

/// Default maximum connections per segmented download.
pub const DEFAULT_MAX_CONNECTIONS: u8 = 8;

/// Minimum allowed connections per download.
pub const MIN_CONNECTIONS: u8 = 1;

/// Maximum allowed connections per download.
pub const MAX_CONNECTIONS: u8 = 32;

/// Default HTTP User-Agent used by `lindm`.
pub const DEFAULT_USER_AGENT: &str = "lindm/0.1";

/// TLS backend policy enforced across `lindm`.
///
/// Pure-Rust `rustls` is preferred over OpenSSL to preserve static portability
/// across Kali Linux and Zorin OS without system `libssl` ABI coupling.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TlsBackend {
    #[default]
    Rustls,
}

/// Core download engine configuration shared by the daemon and UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadConfig {
    pub max_concurrent_downloads: usize,
    pub segments_per_download: u8,
    pub tls_backend: TlsBackend,
}

impl Default for DownloadConfig {
    fn default() -> Self {
        Self {
            max_concurrent_downloads: 4,
            segments_per_download: DEFAULT_MAX_CONNECTIONS,
            tls_backend: TlsBackend::Rustls,
        }
    }
}

impl DownloadConfig {
    /// Validates configuration invariants before initializing runtime components.
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.max_concurrent_downloads == 0 {
            return Err(CoreError::InvalidConfig {
                field: "max_concurrent_downloads",
                reason: "must be at least 1".to_string(),
            });
        }

        if self.segments_per_download < MIN_CONNECTIONS
            || self.segments_per_download > MAX_CONNECTIONS
        {
            return Err(CoreError::InvalidConfig {
                field: "segments_per_download",
                reason: format!("must be between {MIN_CONNECTIONS} and {MAX_CONNECTIONS}"),
            });
        }

        Ok(())
    }
}

/// Worker connection spawn strategy for multi-connection downloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SpawnMode {
    /// Partition the file upfront and open up to `max_connections` immediately.
    #[default]
    AllAtOnce,
    /// Start with a single connection and ramp up by splitting active segments one by one.
    OneByOne,
}

/// General download manager settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GeneralSettings {
    pub max_connections: u8,
    pub spawn_mode: SpawnMode,
    /// Per-download bandwidth limit in KB/s (`0` = unlimited).
    pub bandwidth_limit_kbps: u64,
    pub default_ua: String,
    pub force_default_ua: bool,
    pub download_dir: PathBuf,
    pub create_category_folders: bool,
    pub temp_dir: PathBuf,
    pub preserve_server_mtime: bool,
    pub show_completion_dialog: bool,
    pub autostart: bool,
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            max_connections: DEFAULT_MAX_CONNECTIONS,
            spawn_mode: SpawnMode::AllAtOnce,
            bandwidth_limit_kbps: 0,
            default_ua: DEFAULT_USER_AGENT.to_string(),
            force_default_ua: false,
            download_dir: default_download_dir(),
            create_category_folders: false,
            temp_dir: std::env::temp_dir().join("lindm"),
            preserve_server_mtime: true,
            show_completion_dialog: true,
            autostart: false,
        }
    }
}

impl GeneralSettings {
    /// Validates general settings constraints.
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.max_connections < MIN_CONNECTIONS || self.max_connections > MAX_CONNECTIONS {
            return Err(CoreError::InvalidConfig {
                field: "general.max_connections",
                reason: format!("must be between {MIN_CONNECTIONS} and {MAX_CONNECTIONS}"),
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

    /// Resolves the effective User-Agent honoring `force_default_ua`.
    pub fn effective_user_agent<'a>(&'a self, override_ua: Option<&'a str>) -> &'a str {
        if self.force_default_ua {
            return self.default_ua.as_str();
        }
        match override_ua {
            Some(ua) if !ua.trim().is_empty() => ua,
            _ => self.default_ua.as_str(),
        }
    }

    /// Resolves the output directory for a filename, applying category folders when enabled.
    pub fn target_directory_for(&self, filename: &str) -> PathBuf {
        if !self.create_category_folders {
            return self.download_dir.clone();
        }
        self.download_dir.join(category_folder_for(filename))
    }
}

/// Proxy / SOCKS transport mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    #[default]
    None,
    Http,
    Socks5,
}

/// Optional credentials for proxy authentication.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyAuth {
    pub username: String,
    pub password: String,
}

/// Proxy / SOCKS5 configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ProxySettings {
    pub mode: ProxyMode,
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<ProxyAuth>,
}

impl ProxySettings {
    /// Validates proxy fields when a proxy mode is active.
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

    /// Builds a proxy URL (`http://host:port` or `socks5h://host:port`) when enabled.
    pub fn proxy_url(&self) -> Option<String> {
        let host = self.host.trim();
        match self.mode {
            ProxyMode::None => None,
            ProxyMode::Http => Some(format!("http://{host}:{}", self.port)),
            ProxyMode::Socks5 => Some(format!("socks5h://{host}:{}", self.port)),
        }
    }
}

/// Stored HTTP Basic Auth credentials bound to a domain or host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainCredential {
    pub domain: String,
    pub username: String,
    pub password: String,
}

/// Domain credential store used to authenticate downloads automatically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PasswordStore {
    #[serde(default)]
    pub entries: Vec<DomainCredential>,
}

impl PasswordStore {
    /// Inserts or updates credentials for a domain (normalized to lowercase).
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

    /// Removes credentials matching `domain`, returning `true` if an entry was removed.
    pub fn remove(&mut self, domain: &str) -> bool {
        let normalized = normalize_domain(domain);
        let before = self.entries.len();
        self.entries
            .retain(|entry| normalize_domain(&entry.domain) != normalized);
        self.entries.len() < before
    }

    /// Looks up the most specific credential matching `host` (exact match or parent domain).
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
                if normalized_host == candidate {
                    return Some((usize::MAX, entry));
                }
                if normalized_host.ends_with(&format!(".{candidate}")) {
                    return Some((candidate.len(), entry));
                }
                None
            })
            .max_by_key(|(specificity, _)| *specificity)
            .map(|(_, entry)| entry)
    }

    /// Looks up matching domain credentials for a raw URL.
    pub fn get_for_url(&self, raw_url: &str) -> Option<&DomainCredential> {
        let parsed = Url::parse(raw_url).ok()?;
        let host = parsed.host_str()?;
        self.get_for_host(host)
    }

    /// Validates all stored domain credential entries.
    pub fn validate(&self) -> Result<(), CoreError> {
        for entry in &self.entries {
            if normalize_domain(&entry.domain).is_empty() {
                return Err(CoreError::InvalidConfig {
                    field: "passwords.entries",
                    reason: "domain must not be empty".to_string(),
                });
            }
        }
        Ok(())
    }
}

/// Complete settings structure for `lindm` (General, Proxy/SOCKS, and Passwords).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Settings {
    #[serde(default)]
    pub general: GeneralSettings,
    #[serde(default)]
    pub proxy: ProxySettings,
    #[serde(default)]
    pub passwords: PasswordStore,
    #[serde(default)]
    pub tls_backend: TlsBackend,
}

impl Settings {
    /// Validates every section of the settings structure.
    pub fn validate(&self) -> Result<(), CoreError> {
        self.general.validate()?;
        self.proxy.validate()?;
        self.passwords.validate()?;
        Ok(())
    }
}

impl From<&Settings> for DownloadConfig {
    fn from(settings: &Settings) -> Self {
        Self {
            max_concurrent_downloads: 4,
            segments_per_download: settings.general.max_connections,
            tls_backend: settings.tls_backend,
        }
    }
}

fn default_download_dir() -> PathBuf {
    if let Ok(home) = std::env::var("HOME") {
        let trimmed = home.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("Downloads");
        }
    }
    PathBuf::from("Downloads")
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
