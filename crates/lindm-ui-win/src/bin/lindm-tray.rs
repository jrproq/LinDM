#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::ExitCode;

use anyhow::Context;
use lindm_client::DaemonClient;
use lindm_ui_win::cli::parse_tray_args;

fn main() -> anyhow::Result<ExitCode> {
    let opts = parse_tray_args(std::env::args().skip(1))?;

    if opts.check_only {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("failed to start check runtime")?;
        let health = rt.block_on(async {
            let client = DaemonClient::connect_or_spawn(opts.endpoint).await?;
            client.health().await
        })?;
        println!(
            "lindm-tray connected to lindm-daemon v{} (status={})",
            health.version, health.status
        );
        return Ok(ExitCode::SUCCESS);
    }

    #[cfg(windows)]
    {
        lindm_ui_win::tray_app::run(opts)?;
        Ok(ExitCode::SUCCESS)
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("lindm-tray is only supported on Windows");
    }
}
