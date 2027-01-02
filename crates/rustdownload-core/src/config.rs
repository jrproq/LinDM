use std::fmt;
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use url::Url;

use crate::error::CoreError;

fn is_valid_http_header_value(raw: &str) -> bool {
    raw.bytes()
        .all(|b| b == b'\t' || (0x20..=0x7e).contains(&b))
}

pub const DEFAULT_MAX_CONNECTIONS: u8 = 8;

pub const MIN_CONNECTIONS: u8 = 1;

pub const MAX_CONNECTIONS: u8 = 32;

pub const DEFAULT_MAX_CONCURRENT_DOWNLOADS: u8 = 3;

pub const MIN_CONCURRENT_DOWNLOADS: u8 = 1;

pub const MAX_CONCURRENT_DOWNLOADS: u8 = 16;

pub const UI_SCALE_AUTO: u16 = 0;

pub const MIN_UI_SCALE_PERCENT: u16 = 90;

pub const MAX_UI_SCALE_PERCENT: u16 = 140;

pub const UI_SCALE_STEPS: [u16; 5] = [90, 100, 110, 125, 140];

const fn default_max_concurrent_downloads() -> u8 {
    DEFAULT_MAX_CONCURRENT_DOWNLOADS
}

const fn default_ui_scale_percent() -> u16 {
    UI_SCALE_AUTO
}

pub fn clamp_ui_scale_percent(percent: u16) -> u16 {
    if percent == UI_SCALE_AUTO {
        UI_SCALE_AUTO
    } else {
        percent.clamp(MIN_UI_SCALE_PERCENT, MAX_UI_SCALE_PERCENT)
    }
}

pub fn step_ui_scale_percent(current_effective_percent: u16, zoom_in: bool) -> u16 {
    if zoom_in {
        UI_SCALE_STEPS
            .into_iter()
            .find(|&step| step > current_effective_percent)
            .unwrap_or(MAX_UI_SCALE_PERCENT)
    } else {
        UI_SCALE_STEPS
            .into_iter()
            .rev()
            .find(|&step| step < current_effective_percent)
            .unwrap_or(MIN_UI_SCALE_PERCENT)
    }
}

const fn default_true() -> bool {
    true
}

pub const DEFAULT_USER_AGENT: &str = concat!("rustdownload/", env!("CARGO_PKG_VERSION"));

/// Returns `true` when `ua` is an auto-generated default `rustdownload/<semver>`
/// User-Agent so upgrades can refresh the version without touching custom values.
pub fn is_auto_generated_default_ua(ua: &str) -> bool {
    ua.trim()
        .strip_prefix("rustdownload/")
        .is_some_and(|version| crate::parse_semver(version).is_some())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SpawnMode {
    #[default]
    AllAtOnce,

    OneByOne,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryFolderRule {
    /// Subfolder relative to `download_dir`, an absolute path, or empty to stay in `download_dir`.
    pub folder: String,
    #[serde(default)]
    pub extensions: Vec<String>,
}

impl CategoryFolderRule {
    pub fn new(folder: impl Into<String>, extensions: &[&str]) -> Self {
        Self {
            folder: folder.into(),
            extensions: extensions.iter().map(|s| (*s).to_string()).collect(),
        }
    }

    pub fn resolve(&self, download_dir: &Path) -> PathBuf {
        let trimmed = self.folder.trim();
        if trimmed.is_empty() {
            return download_dir.to_path_buf();
        }
        let candidate = Path::new(trimmed);
        if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            download_dir.join(candidate)
        }
    }

    pub fn matches_extension(&self, ext_lower: &str) -> bool {
        self.extensions
            .iter()
            .any(|e| normalize_extension(e) == ext_lower)
    }

    pub fn validate(&self, field: &'static str) -> Result<(), CoreError> {
        let trimmed = self.folder.trim();
        if trimmed.chars().any(char::is_control) {
            return Err(CoreError::InvalidConfig {
                field,
                reason: "folder path contains control characters".to_string(),
            });
        }
        if !trimmed.is_empty() {
            let path = Path::new(trimmed);
            if path.has_root() && !path.is_absolute() {
                return Err(CoreError::InvalidConfig {
                    field,
                    reason: "drive-relative root path is not allowed; use a subfolder name or full absolute path".to_string(),
                });
            }
            for comp in path.components() {
                if matches!(comp, Component::ParentDir) {
                    return Err(CoreError::InvalidConfig {
                        field,
                        reason: "folder path must not contain `..` components".to_string(),
                    });
                }
            }
        }
        for ext in &self.extensions {
            let norm = normalize_extension(ext);
            if norm.is_empty() {
                continue;
            }
            if !norm
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'_'))
            {
                return Err(CoreError::InvalidConfig {
                    field,
                    reason: format!("invalid file extension `{ext}`"),
                });
            }
        }
        Ok(())
    }
}

