#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;

use rustdownload_daemon::{default_config_dir, run_native_host};

fn resolve_config_dir() -> anyhow::Result<PathBuf> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config-dir" {
            if let Some(value) = args.next() {
                let trimmed = value.trim();
                if !trimmed.is_empty() {
                    return Ok(PathBuf::from(trimmed));
                }
            }
        }
    }
    if let Ok(raw) = std::env::var("RUSTDOWNLOAD_CONFIG_DIR") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }
    default_config_dir()
}

fn main() -> ExitCode {
    let config_dir = match resolve_config_dir() {
        Ok(dir) => dir,
        Err(_) => return ExitCode::FAILURE,
    };
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    match run_native_host(&config_dir, &mut stdin.lock(), &mut stdout.lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}
