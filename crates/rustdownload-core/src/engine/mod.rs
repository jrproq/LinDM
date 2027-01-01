use std::collections::BTreeMap;
use std::fmt;
use std::fs::File;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::{Client, Method};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::api::DownloadOptions;
pub use crate::api::{sum_segment_bytes, PersistedStatus, SegmentSnapshot};
use crate::config::{
    validate_save_dir, ProxySettings, Settings, SpawnMode, MAX_CONNECTIONS, MIN_CONNECTIONS,
};
use crate::error::CoreError;
use crate::probe::{
    build_http_client, is_rate_limit_status, is_strong_etag, probe_url_with_client_until,
    retry_after_from_headers, sanitize_filename, send_request_with_redirects,
    suggested_filename_from_url, ProbeOptions, ProbeResult, RedirectRequest, RequestHopError,
};
use crate::throttle::BandwidthThrottle;
use crate::{ensure_private_dir, retry_transient_fs, validate_download_url};

mod recovery;
mod segments;
mod storage;
mod worker;

#[cfg(windows)]
pub use recovery::apply_zone_identifier;
pub use recovery::format_zone_identifier_payload;
pub use storage::CheckpointStore;

use recovery::{
    finalize_part_file, is_url_fallback_filename, open_part_file_create, open_part_file_existing,
    preallocate_part_file, prepare_part_file_async, remove_part_file_async, validate_resume_probe,
    verify_part_checksum,
};
use segments::{build_initial_segments, Coordinator, HostRateLimiter};
use worker::{
    flush_single_and_pause, flush_single_progress, flush_write_buf, handle_worker_join,
    spawn_segment_worker, write_all_at, WorkerContext, WorkerShared,
};

pub const MIN_INITIAL_SEGMENT_BYTES: u64 = 512 * 1024;

pub const MIN_STEAL_REMAINING_BYTES: u64 = 2 * 1024 * 1024;

const CHECKPOINT_INTERVAL: Duration = Duration::from_millis(1000);
const PROGRESS_PUBLISH_INTERVAL: Duration = Duration::from_millis(50);
const ALL_AT_ONCE_LAUNCH_STAGGER: Duration = Duration::from_millis(10);
const ONE_BY_ONE_RAMP_INTERVAL: Duration = Duration::from_millis(25);
const WRITE_BUFFER_BYTES: usize = 256 * 1024;
const SEGMENT_STALL_TIMEOUT: Duration = Duration::from_secs(10);
const STEAL_STALL_IDLE_THRESHOLD: Duration = Duration::from_secs(2);
const MAX_SEGMENT_RETRIES: usize = 3;
const MAX_RATE_LIMIT_RETRIES: usize = 5;
const MAX_STEPDOWN_RETRIES: usize = 16;
const HOST_LIMITER_PRUNE_THRESHOLD: usize = 128;
const AIMD_MD_DEBOUNCE: Duration = Duration::from_secs(1);
const AIMD_AI_HOLDOFF: Duration = Duration::from_secs(5);
const AIMD_AI_CLEAN_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Clone, Default)]
pub struct DownloadTaskSpec {
    pub id: Option<String>,
    pub url: String,

    pub filename: Option<String>,

    pub user_agent: Option<String>,
    pub referer: Option<String>,

    pub cookies: Option<String>,

    pub headers: BTreeMap<String, String>,

    pub category: Option<String>,

    pub save_dir: Option<PathBuf>,

    pub bandwidth_limit_kbps: Option<u64>,

    pub max_connections: Option<u8>,

    pub proxy: Option<ProxySettings>,

    pub open_folder_on_complete: bool,

    pub checksum: Option<String>,
}

impl fmt::Debug for DownloadTaskSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_headers: BTreeMap<&str, &str> = self
            .headers
            .keys()
            .map(|k| (k.as_str(), "[REDACTED]"))
            .collect();
        f.debug_struct("DownloadTaskSpec")
            .field("id", &self.id)
            .field("url", &self.url)
            .field("filename", &self.filename)
            .field("user_agent", &self.user_agent)
            .field("referer", &self.referer)
            .field("cookies", &self.cookies.as_ref().map(|_| "[REDACTED]"))
            .field("headers", &redacted_headers)
            .field("category", &self.category)
            .field("save_dir", &self.save_dir)
            .field("bandwidth_limit_kbps", &self.bandwidth_limit_kbps)
            .field("max_connections", &self.max_connections)
            .field("proxy", &self.proxy)
            .field("open_folder_on_complete", &self.open_folder_on_complete)
            .field("checksum", &self.checksum)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExpectedChecksum {
    Sha256([u8; 32]),
    Sha512([u8; 64]),
}

impl ExpectedChecksum {
    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        let trimmed = raw.trim();
        let err = |reason: &str| CoreError::InvalidConfig {
            field: "checksum",
            reason: reason.to_string(),
        };
        let (alg, hex) = match trimmed.split_once(':') {
            Some((p, d)) => (Some(p.trim().to_ascii_lowercase()), d.trim()),
            None => (None, trimmed),
        };
        match alg.as_deref() {
            Some("sha256") | None if alg.is_some() || hex.len() == 64 => decode_hex::<32>(hex)
                .map(Self::Sha256)
                .ok_or_else(|| err("expected 64 hex chars for sha256")),
            Some("sha512") | None if alg.is_some() || hex.len() == 128 => decode_hex::<64>(hex)
                .map(Self::Sha512)
                .ok_or_else(|| err("expected 128 hex chars for sha512")),
            Some(_) => Err(err("unsupported algorithm; use sha256 or sha512")),
            None => Err(err("expected sha256 (64 hex) or sha512 (128 hex) checksum")),
        }
    }

    pub fn to_canonical(&self) -> String {
        match self {
            Self::Sha256(b) => format!("sha256:{}", encode_hex(b)),
            Self::Sha512(b) => format!("sha512:{}", encode_hex(b)),
        }
    }
}

fn decode_hex<const N: usize>(raw: &str) -> Option<[u8; N]> {
    let bytes = raw.as_bytes();
    if bytes.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    let (pairs, _) = bytes.as_chunks::<2>();
    for (slot, pair) in out.iter_mut().zip(pairs) {
        *slot = (((pair[0] as char).to_digit(16)? << 4) | (pair[1] as char).to_digit(16)?) as u8;
    }
    Some(out)
}

fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedDownload {
    pub id: String,
    pub url: String,
    pub final_url: String,
    pub filename: String,
    pub dest_path: PathBuf,
    pub part_path: PathBuf,
    pub total_size: Option<u64>,
    pub accept_ranges: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub referer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cookies: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_checksum: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub status: PersistedStatus,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub options: DownloadOptions,
    pub segments: Vec<SegmentSnapshot>,
}

