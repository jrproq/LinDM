use std::process::ExitCode;

use anyhow::bail;
use lindm_client::{run_daemon_check, DaemonEndpoint, EndpointArgs};
use lindm_ui::run_ui;

struct CliOptions {
    endpoint: DaemonEndpoint,
    non_unique: bool,
    check_only: bool,
}

fn main() -> anyhow::Result<ExitCode> {
    let opts = parse_cli_options()?;

    if opts.check_only {
        run_daemon_check("lindm-ui", opts.endpoint, true)?;
        return Ok(ExitCode::SUCCESS);
    }

    let code = run_ui(opts.endpoint, opts.non_unique)?;
    Ok(ExitCode::from((code & 0xff) as u8))
}

fn parse_cli_options() -> anyhow::Result<CliOptions> {
    let mut endpoint_args = EndpointArgs::from_env()?;
    let mut check_only = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if endpoint_args.try_consume(&arg, &mut args)? {
            continue;
        }
        match arg.as_str() {
            "--check" => {
                check_only = true;
            }
            other => bail!("unknown argument `{other}`"),
        }
    }

    let (endpoint, non_unique) = endpoint_args.resolve()?;
    Ok(CliOptions {
        endpoint,
        non_unique,
        check_only,
    })
}
