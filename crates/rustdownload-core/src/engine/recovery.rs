use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use sha2::{Digest, Sha256, Sha512};
use tokio::sync::watch;

use crate::error::CoreError;
#[cfg(any(windows, test))]
use crate::probe::cap_filename_bytes_to;
use crate::probe::{suggested_filename_from_url, ProbeResult};
use crate::{ensure_private_dir, retry_transient_fs};

use super::storage::{normalize_reserved_key, CheckpointStore};
use super::{
    encode_hex, run_blocking, wait_for_cancel, ExpectedChecksum, PersistedDownload,
    WRITE_BUFFER_BYTES,
};

fn hash_file_stream<D: Digest>(
    file: &mut File,
    buf: &mut [u8],
    cancel: &AtomicBool,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut hasher = D::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = file.read(buf)?;
        if n == 0 {
            return Ok(Some(hasher.finalize().to_vec()));
        }
        hasher.update(&buf[..n]);
    }
}

pub(super) async fn verify_part_checksum(
    part_path: PathBuf,
    expected: ExpectedChecksum,
    mut cancel_rx: watch::Receiver<bool>,
) -> Result<bool, CoreError> {
    let cancel_flag = Arc::new(AtomicBool::new(*cancel_rx.borrow()));
    let flag_bridge = Arc::clone(&cancel_flag);
    let bridge = tokio::spawn(async move {
        wait_for_cancel(&mut cancel_rx).await;
        if *cancel_rx.borrow() {
            flag_bridge.store(true, Ordering::Relaxed);
        }
    });
    let flag_worker = Arc::clone(&cancel_flag);
    let res = run_blocking(move || {
        let mut file = retry_transient_fs(|| open_part_file_existing(&part_path, true, false))?;
        let mut buf = vec![0u8; WRITE_BUFFER_BYTES];
        let (alg, want, got) = match &expected {
            ExpectedChecksum::Sha256(w) => (
                "sha256",
                w.as_slice(),
                hash_file_stream::<Sha256>(&mut file, &mut buf, &flag_worker)?,
            ),
            ExpectedChecksum::Sha512(w) => (
                "sha512",
                w.as_slice(),
                hash_file_stream::<Sha512>(&mut file, &mut buf, &flag_worker)?,
            ),
        };
        let Some(actual) = got else {
            return Ok(false);
        };
        if actual.as_slice() != want {
            return Err(CoreError::ChecksumMismatch {
                expected: expected.to_canonical(),
                actual: format!("{alg}:{}", encode_hex(&actual)),
            });
        }
        Ok(true)
    })
    .await;
    bridge.abort();
    res
}

pub(super) fn validate_resume_probe(
    record: &PersistedDownload,
    probe: &ProbeResult,
) -> Result<(), CoreError> {
    if record.accept_ranges && !probe.accept_ranges {
        return Err(CoreError::ValidatorMismatch {
            expected: "Accept-Ranges: bytes".to_string(),
            actual: Some("none".to_string()),
        });
    }

    if let Some(saved_size) = record.total_size {
        if probe.content_length != Some(saved_size) {
            return Err(CoreError::ValidatorMismatch {
                expected: format!("Content-Length {saved_size}"),
                actual: probe
                    .content_length
                    .map(|new_size| format!("Content-Length {new_size}")),
            });
        }
    }

    if let Some(ref saved_etag) = record.etag {
        if probe.etag.as_deref() != Some(saved_etag.as_str()) {
            return Err(CoreError::ValidatorMismatch {
                expected: saved_etag.clone(),
                actual: probe.etag.clone(),
            });
        }
    }

    if let Some(ref saved_lm) = record.last_modified {
        if probe.last_modified.as_deref() != Some(saved_lm.as_str()) {
            return Err(CoreError::ValidatorMismatch {
                expected: saved_lm.clone(),
                actual: probe.last_modified.clone(),
            });
        }
    }

    Ok(())
}

