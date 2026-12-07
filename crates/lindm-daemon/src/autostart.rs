use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::Context;

use crate::auth::xdg_config_home;

/// Default filename under `~/.config/autostart/`.
pub const AUTOSTART_FILENAME: &str = "lindm.desktop";

/// Default binary path written to the autostart `.desktop` entry when `current_exe` is unavailable.
pub const DEFAULT_DAEMON_EXEC: &str = "/usr/bin/lindm-daemon";

/// Returns the default XDG autostart desktop file path (`~/.config/autostart/lindm.desktop`).
pub fn default_autostart_path() -> anyhow::Result<PathBuf> {
    Ok(xdg_config_home()?.join("autostart").join(AUTOSTART_FILENAME))
}

/// Writes or removes an XDG autostart `.desktop` entry at `path`.
pub fn set_autostart_at(path: &Path, enabled: bool, exec_path: &str) -> anyhow::Result<()> {
    if !enabled {
        match fs::remove_file(path) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) => {
                return Err(err).with_context(|| {
                    format!("failed to remove autostart file {}", path.display())
                });
            }
        }
    }

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| {
                format!(
                    "failed to create autostart directory {}",
                    parent.display()
                )
            })?;
        }
    }

    let exec = if exec_path.trim().is_empty() {
        DEFAULT_DAEMON_EXEC
    } else {
        exec_path.trim()
    };

    let content = format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=lindm\n\
         Comment=Pure-Rust Linux Download Manager Daemon\n\
         Exec={exec}\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    );

    fs::write(path, content)
        .with_context(|| format!("failed to write autostart file {}", path.display()))?;
    Ok(())
}

/// Toggles `~/.config/autostart/lindm.desktop` using the current executable path.
pub fn set_autostart(enabled: bool) -> anyhow::Result<PathBuf> {
    let path = default_autostart_path()?;
    let exec_path = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| DEFAULT_DAEMON_EXEC.to_string());
    set_autostart_at(&path, enabled, &exec_path)?;
    Ok(path)
}

/// Returns `true` if the autostart `.desktop` entry exists at `path`.
pub fn is_autostart_enabled_at(path: &Path) -> bool {
    path.exists()
}
