use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context};
use axum::http::header::AUTHORIZATION;
use axum::http::HeaderMap;
use subtle::ConstantTimeEq;

pub use rustdownload_core::{AUTH_TOKEN_FILENAME, EXTENSION_TOKEN_FILENAME};

#[cfg(unix)]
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

pub fn default_config_dir() -> anyhow::Result<PathBuf> {
    rustdownload_core::try_default_config_dir().map_err(anyhow::Error::from)
}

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

pub fn ensure_private_dir(path: &Path) -> anyhow::Result<()> {
    rustdownload_core::ensure_private_dir(path)
        .with_context(|| format!("failed to prepare private directory {}", path.display()))
}

pub fn load_or_create_token(token_path: &Path) -> anyhow::Result<String> {
    match fs::read_to_string(token_path) {
        Ok(existing) => {
            let trimmed = existing.trim();
            if !trimmed.is_empty() {
                enforce_private_permissions(token_path)?;
                return Ok(trimmed.to_string());
            }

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
    let tmp_path = create_private_temp_file(token_path, format!("{token}\n").as_bytes())?;

    // Publish atomically without creating a 0-byte window at `token_path`.
    // Prefer `hard_link` so concurrent startups never clobber a peer's freshly created token.
    match fs::hard_link(&tmp_path, token_path) {
        Ok(()) => {
            let _ = fs::remove_file(&tmp_path);
            Ok(token)
        }
        Err(err) if err.kind() == ErrorKind::AlreadyExists => {
            let _ = fs::remove_file(&tmp_path);
            if let Some(tok) = read_non_empty_token_with_retry(token_path)? {
                return Ok(tok);
            }
            bail!(
                "auth token at {} remained empty after concurrent creation",
                token_path.display()
            );
        }
        Err(_) => {
            if let Err(err) =
                rustdownload_core::retry_transient_fs(|| fs::rename(&tmp_path, token_path))
            {
                let _ = fs::remove_file(&tmp_path);
                return Err(err).with_context(|| {
                    format!(
                        "failed to atomically create auth token file {}",
                        token_path.display()
                    )
                });
            }
            Ok(token)
        }
    }
}

fn read_non_empty_token_with_retry(token_path: &Path) -> anyhow::Result<Option<String>> {
    for attempt in 0..20 {
        let existing = fs::read_to_string(token_path)
            .with_context(|| format!("failed to read auth token from {}", token_path.display()))?;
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

fn create_private_temp_file(path: &Path, contents: &[u8]) -> anyhow::Result<PathBuf> {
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

    let mut file = options.open(&tmp_path).with_context(|| {
        format!(
            "failed to open temp file {} for writing",
            tmp_path.display()
        )
    })?;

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

    Ok(tmp_path)
}

pub fn write_private_file(path: &Path, contents: &[u8]) -> anyhow::Result<()> {
    let tmp_path = create_private_temp_file(path, contents)?;

    if let Err(err) = rustdownload_core::retry_transient_fs(|| fs::rename(&tmp_path, path)) {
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

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    bool::from(a.ct_eq(b))
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Barrier};

    #[test]
    fn concurrent_load_or_create_token_is_atomic_and_consistent() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let token_path = dir.path().join("auth.token");
        let threads = 8usize;
        let barrier = Arc::new(Barrier::new(threads));

        let mut handles = Vec::with_capacity(threads);
        for _ in 0..threads {
            let b = Arc::clone(&barrier);
            let p = token_path.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                load_or_create_token(&p)
            }));
        }

        let mut results = Vec::with_capacity(threads);
        for handle in handles {
            let tok = handle
                .join()
                .map_err(|_| anyhow::anyhow!("worker thread panicked"))??;
            assert_eq!(tok.len(), 64);
            results.push(tok);
        }

        let first = &results[0];
        assert!(
            results.iter().all(|t| t == first),
            "all concurrent callers must observe the same token"
        );

        let entries: Vec<_> = fs::read_dir(dir.path())?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(
            entries.len(),
            1,
            "no stray temp files should remain: {entries:?}"
        );
        Ok(())
    }
}
