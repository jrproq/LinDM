use std::path::PathBuf;

use anyhow::{bail, Context};
use lindm_daemon::{start_server, ServerConfig, DEFAULT_PORT};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = parse_cli_config()?;
    let daemon = start_server(config).await?;
    println!("lindm-daemon listening on http://{}", daemon.addr);

    wait_for_shutdown_signal().await?;
    daemon.shutdown().await
}

fn parse_cli_config() -> anyhow::Result<ServerConfig> {
    let mut port = match std::env::var("LINDM_PORT") {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<u16>()
            .with_context(|| format!("invalid LINDM_PORT value `{raw}`"))?,
        _ => DEFAULT_PORT,
    };

    let mut config_dir = match std::env::var("LINDM_CONFIG_DIR") {
        Ok(raw) if !raw.trim().is_empty() => Some(PathBuf::from(raw.trim())),
        _ => None,
    };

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
            }
            "--config-dir" => {
                let value = args
                    .next()
                    .context("expected directory path after --config-dir")?;
                config_dir = Some(PathBuf::from(value));
            }
            other => bail!("unknown argument `{other}`"),
        }
    }

    let mut cfg = ServerConfig::with_default_paths(port)?;
    if let Some(dir) = config_dir {
        cfg.config_dir = dir;
    }
    Ok(cfg)
}

async fn wait_for_shutdown_signal() -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate())
            .context("failed to install SIGTERM signal handler")?;
        tokio::select! {
            res = tokio::signal::ctrl_c() => {
                res.context("failed waiting for Ctrl-C")?;
            }
            _ = sigterm.recv() => {}
        }
        Ok(())
    }

    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c()
            .await
            .context("failed waiting for Ctrl-C")
    }
}