pub(super) fn sanitize_motw_url(raw: &str) -> Option<String> {
    const MAX_MOTW_URL_BYTES: usize = 2048;
    let cleaned: String = raw
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '\u{2028}' | '\u{2029}'))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parsed = url::Url::parse(trimmed).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let _ = parsed.set_username("");
        let _ = parsed.set_password(None);
    }
    let out: String = parsed.into();
    if out.len() > MAX_MOTW_URL_BYTES {
        return None;
    }
    Some(out)
}

pub fn format_zone_identifier_payload(host_url: &str, referrer_url: Option<&str>) -> String {
    let mut body = String::from("[ZoneTransfer]\r\nZoneId=3\r\n");
    if let Some(host) = sanitize_motw_url(host_url) {
        body.push_str("HostUrl=");
        body.push_str(&host);
        body.push_str("\r\n");
    }
    if let Some(referrer) = referrer_url.and_then(sanitize_motw_url) {
        body.push_str("ReferrerUrl=");
        body.push_str(&referrer);
        body.push_str("\r\n");
    }
    body
}

#[cfg(any(windows, test))]
pub(super) fn zone_identifier_ads_path(path: &Path) -> std::io::Result<std::ffi::OsString> {
    let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        std::io::Error::new(ErrorKind::InvalidInput, "invalid path for Zone.Identifier")
    })?;
    if name.is_empty() || name.contains(':') || name.contains('\0') {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "invalid filename for Zone.Identifier",
        ));
    }
    let mut ads = path.as_os_str().to_os_string();
    ads.push(":Zone.Identifier");
    Ok(ads)
}

#[cfg(windows)]
pub fn apply_zone_identifier(
    path: &Path,
    host_url: &str,
    referrer_url: Option<&str>,
) -> std::io::Result<()> {
    use std::io::Write;
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.file_type().is_file() {
        return Err(std::io::Error::new(
            ErrorKind::InvalidInput,
            "Zone.Identifier target must be a regular file",
        ));
    }
    let ads = zone_identifier_ads_path(path)?;
    let payload = format_zone_identifier_payload(host_url, referrer_url);
    let mut file = retry_transient_fs(|| {
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&ads)
    })?;
    file.write_all(payload.as_bytes())
}

#[cfg(any(windows, test))]
pub(super) fn fit_filename_with_dir_units(dir_units: usize, filename: &str) -> String {
    const WINDOWS_SAFE_PATH_UNITS: usize = 240;
    const COLLISION_SUFFIX_RESERVE: usize = 8;
    let raw_remaining = WINDOWS_SAFE_PATH_UNITS.saturating_sub(dir_units.saturating_add(1));
    let budget = raw_remaining.saturating_sub(COLLISION_SUFFIX_RESERVE);
    let effective_budget = if budget > 0 {
        budget
    } else {
        raw_remaining.max(1)
    };
    if filename.encode_utf16().count() > effective_budget {
        let capped = cap_filename_bytes_to(filename, effective_budget);
        if !capped.is_empty() {
            return capped;
        }
        return "f".to_string();
    }
    filename.to_string()
}

pub(super) fn fit_filename_to_dir(dir: &Path, filename: &str) -> String {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let dir_units = dir.as_os_str().encode_wide().count();
        fit_filename_with_dir_units(dir_units, filename)
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        filename.to_string()
    }
}

pub(super) fn strip_collision_number_from_stem(stem: &str) -> &str {
    let Some(without_close) = stem.strip_suffix(')') else {
        return stem;
    };
    let Some((base, num_str)) = without_close.rsplit_once(" (") else {
        return stem;
    };
    if !base.is_empty()
        && !num_str.is_empty()
        && num_str.bytes().all(|b| b.is_ascii_digit())
        && num_str
            .parse::<usize>()
            .is_ok_and(|n| (1..=999).contains(&n))
    {
        base
    } else {
        stem
    }
}

