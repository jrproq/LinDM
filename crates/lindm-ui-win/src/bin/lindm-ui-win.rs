#![cfg_attr(windows, windows_subsystem = "windows")]

use std::process::ExitCode;

use lindm_client::run_daemon_check;
use lindm_ui_win::cli::parse_ui_args;

fn main() -> anyhow::Result<ExitCode> {
    let opts = parse_ui_args(std::env::args().skip(1))?;

    if opts.check_only {
        run_daemon_check("lindm-ui-win", opts.endpoint, true)?;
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
