use anyhow::{bail, Context};
use lindm_client::{non_empty_trimmed, DaemonEndpoint, EndpointArgs};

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

fn parse_non_empty_id<I>(flag: &str, iter: &mut I) -> anyhow::Result<String>
where
    I: Iterator<Item = String>,
{
    let value = iter
        .next()
        .with_context(|| format!("expected download id after {flag}"))?;
    non_empty_trimmed(&value).with_context(|| format!("{flag} download id must not be empty"))
}

pub fn parse_ui_args<I>(args: I) -> anyhow::Result<UiCliOptions>
where
    I: IntoIterator<Item = String>,
{
    let mut endpoint_args = EndpointArgs::from_env()?;
    let mut completed_id = None;
    let mut progress_id = None;
    let mut startup_action = None;
    let mut check_only = false;

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if endpoint_args.try_consume(&arg, &mut iter)? {
            continue;
        }
        match arg.as_str() {
            "--completed" => {
                completed_id = Some(parse_non_empty_id("--completed", &mut iter)?);
            }
            "--progress" => {
                progress_id = Some(parse_non_empty_id("--progress", &mut iter)?);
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

    let (endpoint, _) = endpoint_args.resolve()?;
    Ok(UiCliOptions {
        endpoint,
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
    let mut endpoint_args = EndpointArgs::from_env()?;
    let mut check_only = false;

    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        if endpoint_args.try_consume(&arg, &mut iter)? {
            continue;
        }
        match arg.as_str() {
            "--check" => {
                check_only = true;
            }
            other => bail!("unknown argument `{other}`"),
        }
    }

    let (endpoint, _) = endpoint_args.resolve()?;
    Ok(TrayCliOptions {
        endpoint,
        check_only,
    })
}
