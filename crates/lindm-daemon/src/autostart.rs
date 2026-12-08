use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context};

use crate::auth::xdg_config_home;

/// Default filename under `~/.config/autostart/`.
pub const AUTOSTART_FILENAME: &str = "lindm.desktop";

/// Canonical systemd user service unit name installed by packaging.
pub const SYSTEMD_USER_UNIT: &str = "lindm.service";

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

/// Standard directories searched by `systemd --user` for installed unit files.
fn default_systemd_unit_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::with_capacity(5);
    if let Ok(config_home) = xdg_config_home() {
        dirs.push(config_home.join("systemd").join("user"));
    }
    dirs.push(PathBuf::from("/etc/systemd/user"));
    dirs.push(PathBuf::from("/usr/local/lib/systemd/user"));
    dirs.push(PathBuf::from("/usr/lib/systemd/user"));
    dirs.push(PathBuf::from("/lib/systemd/user"));
    dirs
}

fn is_systemd_unit_installed_in(dirs: &[PathBuf]) -> bool {
    dirs.iter().any(|dir| dir.join(SYSTEMD_USER_UNIT).is_file())
}

/// Returns `true` if `lindm.service` is installed in a standard systemd user unit directory.
pub fn is_systemd_unit_installed() -> bool {
    is_systemd_unit_installed_in(&default_systemd_unit_dirs())
}

fn toggle_systemd_unit(enabled: bool) -> anyhow::Result<()> {
    let action = if enabled { "enable" } else { "disable" };
    let output = Command::new("systemctl")
        .args(["--user", action, SYSTEMD_USER_UNIT])
        .output()
        .with_context(|| format!("failed to run `systemctl --user {action} {SYSTEMD_USER_UNIT}`"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "`systemctl --user {action} {SYSTEMD_USER_UNIT}` exited with {}: {}",
            output.status,
            stderr.trim()
        );
    }
    Ok(())
}

fn apply_autostart_with<F>(
    desktop_path: &Path,
    enabled: bool,
    exec_path: &str,
    unit_dirs: &[PathBuf],
    toggle_systemd: F,
) -> anyhow::Result<()>
where
    F: FnOnce(bool) -> anyhow::Result<()>,
{
    if is_systemd_unit_installed_in(unit_dirs) {
        toggle_systemd(enabled)?;
        // Remove any stale XDG .desktop entry so systemd and desktop autostart never race on port 47291.
        set_autostart_at(desktop_path, false, exec_path)?;
        return Ok(());
    }
    set_autostart_at(desktop_path, enabled, exec_path)
}

/// Toggles autostart for the current user session, preferring systemd user unit `lindm.service`
/// when installed to avoid dual-autostart port conflicts with `~/.config/autostart/lindm.desktop`.
pub fn set_autostart_for_session(
    desktop_path: &Path,
    enabled: bool,
    exec_path: &str,
) -> anyhow::Result<()> {
    apply_autostart_with(
        desktop_path,
        enabled,
        exec_path,
        &default_systemd_unit_dirs(),
        toggle_systemd_unit,
    )
}

/// Toggles autostart via `lindm.service` when installed, or `~/.config/autostart/lindm.desktop`.
pub fn set_autostart(enabled: bool) -> anyhow::Result<PathBuf> {
    let path = default_autostart_path()?;
    let exec_path = std::env::current_exe()
        .ok()
        .and_then(|p| p.to_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| DEFAULT_DAEMON_EXEC.to_string());
    set_autostart_for_session(&path, enabled, &exec_path)?;
    Ok(path)
}

/// Returns `true` if the autostart `.desktop` entry exists at `path`.
pub fn is_autostart_enabled_at(path: &Path) -> bool {
    path.exists()
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use tempfile::TempDir;

    use super::*;

    #[test]
    fn prefers_systemd_unit_and_removes_competing_desktop_entry() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let unit_dir = temp.path().join("systemd-user");
        fs::create_dir_all(&unit_dir)?;
        fs::write(unit_dir.join(SYSTEMD_USER_UNIT), "[Unit]\n")?;

        let desktop_path = temp.path().join("autostart").join(AUTOSTART_FILENAME);
        set_autostart_at(&desktop_path, true, DEFAULT_DAEMON_EXEC)?;
        assert!(is_autostart_enabled_at(&desktop_path));

        let toggled = Cell::new(None);
        apply_autostart_with(
            &desktop_path,
            true,
            DEFAULT_DAEMON_EXEC,
            std::slice::from_ref(&unit_dir),
            |enabled| {
                toggled.set(Some(enabled));
                Ok(())
            },
        )?;
        assert_eq!(toggled.get(), Some(true));
        assert!(!is_autostart_enabled_at(&desktop_path));

        apply_autostart_with(
            &desktop_path,
            false,
            DEFAULT_DAEMON_EXEC,
            std::slice::from_ref(&unit_dir),
            |enabled| {
                toggled.set(Some(enabled));
                Ok(())
            },
        )?;
        assert_eq!(toggled.get(), Some(false));
        Ok(())
    }

    #[test]
    fn falls_back_to_desktop_entry_when_systemd_unit_is_absent() -> anyhow::Result<()> {
        let temp = TempDir::new()?;
        let empty_unit_dir = temp.path().join("systemd-user");
        let desktop_path = temp.path().join("autostart").join(AUTOSTART_FILENAME);

        let systemd_called = Cell::new(false);
        apply_autostart_with(
            &desktop_path,
            true,
            DEFAULT_DAEMON_EXEC,
            std::slice::from_ref(&empty_unit_dir),
            |_| {
                systemd_called.set(true);
                Ok(())
            },
        )?;
        assert!(!systemd_called.get());
        assert!(is_autostart_enabled_at(&desktop_path));
        Ok(())
    }
}
