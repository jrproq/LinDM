use std::process::ExitCode;

use anyhow::bail;
use lindm_client::{run_daemon_check, DaemonEndpoint, EndpointArgs};
use lindm_ui::run_ui_with_options;

struct CliOptions {
    endpoint: DaemonEndpoint,
    non_unique: bool,
    minimized: bool,
    check_only: bool,
}

fn main() -> anyhow::Result<ExitCode> {
    let opts = parse_cli_options()?;

    if opts.check_only {
        run_daemon_check("lindm-ui", opts.endpoint, true)?;
        return Ok(ExitCode::SUCCESS);
    }

    let code = run_ui_with_options(opts.endpoint, opts.non_unique, opts.minimized)?;
    Ok(ExitCode::from((code & 0xff) as u8))
}

fn parse_cli_options() -> anyhow::Result<CliOptions> {
    parse_cli_options_from(std::env::args().skip(1))
}

fn parse_cli_options_from<I>(args: I) -> anyhow::Result<CliOptions>
where
    I: IntoIterator<Item = String>,
{
    let mut endpoint_args = EndpointArgs::from_env()?;
    let mut minimized = false;
    let mut check_only = false;

    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if endpoint_args.try_consume(&arg, &mut args)? {
            continue;
        }
        match arg.as_str() {
            "--minimized" => {
                minimized = true;
            }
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
        minimized,
        check_only,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_minimized_flag_and_rejects_unknown_flags() -> anyhow::Result<()> {
        let opts = parse_cli_options_from(["--minimized".to_string()])?;
        assert!(opts.minimized);
        assert!(!opts.check_only);

        let normal = parse_cli_options_from(std::iter::empty())?;
        assert!(!normal.minimized);

        assert!(parse_cli_options_from(["--bogus".to_string()]).is_err());
        Ok(())
    }
}
