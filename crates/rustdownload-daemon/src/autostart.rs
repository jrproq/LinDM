#[cfg(any(unix, test))]
use std::path::Path;

use anyhow::bail;

pub const AUTOSTART_FILENAME: &str = "rustdownload.desktop";

pub const SYSTEMD_USER_UNIT: &str = "rustdownload.service";

pub const WINDOWS_RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";

pub const WINDOWS_STARTUP_APPROVED_KEY: &str =
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";

pub const WINDOWS_RUN_VALUE: &str = "rustdownload";

#[cfg(unix)]
pub const DEFAULT_DAEMON_EXEC: &str = "/usr/bin/rustdownload-daemon";

#[cfg(windows)]
pub const DEFAULT_DAEMON_EXEC: &str = "rustdownload.exe";

#[cfg(any(unix, test))]
pub fn resolve_unix_autostart_exec<F>(current_exe: Option<&Path>, ui_exists_at: F) -> String
where
    F: Fn(&Path) -> bool,
{
    if let Some(exe) = current_exe {
        let sibling_ui = exe.with_file_name("rustdownload");
        if ui_exists_at(&sibling_ui) {
            if let Some(s) = sibling_ui.to_str() {
                return s.to_string();
            }
        }
    }
    for standard in ["/usr/bin/rustdownload", "/usr/local/bin/rustdownload"] {
        if ui_exists_at(Path::new(standard)) {
            return standard.to_string();
        }
    }
    if let Some(exe) = current_exe {
        if let Some(s) = exe.to_str() {
            return s.to_string();
        }
    }
    #[cfg(unix)]
    {
        DEFAULT_DAEMON_EXEC.to_string()
    }
    #[cfg(not(unix))]
    {
        "/usr/bin/rustdownload-daemon".to_string()
    }
}

#[cfg(any(unix, test))]
pub fn is_unix_ui_exec(exec_path: &str) -> bool {
    Path::new(exec_path.trim())
        .file_name()
        .is_some_and(|name| name == "rustdownload")
}

#[cfg(any(windows, test))]
pub fn resolve_windows_autostart_exec(
    current_exe: Option<&std::path::Path>,
    tray_exists: bool,
) -> String {
    if let Some(exe) = current_exe {
        if tray_exists {
            let tray = exe.with_file_name("rustdownload.exe");
            if let Some(s) = tray.to_str() {
                return s.to_string();
            }
        }
        if let Some(s) = exe.to_str() {
            return s.to_string();
        }
    }
    "rustdownload.exe".to_string()
}

#[cfg(all(not(unix), not(windows)))]
pub const DEFAULT_DAEMON_EXEC: &str = "rustdownload-daemon";

pub fn format_windows_run_command(exec_path: &str) -> anyhow::Result<String> {
    let raw = exec_path.trim().trim_matches('"');
    let normalized = if let Some(unc) = raw.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{unc}")
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        stripped.to_string()
    } else {
        raw.to_string()
    };
    let trimmed = normalized.trim();
    if trimmed.is_empty()
        || trimmed.ends_with('\\')
        || trimmed.chars().any(|c| c == '"' || c.is_control())
    {
        bail!("invalid executable path for Windows autostart");
    }
    Ok(format!("\"{trimmed}\""))
}

pub fn parse_windows_reg_sz_value(reg_query_stdout: &str, value_name: &str) -> Option<String> {
    for line in reg_query_stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut tokens = trimmed.split_whitespace();
        let name = tokens.next()?;
        if !name.eq_ignore_ascii_case(value_name) {
            continue;
        }
        let kind = tokens.next()?;
        if !kind.eq_ignore_ascii_case("REG_SZ") && !kind.eq_ignore_ascii_case("REG_EXPAND_SZ") {
            continue;
        }
        let after_name = trimmed[name.len()..].trim_start();
        let after_kind = after_name[kind.len()..].trim_start();
        if !after_kind.is_empty() {
            return Some(after_kind.to_string());
        }
    }
    None
}

pub fn extract_windows_run_exe(command: &str) -> Option<&str> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        let exe = rest[..end].trim();
        (!exe.is_empty()).then_some(exe)
    } else {
        let exe = trimmed.split_whitespace().next()?;
        (!exe.is_empty()).then_some(exe)
    }
}