pub(super) fn unnumbered_filename(filename: &str) -> String {
    let path = Path::new(filename);
    match (
        path.file_stem().and_then(|s| s.to_str()),
        path.extension().and_then(|e| e.to_str()),
    ) {
        (Some(stem), Some(ext)) if !stem.is_empty() && !ext.is_empty() => {
            let stripped = strip_collision_number_from_stem(stem);
            if stripped == stem {
                filename.to_string()
            } else {
                format!("{stripped}.{ext}")
            }
        }
        _ => strip_collision_number_from_stem(filename).to_string(),
    }
}

pub(super) fn numbered_filename(filename: &str, n: usize) -> String {
    let path = Path::new(filename);
    match (
        path.file_stem().and_then(|s| s.to_str()),
        path.extension().and_then(|e| e.to_str()),
    ) {
        (Some(stem), Some(ext)) if !stem.is_empty() && !ext.is_empty() => {
            format!("{stem} ({n}).{ext}")
        }
        _ => format!("{filename} ({n})"),
    }
}

pub(super) fn is_url_fallback_filename(url: &str, dir: &Path, current_filename: &str) -> bool {
    let fallback = suggested_filename_from_url(url);
    let fitted = fit_filename_to_dir(dir, &fallback);
    if current_filename == fitted {
        return true;
    }
    let path = Path::new(&fitted);
    let digits_only = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match (
        path.file_stem().and_then(|s| s.to_str()),
        path.extension().and_then(|e| e.to_str()),
    ) {
        (Some(stem), Some(ext)) if !stem.is_empty() && !ext.is_empty() => {
            let prefix = format!("{stem} (");
            let suffix = format!(").{ext}");
            current_filename
                .strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(&suffix))
                .is_some_and(digits_only)
        }
        _ => {
            let prefix = format!("{fitted} (");
            current_filename
                .strip_prefix(&prefix)
                .and_then(|rest| rest.strip_suffix(')'))
                .is_some_and(digits_only)
        }
    }
}

