use anyhow::bail;

pub const AUTOSTART_FILENAME: &str = "lindm.desktop";

pub const SYSTEMD_USER_UNIT: &str = "lindm.service";

pub const WINDOWS_RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

pub const WINDOWS_RUN_VALUE: &str = "LinDM";

#[cfg(unix)]
pub const DEFAULT_DAEMON_EXEC: &str = "/usr/bin/lindm-daemon";

#[cfg(windows)]
pub const DEFAULT_DAEMON_EXEC: &str = "lindm-tray.exe";

#[cfg(any(windows, test))]
pub fn resolve_windows_autostart_exec(
    current_exe: Option<&std::path::Path>,
    tray_exists: bool,
) -> String {
    if let Some(exe) = current_exe {
        if tray_exists {
            let tray = exe.with_file_name("lindm-tray.exe");
            if let Some(s) = tray.to_str() {
                return s.to_string();
            }
        }
        if let Some(s) = exe.to_str() {
            return s.to_string();
        }
    }
    "lindm-tray.exe".to_string()
}

#[cfg(all(not(unix), not(windows)))]
pub const DEFAULT_DAEMON_EXEC: &str = "lindm-daemon";

pub fn format_windows_run_command(exec_path: &str) -> anyhow::Result<String> {
    let trimmed = exec_path.trim().trim_matches('"');
    if trimmed.is_empty()
        || trimmed.ends_with('\\')
        || trimmed.chars().any(|c| c == '"' || c.is_control())
    {
        bail!("invalid daemon executable path for Windows autostart");
    }
    Ok(format!("\"{trimmed}\""))
}

pub fn format_unix_desktop_exec(exec_path: &str) -> anyhow::Result<String> {
    let trimmed = exec_path.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        bail!("invalid daemon executable path for desktop autostart");
    }
    let needs_quoting = trimmed.chars().any(|c| {
        matches!(
            c,
            ' ' | '\t'
                | '"'
                | '\''
                | '\\'
                | '>'
                | '<'
                | '~'
                | '|'
                | '&'
                | ';'
                | '$'
                | '*'
                | '?'
                | '#'
                | '('
                | ')'
                | '`'
                | '%'
        )
    });
    if !needs_quoting {
        return Ok(trimmed.to_string());
    }
    let mut quoted = String::with_capacity(trimmed.len() + 2);
    quoted.push('"');
    for c in trimmed.chars() {
        match c {
            '\\' => quoted.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                quoted.push_str(r"\\");
                quoted.push(c);
            }
            '%' => quoted.push_str("%%"),
            _ => quoted.push(c),
        }
    }
    quoted.push('"');
    Ok(quoted)
}

#[cfg(unix)]
mod unix_impl {
    use std::fs;
    use std::io::ErrorKind;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use anyhow::{bail, Context};

    use super::{
        format_unix_desktop_exec, AUTOSTART_FILENAME, DEFAULT_DAEMON_EXEC, SYSTEMD_USER_UNIT,
    };
    use crate::auth::xdg_config_home;