pub fn is_windows_startup_approved_disabled(reg_query_stdout: &str, value_name: &str) -> bool {
    for line in reg_query_stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut tokens = trimmed.split_whitespace();
        let Some(name) = tokens.next() else {
            continue;
        };
        if !name.eq_ignore_ascii_case(value_name) {
            continue;
        }
        let Some(kind) = tokens.next() else {
            continue;
        };
        if !kind.eq_ignore_ascii_case("REG_BINARY") {
            continue;
        }
        let Some(hex_data) = tokens.next() else {
            continue;
        };
        if hex_data.len() >= 2 {
            if let Ok(first_byte) = u8::from_str_radix(&hex_data[..2], 16) {
                // Windows StartupApproved uses odd first byte (e.g. 0x03) for disabled entries.
                return (first_byte & 1) == 1;
            }
        }
    }
    false
}

pub fn is_desktop_entry_enabled(content: &str) -> bool {
    let mut in_desktop_entry = false;
    let mut saw_desktop_entry = false;
    let mut hidden = false;
    let mut gnome_autostart_enabled = true;

    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_desktop_entry = line == "[Desktop Entry]";
            if in_desktop_entry {
                saw_desktop_entry = true;
            }
            continue;
        }
        if !in_desktop_entry {
            continue;
        }
        if let Some((key, val)) = line.split_once('=') {
            let key = key.trim();
            let val = val.trim();
            if key == "Hidden" && val.eq_ignore_ascii_case("true") {
                hidden = true;
            } else if key == "X-GNOME-Autostart-enabled" && val.eq_ignore_ascii_case("false") {
                gnome_autostart_enabled = false;
            }
        }
    }

    saw_desktop_entry && !hidden && gnome_autostart_enabled
}