fn normalize_extension(raw: &str) -> String {
    raw.trim().trim_start_matches('.').to_ascii_lowercase()
}

pub fn parse_extensions_csv(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split([',', ';', ' ', '\t', '\n']) {
        let norm = normalize_extension(part);
        if !norm.is_empty() && !out.contains(&norm) {
            out.push(norm);
        }
    }
    out
}

pub fn format_extensions_csv(extensions: &[String]) -> String {
    extensions.join(", ")
}

/// Validates an explicit per-download destination directory override.
/// Requires a non-empty absolute path free of control characters and `..` traversal.
pub fn validate_save_dir(raw: &str) -> Result<PathBuf, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidConfig {
            field: "save_dir",
            reason: "must not be empty".to_string(),
        });
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::InvalidConfig {
            field: "save_dir",
            reason: "contains control characters".to_string(),
        });
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(CoreError::InvalidConfig {
            field: "save_dir",
            reason: "must be an absolute directory path".to_string(),
        });
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir) {
            return Err(CoreError::InvalidConfig {
                field: "save_dir",
                reason: "must not contain `..` components".to_string(),
            });
        }
    }
    Ok(path.to_path_buf())
}

fn default_videos_category() -> CategoryFolderRule {
    CategoryFolderRule::new("Videos", &["mp4", "mkv", "webm", "avi", "mov", "flv"])
}

fn default_music_category() -> CategoryFolderRule {
    CategoryFolderRule::new(
        "Music",
        &["mp3", "flac", "ogg", "wav", "aac", "m4a", "opus"],
    )
}

fn default_archives_category() -> CategoryFolderRule {
    CategoryFolderRule::new(
        "Archives",
        &["zip", "tar", "gz", "xz", "zst", "bz2", "7z", "rar"],
    )
}

fn default_programs_category() -> CategoryFolderRule {
    CategoryFolderRule::new(
        "Programs",
        &[
            "deb", "rpm", "appimage", "iso", "img", "dmg", "bin", "exe", "msi", "sh",
        ],
    )
}

fn default_documents_category() -> CategoryFolderRule {
    CategoryFolderRule::new(
        "Documents",
        &[
            "pdf", "doc", "docx", "txt", "md", "odt", "csv", "xlsx", "pptx", "epub",
        ],
    )
}