    pub fn default_autostart_path() -> anyhow::Result<PathBuf> {
        Ok(xdg_config_home()?
            .join("autostart")
            .join(AUTOSTART_FILENAME))
    }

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
                    format!("failed to create autostart directory {}", parent.display())
                })?;
            }
        }

        let raw_exec = if exec_path.trim().is_empty() {
            DEFAULT_DAEMON_EXEC
        } else {
            exec_path.trim()
        };
        let exec = format_unix_desktop_exec(raw_exec)?;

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

    fn toggle_systemd_unit(enabled: bool) -> anyhow::Result<()> {
        let action = if enabled { "enable" } else { "disable" };
        let output = Command::new("systemctl")
            .args(["--user", action, SYSTEMD_USER_UNIT])
            .output()
            .with_context(|| {
                format!("failed to run `systemctl --user {action} {SYSTEMD_USER_UNIT}`")
            })?;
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

    fn is_systemd_running() -> bool {
        Path::new("/run/systemd/system").is_dir()
    }

    fn apply_autostart_with<F>(
        desktop_path: &Path,
        enabled: bool,
        exec_path: &str,
        unit_dirs: &[PathBuf],
        systemd_running: bool,
        toggle_systemd: F,
    ) -> anyhow::Result<()>
    where
        F: FnOnce(bool) -> anyhow::Result<()>,
    {
        if systemd_running && is_systemd_unit_installed_in(unit_dirs) {
            toggle_systemd(enabled)?;

            set_autostart_at(desktop_path, false, exec_path)?;
            return Ok(());
        }
        set_autostart_at(desktop_path, enabled, exec_path)
    }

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
            is_systemd_running(),
            toggle_systemd_unit,
        )
    }

    fn query_systemd_unit_enabled() -> Option<bool> {
        let output = Command::new("systemctl")
            .args(["--user", "is-enabled", SYSTEMD_USER_UNIT])
            .output()
            .ok()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let state = stdout.trim();
        if output.status.success() {
            return Some(true);
        }
        if matches!(
            state,
            "disabled" | "masked" | "masked-runtime" | "not-found" | "indirect"
        ) {
            return Some(false);
        }
        None
    }

    fn detect_autostart_with<F>(
        desktop_path: &Path,
        unit_dirs: &[PathBuf],
        systemd_running: bool,
        query_systemd: F,
    ) -> Option<bool>
    where
        F: FnOnce() -> Option<bool>,
    {
        if systemd_running && is_systemd_unit_installed_in(unit_dirs) {
            return query_systemd();
        }
        Some(is_autostart_enabled_at(desktop_path))
    }

    pub fn detect_session_autostart(desktop_path: &Path) -> Option<bool> {
        detect_autostart_with(
            desktop_path,
            &default_systemd_unit_dirs(),
            is_systemd_running(),
            query_systemd_unit_enabled,
        )
    }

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
                true,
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
                true,
                |enabled| {
                    toggled.set(Some(enabled));
                    Ok(())
                },
            )?;
            assert_eq!(toggled.get(), Some(false));
            Ok(())
        }

        #[test]
        fn falls_back_to_desktop_entry_when_systemd_unit_is_absent_or_inactive(
        ) -> anyhow::Result<()> {
            let temp = TempDir::new()?;
            let empty_unit_dir = temp.path().join("systemd-user");
            let desktop_path = temp.path().join("autostart").join(AUTOSTART_FILENAME);

            let systemd_called = Cell::new(false);
            apply_autostart_with(
                &desktop_path,
                true,
                DEFAULT_DAEMON_EXEC,
                std::slice::from_ref(&empty_unit_dir),
                true,
                |_| {
                    systemd_called.set(true);
                    Ok(())
                },
            )?;
            assert!(!systemd_called.get());
            assert!(is_autostart_enabled_at(&desktop_path));

            // Even when the unit file exists, non-systemd environments fall back to XDG desktop.
            fs::create_dir_all(&empty_unit_dir)?;
            fs::write(empty_unit_dir.join(SYSTEMD_USER_UNIT), "[Unit]\n")?;
            apply_autostart_with(
                &desktop_path,
                false,
                DEFAULT_DAEMON_EXEC,
                std::slice::from_ref(&empty_unit_dir),
                false,
                |_| {
                    systemd_called.set(true);
                    Ok(())
                },
            )?;
            assert!(!systemd_called.get());
            assert!(!is_autostart_enabled_at(&desktop_path));
            Ok(())
        }

        #[test]
        fn detect_autostart_checks_systemd_when_installed_and_falls_back_to_desktop(
        ) -> anyhow::Result<()> {
            let temp = TempDir::new()?;
            let unit_dir = temp.path().join("systemd-user");
            fs::create_dir_all(&unit_dir)?;
            let desktop_path = temp.path().join("autostart").join(AUTOSTART_FILENAME);

            // Without a systemd unit, detection reflects the XDG autostart desktop file.
            assert_eq!(
                detect_autostart_with(&desktop_path, std::slice::from_ref(&unit_dir), true, || {
                    Some(true)
                }),
                Some(false)
            );
            set_autostart_at(&desktop_path, true, DEFAULT_DAEMON_EXEC)?;
            assert_eq!(
                detect_autostart_with(&desktop_path, std::slice::from_ref(&unit_dir), true, || {
                    Some(false)
                }),
                Some(true)
            );

            // With a systemd unit and active systemd, detection delegates to systemd state
            // and returns None if the user D-Bus session cannot be queried.
            fs::write(unit_dir.join(SYSTEMD_USER_UNIT), "[Unit]\n")?;
            assert_eq!(
                detect_autostart_with(&desktop_path, std::slice::from_ref(&unit_dir), true, || {
                    Some(false)
                }),
                Some(false)
            );
            assert_eq!(
                detect_autostart_with(&desktop_path, std::slice::from_ref(&unit_dir), true, || {
                    Some(true)
                }),
                Some(true)
            );
            assert_eq!(
                detect_autostart_with(&desktop_path, std::slice::from_ref(&unit_dir), true, || {
                    None
                }),
                None
            );
            Ok(())
        }
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use anyhow::{bail, Context};

    use super::{
        format_windows_run_command, DEFAULT_DAEMON_EXEC, WINDOWS_RUN_KEY, WINDOWS_RUN_VALUE,
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    fn reg_command() -> Command {
        let exe = std::env::var_os("SystemRoot")
            .filter(|v| !v.is_empty())
            .map(|root| PathBuf::from(root).join("System32").join("reg.exe"))
            .filter(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("reg.exe"));
        let mut cmd = Command::new(exe);
        cmd.creation_flags(CREATE_NO_WINDOW);
        cmd
    }

    pub fn default_autostart_path() -> anyhow::Result<PathBuf> {
        Ok(PathBuf::from(WINDOWS_RUN_KEY))
    }

    pub fn is_autostart_enabled_at(path: &Path) -> bool {
        let key = path.to_string_lossy();
        reg_command()
            .args(["query", key.as_ref(), "/v", WINDOWS_RUN_VALUE])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }

    pub fn set_autostart_at(path: &Path, enabled: bool, exec_path: &str) -> anyhow::Result<()> {
        let key = path.to_string_lossy();
        if !enabled {
            let output = reg_command()
                .args(["delete", key.as_ref(), "/v", WINDOWS_RUN_VALUE, "/f"])
                .output()
                .with_context(|| {
                    format!("failed to run `reg.exe delete {key} /v {WINDOWS_RUN_VALUE}`")
                })?;
            if output.status.success() || !is_autostart_enabled_at(path) {
                return Ok(());
            }
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "`reg.exe delete {key} /v {WINDOWS_RUN_VALUE}` exited with {}: {}",
                output.status,
                stderr.trim()
            );
        }

        let raw_exec = if exec_path.trim().is_empty() {
            DEFAULT_DAEMON_EXEC
        } else {
            exec_path.trim()
        };
        let quoted = format_windows_run_command(raw_exec)?;
        let output = reg_command()
            .args([
                "add",
                key.as_ref(),
                "/v",
                WINDOWS_RUN_VALUE,
                "/t",
                "REG_SZ",
                "/d",
                &quoted,
                "/f",
            ])
            .output()
            .with_context(|| format!("failed to run `reg.exe add {key} /v {WINDOWS_RUN_VALUE}`"))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            bail!(
                "`reg.exe add {key} /v {WINDOWS_RUN_VALUE}` exited with {}: {}",
                output.status,
                stderr.trim()
            );
        }
        Ok(())
    }

    pub fn set_autostart_for_session(
        path: &Path,
        enabled: bool,
        exec_path: &str,
    ) -> anyhow::Result<()> {
        set_autostart_at(path, enabled, exec_path)
    }

    pub fn detect_session_autostart(path: &Path) -> Option<bool> {
        Some(is_autostart_enabled_at(path))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reg_exe_sets_queries_and_removes_quoted_run_value() -> anyhow::Result<()> {
            let key = format!(r"HKCU\Software\LinDMTest_{}", std::process::id());
            let key_path = PathBuf::from(&key);
            let exec = r"C:\Program Files\LinDM\lindm-tray.exe";

            set_autostart_at(&key_path, true, exec)?;
            assert!(is_autostart_enabled_at(&key_path));

            let query = reg_command()
                .args(["query", &key, "/v", WINDOWS_RUN_VALUE])
                .output()?;
            assert!(query.status.success());
            let stdout = String::from_utf8_lossy(&query.stdout);
            assert!(stdout.contains(&format!("\"{exec}\"")));

            set_autostart_at(&key_path, false, exec)?;
            assert!(!is_autostart_enabled_at(&key_path));
            set_autostart_at(&key_path, false, exec)?;

            let _ = reg_command().args(["delete", &key, "/f"]).output();
            Ok(())
        }
    }
}

