use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::Context;
use lindm_client::{parent_folder, resolve_sibling_binary, DaemonClient, DaemonEndpoint};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiLaunchMode<'a> {
    Normal,
    Completed(&'a str),
    Progress(&'a str),
    Action(StartupAction),
}

fn build_daemon_child_cmd(bin: &Path, endpoint: &DaemonEndpoint) -> Command {
    let mut cmd = Command::new(bin);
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
    cmd
}

pub fn spawn_ui(endpoint: &DaemonEndpoint, mode: UiLaunchMode<'_>) -> anyhow::Result<()> {
    let bin = resolve_sibling_binary(ui_binary_name())
        .ok_or_else(|| anyhow::anyhow!("could not locate {}", ui_binary_name()))?;
    let mut cmd = build_daemon_child_cmd(&bin, endpoint);
    match mode {
        UiLaunchMode::Normal => {}
        UiLaunchMode::Completed(id) => {
            cmd.arg("--completed").arg(id);
        }
        UiLaunchMode::Progress(id) => {
            cmd.arg("--progress").arg(id);
        }
        UiLaunchMode::Action(StartupAction::AddUrl) => {
            cmd.arg("--add-url");
        }
        UiLaunchMode::Action(StartupAction::Settings) => {
            cmd.arg("--settings");
        }
    }
    cmd.spawn()
        .with_context(|| format!("failed to spawn {}", bin.display()))?;
    Ok(())
}

pub fn spawn_tray_if_needed(endpoint: &DaemonEndpoint) {
    if is_instance_running(&endpoint.config_dir, TRAY_INSTANCE_FILE) {
        return;
    }
    let Some(bin) = resolve_sibling_binary(tray_binary_name()) else {
        return;
    };
    let _ = build_daemon_child_cmd(&bin, endpoint).spawn();
}

pub use lindm_client::is_safe_open_path;

fn explorer_candidate(root: &Path) -> Option<PathBuf> {
    if !root.is_absolute() {
        return None;
    }
    let candidate = root.join("explorer.exe");
    candidate.is_file().then_some(candidate)
}

pub fn resolve_explorer_exe_from(
    system_root: Option<&OsStr>,
    windir: Option<&OsStr>,
    default_root: &Path,
) -> Option<PathBuf> {
    for root in [system_root, windir].into_iter().flatten() {
        if !root.is_empty() {
            if let Some(found) = explorer_candidate(Path::new(root)) {
                return Some(found);
            }
        }
    }
    explorer_candidate(default_root)
}

#[cfg(windows)]
fn resolve_explorer_exe() -> Option<PathBuf> {
    let sys_root = std::env::var_os("SystemRoot");
    let windir = std::env::var_os("WINDIR");
    resolve_explorer_exe_from(
        sys_root.as_deref(),
        windir.as_deref(),
        Path::new(r"C:\Windows"),
    )
}

/// Quotes an argument for Windows `explorer.exe` via `CommandExt::raw_arg` so commas and spaces
/// are preserved as a single argument and trailing backslashes cannot escape the closing quote.
pub fn quote_windows_explorer_arg(text: &str) -> Option<String> {
    if text.is_empty()
        || text.starts_with('/')
        || text.starts_with('-')
        || text.contains('"')
        || text.chars().any(char::is_control)
    {
        return None;
    }
    let trailing_backslashes = text.bytes().rev().take_while(|&b| b == b'\\').count();
    let mut out = String::with_capacity(text.len() + trailing_backslashes + 2);
    out.push('"');
    out.push_str(text);
    for _ in 0..trailing_backslashes {
        out.push('\\');
    }
    out.push('"');
    Some(out)
}

pub fn format_windows_explorer_path_arg(path: &Path) -> Option<String> {
    quote_windows_explorer_arg(path.to_str()?)
}

pub fn format_windows_explorer_url_arg(raw_url: &str) -> Option<String> {
    let trimmed = raw_url.trim();
    lindm_core::validate_download_url(trimmed).ok()?;
    quote_windows_explorer_arg(trimmed)
}

pub fn open_file(path: &Path) {
    if !is_safe_open_path(path) {
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let Some(explorer) = resolve_explorer_exe() else {
            return;
        };
        let Some(quoted) = format_windows_explorer_path_arg(path) else {
            return;
        };
        let _ = Command::new(explorer)
            .raw_arg(quoted)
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
    open_file(parent_folder(dest_path));
}

pub fn open_http_url(raw_url: &str) {
    let trimmed = raw_url.trim();
    if lindm_core::validate_download_url(trimmed).is_err() {
        return;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let Some(explorer) = resolve_explorer_exe() else {
            return;
        };
        let Some(quoted) = format_windows_explorer_url_arg(trimmed) else {
            return;
        };
        let _ = Command::new(explorer)
            .raw_arg(quoted)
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

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn windows_explorer_path_arg_quotes_commas_spaces_and_trailing_backslashes() {
        assert_eq!(
            format_windows_explorer_path_arg(Path::new(r"C:\Users\A\Downloads\a,b.pdf")).as_deref(),
            Some(r#""C:\Users\A\Downloads\a,b.pdf""#)
        );
        assert_eq!(
            format_windows_explorer_path_arg(Path::new(r"C:\Users\A\My Downloads, 2026\a, b.zip"))
                .as_deref(),
            Some(r#""C:\Users\A\My Downloads, 2026\a, b.zip""#)
        );
        assert_eq!(
            format_windows_explorer_path_arg(Path::new(r"C:\")).as_deref(),
            Some(r#""C:\\""#)
        );
        assert_eq!(
            format_windows_explorer_path_arg(Path::new(r"/select,C:\evil.exe")),
            None
        );
        assert_eq!(
            format_windows_explorer_path_arg(Path::new("C:\\Users\\a\"b\\file.pdf")),
            None
        );
        assert_eq!(
            format_windows_explorer_path_arg(Path::new("C:\\Users\\a\nb\\file.pdf")),
            None
        );
    }

    #[test]
    fn windows_explorer_url_arg_quotes_commas_and_rejects_unsafe_urls() {
        assert_eq!(
            format_windows_explorer_url_arg("https://cdn.example.com/w_800,h_600/img.jpg?a=1,2")
                .as_deref(),
            Some(r#""https://cdn.example.com/w_800,h_600/img.jpg?a=1,2""#)
        );
        assert_eq!(
            format_windows_explorer_url_arg("https://example.com/a\"b"),
            None
        );
        assert_eq!(
            format_windows_explorer_url_arg("https://example.com/a b"),
            None
        );
        assert_eq!(format_windows_explorer_url_arg("file:///etc/passwd"), None);
    }

    #[test]
    fn resolve_explorer_exe_never_falls_back_to_bare_relative_name() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let missing = dir.path().join("missing-root");
        assert_eq!(resolve_explorer_exe_from(None, None, &missing), None);
        assert_eq!(
            resolve_explorer_exe_from(
                Some(OsStr::new("relative-windows-dir")),
                Some(OsStr::new(".")),
                &missing
            ),
            None
        );

        let win_root = dir.path().join("Windows");
        std::fs::create_dir_all(&win_root)?;
        let explorer = win_root.join("explorer.exe");
        std::fs::write(&explorer, b"stub")?;
        assert_eq!(
            resolve_explorer_exe_from(Some(win_root.as_os_str()), None, &missing),
            Some(explorer.clone())
        );
        assert_eq!(
            resolve_explorer_exe_from(None, Some(win_root.as_os_str()), &missing),
            Some(explorer)
        );
        Ok(())
    }
}