impl fmt::Debug for PersistedDownload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PersistedDownload")
            .field("id", &self.id)
            .field("url", &self.url)
            .field("final_url", &self.final_url)
            .field("filename", &self.filename)
            .field("dest_path", &self.dest_path)
            .field("part_path", &self.part_path)
            .field("total_size", &self.total_size)
            .field("accept_ranges", &self.accept_ranges)
            .field("etag", &self.etag)
            .field("last_modified", &self.last_modified)
            .field("category", &self.category)
            .field("referer", &self.referer)
            .field("user_agent", &self.user_agent)
            .field("cookies", &self.cookies.as_ref().map(|_| "[REDACTED]"))
            .field("expected_checksum", &self.expected_checksum)
            .field("last_error", &self.last_error)
            .field("status", &self.status)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .field("options", &self.options)
            .field("segments", &self.segments)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadProgress {
    pub download_id: Arc<str>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub active_workers: usize,
    pub segments: Vec<SegmentSnapshot>,
    pub status: PersistedStatus,
    pub verifying: bool,
    pub adaptive_concurrency_cap: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedDownload {
    pub download_id: String,
    pub final_path: PathBuf,
    pub total_bytes: u64,
    pub segmented: bool,
    pub peak_connections: usize,
    pub work_steals: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadOutcome {
    Completed(CompletedDownload),
    Paused(DownloadProgress),
}

#[derive(Clone, Debug)]
struct DownloadThrottle {
    global: BandwidthThrottle,
    per_download: BandwidthThrottle,
}

impl DownloadThrottle {
    fn new(global: BandwidthThrottle, per_download: BandwidthThrottle) -> Self {
        Self {
            global,
            per_download,
        }
    }

    async fn acquire_or_cancel(&self, bytes: usize, cancel: &watch::Receiver<bool>) -> bool {
        if self.per_download.limit_kbps() > 0 {
            self.per_download.acquire_or_cancel(bytes, cancel).await
        } else {
            self.global.acquire_or_cancel(bytes, cancel).await
        }
    }
}

#[derive(Clone, Debug)]
pub struct DownloadHandle {
    download_id: Arc<str>,
    cancel_tx: watch::Sender<bool>,
    progress_rx: watch::Receiver<DownloadProgress>,
    throttle: BandwidthThrottle,
    max_workers_tx: watch::Sender<usize>,
}

impl DownloadHandle {
    pub fn download_id(&self) -> &str {
        &self.download_id
    }

    pub fn pause(&self) {
        let _ = self.cancel_tx.send(true);
    }

    pub fn progress(&self) -> DownloadProgress {
        self.progress_rx.borrow().clone()
    }

    pub fn downloaded_bytes(&self) -> u64 {
        self.progress_rx.borrow().downloaded_bytes
    }

    pub fn subscribe_progress(&self) -> watch::Receiver<DownloadProgress> {
        self.progress_rx.clone()
    }

    pub fn set_bandwidth_limit_kbps(&self, limit_kbps: u64) {
        self.throttle.set_limit_kbps(limit_kbps);
    }

    pub fn set_max_connections(&self, max_connections: u8) {
        let clamped = usize::from(max_connections.clamp(MIN_CONNECTIONS, MAX_CONNECTIONS));
        let _ = self.max_workers_tx.send(clamped);
    }
}

async fn run_blocking<F, T>(f: F) -> Result<T, CoreError>
where
    F: FnOnce() -> Result<T, CoreError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|err| CoreError::WorkerJoin(err.to_string()))?
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StartAbort {
    #[default]
    None,
    Pause,
    Cancel,
}

async fn wait_for_start_abort(abort_rx: &mut watch::Receiver<StartAbort>) {
    if *abort_rx.borrow() != StartAbort::None {
        return;
    }
    while abort_rx.changed().await.is_ok() {
        if *abort_rx.borrow() != StartAbort::None {
            return;
        }
    }
    std::future::pending::<()>().await;
}

#[derive(Clone, Debug)]
pub struct DownloadEngine {
    settings: Settings,
    client: Client,
    store: CheckpointStore,
    host_limiter: Arc<HostRateLimiter>,
    global_throttle: BandwidthThrottle,
}

impl DownloadEngine {
    pub fn new(settings: Settings, db_path: impl AsRef<Path>) -> Result<Self, CoreError> {
        let client = build_http_client(&settings)?;
        let store = CheckpointStore::open(db_path)?;
        let global_throttle = BandwidthThrottle::new(settings.general.bandwidth_limit_kbps);
        Ok(Self {
            settings,
            client,
            store,
            host_limiter: Arc::new(HostRateLimiter::new()),
            global_throttle,
        })
    }

    pub fn with_store(settings: Settings, store: CheckpointStore) -> Result<Self, CoreError> {
        let client = build_http_client(&settings)?;
        let global_throttle = BandwidthThrottle::new(settings.general.bandwidth_limit_kbps);
        Ok(Self {
            settings,
            client,
            store,
            host_limiter: Arc::new(HostRateLimiter::new()),
            global_throttle,
        })
    }

    /// Build a new engine with updated settings while keeping the shared store,
    /// host rate limiter, and global bandwidth throttle intact for live updates.
    pub fn with_settings(&self, settings: Settings) -> Result<Self, CoreError> {
        let client = build_http_client(&settings)?;
        Ok(Self {
            settings,
            client,
            store: self.store.clone(),
            host_limiter: Arc::clone(&self.host_limiter),
            global_throttle: self.global_throttle.clone(),
        })
    }

    pub fn set_bandwidth_limit_kbps(&self, limit_kbps: u64) {
        self.global_throttle.set_limit_kbps(limit_kbps);
    }

    fn effective_max_connections(&self, override_max: Option<u8>) -> u8 {
        override_max
            .unwrap_or(self.settings.general.max_connections)
            .clamp(MIN_CONNECTIONS, MAX_CONNECTIONS)
    }

    fn download_throttle_for(
        &self,
        override_limit_kbps: Option<u64>,
    ) -> (DownloadThrottle, BandwidthThrottle) {
        let per_download = BandwidthThrottle::new(override_limit_kbps.unwrap_or(0));
        let combined = DownloadThrottle::new(self.global_throttle.clone(), per_download.clone());
        (combined, per_download)
    }

    fn client_and_settings_for(
        &self,
        proxy_override: Option<&ProxySettings>,
    ) -> Result<(Client, Settings), CoreError> {
        match proxy_override {
            Some(proxy) => {
                proxy.validate()?;
                let mut settings = self.settings.clone();
                settings.proxy = proxy.clone();
                let client = build_http_client(&settings)?;
                Ok((client, settings))
            }
            None => Ok((self.client.clone(), self.settings.clone())),
        }
    }

    pub fn store(&self) -> &CheckpointStore {
        &self.store
    }

    fn build_new_record(
        &self,
        spec: &DownloadTaskSpec,
        probe: Option<&ProbeResult>,
        status: PersistedStatus,
        expected_checksum: Option<String>,
    ) -> (PathBuf, PersistedDownload) {
        let download_id = spec
            .id
            .as_deref()
            .and_then(sanitize_download_id)
            .unwrap_or_else(|| format!("dl-{}", Uuid::new_v4()));
        let filename = spec
            .filename
            .as_deref()
            .and_then(sanitize_filename)
            .unwrap_or_else(|| {
                probe.map_or_else(
                    || suggested_filename_from_url(&spec.url),
                    ProbeResult::suggested_filename,
                )
            });
        let sanitized_category = spec.category.as_deref().and_then(sanitize_filename);
        let target_dir = if let Some(save_dir) = spec.save_dir.as_ref() {
            save_dir.clone()
        } else {
            match sanitized_category.as_deref() {
                Some(category) => self.settings.general.download_dir.join(category),
                None => self.settings.general.target_directory_for(&filename),
            }
        };
        let record_options = DownloadOptions {
            bandwidth_limit_kbps: spec.bandwidth_limit_kbps,
            max_connections: spec.max_connections,
            proxy: spec.proxy.clone(),
            open_folder_on_complete: spec.open_folder_on_complete,
        }
        .normalized();
        let effective_conns = self.effective_max_connections(record_options.max_connections);
        let segments = probe.map_or_else(Vec::new, |pr| {
            build_initial_segments(
                pr.content_length,
                pr.accept_ranges,
                effective_conns,
                self.settings.general.spawn_mode,
            )
        });
        let record = PersistedDownload {
            dest_path: target_dir.join(&filename),
            part_path: self
                .settings
                .general
                .temp_dir
                .join(format!("{download_id}.part")),
            id: download_id,
            url: spec.url.clone(),
            final_url: probe.map_or_else(|| spec.url.clone(), |p| p.final_url.clone()),
            filename,
            total_size: probe.and_then(|p| p.content_length),
            accept_ranges: probe.is_some_and(|p| p.accept_ranges),
            etag: probe.and_then(|p| p.etag.clone()),
            last_modified: probe.and_then(|p| p.last_modified.clone()),
            category: sanitized_category,
            referer: spec.referer.clone(),
            user_agent: spec.user_agent.clone(),
            cookies: spec.cookies.clone(),
            expected_checksum,
            last_error: None,
            status,
            created_at: 0,
            updated_at: 0,
            options: record_options,
            segments,
        };
        (target_dir, record)
    }

    async fn persist_new_record(
        &self,
        mut record: PersistedDownload,
        target_dir: PathBuf,
    ) -> Result<PersistedDownload, CoreError> {
        let store = self.store.clone();
        run_blocking(move || {
            store.save_new_download_with_unique_dest(&mut record, &target_dir)?;
            Ok(record)
        })
        .await
    }

    pub async fn start_download(
        &self,
        spec: DownloadTaskSpec,
    ) -> Result<
        (
            DownloadHandle,
            tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
        ),
        CoreError,
    > {
        self.start_download_with_cancel(spec, || false)
            .await?
            .ok_or_else(|| CoreError::InvalidState("download was cancelled".to_string()))
    }

    pub async fn start_download_with_cancel<F: Fn() -> bool + Send + Sync>(
        &self,
        spec: DownloadTaskSpec,
        is_cancelled: F,
    ) -> Result<
        Option<(
            DownloadHandle,
            tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
        )>,
        CoreError,
    > {
        let (_tx, rx) = watch::channel(StartAbort::None);
        self.start_download_with_abort_and_check(spec, rx, is_cancelled)
            .await
    }

    pub async fn start_download_with_abort(
        &self,
        spec: DownloadTaskSpec,
        abort_rx: watch::Receiver<StartAbort>,
    ) -> Result<
        Option<(
            DownloadHandle,
            tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
        )>,
        CoreError,
    > {
        self.start_download_with_abort_and_check(spec, abort_rx, || false)
            .await
    }

    async fn start_download_with_abort_and_check<F: Fn() -> bool + Send + Sync>(
        &self,
        spec: DownloadTaskSpec,
        mut abort_rx: watch::Receiver<StartAbort>,
        is_cancelled: F,
    ) -> Result<
        Option<(
            DownloadHandle,
            tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
        )>,
        CoreError,
    > {
        validate_download_url(&spec.url)?;
        if let Some(dir) = spec.save_dir.as_deref() {
            let raw = dir.to_str().ok_or_else(|| CoreError::InvalidConfig {
                field: "save_dir",
                reason: "must be valid UTF-8".to_string(),
            })?;
            validate_save_dir(raw)?;
        }
        let expected_checksum = spec
            .checksum
            .as_deref()
            .map(ExpectedChecksum::parse)
            .transpose()?
            .map(|c| c.to_canonical());

        let (client, effective_settings) = self.client_and_settings_for(spec.proxy.as_ref())?;
        let options = ProbeOptions {
            user_agent: spec.user_agent.clone(),
            referer: spec.referer.clone(),
            cookies: spec.cookies.clone(),
            headers: spec.headers.clone(),
        };
        let Some(probe) = probe_url_with_client_until(
            &client,
            &spec.url,
            &effective_settings,
            &options,
            wait_for_start_abort(&mut abort_rx),
        )
        .await?
        else {
            return Ok(None);
        };
        if *abort_rx.borrow() != StartAbort::None || is_cancelled() {
            return Ok(None);
        }
        let (target_dir, record) = self.build_new_record(
            &spec,
            Some(&probe),
            PersistedStatus::Downloading,
            expected_checksum,
        );
        prepare_part_file_async(
            self.settings.general.temp_dir.clone(),
            target_dir.clone(),
            record.part_path.clone(),
            record.total_size,
        )
        .await?;
        if *abort_rx.borrow() != StartAbort::None || is_cancelled() {
            remove_part_file_async(record.part_path).await;
            return Ok(None);
        }
        let record = self.persist_new_record(record, target_dir).await?;
        let (throttle, per_download_throttle) =
            self.download_throttle_for(record.options.bandwidth_limit_kbps);

        Ok(Some(self.spawn_run(
            record,
            options,
            throttle,
            per_download_throttle,
            client,
            effective_settings,
        )))
    }

    pub async fn enqueue_record(
        &self,
        spec: DownloadTaskSpec,
    ) -> Result<PersistedDownload, CoreError> {
        validate_download_url(&spec.url)?;
        if let Some(dir) = spec.save_dir.as_deref() {
            let raw = dir.to_str().ok_or_else(|| CoreError::InvalidConfig {
                field: "save_dir",
                reason: "must be valid UTF-8".to_string(),
            })?;
            validate_save_dir(raw)?;
        }
        let expected_checksum = spec
            .checksum
            .as_deref()
            .map(ExpectedChecksum::parse)
            .transpose()?
            .map(|c| c.to_canonical());
        let (target_dir, record) =
            self.build_new_record(&spec, None, PersistedStatus::Queued, expected_checksum);
        self.persist_new_record(record, target_dir).await
    }

    pub async fn start_persisted_with_cancel<F: Fn() -> bool + Send + Sync>(
        &self,
        download_id: &str,
        override_spec: Option<DownloadTaskSpec>,
        is_cancelled: F,
    ) -> Result<
        Option<(
            DownloadHandle,
            tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
        )>,
        CoreError,
    > {
        let (_tx, rx) = watch::channel(if is_cancelled() {
            StartAbort::Cancel
        } else {
            StartAbort::None
        });
        let res = self
            .start_persisted_with_abort_and_check(download_id, override_spec, rx, is_cancelled)
            .await?;
        Ok(res)
    }

    pub async fn start_persisted_with_abort(
        &self,
        download_id: &str,
        override_spec: Option<DownloadTaskSpec>,
        abort_rx: watch::Receiver<StartAbort>,
    ) -> Result<
        Option<(
            DownloadHandle,
            tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
        )>,
        CoreError,
    > {
        self.start_persisted_with_abort_and_check(download_id, override_spec, abort_rx, || false)
            .await
    }

    async fn start_persisted_with_abort_and_check<F: Fn() -> bool + Send + Sync>(
        &self,
        download_id: &str,
        override_spec: Option<DownloadTaskSpec>,
        mut abort_rx: watch::Receiver<StartAbort>,
        is_cancelled: F,
    ) -> Result<
        Option<(
            DownloadHandle,
            tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
        )>,
        CoreError,
    > {
        let store_clone = self.store.clone();
        let id_owned = download_id.to_string();
        let mut record = run_blocking(move || store_clone.load_download(&id_owned)).await?;

        if record.status == PersistedStatus::Completed
            || !record.segments.is_empty()
            || record.total_size.is_some()
        {
            return self
                .resume_download_with_abort(download_id, override_spec, abort_rx, is_cancelled)
                .await;
        }

        let options = probe_options_for_record(&record, override_spec.as_ref());
        let effective_limit = override_spec
            .as_ref()
            .and_then(|s| s.bandwidth_limit_kbps)
            .or(record.options.bandwidth_limit_kbps);
        let (throttle, per_download_throttle) = self.download_throttle_for(effective_limit);
        let effective_proxy = override_spec
            .as_ref()
            .and_then(|s| s.proxy.as_ref())
            .or(record.options.proxy.as_ref());
        let (client, effective_settings) = self.client_and_settings_for(effective_proxy)?;

        let Some(probe) = probe_url_with_client_until(
            &client,
            &record.url,
            &effective_settings,
            &options,
            wait_for_start_abort(&mut abort_rx),
        )
        .await?
        else {
            if *abort_rx.borrow() == StartAbort::Cancel || is_cancelled() {
                remove_part_file_async(record.part_path).await;
            }
            return Ok(None);
        };
        let abort_state = *abort_rx.borrow();
        if abort_state != StartAbort::None || is_cancelled() {
            if abort_state == StartAbort::Cancel || is_cancelled() {
                remove_part_file_async(record.part_path).await;
            }
            return Ok(None);
        }
        let mut target_dir = record
            .dest_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(&self.settings.general.download_dir)
            .to_path_buf();
        let initial_fallback = suggested_filename_from_url(&record.url);
        let suggested = probe.suggested_filename();
        let probed_filename = (suggested != initial_fallback
            && is_url_fallback_filename(&record.url, &target_dir, &record.filename))
        .then_some(suggested);
        if let Some(ref name) = probed_filename {
            if record.category.is_none() && self.settings.general.create_category_folders {
                target_dir = self.settings.general.target_directory_for(name);
            }
        }
        prepare_part_file_async(
            self.settings.general.temp_dir.clone(),
            target_dir.clone(),
            record.part_path.clone(),
            probe.content_length,
        )
        .await?;
        let abort_state = *abort_rx.borrow();
        if abort_state != StartAbort::None || is_cancelled() {
            if abort_state == StartAbort::Cancel || is_cancelled() {
                remove_part_file_async(record.part_path).await;
            }
            return Ok(None);
        }

        record.final_url = probe.final_url;
        record.total_size = probe.content_length;
        record.accept_ranges = probe.accept_ranges;
        record.etag = probe.etag;
        record.last_modified = probe.last_modified;
        record.last_error = None;
        record.status = PersistedStatus::Downloading;
        let effective_conns = self.effective_max_connections(
            override_spec
                .as_ref()
                .and_then(|s| s.max_connections)
                .or(record.options.max_connections),
        );
        record.segments = build_initial_segments(
            record.total_size,
            record.accept_ranges,
            effective_conns,
            self.settings.general.spawn_mode,
        );

        if let Some(new_name) = probed_filename {
            record.filename = new_name;
            record = self.persist_new_record(record, target_dir).await?;
        } else {
            let store_clone = self.store.clone();
            let record_for_save = record.clone();
            run_blocking(move || store_clone.save_download(&record_for_save)).await?;
        }

        Ok(Some(self.spawn_run(
            record,
            options,
            throttle,
            per_download_throttle,
            client,
            effective_settings,
        )))
    }

    pub async fn download(&self, spec: DownloadTaskSpec) -> Result<DownloadOutcome, CoreError> {
        let (_handle, join_handle) = self.start_download(spec).await?;
        join_handle
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))?
    }

    async fn resume_download_with_abort<F: Fn() -> bool + Send + Sync>(
        &self,
        download_id: &str,
        override_spec: Option<DownloadTaskSpec>,
        mut abort_rx: watch::Receiver<StartAbort>,
        is_cancelled: F,
    ) -> Result<
        Option<(
            DownloadHandle,
            tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
        )>,
        CoreError,
    > {
        let store_clone = self.store.clone();
        let id_owned = download_id.to_string();
        let mut record = run_blocking(move || store_clone.load_download(&id_owned)).await?;

        let options = probe_options_for_record(&record, override_spec.as_ref());
        let effective_limit = override_spec
            .as_ref()
            .and_then(|s| s.bandwidth_limit_kbps)
            .or(record.options.bandwidth_limit_kbps);
        let (throttle, per_download_throttle) = self.download_throttle_for(effective_limit);
        let effective_proxy = override_spec
            .as_ref()
            .and_then(|s| s.proxy.as_ref())
            .or(record.options.proxy.as_ref());
        let (client, effective_settings) = self.client_and_settings_for(effective_proxy)?;

        if record.status == PersistedStatus::Completed {
            let total = record
                .total_size
                .unwrap_or_else(|| sum_segment_bytes(&record.segments));
            let (cancel_tx, _cancel_rx) = watch::channel(false);
            let initial_progress = make_progress(
                &record.id,
                total,
                Some(total),
                record.segments.clone(),
                PersistedStatus::Completed,
                false,
            );
            let download_id_arc = Arc::clone(&initial_progress.download_id);
            let (_progress_tx, progress_rx) = watch::channel(initial_progress);
            let (max_workers_tx, _max_workers_rx) = watch::channel(usize::from(
                self.effective_max_connections(record.options.max_connections),
            ));
            let handle = DownloadHandle {
                download_id: download_id_arc,
                cancel_tx,
                progress_rx,
                throttle: per_download_throttle,
                max_workers_tx,
            };
            let completed = CompletedDownload {
                download_id: record.id,
                final_path: record.dest_path,
                total_bytes: total,
                segmented: record.accept_ranges,
                peak_connections: 0,
                work_steals: 0,
            };
            let join = tokio::spawn(async move { Ok(DownloadOutcome::Completed(completed)) });
            return Ok(Some((handle, join)));
        }

        let Some(fresh_probe) = probe_url_with_client_until(
            &client,
            &record.url,
            &effective_settings,
            &options,
            wait_for_start_abort(&mut abort_rx),
        )
        .await?
        else {
            if *abort_rx.borrow() == StartAbort::Cancel || is_cancelled() {
                remove_part_file_async(record.part_path).await;
            }
            return Ok(None);
        };
        let abort_state = *abort_rx.borrow();
        if abort_state != StartAbort::None || is_cancelled() {
            if abort_state == StartAbort::Cancel || is_cancelled() {
                remove_part_file_async(record.part_path).await;
            }
            return Ok(None);
        }

        let restart_fresh = !record.accept_ranges
            || record.total_size.is_none()
            || sum_segment_bytes(&record.segments) == 0;

        if restart_fresh {
            record.final_url = fresh_probe.final_url;
            record.accept_ranges = fresh_probe.accept_ranges;
            record.total_size = fresh_probe.content_length;
            record.etag = fresh_probe.etag;
            record.last_modified = fresh_probe.last_modified;

            let part_path = record.part_path.clone();
            let total_size = record.total_size;
            run_blocking(move || {
                if let Some(parent) = part_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        ensure_private_dir(parent)?;
                    }
                }
                let file = retry_transient_fs(|| open_part_file_create(&part_path))?;
                if let Some(size) = total_size {
                    preallocate_part_file(&file, &part_path, size, true)?;
                }
                Ok(())
            })
            .await?;

            let effective_conns = self.effective_max_connections(
                override_spec
                    .as_ref()
                    .and_then(|s| s.max_connections)
                    .or(record.options.max_connections),
            );
            record.segments = build_initial_segments(
                record.total_size,
                record.accept_ranges,
                effective_conns,
                self.settings.general.spawn_mode,
            );
        } else {
            validate_resume_probe(&record, &fresh_probe)?;
            record.final_url = fresh_probe.final_url;
            if record.etag.is_none() {
                record.etag = fresh_probe.etag;
            }
            if record.last_modified.is_none() {
                record.last_modified = fresh_probe.last_modified;
            }

            let part_path = record.part_path.clone();
            let expected_size = record.total_size;
            run_blocking(move || {
                let file =
                    match retry_transient_fs(|| open_part_file_existing(&part_path, false, true)) {
                        Ok(f) => f,
                        Err(err) if err.kind() == ErrorKind::NotFound => {
                            return Err(CoreError::InvalidState(format!(
                                "missing partial file at {}",
                                part_path.display()
                            )));
                        }
                        Err(err) => return Err(CoreError::Io(err)),
                    };
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
                }
                if let Some(size) = expected_size {
                    if file.metadata()?.len() < size {
                        preallocate_part_file(&file, &part_path, size, false)?;
                    }
                }
                Ok(())
            })
            .await?;
        }

        let abort_state = *abort_rx.borrow();
        if abort_state != StartAbort::None || is_cancelled() {
            if abort_state == StartAbort::Cancel || is_cancelled() {
                remove_part_file_async(record.part_path).await;
            }
            return Ok(None);
        }

        record.last_error = None;
        record.status = PersistedStatus::Downloading;
        let store_clone = self.store.clone();
        let record_for_save = record.clone();
        run_blocking(move || store_clone.save_download(&record_for_save)).await?;

        Ok(Some(self.spawn_run(
            record,
            options,
            throttle,
            per_download_throttle,
            client,
            effective_settings,
        )))
    }

    pub async fn resume(&self, download_id: &str) -> Result<DownloadOutcome, CoreError> {
        let (_tx, rx) = watch::channel(StartAbort::None);
        let (_handle, join_handle) = self
            .resume_download_with_abort(download_id, None, rx, || false)
            .await?
            .ok_or_else(|| CoreError::InvalidState("download cancelled".to_string()))?;
        join_handle
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))?
    }

    fn spawn_run(
        &self,
        record: PersistedDownload,
        options: ProbeOptions,
        throttle: DownloadThrottle,
        per_download_throttle: BandwidthThrottle,
        client: Client,
        effective_settings: Settings,
    ) -> (
        DownloadHandle,
        tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
    ) {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let initial_downloaded = sum_segment_bytes(&record.segments);
        let initial_max_workers =
            usize::from(self.effective_max_connections(record.options.max_connections));
        let (max_workers_tx, max_workers_rx) = watch::channel(initial_max_workers);

        let initial_progress = make_progress(
            &record.id,
            initial_downloaded,
            record.total_size,
            record.segments.clone(),
            PersistedStatus::Downloading,
            false,
        );
        let download_id_arc = Arc::clone(&initial_progress.download_id);
        let (progress_tx, progress_rx) = watch::channel(initial_progress);

        let handle = DownloadHandle {
            download_id: download_id_arc,
            cancel_tx,
            progress_rx,
            throttle: per_download_throttle,
            max_workers_tx,
        };

        let engine = self.clone();
        let join = tokio::spawn(async move {
            engine
                .execute_download(
                    record,
                    options,
                    throttle,
                    client,
                    effective_settings,
                    max_workers_rx,
                    cancel_rx,
                    progress_tx,
                )
                .await
        });

        (handle, join)
    }

    async fn persist_failure(
        &self,
        record: &PersistedDownload,
        segments: Vec<SegmentSnapshot>,
        progress_tx: &watch::Sender<DownloadProgress>,
        err: CoreError,
    ) -> CoreError {
        let (store, id, segs, msg) = (
            self.store.clone(),
            record.id.clone(),
            segments.clone(),
            err.to_string(),
        );
        let _ = run_blocking(move || store.save_failed_download(&id, &segs, &msg)).await;
        let downloaded = sum_segment_bytes(&segments);
        progress_tx.send_replace(make_progress(
            &record.id,
            downloaded,
            record.total_size,
            segments,
            PersistedStatus::Failed,
            false,
        ));
        err
    }

    async fn persist_paused(
        &self,
        record: &PersistedDownload,
        downloaded_bytes: u64,
        segments: Vec<SegmentSnapshot>,
        progress_tx: &watch::Sender<DownloadProgress>,
    ) -> Result<DownloadOutcome, CoreError> {
        let (store, id, segs) = (self.store.clone(), record.id.clone(), segments.clone());
        run_blocking(move || store.save_segments_and_status(&id, PersistedStatus::Paused, &segs))
            .await?;
        let progress = make_progress(
            &record.id,
            downloaded_bytes,
            record.total_size,
            segments,
            PersistedStatus::Paused,
            false,
        );
        progress_tx.send_replace(progress.clone());
        Ok(DownloadOutcome::Paused(progress))
    }

    async fn verify_and_finalize(
        &self,
        record: &PersistedDownload,
        done: RunCompleted,
        cancel_rx: watch::Receiver<bool>,
        progress_tx: &watch::Sender<DownloadProgress>,
    ) -> Result<DownloadOutcome, CoreError> {
        let segs_backup = done.segments.clone();
        match self
            .verify_and_finalize_inner(record, done, cancel_rx, progress_tx)
            .await
        {
            Ok(outcome) => Ok(outcome),
            Err(err) => {
                // Reset completed segment cursors on checksum failure so a subsequent
                // resume re-downloads instead of re-hashing the corrupted .part forever.
                let mut fail_segs = segs_backup;
                if matches!(err, CoreError::ChecksumMismatch { .. }) {
                    for seg in &mut fail_segs {
                        seg.written_byte = seg.start_byte;
                        seg.completed = false;
                    }
                }
                Err(self
                    .persist_failure(record, fail_segs, progress_tx, err)
                    .await)
            }
        }
    }

    async fn verify_and_finalize_inner(
        &self,
        record: &PersistedDownload,
        done: RunCompleted,
        cancel_rx: watch::Receiver<bool>,
        progress_tx: &watch::Sender<DownloadProgress>,
    ) -> Result<DownloadOutcome, CoreError> {
        if let Some(raw) = record.expected_checksum.as_deref() {
            let expected = ExpectedChecksum::parse(raw)?;
            progress_tx.send_replace(make_progress(
                &record.id,
                done.total_bytes,
                Some(done.total_bytes),
                done.segments.clone(),
                PersistedStatus::Downloading,
                true,
            ));
            if !verify_part_checksum(record.part_path.clone(), expected, cancel_rx).await? {
                return self
                    .persist_paused(record, done.total_bytes, done.segments, progress_tx)
                    .await;
            }
        }
        let (final_name, final_path) = finalize_part_file(
            &self.store,
            record,
            self.settings.general.preserve_server_mtime,
        )
        .await?;
        let (store, id, total_bytes, segs, path_db) = (
            self.store.clone(),
            record.id.clone(),
            done.total_bytes,
            done.segments.clone(),
            final_path.clone(),
        );
        run_blocking(move || {
            store.save_completed_download(&id, &final_name, &path_db, total_bytes, &segs)
        })
        .await?;
        progress_tx.send_replace(make_progress(
            &record.id,
            done.total_bytes,
            Some(done.total_bytes),
            done.segments,
            PersistedStatus::Completed,
            false,
        ));
        Ok(DownloadOutcome::Completed(CompletedDownload {
            download_id: record.id.clone(),
            final_path,
            total_bytes: done.total_bytes,
            segmented: done.segmented,
            peak_connections: done.peak_connections,
            work_steals: done.work_steals,
        }))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "per-download overrides keep client, settings, throttle, and live concurrency isolated"
    )]
    async fn execute_download(
        self,
        mut record: PersistedDownload,
        options: ProbeOptions,
        throttle: DownloadThrottle,
        client: Client,
        effective_settings: Settings,
        max_workers_rx: watch::Receiver<usize>,
        cancel_rx: watch::Receiver<bool>,
        progress_tx: watch::Sender<DownloadProgress>,
    ) -> Result<DownloadOutcome, CoreError> {
        if record.total_size == Some(0) {
            let empty = RunCompleted {
                total_bytes: 0,
                segmented: false,
                peak_connections: 0,
                work_steals: 0,
                segments: record.segments.clone(),
            };
            return self
                .verify_and_finalize(&record, empty, cancel_rx, &progress_tx)
                .await;
        }

        let part_path = record.part_path.clone();
        let file = match run_blocking(move || {
            retry_transient_fs(|| open_part_file_existing(&part_path, true, true))
                .map_err(CoreError::from)
        })
        .await
        {
            Ok(file) => file,
            Err(err) => {
                return Err(self
                    .persist_failure(&record, record.segments.clone(), &progress_tx, err)
                    .await);
            }
        };
        let shared_file = Arc::new(file);

        let result = if let Some(total_size) = record.total_size.filter(|_| record.accept_ranges) {
            match self
                .run_segmented(
                    &record,
                    total_size,
                    shared_file.clone(),
                    &options,
                    throttle.clone(),
                    client.clone(),
                    effective_settings.clone(),
                    max_workers_rx,
                    cancel_rx.clone(),
                    &progress_tx,
                )
                .await
            {
                Ok(RunResult::FallbackSingleStream) => {
                    record.accept_ranges = false;
                    let effective_conns =
                        self.effective_max_connections(record.options.max_connections);
                    record.segments = build_initial_segments(
                        record.total_size,
                        false,
                        effective_conns,
                        self.settings.general.spawn_mode,
                    );
                    let store_clone = self.store.clone();
                    let record_for_save = record.clone();
                    if let Err(err) =
                        run_blocking(move || store_clone.save_download(&record_for_save)).await
                    {
                        Err((err, record.segments.clone()))
                    } else {
                        self.run_single_stream(
                            &record,
                            shared_file.clone(),
                            &options,
                            throttle,
                            client,
                            effective_settings,
                            cancel_rx.clone(),
                            &progress_tx,
                        )
                        .await
                    }
                }
                other => other,
            }
        } else {
            self.run_single_stream(
                &record,
                shared_file.clone(),
                &options,
                throttle,
                client,
                effective_settings,
                cancel_rx.clone(),
                &progress_tx,
            )
            .await
        };

        let file_for_sync = shared_file.clone();
        let sync_res =
            run_blocking(move || file_for_sync.sync_data().map_err(CoreError::from)).await;
        drop(shared_file);

        match result {
            Ok(RunResult::Completed(done)) => {
                if let Err(err) = sync_res {
                    return Err(self
                        .persist_failure(&record, done.segments, &progress_tx, err)
                        .await);
                }
                self.verify_and_finalize(&record, done, cancel_rx, &progress_tx)
                    .await
            }
            Ok(RunResult::Paused {
                downloaded_bytes,
                segments,
            }) => {
                if let Err(err) = sync_res {
                    return Err(self
                        .persist_failure(&record, segments, &progress_tx, err)
                        .await);
                }
                self.persist_paused(&record, downloaded_bytes, segments, &progress_tx)
                    .await
            }
            Ok(RunResult::FallbackSingleStream) => Err(self
                .persist_failure(
                    &record,
                    record.segments.clone(),
                    &progress_tx,
                    CoreError::InvalidState("unexpected single-stream fallback state".to_string()),
                )
                .await),
            Err((err, segments)) => Err(self
                .persist_failure(&record, segments, &progress_tx, err)
                .await),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "total_size and per-download overrides are pre-validated by execute_download"
    )]
    async fn run_segmented(
        &self,
        record: &PersistedDownload,
        total_size: u64,
        file: Arc<File>,
        options: &ProbeOptions,
        throttle: DownloadThrottle,
        client: Client,
        effective_settings: Settings,
        mut max_workers_rx: watch::Receiver<usize>,
        cancel_rx: watch::Receiver<bool>,
        progress_tx: &watch::Sender<DownloadProgress>,
    ) -> Result<RunResult, (CoreError, Vec<SegmentSnapshot>)> {
        let download_id: Arc<str> = Arc::from(record.id.as_str());
        let mut max_workers = (*max_workers_rx.borrow()).clamp(1, usize::from(MAX_CONNECTIONS));
        let spawn_mode = effective_settings.general.spawn_mode;
        let host_gate = self.host_limiter.gate_for(&record.final_url, max_workers);

        let coordinator = Arc::new(Coordinator::new_with_host_gate(
            Arc::clone(&download_id),
            Some(total_size),
            &record.segments,
            progress_tx.clone(),
            Some(Arc::clone(&host_gate)),
        ));

        // RFC 9110 §13.1.5 forbids weak ETags (W/"...") in If-Range.
        let if_range = record
            .etag
            .as_deref()
            .filter(|tag| is_strong_etag(tag))
            .map(ToOwned::to_owned)
            .or_else(|| record.last_modified.clone());

        let (ckpt_stop_tx, mut ckpt_stop_rx) = watch::channel(false);
        let ckpt_coord = coordinator.clone();
        let ckpt_store = self.store.clone();
        let ckpt_id = Arc::clone(&download_id);
        let checkpoint_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(CHECKPOINT_INTERVAL);
            interval.tick().await;
            let mut last_persisted_gen: u64 = 0;
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        let Some((gen, snaps)) = ckpt_coord.snapshot_if_dirty(last_persisted_gen) else {
                            continue;
                        };
                        let store = ckpt_store.clone();
                        let id = Arc::clone(&ckpt_id);
                        let res = run_blocking(move || {
                            store.save_segments_and_status(&id, PersistedStatus::Downloading, &snaps)
                        })
                        .await;
                        if res.is_ok() {
                            last_persisted_gen = gen;
                        }
                    }
                    _ = ckpt_stop_rx.changed() => {
                        break;
                    }
                }
            }
        });

        let (abort_tx, abort_rx) = watch::channel(*cancel_rx.borrow());
        let mut cancel_forward_rx = cancel_rx.clone();
        let abort_tx_for_cancel = abort_tx.clone();
        let cancel_bridge = tokio::spawn(async move {
            wait_for_cancel(&mut cancel_forward_rx).await;
            if *cancel_forward_rx.borrow() {
                let _ = abort_tx_for_cancel.send(true);
            }
        });

        let mut workers = JoinSet::new();

        let worker_shared = Arc::new(WorkerShared {
            client,
            settings: effective_settings,
            options: options.clone(),
            origin_url: record.url.clone(),
            url: record.final_url.clone(),
            expected_total_size: Some(total_size),
            expected_etag: record.etag.clone(),
            expected_last_modified: record.last_modified.clone(),
            if_range,
            file,
            coordinator: coordinator.clone(),
            host_gate: Arc::clone(&host_gate),
            throttle,
            max_workers: AtomicUsize::new(max_workers),
            stall_timeout: SEGMENT_STALL_TIMEOUT,
            fallback_single_stream: AtomicBool::new(false),
        });

        let make_worker_ctx = || WorkerContext {
            shared: Arc::clone(&worker_shared),
            cancel_rx: abort_rx.clone(),
        };

        spawn_segment_worker(&mut workers, make_worker_ctx(), abort_tx.clone());

        let mut first_error: Option<CoreError> = None;

        let launch_step = match spawn_mode {
            SpawnMode::AllAtOnce => ALL_AT_ONCE_LAUNCH_STAGGER,
            SpawnMode::OneByOne => ONE_BY_ONE_RAMP_INTERVAL,
        };
        let mut ramp_interval = tokio::time::interval(launch_step);
        ramp_interval.tick().await;

        while !workers.is_empty() {
            let can_spawn_more =
                workers.len() < max_workers && !*abort_rx.borrow() && first_error.is_none();
            if can_spawn_more {
                tokio::select! {
                    _ = ramp_interval.tick() => {
                        let target_workers = max_workers.min(host_gate.current_cwnd());
                        if workers.len() < target_workers
                            && !host_gate.is_in_cooldown()
                            && coordinator.has_acquirable_work()
                        {
                            spawn_segment_worker(&mut workers, make_worker_ctx(), abort_tx.clone());
                        }
                    }
                    changed = max_workers_rx.changed() => {
                        if changed.is_ok() {
                            max_workers = (*max_workers_rx.borrow()).clamp(1, usize::from(MAX_CONNECTIONS));
                            worker_shared.max_workers.store(max_workers, Ordering::Release);
                            host_gate.update_max_cap(max_workers);
                        }
                    }
                    Some(joined) = workers.join_next() => {
                        handle_worker_join(joined, &mut first_error, &abort_tx);
                    }
                }
            } else {
                tokio::select! {
                    changed = max_workers_rx.changed(), if !*abort_rx.borrow() && first_error.is_none() => {
                        if changed.is_ok() {
                            max_workers = (*max_workers_rx.borrow()).clamp(1, usize::from(MAX_CONNECTIONS));
                            worker_shared.max_workers.store(max_workers, Ordering::Release);
                            host_gate.update_max_cap(max_workers);
                        }
                    }
                    Some(joined) = workers.join_next() => {
                        handle_worker_join(joined, &mut first_error, &abort_tx);
                    }
                }
            }
        }

        cancel_bridge.abort();
        let _ = ckpt_stop_tx.send(true);
        let _ = checkpoint_task.await;

        let segments = coordinator.snapshot_segments();

        if let Some(err) = first_error {
            return Err((err, segments));
        }

        if worker_shared.fallback_single_stream.load(Ordering::Acquire)
            && !*cancel_rx.borrow()
            && coordinator.downloaded_bytes() == 0
        {
            return Ok(RunResult::FallbackSingleStream);
        }

        if *cancel_rx.borrow() && !coordinator.is_all_complete() {
            return Ok(RunResult::Paused {
                downloaded_bytes: coordinator.downloaded_bytes(),
                segments,
            });
        }

        if !coordinator.is_all_complete() {
            return Err((
                CoreError::InvalidState(format!(
                    "download ended incomplete ({}/{} bytes)",
                    coordinator.downloaded_bytes(),
                    total_size
                )),
                segments,
            ));
        }

        Ok(RunResult::Completed(RunCompleted {
            total_bytes: total_size,
            segmented: true,
            peak_connections: coordinator.peak_connections(),
            work_steals: coordinator.work_steals(),
            segments,
        }))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "per-download overrides keep client, settings, and throttle isolated"
    )]
    async fn run_single_stream(
        &self,
        record: &PersistedDownload,
        file: Arc<File>,
        options: &ProbeOptions,
        throttle: DownloadThrottle,
        client: Client,
        effective_settings: Settings,
        mut cancel_rx: watch::Receiver<bool>,
        progress_tx: &watch::Sender<DownloadProgress>,
    ) -> Result<RunResult, (CoreError, Vec<SegmentSnapshot>)> {
        let max_cap = usize::from(self.effective_max_connections(record.options.max_connections));
        let host_gate = self.host_limiter.gate_for(&record.final_url, max_cap);
        let mut rate_limit_retries = 0usize;

        let (mut resp, _permit) = loop {
            let Some(permit) = host_gate.acquire(&mut cancel_rx).await else {
                return Ok(RunResult::Paused {
                    downloaded_bytes: 0,
                    segments: vec![single_segment_snapshot(0, record.total_size, false)],
                });
            };

            let resp_res = tokio::select! {
                res = send_request_with_redirects(
                    &client,
                    RedirectRequest {
                        method: Method::GET,
                        origin_url: &record.url,
                        initial_url: &record.final_url,
                        range_header: None,
                        if_range: None,
                    },
                    &effective_settings,
                    options,
                ) => res,
                _ = wait_for_cancel(&mut cancel_rx) => {
                    return Ok(RunResult::Paused {
                        downloaded_bytes: 0,
                        segments: vec![single_segment_snapshot(0, record.total_size, false)],
                    });
                }
            };

            let resp = match resp_res {
                Ok(r) => r,
                Err(RequestHopError::Transport(err)) => {
                    return Err((CoreError::from(err), record.segments.clone()));
                }
                Err(RequestHopError::Hard(err)) => {
                    return Err((err, record.segments.clone()));
                }
            };

            let status = resp.status();
            if is_rate_limit_status(status) {
                let retry_after = match retry_after_from_headers(resp.headers(), &record.final_url)
                {
                    Ok(v) => v,
                    Err(err) => return Err((err, record.segments.clone())),
                };
                host_gate.record_rate_limit(retry_after);

                drop(permit);
                rate_limit_retries += 1;
                if rate_limit_retries > MAX_RATE_LIMIT_RETRIES {
                    return Err((
                        CoreError::RateLimited {
                            url: record.final_url.clone(),
                            retry_after,
                            reason: format!(
                                "HTTP {} exceeded {} rate-limit retries",
                                status.as_u16(),
                                MAX_RATE_LIMIT_RETRIES
                            ),
                        },
                        record.segments.clone(),
                    ));
                }
                continue;
            }

            if !status.is_success() {
                return Err((
                    CoreError::HttpStatus {
                        url: record.final_url.clone(),
                        status: status.as_u16(),
                    },
                    record.segments.clone(),
                ));
            }

            break (resp, permit);
        };

        let expected_total = record.total_size.or_else(|| resp.content_length());
        let download_id: Arc<str> = Arc::from(record.id.as_str());
        let mut offset: u64 = 0;
        let mut write_buf = Vec::with_capacity(WRITE_BUFFER_BYTES);
        let mut last_publish: Option<Instant> = None;

        let publish_single = |offset: u64, last_publish: &mut Option<Instant>, force: bool| {
            let now = Instant::now();
            if !force {
                if let Some(prev) = *last_publish {
                    if now.saturating_duration_since(prev) < PROGRESS_PUBLISH_INTERVAL {
                        return;
                    }
                }
            }
            *last_publish = Some(now);
            progress_tx.send_replace(DownloadProgress {
                download_id: Arc::clone(&download_id),
                downloaded_bytes: offset,
                total_bytes: expected_total,
                active_workers: 1,
                segments: vec![single_segment_snapshot(offset, expected_total, false)],
                status: PersistedStatus::Downloading,
                verifying: false,
                adaptive_concurrency_cap: host_gate.adaptive_cap(),
            });
        };

        loop {
            let chunk_opt = tokio::select! {
                res = resp.chunk() => {
                    match res {
                        Ok(opt) => opt,
                        Err(err) => {
                            if let Ok(flushed) = flush_write_buf(&file, &mut write_buf, offset).await {
                                offset += flushed as u64;
                            }
                            let snap = single_segment_snapshot(offset, expected_total, false);
                            return Err((CoreError::from(err), vec![snap]));
                        }
                    }
                }
                _ = wait_for_cancel(&mut cancel_rx) => {
                    return flush_single_and_pause(&file, &mut write_buf, offset, expected_total)
                        .await;
                }
            };

            let Some(chunk) = chunk_opt else {
                break;
            };

            if chunk.is_empty() {
                continue;
            }

            if let Some(expected) = expected_total {
                let projected = offset
                    .saturating_add(write_buf.len() as u64)
                    .saturating_add(chunk.len() as u64);
                if projected > expected {
                    return Err((
                    CoreError::InvalidState(format!("single-stream response exceeded Content-Length ({projected} > {expected} bytes)")),
                    vec![single_segment_snapshot(offset, Some(expected), false)],
                ));
                }
            }

            if !throttle.acquire_or_cancel(chunk.len(), &cancel_rx).await {
                return flush_single_and_pause(&file, &mut write_buf, offset, expected_total).await;
            }

            if !write_buf.is_empty() && write_buf.len() + chunk.len() > WRITE_BUFFER_BYTES {
                flush_single_progress(
                    &file,
                    &mut write_buf,
                    &mut offset,
                    expected_total,
                    &host_gate,
                    |off| publish_single(off, &mut last_publish, false),
                )
                .await?;
            }

            if write_buf.is_empty() && chunk.len() >= WRITE_BUFFER_BYTES {
                let write_len = chunk.len() as u64;
                let write_file = Arc::clone(&file);
                let write_offset = offset;
                run_blocking(move || {
                    write_all_at(&write_file, &chunk, write_offset).map_err(CoreError::from)
                })
                .await
                .map_err(|err| {
                    (
                        err,
                        vec![single_segment_snapshot(offset, expected_total, false)],
                    )
                })?;
                offset += write_len;
                host_gate.record_clean_bytes(write_len);
                publish_single(offset, &mut last_publish, false);
            } else {
                write_buf.extend_from_slice(&chunk);
                if write_buf.len() >= WRITE_BUFFER_BYTES {
                    flush_single_progress(
                        &file,
                        &mut write_buf,
                        &mut offset,
                        expected_total,
                        &host_gate,
                        |off| publish_single(off, &mut last_publish, false),
                    )
                    .await?;
                }
            }
        }

        flush_single_progress(
            &file,
            &mut write_buf,
            &mut offset,
            expected_total,
            &host_gate,
            |off| publish_single(off, &mut last_publish, true),
        )
        .await?;

        if let Some(expected) = expected_total {
            if offset != expected {
                let snap = single_segment_snapshot(offset, Some(expected), false);
                return Err((
                    CoreError::InvalidState(format!(
                        "single-stream download ended early ({offset}/{expected} bytes)"
                    )),
                    vec![snap],
                ));
            }
        }

        host_gate.record_clean_completion();
        drop(_permit);

        let snap = SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: offset,
            end_byte: offset,
            completed: true,
        };

        Ok(RunResult::Completed(RunCompleted {
            total_bytes: offset,
            segmented: false,
            peak_connections: 1,
            work_steals: 0,
            segments: vec![snap],
        }))
    }
}