#[cfg(unix)]
pub use unix_impl::{
    default_autostart_path, detect_session_autostart, is_autostart_enabled_at, set_autostart_at,
    set_autostart_for_session,
};

#[cfg(windows)]
pub use windows_impl::{
    default_autostart_path, detect_session_autostart, is_autostart_enabled_at, set_autostart_at,
    set_autostart_for_session,
};

#[cfg(all(not(unix), not(windows)))]
pub fn default_autostart_path() -> anyhow::Result<std::path::PathBuf> {
    bail!("autostart is not supported on this platform")
}

#[cfg(all(not(unix), not(windows)))]
pub fn is_autostart_enabled_at(_path: &std::path::Path) -> bool {
    false
}

#[cfg(all(not(unix), not(windows)))]
pub fn detect_session_autostart(_path: &std::path::Path) -> Option<bool> {
    None
}

#[cfg(all(not(unix), not(windows)))]
pub fn set_autostart_at(
    _path: &std::path::Path,
    _enabled: bool,
    _exec_path: &str,
) -> anyhow::Result<()> {
    bail!("autostart is not supported on this platform")
}

#[cfg(all(not(unix), not(windows)))]
pub fn set_autostart_for_session(
    _path: &std::path::Path,
    _enabled: bool,
    _exec_path: &str,
) -> anyhow::Result<()> {
    bail!("autostart is not supported on this platform")
}

