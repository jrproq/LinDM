use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context};
use axum::http::header::AUTHORIZATION;
use axum::http::HeaderMap;
use subtle::ConstantTimeEq;

/// Default filename for the Bearer auth token under `~/.config/lindm/`.
pub const AUTH_TOKEN_FILENAME: &str = "auth.token";

/// Default filename for the scoped browser extension Bearer token under `~/.config/lindm/`.
pub const EXTENSION_TOKEN_FILENAME: &str = "extension.token";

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

/// Creates `path` (recursively) and enforces `0700` permissions on Unix.
pub fn ensure_private_dir(path: &Path) -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder
            .create(path)
            .with_context(|| format!("failed to create directory {}", path.display()))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("failed to chmod 0700 {}", path.display()))?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir_all(path)
            .with_context(|| format!("failed to create directory {}", path.display()))?;
    }
    Ok(())
}

/// Loads an existing Bearer token from `token_path`, or generates and persists a new 32-byte
/// hex token atomically with `0600` permissions on first launch.
pub fn load_or_create_token(token_path: &Path) -> anyhow::Result<String> {
    match fs::read_to_string(token_path) {
        Ok(existing) => {
            let trimmed = existing.trim();
            if !trimmed.is_empty() {
                enforce_private_permissions(token_path)?;
                return Ok(trimmed.to_string());
            }
            // File may be mid-write by a concurrent first-launch creator; wait briefly before replacing.
            if let Some(tok) = read_non_empty_token_with_retry(token_path)? {
                return Ok(tok);
            }
            let token = generate_hex_token()?;
            write_private_file(token_path, format!("{token}\n").as_bytes())?;
            return Ok(token);
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| {
                format!("failed to read auth token from {}", token_path.display())
            });
        }
    }

    if let Some(parent) = token_path.parent() {
        if !parent.as_os_str().is_empty() {
            ensure_private_dir(parent)?;
        }
    }

    let token = generate_hex_token()?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    match options.open(token_path) {
        Ok(mut file) => {
            let write_res = (|| -> anyhow::Result<()> {
                file.write_all(format!("{token}\n").as_bytes())
                    .with_context(|| format!("failed to write {}", token_path.display()))?;
                file.sync_data()
                    .with_context(|| format!("failed to sync {}", token_path.display()))?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(fs::Permissions::from_mode(0o600))
                        .with_context(|| {
                            format!("failed to chmod 0600 {}", token_path.display())
                        })?;
                }
                Ok(())
            })();
            drop(file);
            if let Err(err) = write_res {
                let _ = fs::remove_file(token_path);
                return Err(err);
            }
            Ok(token)
        }
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            if let Some(tok) = read_non_empty_token_with_retry(token_path)? {
                return Ok(tok);
            }
            bail!(
                "auth token at {} remained empty after concurrent creation",
                token_path.display()
            );
        }
        Err(err) => Err(err).with_context(|| {
            format!(
                "failed to create auth token file {}",
                token_path.display()
            )
        }),
    }
}

fn read_non_empty_token_with_retry(token_path: &Path) -> anyhow::Result<Option<String>> {
    for attempt in 0..20 {
        let existing = fs::read_to_string(token_path).with_context(|| {
            format!("failed to read auth token from {}", token_path.display())
        })?;
        let trimmed = existing.trim();
        if !trimmed.is_empty() {
            enforce_private_permissions(token_path)?;
            return Ok(Some(trimmed.to_string()));
        }
        if attempt + 1 < 20 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(None)
}

/// Atomically writes `contents` to `path` via a `0600` sibling temp file and rename.
pub fn write_private_file(path: &Path, contents: &[u8]) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            ensure_private_dir(parent)?;
        }
    }

    let mut nonce = [0u8; 8];
    getrandom::getrandom(&mut nonce)
        .map_err(|err| anyhow::anyhow!("failed to generate temp file nonce: {err}"))?;
    let mut suffix = String::with_capacity(16);
    for byte in nonce {
        use std::fmt::Write as _;
        let _ = write!(&mut suffix, "{byte:02x}");
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("private");
    let tmp_path = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            parent.join(format!(".{file_name}.{suffix}.tmp"))
        }
        _ => PathBuf::from(format!(".{file_name}.{suffix}.tmp")),
    };

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);

    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }

    let mut file = options
        .open(&tmp_path)
        .with_context(|| format!("failed to open temp file {} for writing", tmp_path.display()))?;

    let write_res = (|| -> anyhow::Result<()> {
        file.write_all(contents)
            .with_context(|| format!("failed to write {}", tmp_path.display()))?;
        file.sync_data()
            .with_context(|| format!("failed to sync {}", tmp_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .with_context(|| format!("failed to chmod 0600 {}", tmp_path.display()))?;
        }
        Ok(())
    })();
    drop(file);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!(
                "failed to atomically replace {} from {}",
                path.display(),
                tmp_path.display()
            )
        });
    }

    Ok(())
}

pub(crate) fn enforce_private_permissions(path: &Path) -> anyhow::Result<()> {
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
    bool::from(a.ct_eq(b))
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