struct RunCompleted {
    total_bytes: u64,
    segmented: bool,
    peak_connections: usize,
    work_steals: usize,
    segments: Vec<SegmentSnapshot>,
}

fn make_progress(
    id: &str,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    segments: Vec<SegmentSnapshot>,
    status: PersistedStatus,
    verifying: bool,
) -> DownloadProgress {
    DownloadProgress {
        download_id: Arc::from(id),
        downloaded_bytes,
        total_bytes,
        active_workers: 0,
        segments,
        status,
        verifying,
        adaptive_concurrency_cap: None,
    }
}

fn single_segment_snapshot(
    offset: u64,
    total_size: Option<u64>,
    completed: bool,
) -> SegmentSnapshot {
    SegmentSnapshot {
        segment_id: 0,
        start_byte: 0,
        written_byte: offset,
        end_byte: total_size.unwrap_or(offset),
        completed,
    }
}

enum RunResult {
    Completed(RunCompleted),
    Paused {
        downloaded_bytes: u64,
        segments: Vec<SegmentSnapshot>,
    },
    FallbackSingleStream,
}

fn probe_options_for_record(
    record: &PersistedDownload,
    override_spec: Option<&DownloadTaskSpec>,
) -> ProbeOptions {
    ProbeOptions {
        user_agent: override_spec
            .and_then(|s| s.user_agent.clone())
            .or_else(|| record.user_agent.clone()),
        referer: override_spec
            .and_then(|s| s.referer.clone())
            .or_else(|| record.referer.clone()),
        cookies: override_spec
            .and_then(|s| s.cookies.clone())
            .or_else(|| record.cookies.clone()),
        headers: override_spec.map(|s| s.headers.clone()).unwrap_or_default(),
    }
}

async fn wait_for_cancel(cancel_rx: &mut watch::Receiver<bool>) {
    if *cancel_rx.borrow() {
        return;
    }
    while cancel_rx.changed().await.is_ok() {
        if *cancel_rx.borrow() {
            return;
        }
    }
}

fn sanitize_download_id(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(128)
        .collect();
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

fn unix_timestamp_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
