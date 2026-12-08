use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use lindm_client::{format_bytes, DownloadItem};
use lindm_core::{PersistedStatus, Settings, MAX_CONNECTIONS, MIN_CONNECTIONS};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    ExitUiOnly,
    ConfirmActiveDownloads,
    ShutdownAll,
}

pub fn decide_close_action(close_to_tray: bool, active_downloads: usize) -> CloseAction {
    if close_to_tray {
        CloseAction::ExitUiOnly
    } else if active_downloads > 0 {
        CloseAction::ConfirmActiveDownloads
    } else {
        CloseAction::ShutdownAll
    }
}

pub fn should_tray_spawn_completion(show_completion_dialog: bool, main_ui_open: bool) -> bool {
    show_completion_dialog && !main_ui_open
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilterTab {
    #[default]
    All,
    Active,
    Paused,
    Completed,
}

impl FilterTab {
    pub fn matches(self, status: PersistedStatus) -> bool {
        match self {
            Self::All => true,
            Self::Active => matches!(
                status,
                PersistedStatus::Downloading | PersistedStatus::Queued
            ),
            Self::Paused => matches!(status, PersistedStatus::Paused | PersistedStatus::Failed),
            Self::Completed => status == PersistedStatus::Completed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsDraft {
    pub download_dir: String,
    pub max_connections: u8,
    pub bandwidth_limit_kbps: u64,
    pub autostart: bool,
    pub close_to_tray: bool,
    pub show_completion_dialog: bool,
}

impl SettingsDraft {
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            download_dir: settings.general.download_dir.to_string_lossy().into_owned(),
            max_connections: settings.general.max_connections,
            bandwidth_limit_kbps: settings.general.bandwidth_limit_kbps,
            autostart: settings.general.autostart,
            close_to_tray: settings.general.close_to_tray,
            show_completion_dialog: settings.general.show_completion_dialog,
        }
    }

    pub fn apply_to(&self, base: &Settings) -> Result<Settings, String> {
        let mut next = base.clone();
        next.general.download_dir = PathBuf::from(self.download_dir.trim());
        next.general.max_connections = self.max_connections.clamp(MIN_CONNECTIONS, MAX_CONNECTIONS);
        next.general.bandwidth_limit_kbps = self.bandwidth_limit_kbps;
        next.general.autostart = self.autostart;
        next.general.close_to_tray = self.close_to_tray;
        next.general.show_completion_dialog = self.show_completion_dialog;
        next.validate().map_err(|err| err.to_string())?;
        Ok(next)
    }
}

pub struct AtomicFlagGuard {
    flag: Arc<AtomicBool>,
}

impl AtomicFlagGuard {
    pub fn try_acquire(flag: &Arc<AtomicBool>) -> Option<Self> {
        flag.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self {
                flag: Arc::clone(flag),
            })
    }
}

impl Drop for AtomicFlagGuard {
    fn drop(&mut self) {
        self.flag.store(false, Ordering::Release);
    }
}

pub fn completion_dialog_subtitle(item: &DownloadItem) -> String {
    let size = item
        .total_bytes
        .or(Some(item.downloaded_bytes))
        .map(format_bytes)
        .unwrap_or_else(|| "Unknown size".to_string());
    format!("{size} • Saved to {}", item.dest_path.display())
}