#[cfg(test)]
mod common_tests {
    use super::*;

    #[test]
    fn windows_run_command_quotes_paths_and_rejects_injection() {
        assert_eq!(
            format_windows_run_command(r"C:\Program Files\LinDM\lindm-daemon.exe").ok(),
            Some(r#""C:\Program Files\LinDM\lindm-daemon.exe""#.to_string())
        );
        assert_eq!(
            format_windows_run_command(r#""C:\LinDM\lindm-daemon.exe""#).ok(),
            Some(r#""C:\LinDM\lindm-daemon.exe""#.to_string())
        );
        assert!(format_windows_run_command("").is_err());
        assert!(format_windows_run_command("   ").is_err());
        assert!(format_windows_run_command(r#"C:\a"b\lindm-daemon.exe"#).is_err());
        assert!(format_windows_run_command("C:\\a\\b\\").is_err());
        assert!(format_windows_run_command("C:\\a\r\nb.exe").is_err());
        assert!(format_windows_run_command("C:\\a\tb.exe").is_err());
        assert_eq!(
            format_unix_desktop_exec("/usr/bin/lindm-daemon").ok(),
            Some("/usr/bin/lindm-daemon".to_string())
        );
        assert_eq!(
            format_unix_desktop_exec("/opt/My Apps/lindm-daemon").ok(),
            Some("\"/opt/My Apps/lindm-daemon\"".to_string())
        );
        assert_eq!(
            format_unix_desktop_exec(r#"/opt/a\b/c"d/$e/`f/lindm"#).ok(),
            Some(r#""/opt/a\\\\b/c\\"d/\\$e/\\`f/lindm""#.to_string())
        );
        assert!(format_unix_desktop_exec("/usr/bin/lindm\nExec=evil").is_err());

        let daemon = std::path::PathBuf::from("LinDM").join("lindm-daemon.exe");
        let tray = std::path::PathBuf::from("LinDM").join("lindm-tray.exe");
        assert_eq!(
            resolve_windows_autostart_exec(Some(&daemon), true),
            tray.to_string_lossy()
        );
        assert_eq!(
            resolve_windows_autostart_exec(Some(&daemon), false),
            daemon.to_string_lossy()
        );
        assert_eq!(
            resolve_windows_autostart_exec(None, false),
            "lindm-tray.exe"
        );
    }
}