fn default_other_category() -> CategoryFolderRule {
    CategoryFolderRule::new("", &[])
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategoryFolders {
    #[serde(default = "default_videos_category")]
    pub videos: CategoryFolderRule,
    #[serde(default = "default_music_category")]
    pub music: CategoryFolderRule,
    #[serde(default = "default_archives_category")]
    pub archives: CategoryFolderRule,
    #[serde(default = "default_programs_category")]
    pub programs: CategoryFolderRule,
    #[serde(default = "default_documents_category")]
    pub documents: CategoryFolderRule,
    #[serde(default = "default_other_category")]
    pub other: CategoryFolderRule,
}

impl Default for CategoryFolders {
    fn default() -> Self {
        Self {
            videos: default_videos_category(),
            music: default_music_category(),
            archives: default_archives_category(),
            programs: default_programs_category(),
            documents: default_documents_category(),
            other: default_other_category(),
        }
    }
}

impl CategoryFolders {
    pub fn validate(&self) -> Result<(), CoreError> {
        self.videos.validate("general.category_folders.videos")?;
        self.music.validate("general.category_folders.music")?;
        self.archives
            .validate("general.category_folders.archives")?;
        self.programs
            .validate("general.category_folders.programs")?;
        self.documents
            .validate("general.category_folders.documents")?;
        self.other.validate("general.category_folders.other")?;
        Ok(())
    }

    pub fn resolve_for_filename(&self, download_dir: &Path, filename: &str) -> PathBuf {
        let ext = Path::new(filename)
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase);

        if let Some(ext_lower) = ext.as_deref() {
            for rule in [
                &self.videos,
                &self.music,
                &self.archives,
                &self.programs,
                &self.documents,
            ] {
                if rule.matches_extension(ext_lower) {
                    return rule.resolve(download_dir);
                }
            }
        }
        self.other.resolve(download_dir)
    }

    pub fn summary(&self) -> String {
        let format_entry = |folder: &str| -> String {
            let trimmed = folder.trim();
            if trimmed.is_empty() {
                "Download folder".to_string()
            } else if Path::new(trimmed).is_absolute() {
                trimmed.to_string()
            } else {
                format!("{}/", trimmed.trim_end_matches(['/', '\\']))
            }
        };

        let named = [
            format_entry(&self.videos.folder),
            format_entry(&self.music.folder),
            format_entry(&self.archives.folder),
            format_entry(&self.programs.folder),
            format_entry(&self.documents.folder),
        ]
        .join(", ");

        let other_trimmed = self.other.folder.trim();
        let other_summary = if other_trimmed.is_empty() {
            "Other stays in Download folder".to_string()
        } else {
            format!("Other -> {}", format_entry(other_trimmed))
        };

        format!("{named} · {other_summary}")
    }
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
    #[serde(default)]
    pub category_folders: Box<CategoryFolders>,
    pub temp_dir: PathBuf,
    #[serde(default)]
    pub preserve_server_mtime: bool,
    pub show_completion_dialog: bool,
    #[serde(default = "default_true")]
    pub show_progress_window: bool,
    pub autostart: bool,
    #[serde(default = "default_true")]
    pub close_to_tray: bool,
    #[serde(default = "default_ui_scale_percent")]
    pub ui_scale_percent: u16,
    #[serde(default = "default_true")]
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
            category_folders: Box::new(CategoryFolders::default()),
            temp_dir: default_temp_dir(),
            preserve_server_mtime: false,
            show_completion_dialog: true,
            show_progress_window: true,
            autostart: false,
            close_to_tray: true,
            ui_scale_percent: UI_SCALE_AUTO,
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
        if !(MIN_CONNECTIONS..=MAX_CONNECTIONS).contains(&self.max_connections) {
            return Err(CoreError::InvalidConfig {
                field: "general.max_connections",
                reason: format!("must be between {MIN_CONNECTIONS} and {MAX_CONNECTIONS}"),
            });
        }

        if !(MIN_CONCURRENT_DOWNLOADS..=MAX_CONCURRENT_DOWNLOADS)
            .contains(&self.max_concurrent_downloads)
        {
            return Err(CoreError::InvalidConfig {
                field: "general.max_concurrent_downloads",
                reason: format!(
                    "must be between {MIN_CONCURRENT_DOWNLOADS} and {MAX_CONCURRENT_DOWNLOADS}"
                ),
            });
        }

        let ua = self.default_ua.trim();
        if ua.is_empty() {
            return Err(CoreError::InvalidConfig {
                field: "general.default_ua",
                reason: "must not be empty".to_string(),
            });
        }
        if !is_valid_http_header_value(ua) {
            return Err(CoreError::InvalidConfig {
                field: "general.default_ua",
                reason: "contains invalid HTTP header characters".to_string(),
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

        if self.ui_scale_percent != UI_SCALE_AUTO
            && !(MIN_UI_SCALE_PERCENT..=MAX_UI_SCALE_PERCENT).contains(&self.ui_scale_percent)
        {
            return Err(CoreError::InvalidConfig {
                field: "general.ui_scale_percent",
                reason: format!(
                    "must be 0 (Auto) or between {MIN_UI_SCALE_PERCENT} and {MAX_UI_SCALE_PERCENT}"
                ),
            });
        }

        self.category_folders.validate()?;

        Ok(())
    }

    pub fn effective_user_agent<'a>(&'a self, override_ua: Option<&'a str>) -> &'a str {
        if self.force_default_ua {
            return self.default_ua.trim();
        }
        match override_ua.map(str::trim) {
            Some(ua) if !ua.is_empty() && is_valid_http_header_value(ua) => ua,
            _ => self.default_ua.trim(),
        }
    }

    pub fn target_directory_for(&self, filename: &str) -> PathBuf {
        if !self.create_category_folders {
            return self.download_dir.clone();
        }
        self.category_folders
            .resolve_for_filename(&self.download_dir, filename)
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

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxyAuth {
    pub username: String,
    pub password: String,
}

impl fmt::Debug for ProxyAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyAuth")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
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

        let host = self.host.trim();
        if host.is_empty() {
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

        if host.chars().any(|c| {
            c.is_whitespace() || c.is_control() || matches!(c, '@' | '/' | '\\' | '?' | '#')
        }) {
            return Err(CoreError::InvalidConfig {
                field: "proxy.host",
                reason:
                    "must be a bare hostname or IP address without scheme, path, or credentials"
                        .to_string(),
            });
        }

        let Some(url_str) = self.proxy_url() else {
            return Err(CoreError::InvalidConfig {
                field: "proxy.host",
                reason: "invalid proxy configuration".to_string(),
            });
        };
        let parsed = Url::parse(&url_str).map_err(|_| CoreError::InvalidConfig {
            field: "proxy.host",
            reason: "must be a valid hostname or IP address".to_string(),
        })?;
        if parsed.host().is_none()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || !matches!(parsed.path(), "" | "/")
            || parsed.port_or_known_default() != Some(self.port)
        {
            return Err(CoreError::InvalidConfig {
                field: "proxy.host",
                reason:
                    "must be a bare hostname or IP address without authority or path components"
                        .to_string(),
            });
        }

        Ok(())
    }

    pub fn proxy_url(&self) -> Option<String> {
        let host = self.host.trim();
        let formatted_host = if host.parse::<std::net::Ipv6Addr>().is_ok() {
            format!("[{host}]")
        } else {
            host.to_string()
        };
        match self.mode {
            ProxyMode::None => None,
            ProxyMode::Http => Some(format!("http://{formatted_host}:{}", self.port)),
            ProxyMode::Socks5 => Some(format!("socks5h://{formatted_host}:{}", self.port)),
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainCredential {
    pub domain: String,
    pub username: String,
    pub password: String,
}

impl fmt::Debug for DomainCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DomainCredential")
            .field("domain", &self.domain)
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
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
                        && normalized_host
                            .strip_suffix(suffix)
                            .is_some_and(|prefix| prefix.ends_with('.'))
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
            let raw = entry.domain.trim();
            if raw.is_empty() || raw.starts_with('.') || raw.ends_with('.') {
                return Err(CoreError::InvalidConfig {
                    field: "passwords.entries",
                    reason: "domain must be a valid host or wildcard pattern".to_string(),
                });
            }
            let body = raw.strip_prefix("*.").unwrap_or(raw);
            if body.is_empty()
                || body.starts_with('.')
                || body.ends_with('.')
                || body.contains("..")
                || body.chars().any(|c| {
                    c.is_whitespace()
                        || c.is_control()
                        || matches!(c, '*' | '/' | '\\' | ':' | '?' | '#' | '@')
                })
            {
                return Err(CoreError::InvalidConfig {
                    field: "passwords.entries",
                    reason: "domain must be a valid host or wildcard pattern".to_string(),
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
    /// Migrates legacy settings values on load:
    /// - clamps out-of-range UI scale values (e.g. legacy 85 -> 90, 150 -> 140)
    /// - refreshes auto-generated `rustdownload/<old>` User-Agent to the current version
    ///   while preserving any custom User-Agent.
    pub fn migrate_on_load(&mut self) -> bool {
        let mut changed = false;
        let clamped = clamp_ui_scale_percent(self.general.ui_scale_percent);
        if self.general.ui_scale_percent != clamped {
            self.general.ui_scale_percent = clamped;
            changed = true;
        }
        if is_auto_generated_default_ua(&self.general.default_ua)
            && self.general.default_ua.trim() != DEFAULT_USER_AGENT
        {
            self.general.default_ua = DEFAULT_USER_AGENT.to_string();
            changed = true;
        }
        changed
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        self.general.validate()?;
        self.proxy.validate()?;
        self.passwords.validate()?;
        Ok(())
    }
}

fn non_empty_trimmed_str(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|s| !s.is_empty())
}

#[cfg(any(windows, test))]
fn resolve_windows_config_dir(
    local_app_data: Option<&str>,
    user_profile: Option<&str>,
) -> Option<PathBuf> {
    if let Some(dir) = non_empty_trimmed_str(local_app_data) {
        return Some(PathBuf::from(dir).join("rustdownload"));
    }
    if let Some(profile) = non_empty_trimmed_str(user_profile) {
        return Some(
            PathBuf::from(profile)
                .join("AppData")
                .join("Local")
                .join("rustdownload"),
        );
    }
    None
}

#[cfg(any(not(windows), test))]
fn resolve_unix_config_dir(xdg_config_home: Option<&str>, home: Option<&str>) -> Option<PathBuf> {
    if let Some(xdg) = non_empty_trimmed_str(xdg_config_home) {
        return Some(PathBuf::from(xdg).join("rustdownload"));
    }
    if let Some(h) = non_empty_trimmed_str(home) {
        return Some(PathBuf::from(h).join(".config").join("rustdownload"));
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
    if let Some(profile) = non_empty_trimmed_str(user_profile) {
        return PathBuf::from(profile).join("Downloads");
    }
    if let Some(h) = non_empty_trimmed_str(home) {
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
    try_default_config_dir().unwrap_or_else(|_| PathBuf::from("rustdownload"))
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
        if let Some(home) = non_empty_trimmed_str(std::env::var("HOME").ok().as_deref()) {
            return PathBuf::from(home).join("Downloads");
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
        if let Some(xdg) = non_empty_trimmed_str(std::env::var("XDG_CACHE_HOME").ok().as_deref()) {
            return PathBuf::from(xdg).join("rustdownload").join("parts");
        }
        if let Some(home) = non_empty_trimmed_str(std::env::var("HOME").ok().as_deref()) {
            return PathBuf::from(home)
                .join(".cache")
                .join("rustdownload")
                .join("parts");
        }
        PathBuf::from("rustdownload").join("parts")
    }
}

fn normalize_domain(domain: &str) -> String {
    domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase()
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
            Some(PathBuf::from(r"C:\Users\alice\AppData\Local").join("rustdownload"))
        );
        assert_eq!(
            resolve_windows_config_dir(Some("  "), Some(r"C:\Users\alice")),
            Some(
                PathBuf::from(r"C:\Users\alice")
                    .join("AppData")
                    .join("Local")
                    .join("rustdownload")
            )
        );
        assert_eq!(resolve_windows_config_dir(None, None), None);
        assert_eq!(
            resolve_unix_config_dir(Some("/xdg"), Some("/home/alice")),
            Some(PathBuf::from("/xdg/rustdownload"))
        );
        assert_eq!(
            resolve_unix_config_dir(Some("  "), Some("/home/alice")),
            Some(PathBuf::from("/home/alice/.config/rustdownload"))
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
        assert!(!defaults.general.preserve_server_mtime);
        assert!(defaults.general.close_to_tray);
        assert_eq!(defaults.general.ui_scale_percent, UI_SCALE_AUTO);
        assert!(defaults.general.show_progress_window);
        assert!(defaults.general.check_updates_on_startup);
        assert_eq!(defaults.general.last_update_check_ts, None);
        assert_eq!(defaults.general.last_update_etag, None);
        assert_eq!(defaults.general.last_known_latest_version, None);
        assert_eq!(defaults.general.last_known_release_url, None);
        assert_eq!(defaults.general.dismissed_update_version, None);
    }

    #[test]
    fn proxy_settings_brackets_ipv6_and_rejects_authority_injection() {
        let ipv6_bare = ProxySettings {
            mode: ProxyMode::Http,
            host: "::1".to_string(),
            port: 8080,
            auth: None,
        };
        assert!(ipv6_bare.validate().is_ok());
        assert_eq!(ipv6_bare.proxy_url().as_deref(), Some("http://[::1]:8080"));

        let ipv6_socks = ProxySettings {
            mode: ProxyMode::Socks5,
            host: "2001:db8::1".to_string(),
            port: 1080,
            auth: None,
        };
        assert!(ipv6_socks.validate().is_ok());
        assert_eq!(
            ipv6_socks.proxy_url().as_deref(),
            Some("socks5h://[2001:db8::1]:1080")
        );

        let ipv6_bracketed = ProxySettings {
            mode: ProxyMode::Http,
            host: "[::1]".to_string(),
            port: 8080,
            auth: None,
        };
        assert!(ipv6_bracketed.validate().is_ok());
        assert_eq!(
            ipv6_bracketed.proxy_url().as_deref(),
            Some("http://[::1]:8080")
        );

        let http_default_port = ProxySettings {
            mode: ProxyMode::Http,
            host: "proxy.example.com".to_string(),
            port: 80,
            auth: None,
        };
        assert!(http_default_port.validate().is_ok());

        for bad_host in [
            "http://proxy",
            "proxy:8080",
            "user:pass@proxy",
            "@proxy",
            "proxy/a",
            "proxy?a=1",
            "proxy#frag",
            "pro xy",
            "[::1",
        ] {
            let bad = ProxySettings {
                mode: ProxyMode::Http,
                host: bad_host.to_string(),
                port: 8080,
                auth: None,
            };
            assert!(
                bad.validate().is_err(),
                "expected invalid proxy host `{bad_host}` to fail validation"
            );
        }
    }

    #[test]
    fn user_agent_and_password_store_validation_and_redacted_debug() {
        assert_eq!(
            DEFAULT_USER_AGENT,
            concat!("rustdownload/", env!("CARGO_PKG_VERSION"))
        );

        let mut settings = Settings::default();
        settings.general.default_ua = "bad\nua".to_string();
        assert!(settings.general.validate().is_err());

        settings.general.default_ua = "  CustomUA/1.0  ".to_string();
        assert!(settings.general.validate().is_ok());
        assert_eq!(
            settings
                .general
                .effective_user_agent(Some("  Override/2.0  ")),
            "Override/2.0"
        );
        assert_eq!(
            settings.general.effective_user_agent(Some("bad\r\nua")),
            "CustomUA/1.0"
        );

        let mut valid_store = PasswordStore::default();
        valid_store.entries.push(DomainCredential {
            domain: "*.example.org".to_string(),
            username: "u".to_string(),
            password: "super-secret-password".to_string(),
        });
        assert!(valid_store.validate().is_ok());
        let dbg_cred = format!("{:?}", valid_store.entries[0]);
        assert!(!dbg_cred.contains("super-secret-password"));
        assert!(dbg_cred.contains("[REDACTED]"));

        let auth = ProxyAuth {
            username: "proxyuser".to_string(),
            password: "proxy-secret-password".to_string(),
        };
        let dbg_auth = format!("{auth:?}");
        assert!(!dbg_auth.contains("proxy-secret-password"));
        assert!(dbg_auth.contains("[REDACTED]"));

        for bad_domain in [
            "",
            "*",
            "*.",
            "*..example.org",
            ".example.org",
            "example.org.",
            "https://example.org",
            "example.org/path",
            "example.org:8080",
            "bad host.org",
        ] {
            let mut store = PasswordStore::default();
            store.entries.push(DomainCredential {
                domain: bad_domain.to_string(),
                username: "u".to_string(),
                password: "p".to_string(),
            });
            assert!(
                store.validate().is_err(),
                "expected invalid password domain `{bad_domain}` to fail validation"
            );
        }
    }

    #[test]
    fn category_folders_resolve_subfolders_absolute_paths_and_fallbacks() {
        let mut settings = Settings::default();
        settings.general.download_dir = PathBuf::from("/downloads");
        settings.general.create_category_folders = false;

        // When disabled, everything stays directly in download_dir.
        assert_eq!(
            settings.general.target_directory_for("movie.mp4"),
            PathBuf::from("/downloads")
        );

        settings.general.create_category_folders = true;
        assert_eq!(
            settings.general.target_directory_for("movie.MP4"),
            PathBuf::from("/downloads/Videos")
        );
        assert_eq!(
            settings.general.target_directory_for("track.flac"),
            PathBuf::from("/downloads/Music")
        );
        assert_eq!(
            settings.general.target_directory_for("bundle.tar.gz"),
            PathBuf::from("/downloads/Archives")
        );
        assert_eq!(
            settings.general.target_directory_for("installer.exe"),
            PathBuf::from("/downloads/Programs")
        );
        assert_eq!(
            settings.general.target_directory_for("report.pdf"),
            PathBuf::from("/downloads/Documents")
        );
        // Unmatched extensions default to staying in Download folder.
        assert_eq!(
            settings.general.target_directory_for("photo.raw"),
            PathBuf::from("/downloads")
        );
        assert_eq!(
            settings.general.category_folders.summary(),
            "Videos/, Music/, Archives/, Programs/, Documents/ · Other stays in Download folder"
        );

        // Custom subfolder, custom absolute path, custom extension, and custom Other folder.
        settings.general.category_folders.videos.folder = "Clips/HD".to_string();
        settings
            .general
            .category_folders
            .videos
            .extensions
            .push("m4v".to_string());
        settings.general.category_folders.music.folder = "/media/audio".to_string();
        settings.general.category_folders.other.folder = "Misc".to_string();
        assert!(settings.validate().is_ok());

        assert_eq!(
            settings.general.target_directory_for("clip.m4v"),
            PathBuf::from("/downloads/Clips/HD")
        );
        assert_eq!(
            settings.general.target_directory_for("song.mp3"),
            PathBuf::from("/media/audio")
        );
        assert_eq!(
            settings.general.target_directory_for("readme.unknown"),
            PathBuf::from("/downloads/Misc")
        );

        // Reject path traversal in relative subfolder names and invalid extensions.
        let mut traversal = settings.clone();
        traversal.general.category_folders.videos.folder = "../escape".to_string();
        assert!(traversal.validate().is_err());

        let mut bad_ext = settings.clone();
        bad_ext.general.category_folders.archives.extensions = vec!["zip/bad".to_string()];
        assert!(bad_ext.validate().is_err());

        #[cfg(windows)]
        {
            let mut drive_rel = settings.clone();
            drive_rel.general.category_folders.videos.folder = r"\Windows\Temp".to_string();
            assert!(drive_rel.validate().is_err());
        }
    }

    #[test]
    fn parse_extensions_csv_normalizes_and_deduplicates() {
        assert_eq!(
            parse_extensions_csv(" .MP4, mkv ; webm  mp4 "),
            vec!["mp4", "mkv", "webm"]
        );
    }

    #[test]
    fn validate_save_dir_accepts_absolute_and_rejects_relative_or_traversal() {
        let abs = if cfg!(windows) {
            r"C:\Users\alice\Custom"
        } else {
            "/mnt/data/downloads"
        };
        assert_eq!(validate_save_dir(abs).unwrap(), PathBuf::from(abs));
        assert!(validate_save_dir("").is_err());
        assert!(validate_save_dir("   ").is_err());
        assert!(validate_save_dir("relative/dir").is_err());
        assert!(validate_save_dir("/mnt/data/../escape").is_err());
        assert!(validate_save_dir("/mnt/data/\nfoo").is_err());
    }

    #[test]
    fn ui_scale_percent_validation_clamping_and_stepping() {
        let mut settings = Settings::default();
        assert_eq!(settings.general.ui_scale_percent, UI_SCALE_AUTO);
        assert!(settings.validate().is_ok());

        for step in UI_SCALE_STEPS {
            settings.general.ui_scale_percent = step;
            assert!(settings.validate().is_ok(), "step {step} must be valid");
        }

        for invalid in [1, 85, 89, 141, 150, 200] {
            settings.general.ui_scale_percent = invalid;
            assert!(
                settings.validate().is_err(),
                "scale {invalid} must fail validation"
            );
        }

        assert_eq!(clamp_ui_scale_percent(0), 0);
        assert_eq!(clamp_ui_scale_percent(50), MIN_UI_SCALE_PERCENT);
        assert_eq!(clamp_ui_scale_percent(85), 90);
        assert_eq!(clamp_ui_scale_percent(125), 125);
        assert_eq!(clamp_ui_scale_percent(150), 140);
        assert_eq!(clamp_ui_scale_percent(250), MAX_UI_SCALE_PERCENT);

        assert_eq!(step_ui_scale_percent(100, true), 110);
        assert_eq!(step_ui_scale_percent(100, false), 90);
        assert_eq!(step_ui_scale_percent(125, true), 140);
        assert_eq!(step_ui_scale_percent(140, true), 140);
        assert_eq!(step_ui_scale_percent(90, false), 90);
        assert_eq!(step_ui_scale_percent(115, true), 125);
        assert_eq!(step_ui_scale_percent(115, false), 110);
    }

    #[test]
    fn migrate_on_load_clamps_legacy_scale_and_refreshes_default_ua_only() {
        let mut legacy = Settings::default();
        legacy.general.ui_scale_percent = 85;
        legacy.general.default_ua = "rustdownload/1.0.0".to_string();
        assert!(legacy.migrate_on_load());
        assert_eq!(legacy.general.ui_scale_percent, 90);
        assert_eq!(legacy.general.default_ua, DEFAULT_USER_AGENT);
        assert!(!legacy.migrate_on_load());
        assert!(legacy.validate().is_ok());

        let mut high_scale = Settings::default();
        high_scale.general.ui_scale_percent = 150;
        high_scale.general.default_ua = "Mozilla/5.0 (Custom Browser)".to_string();
        assert!(high_scale.migrate_on_load());
        assert_eq!(high_scale.general.ui_scale_percent, 140);
        assert_eq!(
            high_scale.general.default_ua,
            "Mozilla/5.0 (Custom Browser)"
        );
        assert!(high_scale.validate().is_ok());

        // Custom UA with a rustdownload prefix but non-semver suffix stays untouched.
        let mut custom_prefix = Settings::default();
        custom_prefix.general.default_ua = "rustdownload/custom-build".to_string();
        assert!(!custom_prefix.migrate_on_load());
        assert_eq!(
            custom_prefix.general.default_ua,
            "rustdownload/custom-build"
        );
    }
}
