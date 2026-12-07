use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use axum::http::header::AUTHORIZATION;
use axum::http::HeaderMap;

/// Default filename for the Bearer auth token under `~/.config/lindm/`.
pub const AUTH_TOKEN_FILENAME: &str = "auth.token";

/// Returns the user's configuration base directory (`$XDG_CONFIG_HOME` or `$HOME/.config`).
pub fn xdg_config_home() -> anyhow::Result<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
        }
    }

    let home = std::env::var("HOME").context("HOME environment variable is not set")?;
    let trimmed = home.trim();
    if trimmed.is_empty() {
        bail!("HOME environment variable is empty");
    }
    Ok(PathBuf::from(trimmed).join(".config"))
}

/// Returns the default daemon configuration directory (`~/.config/lindm`).
pub fn default_config_dir() -> anyhow::Result<PathBuf> {
    Ok(xdg_config_home()?.join("lindm"))
}

/// Returns the default auth token file path (`~/.config/lindm/auth.token`).
pub fn default_token_path() -> anyhow::Result<PathBuf> {
    Ok(default_config_dir()?.join(AUTH_TOKEN_FILENAME))
}

/// Generates a cryptographically random 32-byte lowercase hex token (64 hex chars).
pub fn generate_hex_token() -> anyhow::Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes)
        .map_err(|err| anyhow::anyhow!("failed to generate random auth token: {err}"))?;

    let mut hex = String::with_capacity(64);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(hex)
}

/// Loads an existing Bearer token from `token_path`, or generates and persists a new 32-byte
/// hex token with `0600` permissions on first launch.
pub fn load_or_create_token(token_path: &Path) -> anyhow::Result<String> {
    if token_path.exists() {
        let existing = fs::read_to_string(token_path).with_context(|| {
            format!("failed to read auth token from {}", token_path.display())
        })?;
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            enforce_private_permissions(token_path)?;
            return Ok(trimmed.to_string());
        }
    }

    let token = generate_hex_token()?;
    write_private_file(token_path, format!("{token}\n").as_bytes())?;
    Ok(token)
}

/// Writes `contents` to `path` with `0600` permissions on Unix.
pub fn write_private_file(path: &Path, contents: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).with_context(|| {
                format!("failed to create parent directory {}", parent.display())
            })?;
        }
    }

    let mut options = OpenOptions::new();
    options.create(true).write(true).truncate(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options
        .open(path)
        .with_context(|| format!("failed to open {} for writing", path.display()))?;
    file.write_all(contents)
        .with_context(|| format!("failed to write {}", path.display()))?;
    file.sync_data()
        .with_context(|| format!("failed to sync {}", path.display()))?;

    enforce_private_permissions(path)?;
    Ok(())
}

fn enforce_private_permissions(path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o600);
        fs::set_permissions(path, perms)
            .with_context(|| format!("failed to chmod 0600 {}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

/// Constant-time equality comparison for secret tokens.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Extracts `<token>` from an `Authorization: Bearer <token>` header.
pub fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let raw = headers.get(AUTHORIZATION)?.to_str().ok()?.trim();
    let (scheme, token) = raw.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed)
}
