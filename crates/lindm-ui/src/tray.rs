use std::path::Path;
use std::process::Stdio;

use ksni::TrayMethods;
use tokio::sync::mpsc;

/// User actions triggered from the StatusNotifierItem system tray icon/menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ToggleWindow,
    ShowAddUrl,
    ShowSettings,
    QuitUi,
}

/// System tray item backed by `ksni` (pure-Rust D-Bus StatusNotifierItem).
#[derive(Debug)]
pub struct LindmTray {
    tx: mpsc::UnboundedSender<TrayCommand>,
    active_downloads: usize,
}

impl LindmTray {
    pub fn new(tx: mpsc::UnboundedSender<TrayCommand>) -> Self {
        Self {
            tx,
            active_downloads: 0,
        }
    }

    pub fn set_active_downloads(&mut self, count: usize) {
        self.active_downloads = count;
    }
}

impl ksni::Tray for LindmTray {
    fn id(&self) -> String {
        "lindm".to_string()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::ApplicationStatus
    }

    fn icon_name(&self) -> String {
        "folder-download".to_string()
    }

    fn title(&self) -> String {
        if self.active_downloads == 0 {
            "lindm".to_string()
        } else {
            format!("lindm ({} active)", self.active_downloads)
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayCommand::ToggleWindow);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{MenuItem, StandardItem};
        vec![
            StandardItem {
                label: "Show / Hide lindm".to_string(),
                icon_name: "view-restore".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayCommand::ToggleWindow);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Add URL…".to_string(),
                icon_name: "list-add".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayCommand::ShowAddUrl);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Settings…".to_string(),
                icon_name: "preferences-system".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayCommand::ShowSettings);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit UI (keep daemon running)".to_string(),
                icon_name: "application-exit".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayCommand::QuitUi);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Spawns the StatusNotifierItem tray service on the active Tokio runtime.
///
/// Returns `None` gracefully when no D-Bus session bus / tray watcher is available.
pub async fn spawn_tray(tx: mpsc::UnboundedSender<TrayCommand>) -> Option<ksni::Handle<LindmTray>> {
    match LindmTray::new(tx).assume_sni_available(true).spawn().await {
        Ok(handle) => Some(handle),
        Err(err) => {
            eprintln!("lindm-ui: system tray unavailable ({err}); continuing without tray icon");
            None
        }
    }
}

/// Builds `notify-send` CLI arguments with `--` before positional arguments to block option injection.
pub fn completion_notification_args(filename: &str, dest_path: &Path) -> [String; 5] {
    [
        "--app-name=lindm".to_string(),
        "--icon=folder-download".to_string(),
        "--".to_string(),
        "Download Complete".to_string(),
        format!("{filename}\nSaved to {}", dest_path.display()),
    ]
}

/// Sends a best-effort desktop notification on download completion via `notify-send`.
pub async fn send_completion_notification(filename: &str, dest_path: &Path) {
    // shortcut: uses notify-send CLI for broad Kali Xfce/GNOME/Zorin support without requiring a registered desktop-id portal; switch to zbus org.freedesktop.Notifications if interactive notification actions are needed.
    let _ = tokio::process::Command::new("notify-send")
        .args(completion_notification_args(filename, dest_path))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

/// Opens a file or directory using the desktop's default handler (`xdg-open`).
pub async fn open_with_default_app(path: &Path) {
    let _ = tokio::process::Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}
