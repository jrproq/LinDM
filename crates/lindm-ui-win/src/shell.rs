use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::Context;
use lindm_client::{DaemonClient, DaemonEndpoint};

use crate::cli::StartupAction;
use crate::instance::{is_instance_running, TRAY_INSTANCE_FILE};

const DAEMON_BOOT_ATTEMPTS: usize = 3;
const DAEMON_BOOT_RETRY_DELAY: Duration = Duration::from_millis(250);

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub async fn retry_connect_daemon<F, Fut>(
    attempts: usize,
    retry_delay: Duration,
    mut connect: F,
) -> Option<DaemonClient>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<DaemonClient>>,
{
    let max_attempts = attempts.max(1);
    for attempt in 0..max_attempts {
        if let Ok(client) = connect().await {
            return Some(client);
        }
        if attempt + 1 < max_attempts {
            tokio::time::sleep(retry_delay).await;
        }
    }
    None
}

pub async fn ensure_daemon_running(endpoint: &DaemonEndpoint) -> Option<DaemonClient> {
    retry_connect_daemon(DAEMON_BOOT_ATTEMPTS, DAEMON_BOOT_RETRY_DELAY, || {
        DaemonClient::connect_or_spawn(endpoint.clone())
    })
    .await
}

pub fn ui_binary_name() -> &'static str {
    #[cfg(windows)]
    {
        "lindm-ui-win.exe"
    }
    #[cfg(not(windows))]
    {
        "lindm-ui-win"
    }
}

pub fn tray_binary_name() -> &'static str {
    #[cfg(windows)]
    {
        "lindm-tray.exe"
    }
    #[cfg(not(windows))]
    {
        "lindm-tray"
    }
}

pub fn resolve_sibling_binary(name: &str) -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(name);
            if sibling.is_file() {
                return sibling;
            }
        }
    }
    PathBuf::from(name)
}

pub fn spawn_ui(endpoint: &DaemonEndpoint, completed_id: Option<&str>) -> anyhow::Result<()> {
    spawn_ui_args(endpoint, completed_id, None, None)
}

pub fn spawn_ui_progress(endpoint: &DaemonEndpoint, download_id: &str) -> anyhow::Result<()> {
    spawn_ui_args(endpoint, None, Some(download_id), None)
}

pub fn spawn_ui_with_action(
    endpoint: &DaemonEndpoint,
    completed_id: Option<&str>,
    action: Option<StartupAction>,
) -> anyhow::Result<()> {
    spawn_ui_args(endpoint, completed_id, None, action)
}

fn spawn_ui_args(
    endpoint: &DaemonEndpoint,
    completed_id: Option<&str>,
    progress_id: Option<&str>,
    action: Option<StartupAction>,
) -> anyhow::Result<()> {
    let bin = resolve_sibling_binary(ui_binary_name());
    let mut cmd = Command::new(&bin);
    cmd.arg("--port")
        .arg(endpoint.port.to_string())
        .arg("--config-dir")
        .arg(&endpoint.config_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if let Some(id) = completed_id {
        cmd.arg("--completed").arg(id);
    }
    if let Some(id) = progress_id {
        cmd.arg("--progress").arg(id);
    }
    match action {
        Some(StartupAction::AddUrl) => {
            cmd.arg("--add-url");
        }
        Some(StartupAction::Settings) => {
            cmd.arg("--settings");
        }
        None => {}
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn()
        .with_context(|| format!("failed to spawn {}", bin.display()))?;
    Ok(())
}

pub fn spawn_tray_if_needed(endpoint: &DaemonEndpoint) {
    if is_instance_running(&endpoint.config_dir, TRAY_INSTANCE_FILE) {
        return;
    }
    let bin = resolve_sibling_binary(tray_binary_name());
    let mut cmd = Command::new(&bin);
    cmd.arg("--port")
        .arg(endpoint.port.to_string())
        .arg("--config-dir")
        .arg(&endpoint.config_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd.spawn();
}

pub use lindm_client::is_safe_open_path;

#[cfg(windows)]
fn resolve_explorer_exe() -> PathBuf {
    std::env::var_os("SystemRoot")
        .filter(|v| !v.is_empty())
        .map(|root| PathBuf::from(root).join("explorer.exe"))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("explorer.exe"))
}

pub fn open_file(path: &Path) {
    if !is_safe_open_path(path) {
        return;
    }
    #[cfg(windows)]
    {
        let text = path.to_string_lossy();
        if text.starts_with('/') {
            return;
        }
        let _ = Command::new(resolve_explorer_exe())
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("xdg-open")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

pub fn open_folder(dest_path: &Path) {
    let target = dest_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(dest_path);
    open_file(target);
}

pub fn open_http_url(raw_url: &str) {
    let trimmed = raw_url.trim();
    if lindm_core::validate_download_url(trimmed).is_err() {
        return;
    }
    #[cfg(windows)]
    {
        let _ = Command::new(resolve_explorer_exe())
            .arg(trimmed)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("xdg-open")
            .arg(trimmed)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}
