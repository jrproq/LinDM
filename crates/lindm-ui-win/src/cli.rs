use std::path::PathBuf;

use anyhow::{bail, Context};
use lindm_client::{default_config_dir, DaemonEndpoint, DEFAULT_DAEMON_PORT};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartupAction {
    AddUrl,
    Settings,
}

#[derive(Debug, Clone)]
pub struct UiCliOptions {
    pub endpoint: DaemonEndpoint,
    pub completed_id: Option<String>,
    pub progress_id: Option<String>,
    pub startup_action: Option<StartupAction>,
    pub check_only: bool,
}

#[derive(Debug, Clone)]
pub struct TrayCliOptions {
    pub endpoint: DaemonEndpoint,
    pub check_only: bool,
}

fn env_port() -> anyhow::Result<u16> {
    match std::env::var("LINDM_PORT") {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<u16>()
            .with_context(|| format!("invalid LINDM_PORT value `{raw}`")),
        _ => Ok(DEFAULT_DAEMON_PORT),
    }
}

fn env_config_dir() -> Option<PathBuf> {
    match std::env::var("LINDM_CONFIG_DIR") {
        Ok(raw) if !raw.trim().is_empty() => Some(PathBuf::from(raw.trim())),
        _ => None,
    }
}

pub fn parse_ui_args<I>(args: I) -> anyhow::Result<UiCliOptions>
where
    I: IntoIterator<Item = String>,
{
    let mut port = env_port()?;
    let mut config_dir = env_config_dir();
    let mut completed_id = None;
    let mut progress_id = None;
    let mut startup_action = None;
    let mut check_only = false;

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--port" | "-p" => {
                let value = iter.next().context("expected port number after --port")?;
                port = value
                    .parse::<u16>()
                    .with_context(|| format!("invalid --port value `{value}`"))?;
            }
            "--config-dir" => {
                let value = iter
                    .next()
                    .context("expected directory path after --config-dir")?;
                config_dir = Some(PathBuf::from(value));
            }
            "--completed" => {
                let value = iter
                    .next()
                    .context("expected download id after --completed")?;
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    bail!("--completed download id must not be empty");
                }
                completed_id = Some(trimmed.to_string());
            }
            "--progress" => {
                let value = iter
                    .next()
                    .context("expected download id after --progress")?;
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    bail!("--progress download id must not be empty");
                }
                progress_id = Some(trimmed.to_string());
            }
            "--add-url" => {
                startup_action = Some(StartupAction::AddUrl);
            }
            "--settings" => {
                startup_action = Some(StartupAction::Settings);
            }
            "--check" => {
                check_only = true;
            }
            other => bail!("unknown argument `{other}`"),
        }
    }

    let resolved_dir = match config_dir {
        Some(dir) => dir,
        None => default_config_dir()?,
    };

    Ok(UiCliOptions {
        endpoint: DaemonEndpoint {
            port,
            config_dir: resolved_dir,
            daemon_bin: None,
        },
        completed_id,
        progress_id,
        startup_action,
        check_only,
    })
}

pub fn parse_tray_args<I>(args: I) -> anyhow::Result<TrayCliOptions>
where
    I: IntoIterator<Item = String>,
{
    let mut port = env_port()?;
    let mut config_dir = env_config_dir();
    let mut check_only = false;

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--port" | "-p" => {
                let value = iter.next().context("expected port number after --port")?;
                port = value
                    .parse::<u16>()
                    .with_context(|| format!("invalid --port value `{value}`"))?;
            }
            "--config-dir" => {
                let value = iter
                    .next()
                    .context("expected directory path after --config-dir")?;
                config_dir = Some(PathBuf::from(value));
            }
            "--check" => {
                check_only = true;
            }
            other => bail!("unknown argument `{other}`"),
        }
    }

    let resolved_dir = match config_dir {
        Some(dir) => dir,
        None => default_config_dir()?,
    };

    Ok(TrayCliOptions {
        endpoint: DaemonEndpoint {
            port,
            config_dir: resolved_dir,
            daemon_bin: None,
        },
        check_only,
    })
}
