#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::path::PathBuf;

use anyhow::{bail, Context};
use rustdownload_daemon::{run_native_host, start_server, ServerConfig, DEFAULT_PORT};

fn main() -> anyhow::Result<()> {
    let (config, native_host) = parse_cli_config()?;
    if native_host {
        return run_native_host(
            &config.config_dir,
            &mut std::io::stdin().lock(),
            &mut std::io::stdout().lock(),
        );
    }
    let workers = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(2, 4));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()
        .context("failed to initialize daemon async runtime")?;
    rt.block_on(async move {
        let daemon = start_server(config).await?;
        println!("rustdownload-daemon listening on http://{}", daemon.addr);
        daemon.wait_until(wait_for_shutdown_signal()).await
    })
}

fn parse_cli_config() -> anyhow::Result<(ServerConfig, bool)> {
    parse_cli_config_from(std::env::args().skip(1))
}

fn parse_cli_config_from<I>(args: I) -> anyhow::Result<(ServerConfig, bool)>
where
    I: IntoIterator<Item = String>,
{
    let mut native_host = false;
    let mut port = match std::env::var("RUSTDOWNLOAD_PORT") {
        Ok(raw) if !raw.trim().is_empty() => raw
            .trim()
            .parse::<u16>()
            .with_context(|| format!("invalid RUSTDOWNLOAD_PORT value `{raw}`"))?,
        _ => DEFAULT_PORT,
    };

    let mut config_dir = match std::env::var("RUSTDOWNLOAD_CONFIG_DIR") {
        Ok(raw) if !raw.trim().is_empty() => Some(PathBuf::from(raw.trim())),
        _ => None,
    };

    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--port" | "-p" => {
                let value = args.next().context("expected port number after --port")?;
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
            "--native-host" => native_host = true,
            other
                if native_host
                    && (!other.starts_with('-') || other.starts_with("--parent-window=")) => {}
            other => bail!("unknown argument `{other}`"),
        }
    }

    let cfg = ServerConfig::with_paths(port, config_dir)?;
    Ok((cfg, native_host))
}

async fn wait_for_shutdown_signal() -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm =
            signal(SignalKind::terminate()).context("failed to install SIGTERM signal handler")?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_host_allows_browser_positional_and_parent_window_args() -> anyhow::Result<()> {
        let (cfg, native) = parse_cli_config_from([
            "--config-dir".to_string(),
            "/tmp/rustdownload-test-cfg".to_string(),
            "--native-host".to_string(),
            "/usr/lib/mozilla/native-messaging-hosts/com.rustdownload.host.json".to_string(),
            "rustdownload@rustdownload.local".to_string(),
        ])?;
        assert!(native);
        assert_eq!(cfg.config_dir, PathBuf::from("/tmp/rustdownload-test-cfg"));

        let (_, chrome_native) = parse_cli_config_from([
            "--native-host".to_string(),
            "chrome-extension://abcdefghijklmnop/".to_string(),
            "--parent-window=123456".to_string(),
        ])?;
        assert!(chrome_native);

        assert!(parse_cli_config_from(["unexpected-positional".to_string()]).is_err());
        assert!(
            parse_cli_config_from(["--native-host".to_string(), "--bogus-flag".to_string()])
                .is_err()
        );
        Ok(())
    }
}
