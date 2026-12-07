use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{bail, Context};
use lindm_ui::{default_config_dir, run_ui, DaemonClient, DaemonEndpoint, DEFAULT_DAEMON_PORT};

struct CliOptions {
    endpoint: DaemonEndpoint,
    non_unique: bool,
    check_only: bool,
}

fn main() -> anyhow::Result<ExitCode> {
    let opts = parse_cli_options()?;

    if opts.check_only {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("failed to start check runtime")?;
        let (health, count) = rt.block_on(async {
            let client = DaemonClient::connect_or_spawn(opts.endpoint).await?;
            let health = client.health().await?;
            let downloads = client.list_downloads().await?;
            let _settings = client.get_settings().await?;
            anyhow::Ok((health, downloads.len()))
        })?;
        println!(
            "lindm-ui connected to lindm-daemon v{} (status={}, downloads={count})",
            health.version, health.status
        );
        return Ok(ExitCode::SUCCESS);
    }

    let code = run_ui(opts.endpoint, opts.non_unique)?;
    Ok(ExitCode::from((code & 0xff) as u8))
}

fn parse_cli_options() -> anyhow::Result<CliOptions> {
    let mut port = match std::env::var("LINDM_PORT") {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<u16>()
            .with_context(|| format!("invalid LINDM_PORT value `{raw}`"))?,
        _ => DEFAULT_DAEMON_PORT,
    };

    let mut config_dir = match std::env::var("LINDM_CONFIG_DIR") {
        Ok(raw) if !raw.trim().is_empty() => Some(PathBuf::from(raw.trim())),
        _ => None,
    };

    let mut custom_target = std::env::var("LINDM_PORT").is_ok()
        || std::env::var("LINDM_CONFIG_DIR").is_ok();
    let mut check_only = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" | "-p" => {
                let value = args
                    .next()
                    .context("expected port number after --port")?;
                port = value
                    .parse::<u16>()
                    .with_context(|| format!("invalid --port value `{value}`"))?;
                custom_target = true;
            }
            "--config-dir" => {
                let value = args
                    .next()
                    .context("expected directory path after --config-dir")?;
                config_dir = Some(PathBuf::from(value));
                custom_target = true;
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

    Ok(CliOptions {
        endpoint: DaemonEndpoint {
            port,
            config_dir: resolved_dir,
            daemon_bin: None,
        },
        non_unique: custom_target,
        check_only,
    })
}
