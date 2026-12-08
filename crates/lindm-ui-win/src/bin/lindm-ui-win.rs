#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::ExitCode;

use anyhow::Context;
use lindm_client::DaemonClient;
use lindm_ui_win::cli::parse_ui_args;

fn main() -> anyhow::Result<ExitCode> {
    let opts = parse_ui_args(std::env::args().skip(1))?;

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
            "lindm-ui-win connected to lindm-daemon v{} (status={}, downloads={count})",
            health.version, health.status
        );
        return Ok(ExitCode::SUCCESS);
    }

    #[cfg(windows)]
    {
        lindm_ui_win::app::run(opts)?;
        Ok(ExitCode::SUCCESS)
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("lindm-ui-win desktop GUI is only supported on Windows");
    }
}