fn path_occupied_on_disk(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

pub(super) fn pick_unique_dest_path(
    dir: &Path,
    base_filename: &str,
    reserved: &HashSet<String>,
) -> Result<(String, PathBuf), CoreError> {
    const MAX_COLLISION_ATTEMPTS: usize = 10_000;
    let fitted = fit_filename_to_dir(dir, base_filename);
    let unnumbered = unnumbered_filename(&fitted);
    for n in 0..MAX_COLLISION_ATTEMPTS {
        let name = if n == 0 {
            fitted.clone()
        } else {
            numbered_filename(&unnumbered, n)
        };
        let candidate = dir.join(&name);
        let candidate_key = normalize_reserved_key(candidate.to_string_lossy().as_ref());
        if !path_occupied_on_disk(&candidate) && !reserved.contains(&candidate_key) {
            return Ok((name, candidate));
        }
    }
    Err(CoreError::InvalidState(format!(
        "exhausted unique filename candidates for `{base_filename}` in {}",
        dir.display()
    )))
}

#[cfg(any(not(target_os = "linux"), test))]
pub(super) fn copy_file_buffered(src: &mut File, dst: &mut File) -> std::io::Result<u64> {
    use std::io::Write;
    let mut buf = vec![0u8; WRITE_BUFFER_BYTES];
    let mut total = 0u64;
    loop {
        let n = match src.read(&mut buf) {
            Ok(0) => return Ok(total),
            Ok(n) => n,
            Err(err) if err.kind() == ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        dst.write_all(&buf[..n])?;
        total = total.saturating_add(n as u64);
    }
}

pub(super) fn remove_part_file_with_retry(part_path: &Path) -> std::io::Result<()> {
    match retry_transient_fs(|| std::fs::remove_file(part_path)) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn remove_part_file_best_effort(part_path: &Path, candidate_path: &Path) {
    if let Err(err) = remove_part_file_with_retry(part_path) {
        eprintln!(
            "rustdownload-core: warning: failed to remove temporary part file `{}` after placing `{}`: {err}",
            part_path.display(),
            candidate_path.display()
        );
    }
}

#[cfg(unix)]
fn standard_finalized_file_mode() -> u32 {
    static MODE: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *MODE.get_or_init(|| {
        let umask = std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status.lines().find_map(|line| {
                    let raw = line.strip_prefix("Umask:")?.trim();
                    u32::from_str_radix(raw, 8).ok()
                })
            })
            .unwrap_or(0o022);
        0o666 & !umask
    })
}

pub(super) async fn finalize_part_file(
    store: &CheckpointStore,
    record: &PersistedDownload,
    preserve_server_mtime: bool,
) -> Result<(String, PathBuf), CoreError> {
    let store = store.clone();
    let download_id = record.id.clone();
    let part_path = record.part_path.clone();
    let dest_path = record.dest_path.clone();
    let base_filename = record.filename.clone();
    let host_url = if record.final_url.trim().is_empty() {
        record.url.clone()
    } else {
        record.final_url.clone()
    };
    let referer = record.referer.clone();
    let last_modified = if preserve_server_mtime {
        record.last_modified.clone()
    } else {
        None
    };

    run_blocking(move || {
        let target_dir = dest_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        std::fs::create_dir_all(&target_dir)?;

        let mtime = if preserve_server_mtime {
            last_modified
                .as_deref()
                .and_then(|lm| httpdate::parse_http_date(lm).ok())
        } else {
            Some(std::time::SystemTime::now())
        };

        #[cfg(windows)]
        let _ = apply_zone_identifier(&part_path, &host_url, referer.as_deref());

        if let Some(ts) = mtime {
            if let Ok(file) =
                retry_transient_fs(|| open_part_file_existing(&part_path, false, true))
            {
                let _ = file.set_modified(ts);
            }
        }

        let reserved = store.reserved_dest_paths(&download_id)?;
        let fitted_base = fit_filename_to_dir(&target_dir, &base_filename);
        let unnumbered_base = unnumbered_filename(&fitted_base);

        const MAX_COLLISION_ATTEMPTS: usize = 10_000;
        for n in 0..MAX_COLLISION_ATTEMPTS {
            let candidate_name = if n == 0 {
                fitted_base.clone()
            } else {
                numbered_filename(&unnumbered_base, n)
            };
            let candidate_path = target_dir.join(&candidate_name);
            let candidate_key = normalize_reserved_key(candidate_path.to_string_lossy().as_ref());
            if path_occupied_on_disk(&candidate_path) || reserved.contains(&candidate_key) {
                continue;
            }

            let placed = match retry_transient_fs(|| {
                std::fs::hard_link(&part_path, &candidate_path)
            }) {
                Ok(()) => {
                    remove_part_file_best_effort(&part_path, &candidate_path);
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let mode = standard_finalized_file_mode();
                        if let Err(err) = std::fs::set_permissions(
                            &candidate_path,
                            std::fs::Permissions::from_mode(mode),
                        ) {
                            eprintln!(
                                "rustdownload-core: warning: failed to set permissions ({mode:#o}) on `{}`: {err}",
                                candidate_path.display()
                            );
                        }
                    }
                    true
                }
                Err(err) if err.kind() == ErrorKind::AlreadyExists => false,
                Err(err) if err.kind() == ErrorKind::NotFound => return Err(CoreError::Io(err)),
                Err(_) => {
                    let mut dest_file = match retry_transient_fs(|| {
                        OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&candidate_path)
                    }) {
                        Ok(f) => f,
                        Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
                        Err(err) => return Err(CoreError::Io(err)),
                    };

                    let copy_res = (|| -> std::io::Result<()> {
                        let mut src = retry_transient_fs(|| {
                            open_part_file_existing(&part_path, true, false)
                        })?;
                        #[cfg(target_os = "linux")]
                        std::io::copy(&mut src, &mut dest_file)?;
                        #[cfg(not(target_os = "linux"))]
                        copy_file_buffered(&mut src, &mut dest_file)?;
                        dest_file.sync_data()?;
                        if let Some(ts) = mtime {
                            let _ = dest_file.set_modified(ts);
                        }
                        Ok(())
                    })();
                    drop(dest_file);

                    if let Err(err) = copy_res {
                        let _ = retry_transient_fs(|| std::fs::remove_file(&candidate_path));
                        return Err(CoreError::Io(err));
                    }
                    #[cfg(windows)]
                    {
                        let _ =
                            apply_zone_identifier(&candidate_path, &host_url, referer.as_deref());
                        if let Some(ts) = mtime {
                            if let Ok(file) = retry_transient_fs(|| {
                                open_part_file_existing(&candidate_path, false, true)
                            }) {
                                let _ = file.set_modified(ts);
                            }
                        }
                    }
                    remove_part_file_best_effort(&part_path, &candidate_path);
                    true
                }
            };

            if placed {
                #[cfg(not(windows))]
                let _ = (&host_url, &referer);
                return Ok((candidate_name, candidate_path));
            }
        }

        Err(CoreError::InvalidState(format!(
            "exhausted unique destination paths while finalizing `{base_filename}`"
        )))
    })
    .await
}