pub fn format_unix_desktop_exec_command(exec_path: &str, args: &[&str]) -> anyhow::Result<String> {
    let mut cmd = format_unix_desktop_exec(exec_path)?;
    for arg in args {
        let trimmed = arg.trim();
        if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            bail!("invalid desktop autostart argument");
        }
        cmd.push(' ');
        cmd.push_str(trimmed);
    }
    Ok(cmd)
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
        format_unix_desktop_exec, format_unix_desktop_exec_command, is_desktop_entry_enabled,
        is_unix_ui_exec, AUTOSTART_FILENAME, DEFAULT_DAEMON_EXEC, SYSTEMD_USER_UNIT,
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
        let is_ui = is_unix_ui_exec(raw_exec);
        let exec = if is_ui {
            format_unix_desktop_exec_command(raw_exec, &["--minimized"])?
        } else {
            format_unix_desktop_exec(raw_exec)?
        };
        let comment = if is_ui {
            "Pure-Rust Linux Download Manager"
        } else {
            "Pure-Rust Linux Download Manager Daemon"
        };

        let content = format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=rustdownload\n\
             Comment={comment}\n\
             Icon=rustdownload\n\
             Exec={exec}\n\
             Terminal=false\n\
             Hidden=false\n\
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
        set_autostart_at(desktop_path, enabled, exec_path)?;
        if systemd_running && is_systemd_unit_installed_in(unit_dirs) {
            if let Err(err) = toggle_systemd(enabled) {
                eprintln!(
                    "rustdownload-daemon: warning: failed to update systemd user unit {SYSTEMD_USER_UNIT}: {err}"
                );
            }
        }
        Ok(())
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
        has_ui_binary: bool,
        unit_dirs: &[PathBuf],
        systemd_running: bool,
        query_systemd: F,
    ) -> Option<bool>
    where
        F: FnOnce() -> Option<bool>,
    {
        if has_ui_binary {
            return Some(is_autostart_enabled_at(desktop_path));
        }
        if systemd_running && is_systemd_unit_installed_in(unit_dirs) {
            return query_systemd();
        }
        Some(is_autostart_enabled_at(desktop_path))
    }

    pub fn detect_session_autostart(desktop_path: &Path, exec_path: &str) -> Option<bool> {
        detect_autostart_with(
            desktop_path,
            is_unix_ui_exec(exec_path),
            &default_systemd_unit_dirs(),
            is_systemd_running(),
            query_systemd_unit_enabled,
        )
    }

    pub fn is_autostart_enabled_at(path: &Path) -> bool {
        fs::read_to_string(path)
            .map(|content| is_desktop_entry_enabled(&content))
            .unwrap_or(false)
    }

    #[cfg(test)]
    mod tests {
        use std::cell::Cell;

        use tempfile::TempDir;

        use super::*;

        #[test]
        fn keeps_desktop_entry_alongside_systemd_unit_and_removes_both_when_disabled(
        ) -> anyhow::Result<()> {
            let temp = TempDir::new()?;
            let unit_dir = temp.path().join("systemd-user");
            fs::create_dir_all(&unit_dir)?;
            fs::write(unit_dir.join(SYSTEMD_USER_UNIT), "[Unit]\n")?;

            let desktop_path = temp.path().join("autostart").join(AUTOSTART_FILENAME);
            let toggled = Cell::new(None);
            apply_autostart_with(
                &desktop_path,
                true,
                "/usr/bin/rustdownload",
                std::slice::from_ref(&unit_dir),
                true,
                |enabled| {
                    toggled.set(Some(enabled));
                    Ok(())
                },
            )?;
            assert_eq!(toggled.get(), Some(true));
            assert!(is_autostart_enabled_at(&desktop_path));
            let content = fs::read_to_string(&desktop_path)?;
            assert!(content.contains("Exec=/usr/bin/rustdownload --minimized\n"));
            assert!(content.contains("Hidden=false\n"));
            assert!(content.contains("X-GNOME-Autostart-enabled=true\n"));
            assert!(!content.contains("OnlyShowIn="));

            apply_autostart_with(
                &desktop_path,
                false,
                "/usr/bin/rustdownload",
                std::slice::from_ref(&unit_dir),
                true,
                |enabled| {
                    toggled.set(Some(enabled));
                    Ok(())
                },
            )?;
            assert_eq!(toggled.get(), Some(false));
            assert!(!is_autostart_enabled_at(&desktop_path));
            Ok(())
        }

        #[test]
        fn succeeds_with_desktop_entry_even_when_systemd_toggle_fails_or_is_absent(
        ) -> anyhow::Result<()> {
            let temp = TempDir::new()?;
            let unit_dir = temp.path().join("systemd-user");
            let desktop_path = temp.path().join("autostart").join(AUTOSTART_FILENAME);

            let systemd_called = Cell::new(false);
            apply_autostart_with(
                &desktop_path,
                true,
                "/usr/bin/rustdownload",
                std::slice::from_ref(&unit_dir),
                true,
                |_| {
                    systemd_called.set(true);
                    Ok(())
                },
            )?;
            assert!(!systemd_called.get());
            assert!(is_autostart_enabled_at(&desktop_path));

            // Even when systemd is present but user D-Bus fails, XDG desktop autostart still saves.
            fs::create_dir_all(&unit_dir)?;
            fs::write(unit_dir.join(SYSTEMD_USER_UNIT), "[Unit]\n")?;
            apply_autostart_with(
                &desktop_path,
                true,
                "/usr/bin/rustdownload",
                std::slice::from_ref(&unit_dir),
                true,
                |_| anyhow::bail!("no user D-Bus session"),
            )?;
            assert!(is_autostart_enabled_at(&desktop_path));

            apply_autostart_with(
                &desktop_path,
                false,
                "/usr/bin/rustdownload",
                std::slice::from_ref(&unit_dir),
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
        fn detect_autostart_checks_desktop_entry_for_ui_and_respects_xfce_hidden_flag(
        ) -> anyhow::Result<()> {
            let temp = TempDir::new()?;
            let unit_dir = temp.path().join("systemd-user");
            fs::create_dir_all(&unit_dir)?;
            fs::write(unit_dir.join(SYSTEMD_USER_UNIT), "[Unit]\n")?;
            let desktop_path = temp.path().join("autostart").join(AUTOSTART_FILENAME);

            // Desktop install with rustdownload: systemd unit alone does NOT count as UI login autostart.
            assert_eq!(
                detect_autostart_with(
                    &desktop_path,
                    true,
                    std::slice::from_ref(&unit_dir),
                    true,
                    || Some(true)
                ),
                Some(false)
            );
            set_autostart_at(&desktop_path, true, "/usr/bin/rustdownload")?;
            assert_eq!(
                detect_autostart_with(
                    &desktop_path,
                    true,
                    std::slice::from_ref(&unit_dir),
                    true,
                    || Some(false)
                ),
                Some(true)
            );

            // Xfce disables entries by writing Hidden=true instead of deleting the file.
            fs::write(
                &desktop_path,
                "[Desktop Entry]\nType=Application\nExec=/usr/bin/rustdownload --minimized\nHidden=true\n",
            )?;
            assert!(!is_autostart_enabled_at(&desktop_path));
            assert_eq!(
                detect_autostart_with(
                    &desktop_path,
                    true,
                    std::slice::from_ref(&unit_dir),
                    true,
                    || Some(true)
                ),
                Some(false)
            );

            // Headless daemon-only install delegates to systemd when installed and running.
            assert_eq!(
                detect_autostart_with(
                    &desktop_path,
                    false,
                    std::slice::from_ref(&unit_dir),
                    true,
                    || Some(true)
                ),
                Some(true)
            );
            assert_eq!(
                detect_autostart_with(
                    &desktop_path,
                    false,
                    std::slice::from_ref(&unit_dir),
                    true,
                    || None
                ),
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
        extract_windows_run_exe, format_windows_run_command, is_windows_startup_approved_disabled,
        parse_windows_reg_sz_value, DEFAULT_DAEMON_EXEC, WINDOWS_RUN_KEY, WINDOWS_RUN_VALUE,
        WINDOWS_STARTUP_APPROVED_KEY,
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
        let run_value = if Path::new(raw_exec)
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("rustdownload.exe"))
        {
            format!("{quoted} --minimized")
        } else {
            quoted
        };
        let output = reg_command()
            .args([
                "add",
                key.as_ref(),
                "/v",
                WINDOWS_RUN_VALUE,
                "/t",
                "REG_SZ",
                "/d",
                &run_value,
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
        if key.eq_ignore_ascii_case(WINDOWS_RUN_KEY) {
            // Clear any Task Manager StartupApproved disabled flag so sign-in launch succeeds.
            let _ = reg_command()
                .args([
                    "delete",
                    WINDOWS_STARTUP_APPROVED_KEY,
                    "/v",
                    WINDOWS_RUN_VALUE,
                    "/f",
                ])
                .output();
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

    pub fn detect_session_autostart(path: &Path, _exec_path: &str) -> Option<bool> {
        let key = path.to_string_lossy();
        let output = reg_command()
            .args(["query", key.as_ref(), "/v", WINDOWS_RUN_VALUE])
            .output()
            .ok()?;
        if !output.status.success() {
            return Some(false);
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        let Some(cmd) = parse_windows_reg_sz_value(&stdout, WINDOWS_RUN_VALUE) else {
            return Some(false);
        };
        let Some(exe) = extract_windows_run_exe(&cmd) else {
            return Some(false);
        };
        let exe_path = Path::new(exe);
        if exe_path.is_absolute() && !exe_path.is_file() {
            return Some(false);
        }
        if key.eq_ignore_ascii_case(WINDOWS_RUN_KEY) {
            if let Ok(approved) = reg_command()
                .args([
                    "query",
                    WINDOWS_STARTUP_APPROVED_KEY,
                    "/v",
                    WINDOWS_RUN_VALUE,
                ])
                .output()
            {
                if approved.status.success() {
                    let approved_out = String::from_utf8_lossy(&approved.stdout);
                    if is_windows_startup_approved_disabled(&approved_out, WINDOWS_RUN_VALUE) {
                        return Some(false);
                    }
                }
            }
        }
        Some(true)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reg_exe_sets_queries_and_removes_quoted_run_value() -> anyhow::Result<()> {
            let key = format!(r"HKCU\Software\RustdownloadTest_{}", std::process::id());
            let key_path = PathBuf::from(&key);
            let exec = r"C:\Program Files\rustdownload\rustdownload.exe";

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
pub fn detect_session_autostart(_path: &std::path::Path, _exec_path: &str) -> Option<bool> {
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
            format_windows_run_command(r"C:\Program Files\rustdownload\rustdownload-daemon.exe")
                .ok(),
            Some(r#""C:\Program Files\rustdownload\rustdownload-daemon.exe""#.to_string())
        );
        assert_eq!(
            format_windows_run_command(r#""C:\rustdownload\rustdownload-daemon.exe""#).ok(),
            Some(r#""C:\rustdownload\rustdownload-daemon.exe""#.to_string())
        );
        assert_eq!(
            format_windows_run_command(r"\\?\C:\Program Files\rustdownload\rustdownload.exe").ok(),
            Some(r#""C:\Program Files\rustdownload\rustdownload.exe""#.to_string())
        );
        assert_eq!(
            format_windows_run_command(r"\\?\UNC\server\share\rustdownload\rustdownload.exe").ok(),
            Some(r#""\\server\share\rustdownload\rustdownload.exe""#.to_string())
        );
        assert!(format_windows_run_command("").is_err());
        assert!(format_windows_run_command("   ").is_err());
        assert!(format_windows_run_command(r#"C:\a"b\rustdownload-daemon.exe"#).is_err());
        assert!(format_windows_run_command("C:\\a\\b\\").is_err());
        assert!(format_windows_run_command("C:\\a\r\nb.exe").is_err());
        assert!(format_windows_run_command("C:\\a\tb.exe").is_err());
        assert_eq!(
            format_unix_desktop_exec("/usr/bin/rustdownload-daemon").ok(),
            Some("/usr/bin/rustdownload-daemon".to_string())
        );
        assert_eq!(
            format_unix_desktop_exec_command("/opt/My Apps/rustdownload", &["--minimized"]).ok(),
            Some("\"/opt/My Apps/rustdownload\" --minimized".to_string())
        );
        assert_eq!(
            format_unix_desktop_exec("/opt/My Apps/rustdownload-daemon").ok(),
            Some("\"/opt/My Apps/rustdownload-daemon\"".to_string())
        );
        assert_eq!(
            format_unix_desktop_exec(r#"/opt/a\b/c"d/$e/`f/rustdownload"#).ok(),
            Some(r#""/opt/a\\\\b/c\\"d/\\$e/\\`f/rustdownload""#.to_string())
        );
        assert!(format_unix_desktop_exec("/usr/bin/rustdownload\nExec=evil").is_err());
        assert!(format_unix_desktop_exec_command("/usr/bin/rustdownload", &["--bad arg"]).is_err());

        let daemon = std::path::PathBuf::from("rustdownload").join("rustdownload-daemon.exe");
        let tray = std::path::PathBuf::from("rustdownload").join("rustdownload.exe");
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
            "rustdownload.exe"
        );

        let unix_daemon = std::path::PathBuf::from("/opt/portable").join("rustdownload-daemon");
        let unix_sibling_ui = std::path::PathBuf::from("/opt/portable").join("rustdownload");
        assert_eq!(
            resolve_unix_autostart_exec(Some(&unix_daemon), |p| p == unix_sibling_ui),
            unix_sibling_ui.to_string_lossy()
        );
        assert_eq!(
            resolve_unix_autostart_exec(Some(&unix_daemon), |p| p
                == Path::new("/usr/bin/rustdownload")),
            "/usr/bin/rustdownload"
        );
        assert_eq!(
            resolve_unix_autostart_exec(Some(&unix_daemon), |_| false),
            unix_daemon.to_string_lossy()
        );
        assert!(is_unix_ui_exec("/usr/bin/rustdownload"));
        assert!(!is_unix_ui_exec("/usr/bin/rustdownload-daemon"));

        assert!(is_desktop_entry_enabled(
            "[Desktop Entry]\nType=Application\nExec=/usr/bin/rustdownload --minimized\nHidden=false\nX-GNOME-Autostart-enabled=true\n"
        ));
        assert!(!is_desktop_entry_enabled(
            "[Desktop Entry]\nType=Application\nHidden=true\n"
        ));
        assert!(!is_desktop_entry_enabled(
            "[Desktop Entry]\nType=Application\nX-GNOME-Autostart-enabled=false\n"
        ));

        let reg_run_out = "\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Run\r\n    rustdownload    REG_SZ    \"C:\\Program Files\\rustdownload\\rustdownload.exe\"\r\n";
        let cmd = parse_windows_reg_sz_value(reg_run_out, "rustdownload");
        assert_eq!(
            cmd.as_deref(),
            Some(r#""C:\Program Files\rustdownload\rustdownload.exe""#)
        );
        assert_eq!(
            cmd.as_deref().and_then(extract_windows_run_exe),
            Some(r"C:\Program Files\rustdownload\rustdownload.exe")
        );

        let approved_enabled = "\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run\r\n    rustdownload    REG_BINARY    020000000000000000000000\r\n";
        let approved_disabled = "\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run\r\n    rustdownload    REG_BINARY    03000000B41A2C3D4E5F0100\r\n";
        assert!(!is_windows_startup_approved_disabled(
            approved_enabled,
            "rustdownload"
        ));
        assert!(is_windows_startup_approved_disabled(
            approved_disabled,
            "rustdownload"
        ));
    }
}