pub(super) async fn remove_part_file_async(part_path: PathBuf) {
    let _ = run_blocking(move || {
        let _ = remove_part_file_with_retry(&part_path);
        Ok(())
    })
    .await;
}

pub(super) async fn prepare_part_file_async(
    temp_dir: PathBuf,
    target_dir: PathBuf,
    part_path: PathBuf,
    total_size: Option<u64>,
) -> Result<(), CoreError> {
    run_blocking(move || {
        ensure_private_dir(&temp_dir)?;
        std::fs::create_dir_all(&target_dir)?;
        let file = retry_transient_fs(|| open_part_file_create(&part_path))?;
        if let Some(size) = total_size {
            preallocate_part_file(&file, &part_path, size, true)?;
        }
        Ok(())
    })
    .await
}

pub(super) fn open_part_file_create(path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).read(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

pub(super) fn open_part_file_existing(
    path: &Path,
    read: bool,
    write: bool,
) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(read).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

pub(super) fn preallocate_part_file(
    file: &File,
    part_path: &Path,
    size: u64,
    remove_on_enospc: bool,
) -> std::io::Result<()> {
    if size == 0 {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        let res = loop {
            match rustix::fs::fallocate(file, rustix::fs::FallocateFlags::empty(), 0, size) {
                Err(rustix::io::Errno::INTR) => continue,
                other => break other,
            }
        };
        handle_fallocate_result(res, file, part_path, size, remove_on_enospc)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let res = file.set_len(size);
        if let Err(ref err) = res {
            #[cfg(unix)]
            if remove_on_enospc && err.raw_os_error() == Some(libc::ENOSPC) {
                let _ = std::fs::remove_file(part_path);
            }
            #[cfg(windows)]
            if remove_on_enospc && matches!(err.raw_os_error(), Some(39 | 112)) {
                let _ = std::fs::remove_file(part_path);
            }
            #[cfg(all(not(unix), not(windows)))]
            let _ = (err, part_path, remove_on_enospc);
        }
        res
    }
}

#[cfg(target_os = "linux")]
pub(super) fn handle_fallocate_result(
    res: Result<(), rustix::io::Errno>,
    file: &File,
    part_path: &Path,
    size: u64,
    remove_on_enospc: bool,
) -> std::io::Result<()> {
    use rustix::io::Errno;

    match res {
        Ok(()) => Ok(()),
        Err(Errno::OPNOTSUPP | Errno::NOSYS | Errno::INVAL) => {
            let set_res = file.set_len(size);
            if let Err(ref err) = set_res {
                if remove_on_enospc && err.raw_os_error() == Some(libc::ENOSPC) {
                    let _ = std::fs::remove_file(part_path);
                }
            }
            set_res
        }
        Err(Errno::NOSPC) => {
            if remove_on_enospc {
                let _ = std::fs::remove_file(part_path);
            }
            Err(std::io::Error::from(Errno::NOSPC))
        }
        Err(err) => Err(std::io::Error::from(err)),
    }
}
