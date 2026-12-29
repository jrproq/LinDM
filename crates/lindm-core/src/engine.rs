use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use reqwest::header::{CONTENT_RANGE, ETAG, LAST_MODIFIED};
use reqwest::{Client, Method, StatusCode};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use tokio::sync::{watch, Notify};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::api::DownloadOptions;
use crate::config::{
    ProxyMode, ProxySettings, Settings, SpawnMode, MAX_CONNECTIONS, MIN_CONNECTIONS,
};
use crate::error::CoreError;
#[cfg(any(windows, test))]
use crate::probe::cap_filename_bytes_to;
use crate::probe::{
    build_http_client, exponential_backoff_with_jitter, is_rate_limit_status, is_strong_etag,
    probe_url_with_client_until, retry_after_from_headers, same_origin, sanitize_filename,
    send_request_with_redirects, suggested_filename_from_url, ProbeOptions, ProbeResult,
    RequestHopError,
};
use crate::throttle::BandwidthThrottle;
use crate::{ensure_private_dir, retry_transient_fs, validate_download_url};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedStatus {
    Queued,
    Downloading,
    Paused,
    Completed,
    Failed,
}

impl PersistedStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Downloading => "downloading",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, CoreError> {
        match raw {
            "queued" => Ok(Self::Queued),
            "downloading" => Ok(Self::Downloading),
            "paused" => Ok(Self::Paused),
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            other => Err(CoreError::InvalidState(format!(
                "unknown persisted download status `{other}`"
            ))),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentSnapshot {
    pub segment_id: u32,
    pub start_byte: u64,
    pub written_byte: u64,
    pub end_byte: u64,
    pub completed: bool,
}

pub fn sum_segment_bytes(segments: &[SegmentSnapshot]) -> u64 {
    segments
        .iter()
        .map(|s| s.written_byte.saturating_sub(s.start_byte))
        .sum()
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

#[derive(Clone, Debug)]
pub struct CheckpointStore {
    conn: Arc<Mutex<Connection>>,
}

impl CheckpointStore {
    pub fn open(db_path: impl AsRef<Path>) -> Result<Self, CoreError> {
        let path = db_path.as_ref();
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path)?;
        let store = Self::init_connection(conn)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::Permissions::from_mode(0o600);
            let _ = std::fs::set_permissions(path, mode.clone());
            for suffix in ["-wal", "-shm"] {
                let mut sidecar = path.as_os_str().to_os_string();
                sidecar.push(suffix);
                let _ = std::fs::set_permissions(Path::new(&sidecar), mode.clone());
            }
        }
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self, CoreError> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(conn)
    }

    fn init_connection(conn: Connection) -> Result<Self, CoreError> {
        conn.execute_batch(
            "
            PRAGMA busy_timeout = 5000;
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;
            PRAGMA foreign_keys = ON;

            CREATE TABLE IF NOT EXISTS downloads (
                id TEXT PRIMARY KEY,
                url TEXT NOT NULL,
                final_url TEXT NOT NULL,
                filename TEXT NOT NULL,
                dest_path TEXT NOT NULL,
                part_path TEXT NOT NULL,
                total_size INTEGER,
                accept_ranges INTEGER NOT NULL,
                etag TEXT,
                last_modified TEXT,
                category TEXT,
                referer TEXT,
                user_agent TEXT,
                cookies TEXT,
                expected_checksum TEXT,
                last_error TEXT,
                status TEXT NOT NULL,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL,
                bandwidth_limit_kbps INTEGER,
                max_connections INTEGER,
                proxy_mode TEXT,
                proxy_host TEXT,
                proxy_port INTEGER,
                open_folder_on_complete INTEGER NOT NULL DEFAULT 0
            );

            CREATE TABLE IF NOT EXISTS segments (
                download_id TEXT NOT NULL,
                segment_id INTEGER NOT NULL,
                start_byte INTEGER NOT NULL,
                written_byte INTEGER NOT NULL,
                end_byte INTEGER NOT NULL,
                completed INTEGER NOT NULL,
                PRIMARY KEY (download_id, segment_id),
                FOREIGN KEY (download_id) REFERENCES downloads(id) ON DELETE CASCADE
            );
            ",
        )?;

        let existing_cols: HashSet<String> = {
            let mut stmt = conn.prepare("PRAGMA table_info(downloads)")?;
            let cols = stmt
                .query_map([], |row| row.get::<_, String>(1))?
                .collect::<Result<HashSet<_>, _>>()?;
            cols
        };
        for col in [
            "category",
            "referer",
            "user_agent",
            "cookies",
            "expected_checksum",
            "last_error",
            "proxy_mode",
            "proxy_host",
        ] {
            if !existing_cols.contains(col) {
                conn.execute(&format!("ALTER TABLE downloads ADD COLUMN {col} TEXT"), [])?;
            }
        }
        for col in ["bandwidth_limit_kbps", "max_connections", "proxy_port"] {
            if !existing_cols.contains(col) {
                conn.execute(
                    &format!("ALTER TABLE downloads ADD COLUMN {col} INTEGER"),
                    [],
                )?;
            }
        }
        for col in ["created_at", "updated_at", "open_folder_on_complete"] {
            if !existing_cols.contains(col) {
                conn.execute(
                    &format!("ALTER TABLE downloads ADD COLUMN {col} INTEGER NOT NULL DEFAULT 0"),
                    [],
                )?;
            }
        }

        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_downloads_status \
             ON downloads(status, created_at DESC, id ASC);",
        )?;

        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn save_download(&self, record: &PersistedDownload) -> Result<(), CoreError> {
        let mut guard = self.lock_conn();
        let tx = guard.transaction()?;
        upsert_download_tx(&tx, record, unix_timestamp_secs())?;
        tx.commit()?;
        Ok(())
    }

    fn save_new_download_with_unique_dest(
        &self,
        record: &mut PersistedDownload,
        target_dir: &Path,
    ) -> Result<(), CoreError> {
        let mut guard = self.lock_conn();
        let tx = guard.transaction()?;

        let reserved = query_reserved_dest_paths(&tx, &record.id)?;
        let (unique_name, unique_path) =
            pick_unique_dest_path(target_dir, &record.filename, &reserved)?;
        record.filename = unique_name;
        record.dest_path = unique_path;
        let now = unix_timestamp_secs();
        record.created_at = now;
        record.updated_at = now;

        upsert_download_tx(&tx, record, now)?;
        tx.commit()?;
        Ok(())
    }

    fn reserved_dest_paths(&self, exclude_id: &str) -> Result<HashSet<String>, CoreError> {
        let guard = self.lock_conn();
        query_reserved_dest_paths(&guard, exclude_id)
    }

    pub fn reset_stale_downloading(&self) -> Result<usize, CoreError> {
        let now = unix_timestamp_secs();
        let guard = self.lock_conn();
        let updated = guard.execute(
            "UPDATE downloads SET status = 'paused', updated_at = ?1 WHERE status = 'downloading'",
            params![now],
        )?;
        Ok(updated)
    }

    pub fn save_segments_and_status(
        &self,
        download_id: &str,
        status: PersistedStatus,
        segments: &[SegmentSnapshot],
    ) -> Result<(), CoreError> {
        let now = unix_timestamp_secs();
        let mut guard = self.lock_conn();
        let tx = guard.transaction()?;

        let sql = match status {
            PersistedStatus::Completed => {
                "UPDATE downloads SET status = ?1, cookies = NULL, last_error = NULL, updated_at = ?2 WHERE id = ?3"
            }
            PersistedStatus::Queued | PersistedStatus::Downloading => {
                "UPDATE downloads SET status = ?1, last_error = NULL, updated_at = ?2 WHERE id = ?3"
            }
            PersistedStatus::Paused | PersistedStatus::Failed => {
                "UPDATE downloads SET status = ?1, updated_at = ?2 WHERE id = ?3"
            }
        };
        tx.execute(sql, params![status.as_str(), now, download_id])?;

        upsert_segments_tx(&tx, download_id, segments)?;
        tx.commit()?;
        Ok(())
    }

    pub fn save_failed_download(
        &self,
        download_id: &str,
        segments: &[SegmentSnapshot],
        error: &str,
    ) -> Result<(), CoreError> {
        let mut guard = self.lock_conn();
        let tx = guard.transaction()?;
        tx.execute(
            "UPDATE downloads SET status = 'failed', last_error = ?1, updated_at = ?2 WHERE id = ?3",
            params![error, unix_timestamp_secs(), download_id],
        )?;
        upsert_segments_tx(&tx, download_id, segments)?;
        tx.commit()?;
        Ok(())
    }

    fn save_completed_download(
        &self,
        download_id: &str,
        filename: &str,
        dest_path: &Path,
        total_bytes: u64,
        segments: &[SegmentSnapshot],
    ) -> Result<(), CoreError> {
        let now = unix_timestamp_secs();
        let total_size = u64_to_sql_i64(total_bytes);
        let mut guard = self.lock_conn();
        let tx = guard.transaction()?;

        tx.execute(
            "
            UPDATE downloads
            SET filename = ?1, dest_path = ?2, total_size = COALESCE(total_size, ?3), status = 'completed', cookies = NULL, last_error = NULL, updated_at = ?4
            WHERE id = ?5
            ",
            params![
                filename,
                dest_path.to_string_lossy().as_ref(),
                total_size,
                now,
                download_id
            ],
        )?;

        upsert_segments_tx(&tx, download_id, segments)?;
        tx.commit()?;
        Ok(())
    }

    pub fn load_download(&self, download_id: &str) -> Result<PersistedDownload, CoreError> {
        let guard = self.lock_conn();

        let mut dl_stmt = guard.prepare_cached(&format!(
            "SELECT {DOWNLOAD_SELECT_COLS} FROM downloads WHERE id = ?1"
        ))?;
        let row_opt = dl_stmt
            .query_row(params![download_id], DownloadRowRecord::from_row)
            .optional()?;

        let Some(rec) = row_opt else {
            return Err(CoreError::DownloadNotFound(download_id.to_string()));
        };

        let mut stmt = guard.prepare_cached(
            "
            SELECT segment_id, start_byte, written_byte, end_byte, completed
            FROM segments
            WHERE download_id = ?1
            ORDER BY segment_id ASC
            ",
        )?;

        let segments = stmt
            .query_map(params![download_id], |row| segment_from_row(row, 0))?
            .collect::<Result<Vec<_>, _>>()?;

        rec.into_persisted(segments)
    }

    pub fn list_downloads(&self) -> Result<Vec<PersistedDownload>, CoreError> {
        let guard = self.lock_conn();

        let mut dl_stmt = guard.prepare_cached(&format!(
            "SELECT {DOWNLOAD_SELECT_COLS} FROM downloads ORDER BY created_at DESC, id ASC"
        ))?;
        let records = dl_stmt
            .query_map([], DownloadRowRecord::from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        if records.is_empty() {
            return Ok(Vec::new());
        }

        let mut seg_stmt = guard.prepare_cached(
            "
            SELECT download_id, segment_id, start_byte, written_byte, end_byte, completed
            FROM segments
            ORDER BY download_id ASC, segment_id ASC
            ",
        )?;
        let mut segments_by_id = load_grouped_segments(&mut seg_stmt, records.len())?;

        let mut downloads = Vec::with_capacity(records.len());
        for rec in records {
            let segments = segments_by_id.remove(&rec.id).unwrap_or_default();
            downloads.push(rec.into_persisted(segments)?);
        }
        Ok(downloads)
    }

    pub fn list_active_downloads(&self) -> Result<Vec<PersistedDownload>, CoreError> {
        let guard = self.lock_conn();

        let mut dl_stmt = guard.prepare_cached(&format!(
            "SELECT {DOWNLOAD_SELECT_COLS} FROM downloads \
             WHERE status IN ('downloading', 'queued', 'paused') \
             ORDER BY created_at DESC, id ASC"
        ))?;
        let records = dl_stmt
            .query_map([], DownloadRowRecord::from_row)?
            .collect::<Result<Vec<_>, _>>()?;
        if records.is_empty() {
            return Ok(Vec::new());
        }

        let mut seg_stmt = guard.prepare_cached(
            "
            SELECT segment_id, start_byte, written_byte, end_byte, completed
            FROM segments
            WHERE download_id = ?1
            ORDER BY segment_id ASC
            ",
        )?;

        let mut downloads = Vec::with_capacity(records.len());
        for rec in records {
            let segments = seg_stmt
                .query_map(params![&rec.id], |row| segment_from_row(row, 0))?
                .collect::<Result<Vec<_>, _>>()?;
            downloads.push(rec.into_persisted(segments)?);
        }
        Ok(downloads)
    }

    pub fn list_queued_ids(&self) -> Result<Vec<String>, CoreError> {
        let guard = self.lock_conn();
        let mut stmt = guard.prepare_cached(
            "SELECT id FROM downloads WHERE status = 'queued' ORDER BY created_at ASC, id ASC",
        )?;
        let ids = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(ids)
    }

    pub fn delete_download(&self, download_id: &str) -> Result<bool, CoreError> {
        let guard = self.lock_conn();
        let deleted = guard.execute("DELETE FROM downloads WHERE id = ?1", params![download_id])?;
        Ok(deleted > 0)
    }

    pub fn update_download_url(
        &self,
        download_id: &str,
        new_url: &str,
    ) -> Result<PersistedDownload, CoreError> {
        let trimmed = new_url.trim();
        validate_download_url(trimmed)?;
        {
            let mut guard = self.lock_conn();
            let tx = guard.transaction()?;
            let row: Option<(String, String)> = tx
                .query_row(
                    "SELECT status, url FROM downloads WHERE id = ?1",
                    params![download_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((status_raw, old_url)) = row else {
                return Err(CoreError::DownloadNotFound(download_id.to_string()));
            };
            let status = PersistedStatus::parse(&status_raw)?;
            if !matches!(status, PersistedStatus::Paused | PersistedStatus::Failed) {
                return Err(CoreError::InvalidState(
                    "URL can only be edited when download is paused or failed".to_string(),
                ));
            }
            if same_origin(&old_url, trimmed) {
                tx.execute(
                    "
                    UPDATE downloads
                    SET url = ?1, final_url = ?1, etag = NULL, last_modified = NULL, last_error = NULL, updated_at = ?2
                    WHERE id = ?3
                    ",
                    params![trimmed, unix_timestamp_secs(), download_id],
                )?;
            } else {
                tx.execute(
                    "
                    UPDATE downloads
                    SET url = ?1, final_url = ?1, cookies = NULL, etag = NULL, last_modified = NULL, last_error = NULL, updated_at = ?2
                    WHERE id = ?3
                    ",
                    params![trimmed, unix_timestamp_secs(), download_id],
                )?;
            }
            tx.commit()?;
        }
        self.load_download(download_id)
    }

    pub fn update_download_options(
        &self,
        download_id: &str,
        options: &DownloadOptions,
    ) -> Result<PersistedDownload, CoreError> {
        let normalized = options.clone().normalized();
        normalized.validate()?;
        let (proxy_mode, proxy_host, proxy_port) = split_proxy_columns(normalized.proxy.as_ref());
        {
            let guard = self.lock_conn();
            let updated = guard.execute(
                "
                UPDATE downloads
                SET bandwidth_limit_kbps = ?1,
                    max_connections = ?2,
                    proxy_mode = ?3,
                    proxy_host = ?4,
                    proxy_port = ?5,
                    open_folder_on_complete = ?6,
                    updated_at = ?7
                WHERE id = ?8
                ",
                params![
                    normalized.bandwidth_limit_kbps.map(u64_to_sql_i64),
                    normalized.max_connections.map(i64::from),
                    proxy_mode,
                    proxy_host,
                    proxy_port,
                    i64::from(normalized.open_folder_on_complete),
                    unix_timestamp_secs(),
                    download_id,
                ],
            )?;
            if updated == 0 {
                return Err(CoreError::DownloadNotFound(download_id.to_string()));
            }
        }
        self.load_download(download_id)
    }
}

const DOWNLOAD_SELECT_COLS: &str = "id, url, final_url, filename, dest_path, part_path, \
    total_size, accept_ranges, etag, last_modified, category, referer, user_agent, cookies, \
    expected_checksum, last_error, status, created_at, updated_at, bandwidth_limit_kbps, \
    max_connections, proxy_mode, proxy_host, proxy_port, open_folder_on_complete";

fn split_proxy_columns(
    proxy: Option<&ProxySettings>,
) -> (Option<&'static str>, Option<&str>, Option<i64>) {
    let Some(proxy) = proxy else {
        return (None, None, None);
    };
    let mode = match proxy.mode {
        ProxyMode::None => "none",
        ProxyMode::Http => "http",
        ProxyMode::Socks5 => "socks5",
    };
    (
        Some(mode),
        Some(proxy.host.as_str()),
        Some(i64::from(proxy.port)),
    )
}

fn parse_proxy_columns(
    mode: Option<&str>,
    host: Option<String>,
    port: Option<i64>,
) -> Option<ProxySettings> {
    let mode = match mode? {
        "none" => ProxyMode::None,
        "http" => ProxyMode::Http,
        "socks5" => ProxyMode::Socks5,
        _ => return None,
    };
    let candidate = ProxySettings {
        mode,
        host: host.unwrap_or_default(),
        port: port.and_then(|v| u16::try_from(v).ok()).unwrap_or(0),
        auth: None,
    };
    candidate.validate().is_ok().then_some(candidate)
}

fn load_grouped_segments(
    stmt: &mut rusqlite::CachedStatement<'_>,
    expected_downloads: usize,
) -> Result<HashMap<String, Vec<SegmentSnapshot>>, CoreError> {
    let mut segments_by_id: HashMap<String, Vec<SegmentSnapshot>> =
        HashMap::with_capacity(expected_downloads);
    let mut rows = stmt.query([])?;
    let mut current_id = String::new();
    let mut current_segs: Vec<SegmentSnapshot> = Vec::new();

    while let Some(row) = rows.next()? {
        let dl_id = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        let seg = segment_from_row(row, 1)?;
        if dl_id != current_id {
            if !current_segs.is_empty() {
                segments_by_id.insert(
                    std::mem::take(&mut current_id),
                    std::mem::take(&mut current_segs),
                );
            }
            current_id.push_str(dl_id);
        }
        current_segs.push(seg);
    }
    if !current_segs.is_empty() {
        segments_by_id.insert(current_id, current_segs);
    }
    Ok(segments_by_id)
}

fn segment_from_row(row: &rusqlite::Row<'_>, offset: usize) -> rusqlite::Result<SegmentSnapshot> {
    let segment_id: i64 = row.get(offset)?;
    let start_byte: i64 = row.get(offset + 1)?;
    let written_byte: i64 = row.get(offset + 2)?;
    let end_byte: i64 = row.get(offset + 3)?;
    let completed: i64 = row.get(offset + 4)?;
    Ok(SegmentSnapshot {
        segment_id: segment_id.max(0) as u32,
        start_byte: start_byte.max(0) as u64,
        written_byte: written_byte.max(0) as u64,
        end_byte: end_byte.max(0) as u64,
        completed: completed != 0,
    })
}

struct DownloadRowRecord {
    id: String,
    url: String,
    final_url: String,
    filename: String,
    dest_path: String,
    part_path: String,
    total_size: Option<i64>,
    accept_ranges: i64,
    etag: Option<String>,
    last_modified: Option<String>,
    category: Option<String>,
    referer: Option<String>,
    user_agent: Option<String>,
    cookies: Option<String>,
    expected_checksum: Option<String>,
    last_error: Option<String>,
    status_raw: String,
    created_at: i64,
    updated_at: i64,
    bandwidth_limit_kbps: Option<i64>,
    max_connections: Option<i64>,
    proxy_mode: Option<String>,
    proxy_host: Option<String>,
    proxy_port: Option<i64>,
    open_folder_on_complete: i64,
}

impl DownloadRowRecord {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            url: row.get(1)?,
            final_url: row.get(2)?,
            filename: row.get(3)?,
            dest_path: row.get(4)?,
            part_path: row.get(5)?,
            total_size: row.get(6)?,
            accept_ranges: row.get(7)?,
            etag: row.get(8)?,
            last_modified: row.get(9)?,
            category: row.get(10)?,
            referer: row.get(11)?,
            user_agent: row.get(12)?,
            cookies: row.get(13)?,
            expected_checksum: row.get(14)?,
            last_error: row.get(15)?,
            status_raw: row.get(16)?,
            created_at: row.get(17)?,
            updated_at: row.get(18)?,
            bandwidth_limit_kbps: row.get(19)?,
            max_connections: row.get(20)?,
            proxy_mode: row.get(21)?,
            proxy_host: row.get(22)?,
            proxy_port: row.get(23)?,
            open_folder_on_complete: row.get(24)?,
        })
    }

    fn into_persisted(
        self,
        segments: Vec<SegmentSnapshot>,
    ) -> Result<PersistedDownload, CoreError> {
        let proxy =
            parse_proxy_columns(self.proxy_mode.as_deref(), self.proxy_host, self.proxy_port);
        let max_connections = self
            .max_connections
            .and_then(|v| u8::try_from(v).ok())
            .filter(|v| (MIN_CONNECTIONS..=MAX_CONNECTIONS).contains(v));
        let bandwidth_limit_kbps = self
            .bandwidth_limit_kbps
            .and_then(|v| u64::try_from(v).ok())
            .filter(|&v| v > 0);
        let options = DownloadOptions {
            bandwidth_limit_kbps,
            max_connections,
            proxy,
            open_folder_on_complete: self.open_folder_on_complete != 0,
        };
        Ok(PersistedDownload {
            id: self.id,
            url: self.url,
            final_url: self.final_url,
            filename: self.filename,
            dest_path: PathBuf::from(self.dest_path),
            part_path: PathBuf::from(self.part_path),
            total_size: self.total_size.map(|v| v.max(0) as u64),
            accept_ranges: self.accept_ranges != 0,
            etag: self.etag,
            last_modified: self.last_modified,
            category: self.category,
            referer: self.referer,
            user_agent: self.user_agent,
            cookies: self.cookies,
            expected_checksum: self.expected_checksum,
            last_error: self.last_error,
            status: PersistedStatus::parse(&self.status_raw)?,
            created_at: self.created_at,
            updated_at: self.updated_at,
            options,
            segments,
        })
    }
}

fn u64_to_sql_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn upsert_download_tx(
    tx: &rusqlite::Transaction<'_>,
    record: &PersistedDownload,
    now: i64,
) -> Result<(), CoreError> {
    let cookies = if record.status == PersistedStatus::Completed {
        None
    } else {
        record.cookies.as_deref()
    };
    let normalized_opts = record.options.clone().normalized();
    let (proxy_mode, proxy_host, proxy_port) = split_proxy_columns(normalized_opts.proxy.as_ref());
    tx.execute(
        "
        INSERT INTO downloads (
            id, url, final_url, filename, dest_path, part_path,
            total_size, accept_ranges, etag, last_modified,
            category, referer, user_agent, cookies,
            expected_checksum, last_error, status,
            created_at, updated_at,
            bandwidth_limit_kbps, max_connections, proxy_mode, proxy_host, proxy_port, open_folder_on_complete
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25)
        ON CONFLICT(id) DO UPDATE SET
            url = excluded.url,
            final_url = excluded.final_url,
            filename = excluded.filename,
            dest_path = excluded.dest_path,
            part_path = excluded.part_path,
            total_size = excluded.total_size,
            accept_ranges = excluded.accept_ranges,
            etag = excluded.etag,
            last_modified = excluded.last_modified,
            category = excluded.category,
            referer = excluded.referer,
            user_agent = excluded.user_agent,
            cookies = excluded.cookies,
            expected_checksum = excluded.expected_checksum,
            last_error = excluded.last_error,
            status = excluded.status,
            updated_at = excluded.updated_at,
            bandwidth_limit_kbps = excluded.bandwidth_limit_kbps,
            max_connections = excluded.max_connections,
            proxy_mode = excluded.proxy_mode,
            proxy_host = excluded.proxy_host,
            proxy_port = excluded.proxy_port,
            open_folder_on_complete = excluded.open_folder_on_complete
        ",
        params![
            record.id,
            record.url,
            record.final_url,
            record.filename,
            record.dest_path.to_string_lossy().as_ref(),
            record.part_path.to_string_lossy().as_ref(),
            record.total_size.map(u64_to_sql_i64),
            i64::from(record.accept_ranges),
            record.etag,
            record.last_modified,
            record.category,
            record.referer,
            record.user_agent,
            cookies,
            record.expected_checksum,
            record.last_error,
            record.status.as_str(),
            now,
            now,
            normalized_opts.bandwidth_limit_kbps.map(u64_to_sql_i64),
            normalized_opts.max_connections.map(i64::from),
            proxy_mode,
            proxy_host,
            proxy_port,
            i64::from(normalized_opts.open_folder_on_complete),
        ],
    )?;
    upsert_segments_tx(tx, &record.id, &record.segments)
}

fn upsert_segments_tx(
    tx: &rusqlite::Transaction<'_>,
    download_id: &str,
    segments: &[SegmentSnapshot],
) -> Result<(), CoreError> {
    let mut stmt = tx.prepare_cached(
        "
        INSERT INTO segments (
            download_id, segment_id, start_byte, written_byte, end_byte, completed
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        ON CONFLICT(download_id, segment_id) DO UPDATE SET
            start_byte = excluded.start_byte,
            written_byte = excluded.written_byte,
            end_byte = excluded.end_byte,
            completed = excluded.completed
        WHERE
            segments.start_byte != excluded.start_byte
            OR segments.written_byte != excluded.written_byte
            OR segments.end_byte != excluded.end_byte
            OR segments.completed != excluded.completed
        ",
    )?;
    for seg in segments {
        stmt.execute(params![
            download_id,
            i64::from(seg.segment_id),
            u64_to_sql_i64(seg.start_byte),
            u64_to_sql_i64(seg.written_byte),
            u64_to_sql_i64(seg.end_byte),
            i64::from(seg.completed),
        ])?;
    }
    Ok(())
}

fn normalize_reserved_key(path: &str) -> String {
    #[cfg(windows)]
    {
        path.to_ascii_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_string()
    }
}

fn query_reserved_dest_paths(
    conn: &Connection,
    exclude_id: &str,
) -> Result<HashSet<String>, CoreError> {
    let mut stmt = conn.prepare_cached(
        "SELECT dest_path FROM downloads WHERE status != 'completed' AND id != ?1",
    )?;
    let reserved = stmt
        .query_map(params![exclude_id], |row| {
            Ok(normalize_reserved_key(&row.get::<_, String>(0)?))
        })?
        .collect::<Result<HashSet<_>, _>>()?;
    Ok(reserved)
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
        let target_dir = match sanitized_category.as_deref() {
            Some(category) => self.settings.general.download_dir.join(category),
            None => self.settings.general.target_directory_for(&filename),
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
                    Method::GET,
                    &record.url,
                    &record.final_url,
                    None,
                    None,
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

async fn verify_part_checksum(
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

async fn flush_single_and_pause(
    file: &Arc<File>,
    write_buf: &mut Vec<u8>,
    offset: u64,
    total_size: Option<u64>,
) -> Result<RunResult, (CoreError, Vec<SegmentSnapshot>)> {
    let flushed = flush_write_buf(file, write_buf, offset)
        .await
        .map_err(|err| {
            (
                err,
                vec![single_segment_snapshot(offset, total_size, false)],
            )
        })?;
    let new_offset = offset + flushed as u64;
    Ok(RunResult::Paused {
        downloaded_bytes: new_offset,
        segments: vec![single_segment_snapshot(new_offset, total_size, false)],
    })
}

async fn flush_single_progress(
    file: &Arc<File>,
    write_buf: &mut Vec<u8>,
    offset: &mut u64,
    total_size: Option<u64>,
    host_gate: &HostGate,
    publish: impl FnOnce(u64),
) -> Result<(), (CoreError, Vec<SegmentSnapshot>)> {
    let flushed = flush_write_buf(file, write_buf, *offset)
        .await
        .map_err(|err| {
            (
                err,
                vec![single_segment_snapshot(*offset, total_size, false)],
            )
        })?;
    if flushed > 0 {
        *offset += flushed as u64;
        host_gate.record_clean_bytes(flushed as u64);
        publish(*offset);
    }
    Ok(())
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SegmentStatus {
    Pending,
    Active,
    Completed,
}

#[derive(Debug, Clone)]
struct LiveSegment {
    id: u32,
    start: u64,
    written: u64,
    cursor: u64,
    end: u64,
    status: SegmentStatus,
    last_activity: Instant,
}

enum ChunkPlan {
    Done,
    Write {
        offset: u64,
        len: usize,
        remaining_after: u64,
    },
}

struct CoordinatorInner {
    segments: Vec<LiveSegment>,
    next_segment_id: u32,
    active_workers: usize,
    yielding_workers: usize,
    peak_connections: usize,
    work_steals: usize,
    dirty_gen: u64,
    last_publish: Option<Instant>,
}

struct Coordinator {
    download_id: Arc<str>,
    total_bytes: Option<u64>,
    min_steal_remaining_bytes: u64,
    stall_steal_threshold: Duration,
    state: Mutex<CoordinatorInner>,
    progress_tx: watch::Sender<DownloadProgress>,
    host_gate: Option<Arc<HostGate>>,
}

impl Coordinator {
    #[cfg(test)]
    fn new(
        download_id: Arc<str>,
        total_bytes: Option<u64>,
        initial: &[SegmentSnapshot],
        progress_tx: watch::Sender<DownloadProgress>,
    ) -> Self {
        Self::new_with_host_gate(download_id, total_bytes, initial, progress_tx, None)
    }

    fn new_with_host_gate(
        download_id: Arc<str>,
        total_bytes: Option<u64>,
        initial: &[SegmentSnapshot],
        progress_tx: watch::Sender<DownloadProgress>,
        host_gate: Option<Arc<HostGate>>,
    ) -> Self {
        Self::with_steal_config_and_gate(
            download_id,
            total_bytes,
            initial,
            progress_tx,
            MIN_STEAL_REMAINING_BYTES,
            STEAL_STALL_IDLE_THRESHOLD,
            host_gate,
        )
    }

    #[cfg(test)]
    fn with_steal_config(
        download_id: Arc<str>,
        total_bytes: Option<u64>,
        initial: &[SegmentSnapshot],
        progress_tx: watch::Sender<DownloadProgress>,
        min_steal_remaining_bytes: u64,
        stall_steal_threshold: Duration,
    ) -> Self {
        Self::with_steal_config_and_gate(
            download_id,
            total_bytes,
            initial,
            progress_tx,
            min_steal_remaining_bytes,
            stall_steal_threshold,
            None,
        )
    }

    fn with_steal_config_and_gate(
        download_id: Arc<str>,
        total_bytes: Option<u64>,
        initial: &[SegmentSnapshot],
        progress_tx: watch::Sender<DownloadProgress>,
        min_steal_remaining_bytes: u64,
        stall_steal_threshold: Duration,
        host_gate: Option<Arc<HostGate>>,
    ) -> Self {
        let now = Instant::now();
        let mut max_id: u32 = 0;
        let segments: Vec<LiveSegment> = initial
            .iter()
            .map(|s| {
                max_id = max_id.max(s.segment_id.saturating_add(1));
                let is_done = s.completed || s.written_byte >= s.end_byte;
                LiveSegment {
                    id: s.segment_id,
                    start: s.start_byte,
                    written: s.written_byte,
                    cursor: s.written_byte,
                    end: s.end_byte,
                    status: if is_done {
                        SegmentStatus::Completed
                    } else {
                        SegmentStatus::Pending
                    },
                    last_activity: now,
                }
            })
            .collect();

        Self {
            download_id,
            total_bytes,
            min_steal_remaining_bytes,
            stall_steal_threshold,
            state: Mutex::new(CoordinatorInner {
                segments,
                next_segment_id: max_id,
                active_workers: 0,
                yielding_workers: 0,
                peak_connections: 0,
                work_steals: 0,
                dirty_gen: 0,
                last_publish: None,
            }),
            progress_tx,
            host_gate,
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, CoordinatorInner> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn steal_midpoint(&self, seg: &LiveSegment) -> Option<u64> {
        if seg.status != SegmentStatus::Active {
            return None;
        }
        let remaining = seg.end.saturating_sub(seg.cursor);
        if remaining < self.min_steal_remaining_bytes {
            return None;
        }
        let midpoint = (seg.cursor + remaining / 2) & !4095u64;
        (midpoint > seg.cursor && midpoint < seg.end).then_some(midpoint)
    }

    fn acquire_work(&self) -> Option<u32> {
        let mut guard = self.lock_state();
        let now = Instant::now();

        if let Some(seg) = guard
            .segments
            .iter_mut()
            .find(|s| s.status == SegmentStatus::Pending && s.written < s.end)
        {
            seg.status = SegmentStatus::Active;
            seg.cursor = seg.written;
            seg.last_activity = now;
            let seg_id = seg.id;
            guard.active_workers += 1;
            guard.peak_connections = guard.peak_connections.max(guard.active_workers);
            self.publish_locked(&mut guard, true);
            return Some(seg_id);
        }

        let (idx, midpoint) = guard
            .segments
            .iter()
            .enumerate()
            .filter_map(|(idx, s)| {
                let midpoint = self.steal_midpoint(s)?;
                let remaining = s.end.saturating_sub(s.cursor);
                let idle = now.saturating_duration_since(s.last_activity);
                let is_stalled = idle >= self.stall_steal_threshold;
                Some((idx, midpoint, is_stalled, idle, remaining))
            })
            .max_by(|a, b| {
                a.2.cmp(&b.2)
                    .then_with(|| {
                        if a.2 {
                            a.3.cmp(&b.3)
                        } else {
                            std::cmp::Ordering::Equal
                        }
                    })
                    .then_with(|| a.4.cmp(&b.4))
            })
            .map(|(idx, midpoint, _, _, _)| (idx, midpoint))?;

        let old_end = {
            let victim = &mut guard.segments[idx];
            let old_end = victim.end;
            victim.end = midpoint;
            old_end
        };

        let new_id = guard.next_segment_id;
        guard.next_segment_id = guard.next_segment_id.saturating_add(1);
        guard.segments.push(LiveSegment {
            id: new_id,
            start: midpoint,
            written: midpoint,
            cursor: midpoint,
            end: old_end,
            status: SegmentStatus::Active,
            last_activity: now,
        });
        guard.work_steals += 1;
        guard.active_workers += 1;
        guard.peak_connections = guard.peak_connections.max(guard.active_workers);
        guard.dirty_gen = guard.dirty_gen.wrapping_add(1);
        self.publish_locked(&mut guard, true);

        Some(new_id)
    }

    fn claim_chunk_write(&self, segment_id: u32, chunk_len: usize) -> ChunkPlan {
        let mut guard = self.lock_state();

        let Some(seg) = guard.segments.iter_mut().find(|s| s.id == segment_id) else {
            return ChunkPlan::Done;
        };

        let allowed = seg.end.saturating_sub(seg.cursor);
        if allowed == 0 {
            return ChunkPlan::Done;
        }

        let to_write = (chunk_len as u64).min(allowed) as usize;
        let offset = seg.cursor;
        seg.cursor += to_write as u64;
        let remaining_after = seg.end.saturating_sub(seg.cursor);
        seg.last_activity = Instant::now();
        ChunkPlan::Write {
            offset,
            len: to_write,
            remaining_after,
        }
    }

    fn commit_chunk_write(&self, segment_id: u32, written_len: usize) -> bool {
        let mut guard = self.lock_state();

        let mut finished = false;
        if let Some(seg) = guard.segments.iter_mut().find(|s| s.id == segment_id) {
            seg.written += written_len as u64;
            seg.last_activity = Instant::now();
            if seg.written >= seg.end {
                seg.written = seg.end;
                seg.cursor = seg.end;
                seg.status = SegmentStatus::Completed;
                finished = true;
            }
        }
        guard.dirty_gen = guard.dirty_gen.wrapping_add(1);
        self.publish_locked(&mut guard, finished);
        finished
    }

    fn rewind_cursor(&self, segment_id: u32) {
        let mut guard = self.lock_state();
        if let Some(seg) = guard.segments.iter_mut().find(|s| s.id == segment_id) {
            seg.cursor = seg.written;
        }
    }

    fn release_segment(&self, segment_id: u32, was_yielding: bool) {
        let mut guard = self.lock_state();
        if let Some(seg) = guard.segments.iter_mut().find(|s| s.id == segment_id) {
            seg.cursor = seg.written;
            if seg.status != SegmentStatus::Completed {
                seg.status = SegmentStatus::Pending;
            }
        }
        guard.active_workers = guard.active_workers.saturating_sub(1);
        if was_yielding {
            guard.yielding_workers = guard.yielding_workers.saturating_sub(1);
        }
        self.publish_locked(&mut guard, true);
    }

    fn claim_yield_slot(&self, max_workers: usize) -> bool {
        let cap = max_workers.max(1);
        let mut guard = self.lock_state();
        if guard.active_workers.saturating_sub(guard.yielding_workers) > cap {
            guard.yielding_workers += 1;
            true
        } else {
            false
        }
    }

    fn active_workers(&self) -> usize {
        self.lock_state().active_workers
    }

    fn current_segment_bounds(&self, segment_id: u32) -> Option<(u64, u64)> {
        let guard = self.lock_state();
        guard
            .segments
            .iter()
            .find(|s| s.id == segment_id)
            .map(|s| (s.written, s.end))
    }

    fn is_all_complete(&self) -> bool {
        let guard = self.lock_state();
        !guard.segments.is_empty()
            && guard
                .segments
                .iter()
                .all(|s| s.status == SegmentStatus::Completed && s.written >= s.end)
    }

    fn has_acquirable_work(&self) -> bool {
        let guard = self.lock_state();
        guard.segments.iter().any(|s| {
            (s.status == SegmentStatus::Pending && s.written < s.end)
                || self.steal_midpoint(s).is_some()
        })
    }

    fn downloaded_bytes(&self) -> u64 {
        let guard = self.lock_state();
        guard
            .segments
            .iter()
            .map(|s| s.written.saturating_sub(s.start))
            .sum()
    }

    fn peak_connections(&self) -> usize {
        self.lock_state().peak_connections
    }

    fn work_steals(&self) -> usize {
        self.lock_state().work_steals
    }

    fn snapshot_segments(&self) -> Vec<SegmentSnapshot> {
        let guard = self.lock_state();
        snapshot_segments_locked(&guard)
    }

    fn snapshot_if_dirty(&self, last_persisted_gen: u64) -> Option<(u64, Vec<SegmentSnapshot>)> {
        let guard = self.lock_state();
        if guard.dirty_gen == last_persisted_gen {
            return None;
        }
        Some((guard.dirty_gen, snapshot_segments_locked(&guard)))
    }

    fn publish_locked(&self, guard: &mut CoordinatorInner, force: bool) {
        let now = Instant::now();
        if !force {
            if let Some(last) = guard.last_publish {
                if now.saturating_duration_since(last) < PROGRESS_PUBLISH_INTERVAL {
                    return;
                }
            }
        }
        guard.last_publish = Some(now);

        let downloaded: u64 = guard
            .segments
            .iter()
            .map(|s| s.written.saturating_sub(s.start))
            .sum();
        let segments = snapshot_segments_locked(guard);
        self.progress_tx.send_replace(DownloadProgress {
            download_id: Arc::clone(&self.download_id),
            downloaded_bytes: downloaded,
            total_bytes: self.total_bytes,
            active_workers: guard.active_workers,
            segments,
            status: PersistedStatus::Downloading,
            verifying: false,
            adaptive_concurrency_cap: self.host_gate.as_deref().and_then(HostGate::adaptive_cap),
        });
    }
}

fn snapshot_segments_locked(guard: &CoordinatorInner) -> Vec<SegmentSnapshot> {
    guard
        .segments
        .iter()
        .map(|s| SegmentSnapshot {
            segment_id: s.id,
            start_byte: s.start,
            written_byte: s.written,
            end_byte: s.end,
            completed: s.status == SegmentStatus::Completed,
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct HostKey {
    host: String,
    port: u16,
}

impl HostKey {
    fn from_url(raw_url: &str) -> Self {
        if let Ok(parsed) = url::Url::parse(raw_url) {
            if let Some(host) = parsed.host_str() {
                let port = parsed.port_or_known_default().unwrap_or(0);
                return Self {
                    host: host.to_ascii_lowercase(),
                    port,
                };
            }
        }
        Self {
            host: raw_url.to_ascii_lowercase(),
            port: 0,
        }
    }
}

#[derive(Debug, Default)]
struct HostRateLimiter {
    hosts: Mutex<HashMap<HostKey, Arc<HostGate>>>,
}

impl HostRateLimiter {
    fn new() -> Self {
        Self::default()
    }

    fn lock_hosts(&self) -> std::sync::MutexGuard<'_, HashMap<HostKey, Arc<HostGate>>> {
        self.hosts.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn gate_for(&self, raw_url: &str, max_cap: usize) -> Arc<HostGate> {
        let key = HostKey::from_url(raw_url);
        let clamped_cap = max_cap.clamp(1, usize::from(MAX_CONNECTIONS));
        let mut map = self.lock_hosts();

        if let Some(existing) = map.get(&key) {
            existing.update_max_cap(clamped_cap);
            return Arc::clone(existing);
        }

        let gate = Arc::new(HostGate::new(clamped_cap));
        map.insert(key, Arc::clone(&gate));
        if map.len() > HOST_LIMITER_PRUNE_THRESHOLD {
            let now = Instant::now();
            map.retain(|_, entry| Arc::strong_count(entry) > 1 || entry.has_active_cooldown(now));
        }
        gate
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RateLimitStep {
    stepped_down: bool,
    cwnd: usize,
    hit_ai_probe: bool,
}

#[derive(Debug)]
struct AimdState {
    cwnd: usize,
    max_cap: usize,
    soft_cap: Option<usize>,
    generation: u64,
    ai_probing: bool,
    last_step_reduced: bool,
    last_step_hit_ai_probe: bool,
    in_flight: usize,
    cooldown_until: Option<Instant>,
    last_decrease_at: Option<Instant>,
    clean_completions: usize,
    clean_bytes_accum: u64,
    consecutive_429s: u32,
    jitter_seq: u64,
}

impl AimdState {
    fn effective_cap(&self) -> usize {
        self.soft_cap
            .map_or(self.max_cap, |soft| soft.min(self.max_cap))
            .max(1)
    }
}

#[derive(Debug)]
struct HostGate {
    ai_active: AtomicBool,
    state: Mutex<AimdState>,
    notify: Notify,
}

struct HostPermit {
    gate: Arc<HostGate>,
    generation: u64,
}

impl Drop for HostPermit {
    fn drop(&mut self) {
        {
            let mut guard = self.gate.lock_state();
            guard.in_flight = guard.in_flight.saturating_sub(1);
        }

        self.gate.notify.notify_waiters();
    }
}

impl HostGate {
    fn new(max_cap: usize) -> Self {
        let cap = max_cap.clamp(1, usize::from(MAX_CONNECTIONS));
        Self {
            ai_active: AtomicBool::new(false),
            state: Mutex::new(AimdState {
                cwnd: cap,
                max_cap: cap,
                soft_cap: None,
                generation: 0,
                ai_probing: false,
                last_step_reduced: false,
                last_step_hit_ai_probe: false,
                in_flight: 0,
                cooldown_until: None,
                last_decrease_at: None,
                clean_completions: 0,
                clean_bytes_accum: 0,
                consecutive_429s: 0,
                jitter_seq: 0,
            }),
            notify: Notify::new(),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, AimdState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn current_cwnd(&self) -> usize {
        self.lock_state().cwnd
    }

    fn adaptive_cap(&self) -> Option<usize> {
        let guard = self.lock_state();
        let eff = guard.cwnd.min(guard.effective_cap());
        (guard.last_decrease_at.is_some() && eff < guard.max_cap).then_some(eff)
    }

    fn in_flight(&self) -> usize {
        self.lock_state().in_flight
    }

    fn is_in_cooldown(&self) -> bool {
        self.has_active_cooldown(Instant::now())
    }

    fn has_active_cooldown(&self, now: Instant) -> bool {
        self.lock_state()
            .cooldown_until
            .is_some_and(|until| until > now)
    }

    fn update_max_cap(&self, max_cap: usize) {
        let mut notify = false;
        {
            let mut guard = self.lock_state();
            let cap = max_cap.clamp(1, usize::from(MAX_CONNECTIONS));
            if cap > guard.max_cap {
                guard.max_cap = cap;
                let eff_cap = guard.effective_cap();
                if guard.last_decrease_at.is_none() {
                    guard.cwnd = eff_cap;
                    notify = true;
                } else if guard.cwnd < eff_cap {
                    self.ai_active.store(true, Ordering::Release);
                }
            } else if cap < guard.max_cap {
                guard.max_cap = cap;
                let eff_cap = guard.effective_cap();
                if guard.cwnd > eff_cap {
                    guard.cwnd = eff_cap;
                }
                if guard.cwnd >= eff_cap {
                    self.ai_active.store(false, Ordering::Release);
                }
            }
        }
        if notify {
            self.notify.notify_waiters();
        }
    }

    async fn acquire(
        self: &Arc<Self>,
        cancel_rx: &mut watch::Receiver<bool>,
    ) -> Option<HostPermit> {
        loop {
            if *cancel_rx.borrow() {
                return None;
            }
            let notified = self.notify.notified();
            tokio::pin!(notified);

            notified.as_mut().enable();

            let wait_until = {
                let mut guard = self.lock_state();
                let now = Instant::now();
                let active_cooldown = match guard.cooldown_until {
                    Some(until) if until > now => Some(until),
                    Some(_) => {
                        guard.cooldown_until = None;
                        None
                    }
                    None => None,
                };
                if let Some(until) = active_cooldown {
                    Some(until)
                } else if guard.in_flight < guard.cwnd {
                    guard.in_flight += 1;
                    let generation = guard.generation;
                    return Some(HostPermit {
                        gate: Arc::clone(self),
                        generation,
                    });
                } else {
                    None
                }
            };

            if let Some(until) = wait_until {
                tokio::select! {
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(until)) => {}
                    _ = notified => {}
                    _ = wait_for_cancel(cancel_rx) => return None,
                }
            } else {
                tokio::select! {
                    _ = notified => {}
                    _ = wait_for_cancel(cancel_rx) => return None,
                }
            }
        }
    }

    fn record_rate_limit(&self, retry_after: Option<Duration>) -> RateLimitStep {
        self.record_rate_limit_at(retry_after, Instant::now())
    }

    fn record_rate_limit_for_permit(
        &self,
        permit_gen: u64,
        retry_after: Option<Duration>,
    ) -> RateLimitStep {
        self.record_rate_limit_inner(Some(permit_gen), retry_after, Instant::now())
    }

    fn record_burst_pressure(&self, permit_gen: u64) -> RateLimitStep {
        let now = Instant::now();
        let delay = {
            let mut guard = self.lock_state();
            guard.jitter_seq = guard.jitter_seq.wrapping_add(1);
            let exp = guard.consecutive_429s.min(3);
            let raw = exponential_backoff_with_jitter(exp, guard.jitter_seq);
            // Burst socket drops recover faster than explicit HTTP rate limits (200ms..4s).
            (raw / 4).clamp(Duration::from_millis(200), Duration::from_secs(4))
        };
        self.record_rate_limit_inner(Some(permit_gen), Some(delay), now)
    }

    fn record_rate_limit_at(&self, retry_after: Option<Duration>, now: Instant) -> RateLimitStep {
        self.record_rate_limit_inner(None, retry_after, now)
    }

    fn record_rate_limit_inner(
        &self,
        permit_gen: Option<u64>,
        retry_after: Option<Duration>,
        now: Instant,
    ) -> RateLimitStep {
        let step = {
            let mut guard = self.lock_state();
            // Siblings from an earlier generation share a single halving; a fresh permit acquired
            // at the current generation always steps down even when Retry-After is 0.
            let within_debounce = match permit_gen {
                Some(gen) => gen < guard.generation,
                None => guard
                    .last_decrease_at
                    .is_some_and(|last| now.saturating_duration_since(last) < AIMD_MD_DEBOUNCE),
            };

            let backoff_exp = if within_debounce {
                guard.consecutive_429s.saturating_sub(1)
            } else {
                let prev_cwnd = guard.cwnd;
                let hit_ai_probe = guard.ai_probing && prev_cwnd > 1;
                if hit_ai_probe {
                    let learned = (prev_cwnd - 1).max(1);
                    guard.soft_cap = Some(guard.soft_cap.map_or(learned, |c| c.min(learned)));
                }
                guard.ai_probing = false;
                let next_cwnd = (prev_cwnd / 2).max(1).min(guard.effective_cap());
                guard.cwnd = next_cwnd;
                guard.generation = guard.generation.wrapping_add(1);
                guard.last_step_reduced = next_cwnd < prev_cwnd;
                guard.last_step_hit_ai_probe = hit_ai_probe;
                guard.last_decrease_at = Some(now);
                let exp = guard.consecutive_429s;
                guard.consecutive_429s = guard.consecutive_429s.saturating_add(1);
                exp
            };

            guard.clean_completions = 0;
            guard.clean_bytes_accum = 0;

            let delay = retry_after.unwrap_or_else(|| {
                guard.jitter_seq = guard.jitter_seq.wrapping_add(1);
                exponential_backoff_with_jitter(backoff_exp, guard.jitter_seq)
            });
            let retry_at = now + delay;
            guard.cooldown_until = Some(match guard.cooldown_until {
                Some(existing) => existing.max(retry_at),
                None => retry_at,
            });
            let ai_needed = guard.cwnd < guard.effective_cap();
            self.ai_active.store(ai_needed, Ordering::Release);
            RateLimitStep {
                stepped_down: guard.last_step_reduced,
                cwnd: guard.cwnd,
                hit_ai_probe: guard.last_step_hit_ai_probe,
            }
        };
        self.notify.notify_waiters();
        step
    }

    fn record_clean_completion(&self) {
        if !self.ai_active.load(Ordering::Acquire) {
            return;
        }
        self.record_clean_completion_at(Instant::now());
    }

    fn record_clean_completion_at(&self, now: Instant) {
        if !self.ai_active.load(Ordering::Acquire) {
            return;
        }
        let increased = {
            let mut guard = self.lock_state();
            if !Self::ai_eligible_locked(&mut guard, now) {
                return;
            }
            let inc = Self::advance_ai_locked(&mut guard);
            if guard.cwnd >= guard.effective_cap() {
                self.ai_active.store(false, Ordering::Release);
            }
            inc
        };
        if increased {
            self.notify.notify_waiters();
        }
    }

    fn record_clean_bytes(&self, bytes: u64) {
        if bytes == 0 || !self.ai_active.load(Ordering::Acquire) {
            return;
        }
        self.record_clean_bytes_at(bytes, Instant::now());
    }

    fn record_clean_bytes_at(&self, bytes: u64, now: Instant) {
        if bytes == 0 || !self.ai_active.load(Ordering::Acquire) {
            return;
        }
        let increased = {
            let mut guard = self.lock_state();
            if !Self::ai_eligible_locked(&mut guard, now) {
                return;
            }
            guard.clean_bytes_accum = guard.clean_bytes_accum.saturating_add(bytes);
            let mut any_inc = false;
            while guard.clean_bytes_accum >= AIMD_AI_CLEAN_BYTES {
                guard.clean_bytes_accum -= AIMD_AI_CLEAN_BYTES;
                if Self::advance_ai_locked(&mut guard) {
                    any_inc = true;
                }
            }
            if guard.cwnd >= guard.effective_cap() {
                guard.clean_bytes_accum = 0;
                self.ai_active.store(false, Ordering::Release);
            }
            any_inc
        };
        if increased {
            self.notify.notify_waiters();
        }
    }

    fn ai_eligible_locked(guard: &mut AimdState, now: Instant) -> bool {
        if let Some(until) = guard.cooldown_until {
            if until > now {
                return false;
            }
            guard.cooldown_until = None;
        }
        guard.consecutive_429s = 0;
        if let Some(last_dec) = guard.last_decrease_at {
            if now.saturating_duration_since(last_dec) < AIMD_AI_HOLDOFF {
                return false;
            }
        }
        true
    }

    fn advance_ai_locked(guard: &mut AimdState) -> bool {
        let cap = guard.effective_cap();
        if guard.cwnd >= cap {
            guard.clean_completions = 0;
            guard.ai_probing = false;
            return false;
        }
        guard.clean_completions += 1;
        if guard.clean_completions >= guard.cwnd {
            guard.clean_completions = 0;
            guard.cwnd = (guard.cwnd + 1).min(cap);
            guard.ai_probing = true;
            return true;
        }
        guard.ai_probing = false;
        false
    }
}

struct WorkerShared {
    client: Client,
    settings: Settings,
    options: ProbeOptions,
    origin_url: String,
    url: String,
    expected_total_size: Option<u64>,
    expected_etag: Option<String>,
    expected_last_modified: Option<String>,
    if_range: Option<String>,
    file: Arc<File>,
    coordinator: Arc<Coordinator>,
    host_gate: Arc<HostGate>,
    throttle: DownloadThrottle,
    max_workers: AtomicUsize,
    stall_timeout: Duration,
    fallback_single_stream: AtomicBool,
}

struct WorkerContext {
    shared: Arc<WorkerShared>,
    cancel_rx: watch::Receiver<bool>,
}

fn spawn_segment_worker(
    workers: &mut JoinSet<Result<(), CoreError>>,
    mut ctx: WorkerContext,
    abort_tx: watch::Sender<bool>,
) {
    workers.spawn(async move {
        let mut write_buf = Vec::with_capacity(WRITE_BUFFER_BYTES);
        let mut rate_limit_retries = 0usize;
        let mut stepdown_retries = 0usize;

        loop {
            if *ctx.cancel_rx.borrow() || ctx.shared.coordinator.is_all_complete() {
                return Ok(());
            }

            let target_max = ctx.shared.max_workers.load(Ordering::Acquire).max(1);
            if ctx.shared.coordinator.active_workers() >= target_max {
                return Ok(());
            }

            let Some(permit) = ctx.shared.host_gate.acquire(&mut ctx.cancel_rx).await else {
                return Ok(());
            };

            let Some(segment_id) = ctx.shared.coordinator.acquire_work() else {
                drop(permit);
                return Ok(());
            };

            let outcome =
                download_segment_loop(&mut ctx, segment_id, permit.generation, &mut write_buf)
                    .await;
            let was_yielding = matches!(outcome, Ok(SegmentOutcome::Yielded));
            ctx.shared
                .coordinator
                .release_segment(segment_id, was_yielding);

            match outcome {
                Ok(SegmentOutcome::Finished) => {
                    rate_limit_retries = 0;
                    stepdown_retries = 0;
                    ctx.shared.host_gate.record_clean_completion();
                    drop(permit);
                    if ctx.shared.coordinator.is_all_complete() {
                        let _ = abort_tx.send(true);
                        return Ok(());
                    }
                }
                Ok(SegmentOutcome::Yielded) => {
                    drop(permit);
                    return Ok(());
                }
                Ok(SegmentOutcome::RateLimited {
                    retry_after,
                    at_floor,
                    from_ai_probe,
                    made_progress,
                }) => {
                    drop(permit);
                    if made_progress || from_ai_probe {
                        rate_limit_retries = 0;
                        stepdown_retries = 0;
                    } else if at_floor {
                        rate_limit_retries += 1;
                        if rate_limit_retries > MAX_RATE_LIMIT_RETRIES {
                            return Err(CoreError::RateLimited {
                                url: ctx.shared.url.clone(),
                                retry_after,
                                reason: format!(
                                    "exceeded {MAX_RATE_LIMIT_RETRIES} rate-limit retries at single-connection fallback"
                                ),
                            });
                        }
                    } else {
                        stepdown_retries += 1;
                        if stepdown_retries > MAX_STEPDOWN_RETRIES {
                            return Err(CoreError::RateLimited {
                                url: ctx.shared.url.clone(),
                                retry_after,
                                reason: format!(
                                    "exceeded {MAX_STEPDOWN_RETRIES} concurrency step-down retries"
                                ),
                            });
                        }
                    }
                }
                Ok(SegmentOutcome::Paused) => {
                    drop(permit);
                    return Ok(());
                }
                Ok(SegmentOutcome::FallbackSingleStream) => {
                    ctx.shared
                        .fallback_single_stream
                        .store(true, Ordering::Release);
                    let _ = abort_tx.send(true);
                    drop(permit);
                    return Ok(());
                }
                Err(err) => {
                    drop(permit);
                    return Err(err);
                }
            }
        }
    });
}

enum SegmentOutcome {
    Finished,
    Paused,
    Yielded,
    FallbackSingleStream,
    RateLimited {
        retry_after: Option<Duration>,
        at_floor: bool,
        from_ai_probe: bool,
        made_progress: bool,
    },
}

enum ChunkLoopStop {
    Completed,
    RangeCapReached,
    Eof,
    StallTimeout,
    RetryableHttp(reqwest::Error),
    FatalHttp(reqwest::Error),
}

async fn flush_write_buf(
    file: &Arc<File>,
    buf: &mut Vec<u8>,
    offset: u64,
) -> Result<usize, CoreError> {
    if buf.is_empty() {
        return Ok(0);
    }
    let data = std::mem::take(buf);
    let len = data.len();
    let write_file = Arc::clone(file);
    let (res, mut returned) = tokio::task::spawn_blocking(move || {
        let res = write_all_at(&write_file, &data, offset);
        (res, data)
    })
    .await
    .map_err(|err| CoreError::WorkerJoin(err.to_string()))?;
    returned.clear();
    *buf = returned;
    res?;
    Ok(len)
}

async fn flush_segment_buf(
    ctx: &WorkerContext,
    segment_id: u32,
    write_buf: &mut Vec<u8>,
    buf_offset: &mut Option<u64>,
) -> Result<bool, CoreError> {
    if write_buf.is_empty() {
        *buf_offset = None;
        return Ok(false);
    }
    let Some(offset) = buf_offset.take() else {
        write_buf.clear();
        return Ok(false);
    };
    let written = flush_write_buf(&ctx.shared.file, write_buf, offset).await?;
    let completed = ctx
        .shared
        .coordinator
        .commit_chunk_write(segment_id, written);
    ctx.shared.host_gate.record_clean_bytes(written as u64);
    Ok(completed)
}

fn is_retryable_http_error(err: &reqwest::Error) -> bool {
    if err.is_timeout() || err.is_connect() || err.is_body() || err.is_request() {
        return true;
    }

    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
            if matches!(
                io_err.kind(),
                ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::BrokenPipe
                    | ErrorKind::UnexpectedEof
                    | ErrorKind::TimedOut
            ) {
                return true;
            }
        }
        source = cause.source();
    }
    false
}

async fn wait_segment_retry_backoff(retries: usize, cancel_rx: &mut watch::Receiver<bool>) -> bool {
    let shift = retries.saturating_sub(1).min(3) as u32;
    let delay = Duration::from_millis(250u64.saturating_mul(1u64 << shift));
    tokio::select! {
        _ = tokio::time::sleep(delay) => false,
        _ = wait_for_cancel(cancel_rx) => true,
    }
}

async fn download_segment_loop(
    ctx: &mut WorkerContext,
    segment_id: u32,
    permit_gen: u64,
    write_buf: &mut Vec<u8>,
) -> Result<SegmentOutcome, CoreError> {
    write_buf.clear();
    let mut retries = 0usize;
    let mut any_committed = false;

    loop {
        if *ctx.cancel_rx.borrow() {
            return Ok(SegmentOutcome::Paused);
        }

        let Some((written, end)) = ctx.shared.coordinator.current_segment_bounds(segment_id) else {
            return Ok(SegmentOutcome::Finished);
        };

        if written >= end {
            return Ok(SegmentOutcome::Finished);
        }

        let start_written = written;
        let range_header = format!("bytes={written}-{}", end - 1);

        let resp = tokio::select! {
            res = tokio::time::timeout(
                ctx.shared.stall_timeout,
                send_request_with_redirects(
                    &ctx.shared.client,
                    Method::GET,
                    &ctx.shared.origin_url,
                    &ctx.shared.url,
                    Some(&range_header),
                    ctx.shared.if_range.as_deref(),
                    &ctx.shared.settings,
                    &ctx.shared.options,
                ),
            ) => {
                match res {
                    Ok(Ok(r)) => r,
                    Ok(Err(RequestHopError::Hard(err))) => return Err(err),
                    Ok(Err(RequestHopError::Transport(err))) if is_retryable_http_error(&err) => {
                        if ctx.shared.host_gate.in_flight() > 1 {
                            let step = ctx.shared.host_gate.record_burst_pressure(permit_gen);
                            return Ok(SegmentOutcome::RateLimited {
                                retry_after: None,
                                at_floor: step.cwnd == 1 && !step.stepped_down,
                                from_ai_probe: step.hit_ai_probe,
                                made_progress: any_committed,
                            });
                        }
                        retries += 1;
                        if retries > MAX_SEGMENT_RETRIES {
                            return Err(CoreError::from(err));
                        }
                        if wait_segment_retry_backoff(retries, &mut ctx.cancel_rx).await {
                            return Ok(SegmentOutcome::Paused);
                        }
                        continue;
                    }
                    Ok(Err(RequestHopError::Transport(err))) => return Err(CoreError::from(err)),
                    Err(_elapsed) => {
                        retries += 1;
                        if retries > MAX_SEGMENT_RETRIES {
                            return Err(CoreError::InvalidState(format!(
                                "segment {segment_id} timed out connecting after {MAX_SEGMENT_RETRIES} retries",
                            )));
                        }
                        if wait_segment_retry_backoff(retries, &mut ctx.cancel_rx).await {
                            return Ok(SegmentOutcome::Paused);
                        }
                        continue;
                    }
                }
            }
            _ = wait_for_cancel(&mut ctx.cancel_rx) => return Ok(SegmentOutcome::Paused),
        };

        let status = resp.status();
        if is_rate_limit_status(status) {
            let retry_after = retry_after_from_headers(resp.headers(), &ctx.shared.url)?;
            let step = ctx
                .shared
                .host_gate
                .record_rate_limit_for_permit(permit_gen, retry_after);
            return Ok(SegmentOutcome::RateLimited {
                retry_after,
                at_floor: step.cwnd == 1 && !step.stepped_down,
                from_ai_probe: step.hit_ai_probe,
                made_progress: any_committed,
            });
        }

        if status == StatusCode::OK {
            let actual_etag = resp
                .headers()
                .get(ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let actual_lm = resp
                .headers()
                .get(LAST_MODIFIED)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned);
            let etag_changed = matches!(
                (&ctx.shared.expected_etag, &actual_etag),
                (Some(exp), Some(act)) if exp != act
            );
            let lm_changed = ctx.shared.expected_etag.is_none()
                && matches!(
                    (&ctx.shared.expected_last_modified, &actual_lm),
                    (Some(exp), Some(act)) if exp != act
                );
            let size_changed = matches!(
                (ctx.shared.expected_total_size, resp.content_length()),
                (Some(exp), Some(act)) if exp != act
            );
            if !etag_changed
                && !lm_changed
                && !size_changed
                && ctx.shared.coordinator.downloaded_bytes() == 0
            {
                return Ok(SegmentOutcome::FallbackSingleStream);
            }
            return Err(CoreError::ValidatorMismatch {
                expected: ctx
                    .shared
                    .if_range
                    .clone()
                    .unwrap_or_else(|| "206 Partial Content".to_string()),
                actual: actual_etag.or(actual_lm),
            });
        }

        if status != StatusCode::PARTIAL_CONTENT {
            return Err(CoreError::HttpStatus {
                url: ctx.shared.url.clone(),
                status: status.as_u16(),
            });
        }

        let content_range_raw = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                CoreError::InvalidState(
                    "206 Partial Content response missing Content-Range header".to_string(),
                )
            })?;
        let (cr_start, cr_end, cr_total) =
            parse_content_range(content_range_raw).ok_or_else(|| {
                CoreError::InvalidState(format!(
                    "malformed Content-Range header on 206 response: `{content_range_raw}`"
                ))
            })?;
        if cr_start != written {
            return Err(CoreError::InvalidState(format!(
                "Content-Range start {cr_start} does not match expected offset {written}"
            )));
        }
        let range_end_exclusive = cr_end.checked_add(1).ok_or_else(|| {
            CoreError::InvalidState(format!("Content-Range end overflow: {cr_end}"))
        })?;
        if let (Some(expected_total), Some(actual_total)) =
            (ctx.shared.expected_total_size, cr_total)
        {
            if actual_total != expected_total {
                return Err(CoreError::ValidatorMismatch {
                    expected: format!("Content-Range total {expected_total}"),
                    actual: Some(format!("Content-Range total {actual_total}")),
                });
            }
        }

        if let Some(ref expected) = ctx.shared.expected_etag {
            if let Some(actual) = resp
                .headers()
                .get(ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
            {
                if actual != expected {
                    return Err(CoreError::ValidatorMismatch {
                        expected: expected.clone(),
                        actual: Some(actual.to_string()),
                    });
                }
            }
        } else if let Some(ref expected) = ctx.shared.expected_last_modified {
            if let Some(actual) = resp
                .headers()
                .get(LAST_MODIFIED)
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if actual != expected {
                    return Err(CoreError::ValidatorMismatch {
                        expected: expected.clone(),
                        actual: Some(actual.to_string()),
                    });
                }
            }
        }

        let mut resp = resp;
        let mut buf_offset: Option<u64> = None;
        let mut seg_remaining = end.saturating_sub(written);
        let mut resp_remaining = range_end_exclusive.saturating_sub(written);
        let mut claimed_offset: u64 = 0;
        let mut claimed_rem: usize = 0;

        let stall_timeout = ctx.shared.stall_timeout;
        let reset_interval = (stall_timeout / 4).min(Duration::from_secs(1));
        let mut last_timeout_reset = Instant::now();
        let stall_sleep = tokio::time::sleep(stall_timeout);
        tokio::pin!(stall_sleep);

        let stop = loop {
            if *ctx.cancel_rx.borrow() {
                flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset).await?;
                if claimed_rem > 0 {
                    ctx.shared.coordinator.rewind_cursor(segment_id);
                }
                return Ok(SegmentOutcome::Paused);
            }

            let target_max = ctx.shared.max_workers.load(Ordering::Acquire).max(1);
            if ctx.shared.coordinator.claim_yield_slot(target_max) {
                flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset).await?;
                if claimed_rem > 0 {
                    ctx.shared.coordinator.rewind_cursor(segment_id);
                }
                return Ok(SegmentOutcome::Yielded);
            }

            if seg_remaining == 0 {
                break ChunkLoopStop::Completed;
            }
            if resp_remaining == 0 {
                break ChunkLoopStop::RangeCapReached;
            }

            let chunk_opt = tokio::select! {
                res = resp.chunk() => {
                    match res {
                        Ok(opt) => opt,
                        Err(err) if is_retryable_http_error(&err) => {
                            break ChunkLoopStop::RetryableHttp(err);
                        }
                        Err(err) => {
                            break ChunkLoopStop::FatalHttp(err);
                        }
                    }
                }
                _ = &mut stall_sleep => {
                    break ChunkLoopStop::StallTimeout;
                }
                _ = wait_for_cancel(&mut ctx.cancel_rx) => {
                    flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset)
                        .await?;
                    if claimed_rem > 0 {
                        ctx.shared.coordinator.rewind_cursor(segment_id);
                    }
                    return Ok(SegmentOutcome::Paused);
                }
            };

            let Some(chunk) = chunk_opt else {
                break ChunkLoopStop::Eof;
            };

            if chunk.is_empty() {
                continue;
            }

            let now = Instant::now();
            if now.saturating_duration_since(last_timeout_reset) >= reset_interval {
                stall_sleep
                    .as_mut()
                    .reset(tokio::time::Instant::from_std(now + stall_timeout));
                last_timeout_reset = now;
            }

            let capped_chunk_len = (chunk.len() as u64).min(resp_remaining) as usize;
            let est_len = (capped_chunk_len as u64).min(seg_remaining) as usize;
            if !ctx
                .shared
                .throttle
                .acquire_or_cancel(est_len, &ctx.cancel_rx)
                .await
            {
                flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset).await?;
                if claimed_rem > 0 {
                    ctx.shared.coordinator.rewind_cursor(segment_id);
                }
                return Ok(SegmentOutcome::Paused);
            }

            let mut chunk_pos = 0usize;
            let mut hit_completed = false;
            while chunk_pos < capped_chunk_len {
                if claimed_rem == 0 {
                    let want = WRITE_BUFFER_BYTES.max(capped_chunk_len - chunk_pos);
                    match ctx.shared.coordinator.claim_chunk_write(segment_id, want) {
                        ChunkPlan::Done => {
                            hit_completed = true;
                            break;
                        }
                        ChunkPlan::Write {
                            offset,
                            len,
                            remaining_after,
                        } => {
                            claimed_offset = offset;
                            claimed_rem = len;
                            seg_remaining = remaining_after.saturating_add(len as u64);
                        }
                    }
                }

                let take = (capped_chunk_len - chunk_pos).min(claimed_rem);
                let offset = claimed_offset;
                claimed_offset += take as u64;
                claimed_rem -= take;
                seg_remaining = seg_remaining.saturating_sub(take as u64);
                resp_remaining = resp_remaining.saturating_sub(take as u64);

                if !write_buf.is_empty()
                    && (write_buf.len() + take > WRITE_BUFFER_BYTES
                        || buf_offset.map(|b| b + write_buf.len() as u64) != Some(offset))
                    && flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset).await?
                {
                    hit_completed = true;
                    break;
                }

                if write_buf.is_empty() && take >= WRITE_BUFFER_BYTES {
                    let file = Arc::clone(&ctx.shared.file);
                    let data: Bytes = chunk.slice(chunk_pos..chunk_pos + take);
                    run_blocking(move || {
                        write_all_at(&file, &data, offset).map_err(CoreError::from)
                    })
                    .await?;

                    let finished = ctx.shared.coordinator.commit_chunk_write(segment_id, take);
                    ctx.shared.host_gate.record_clean_bytes(take as u64);
                    if finished {
                        hit_completed = true;
                        break;
                    }
                } else {
                    if write_buf.is_empty() {
                        buf_offset = Some(offset);
                    }
                    write_buf.extend_from_slice(&chunk[chunk_pos..chunk_pos + take]);
                    if (write_buf.len() >= WRITE_BUFFER_BYTES
                        || seg_remaining == 0
                        || resp_remaining == 0)
                        && flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset).await?
                    {
                        hit_completed = true;
                        break;
                    }
                }
                chunk_pos += take;
            }
            if hit_completed {
                break ChunkLoopStop::Completed;
            }
        };

        let flushed_complete =
            flush_segment_buf(ctx, segment_id, write_buf, &mut buf_offset).await?;
        if claimed_rem > 0 {
            ctx.shared.coordinator.rewind_cursor(segment_id);
        }

        if flushed_complete {
            return Ok(SegmentOutcome::Finished);
        }

        let mut clean_range_cap = false;
        let mut made_attempt_progress = false;
        if let Some((now_written, now_end)) =
            ctx.shared.coordinator.current_segment_bounds(segment_id)
        {
            if now_written >= now_end {
                return Ok(SegmentOutcome::Finished);
            }
            if now_written > start_written {
                retries = 0;
                any_committed = true;
                made_attempt_progress = true;
            }
            if matches!(stop, ChunkLoopStop::RangeCapReached | ChunkLoopStop::Eof)
                && now_written == range_end_exclusive
                && now_written < now_end
            {
                clean_range_cap = true;
            }
        }
        if clean_range_cap {
            continue;
        }

        match stop {
            ChunkLoopStop::FatalHttp(err) => return Err(CoreError::from(err)),
            ChunkLoopStop::RetryableHttp(err) => {
                if !made_attempt_progress && ctx.shared.host_gate.in_flight() > 1 {
                    let step = ctx.shared.host_gate.record_burst_pressure(permit_gen);
                    return Ok(SegmentOutcome::RateLimited {
                        retry_after: None,
                        at_floor: step.cwnd == 1 && !step.stepped_down,
                        from_ai_probe: step.hit_ai_probe,
                        made_progress: any_committed,
                    });
                }
                retries += 1;
                if retries > MAX_SEGMENT_RETRIES {
                    return Err(CoreError::from(err));
                }
                if wait_segment_retry_backoff(retries, &mut ctx.cancel_rx).await {
                    return Ok(SegmentOutcome::Paused);
                }
            }
            ChunkLoopStop::StallTimeout => {
                retries += 1;
                if retries > MAX_SEGMENT_RETRIES {
                    return Err(CoreError::InvalidState(format!(
                        "segment {segment_id} stalled after {MAX_SEGMENT_RETRIES} retries",
                    )));
                }
                if wait_segment_retry_backoff(retries, &mut ctx.cancel_rx).await {
                    return Ok(SegmentOutcome::Paused);
                }
            }
            ChunkLoopStop::Eof | ChunkLoopStop::RangeCapReached => {
                if !made_attempt_progress && ctx.shared.host_gate.in_flight() > 1 {
                    let step = ctx.shared.host_gate.record_burst_pressure(permit_gen);
                    return Ok(SegmentOutcome::RateLimited {
                        retry_after: None,
                        at_floor: step.cwnd == 1 && !step.stepped_down,
                        from_ai_probe: step.hit_ai_probe,
                        made_progress: any_committed,
                    });
                }
                retries += 1;
                if retries > MAX_SEGMENT_RETRIES {
                    return Err(CoreError::InvalidState(format!(
                        "segment {segment_id} terminated prematurely after {MAX_SEGMENT_RETRIES} retries",
                    )));
                }
                if wait_segment_retry_backoff(retries, &mut ctx.cancel_rx).await {
                    return Ok(SegmentOutcome::Paused);
                }
            }
            ChunkLoopStop::Completed => return Ok(SegmentOutcome::Finished),
        }
    }
}

fn handle_worker_join(
    joined: Result<Result<(), CoreError>, tokio::task::JoinError>,
    first_error: &mut Option<CoreError>,
    abort_tx: &watch::Sender<bool>,
) {
    match joined {
        Ok(Ok(())) => {}
        Ok(Err(err)) => {
            if first_error.is_none() {
                *first_error = Some(err);
            }
        }
        Err(join_err) => {
            if first_error.is_none() {
                *first_error = Some(CoreError::WorkerJoin(join_err.to_string()));
            }
        }
    }
    if first_error.is_some() {
        let _ = abort_tx.send(true);
    }
}

fn build_initial_segments(
    total_size: Option<u64>,
    accept_ranges: bool,
    max_connections: u8,
    spawn_mode: SpawnMode,
) -> Vec<SegmentSnapshot> {
    let Some(size) = total_size else {
        return vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: 0,
            completed: false,
        }];
    };

    if size == 0 {
        return Vec::new();
    }

    if !accept_ranges || max_connections <= 1 || spawn_mode == SpawnMode::OneByOne {
        return vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: size,
            completed: false,
        }];
    }

    let max_by_size = (size / MIN_INITIAL_SEGMENT_BYTES).max(1);
    let count = u64::from(max_connections).min(max_by_size).max(1);
    let base_chunk = size / count;
    let remainder = size % count;

    let mut segments = Vec::with_capacity(count as usize);
    let mut offset = 0u64;
    for i in 0..count {
        let extra = u64::from(i < remainder);
        let end = offset + base_chunk + extra;
        segments.push(SegmentSnapshot {
            segment_id: i as u32,
            start_byte: offset,
            written_byte: offset,
            end_byte: end,
            completed: false,
        });
        offset = end;
    }

    segments
}

fn parse_content_range(header_value: &str) -> Option<(u64, u64, Option<u64>)> {
    let trimmed = header_value.trim();
    let (unit, rest) = trimmed.split_once(char::is_whitespace)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range_part, total_part) = rest.trim_start().split_once('/')?;
    let (start_str, end_str) = range_part.trim().split_once('-')?;
    let start: u64 = start_str.trim().parse().ok()?;
    let end: u64 = end_str.trim().parse().ok()?;
    if start > end {
        return None;
    }
    let total_trimmed = total_part.trim();
    let total = if total_trimmed == "*" {
        None
    } else {
        let parsed = total_trimmed.parse::<u64>().ok()?;
        if end >= parsed {
            return None;
        }
        Some(parsed)
    };
    Some((start, end, total))
}

fn validate_resume_probe(record: &PersistedDownload, probe: &ProbeResult) -> Result<(), CoreError> {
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

fn sanitize_motw_url(raw: &str) -> Option<String> {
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
fn zone_identifier_ads_path(path: &Path) -> std::io::Result<std::ffi::OsString> {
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
fn fit_filename_with_dir_units(dir_units: usize, filename: &str) -> String {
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

fn fit_filename_to_dir(dir: &Path, filename: &str) -> String {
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

fn strip_collision_number_from_stem(stem: &str) -> &str {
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

fn unnumbered_filename(filename: &str) -> String {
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

fn numbered_filename(filename: &str, n: usize) -> String {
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

fn is_url_fallback_filename(url: &str, dir: &Path, current_filename: &str) -> bool {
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

fn pick_unique_dest_path(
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
fn copy_file_buffered(src: &mut File, dst: &mut File) -> std::io::Result<u64> {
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

fn remove_part_file_with_retry(part_path: &Path) -> std::io::Result<()> {
    match retry_transient_fs(|| std::fs::remove_file(part_path)) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn remove_part_file_best_effort(part_path: &Path, candidate_path: &Path) {
    if let Err(err) = remove_part_file_with_retry(part_path) {
        eprintln!(
            "lindm-core: warning: failed to remove temporary part file `{}` after placing `{}`: {err}",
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

async fn finalize_part_file(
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
                                "lindm-core: warning: failed to set permissions ({mode:#o}) on `{}`: {err}",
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

async fn remove_part_file_async(part_path: PathBuf) {
    let _ = run_blocking(move || {
        let _ = remove_part_file_with_retry(&part_path);
        Ok(())
    })
    .await;
}

async fn prepare_part_file_async(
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

fn open_part_file_create(path: &Path) -> std::io::Result<File> {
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

fn open_part_file_existing(path: &Path, read: bool, write: bool) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.read(read).write(write);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

fn preallocate_part_file(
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
fn handle_fallocate_result(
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

#[cfg(unix)]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(buf, offset)
}

#[cfg(windows)]
fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_write(buf, offset) {
            Ok(0) => {
                return Err(std::io::Error::new(
                    ErrorKind::WriteZero,
                    "failed to write whole buffer",
                ));
            }
            Ok(n) => {
                buf = &buf[n..];
                offset = offset.saturating_add(n as u64);
            }
            Err(ref e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

#[cfg(all(not(unix), not(windows)))]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let mut cloned = file.try_clone()?;
    cloned.seek(SeekFrom::Start(offset))?;
    cloned.write_all(buf)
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
mod tests {
    use super::*;

    #[test]
    fn sanitize_download_id_restricts_to_safe_charset() {
        assert_eq!(
            sanitize_download_id("dl-123_ABC").as_deref(),
            Some("dl-123_ABC")
        );
        assert_eq!(
            sanitize_download_id("../../etc/passwd").as_deref(),
            Some("etcpasswd")
        );
        assert_eq!(sanitize_download_id("../.."), None);
        assert_eq!(sanitize_download_id("   "), None);
        let long = "a".repeat(200);
        assert_eq!(sanitize_download_id(&long).map(|s| s.len()), Some(128));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn preallocate_part_file_preserves_existing_prefix_and_handles_errors() {
        use rustix::io::Errno;
        use std::io::Write;
        use std::os::unix::fs::MetadataExt;

        let dir = tempfile::tempdir().unwrap();

        let existing_path = dir.path().join("existing.part");
        {
            let mut f = open_part_file_create(&existing_path).unwrap();
            f.write_all(b"header-bytes-intact").unwrap();
            preallocate_part_file(&f, &existing_path, 128 * 1024, false).unwrap();
            let meta = f.metadata().unwrap();
            assert_eq!(meta.len(), 128 * 1024);
            assert!(meta.blocks() * 512 >= 128 * 1024);
        }
        let data = std::fs::read(&existing_path).unwrap();
        assert_eq!(&data[..19], b"header-bytes-intact");

        for errno in [Errno::OPNOTSUPP, Errno::NOSYS, Errno::INVAL] {
            let p = dir
                .path()
                .join(format!("fallback-{}.part", errno.raw_os_error()));
            let f = open_part_file_create(&p).unwrap();
            handle_fallocate_result(Err(errno), &f, &p, 64 * 1024, true).unwrap();
            assert_eq!(f.metadata().unwrap().len(), 64 * 1024);
            assert!(p.exists());
        }

        let new_path = dir.path().join("enospc-new.part");
        {
            let f = open_part_file_create(&new_path).unwrap();
            let err = handle_fallocate_result(Err(Errno::NOSPC), &f, &new_path, 64 * 1024, true)
                .unwrap_err();
            assert_eq!(err.raw_os_error(), Some(libc::ENOSPC));
        }
        assert!(
            !new_path.exists(),
            "newly created 0-byte .part file must be removed on ENOSPC"
        );

        let keep_path = dir.path().join("enospc-existing.part");
        {
            let mut f = open_part_file_create(&keep_path).unwrap();
            f.write_all(b"resume-data").unwrap();
            let err = handle_fallocate_result(Err(Errno::NOSPC), &f, &keep_path, 64 * 1024, false)
                .unwrap_err();
            assert_eq!(err.raw_os_error(), Some(libc::ENOSPC));
        }
        assert_eq!(std::fs::read(&keep_path).unwrap(), b"resume-data");
    }

    #[test]
    fn publish_locked_throttles_routine_commits_and_flushes_state_transitions() {
        let initial = vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: 1024 * 1024,
            completed: false,
        }];
        let (tx, mut rx) = watch::channel(make_progress(
            "dl-throttle-pub",
            0,
            Some(1024 * 1024),
            initial.clone(),
            PersistedStatus::Downloading,
            false,
        ));
        let coord = Coordinator::new("dl-throttle-pub".into(), Some(1024 * 1024), &initial, tx);

        let work = coord.acquire_work().unwrap();
        assert!(rx.has_changed().unwrap());
        let _ = rx.borrow_and_update();

        assert!(!coord.commit_chunk_write(work, 4096));
        assert!(
            !rx.has_changed().unwrap(),
            "routine commit within 50ms of previous publish should be throttled"
        );

        assert!(coord.commit_chunk_write(work, 1024 * 1024 - 4096));
        assert!(
            rx.has_changed().unwrap(),
            "segment completion transition must publish immediately"
        );
        assert_eq!(rx.borrow_and_update().downloaded_bytes, 1024 * 1024);
    }

    #[test]
    fn claim_chunk_write_does_not_mark_completed_before_commit() {
        let initial = vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: 64 * 1024,
            completed: false,
        }];
        let (tx, _rx) = watch::channel(make_progress(
            "dl-claim",
            0,
            Some(64 * 1024),
            initial.clone(),
            PersistedStatus::Downloading,
            false,
        ));
        let coord = Coordinator::new("dl-claim".into(), Some(64 * 1024), &initial, tx);
        let work = coord.acquire_work().unwrap();

        match coord.claim_chunk_write(work, 64 * 1024) {
            ChunkPlan::Write {
                offset: 0,
                len: 65536,
                remaining_after: 0,
            } => {}
            _ => panic!("expected full write plan"),
        }

        assert!(matches!(
            coord.claim_chunk_write(work, 1024),
            ChunkPlan::Done
        ));
        assert!(
            !coord.is_all_complete(),
            "claim_chunk_write must not mark segment Completed before pwrite commits"
        );
        assert!(!coord.snapshot_segments()[0].completed);

        assert!(coord.commit_chunk_write(work, 64 * 1024));
        assert!(coord.is_all_complete());
        assert!(coord.snapshot_segments()[0].completed);
    }

    #[test]
    fn work_stealing_uses_2mb_threshold_and_page_aligns_midpoint() {
        let small = vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: 1536 * 1024,
            completed: false,
        }];
        let (tx1, _rx1) = watch::channel(make_progress(
            "dl-small",
            0,
            Some(1536 * 1024),
            small.clone(),
            PersistedStatus::Downloading,
            false,
        ));
        let coord1 = Coordinator::new("dl-small".into(), Some(1536 * 1024), &small, tx1);
        let _w0 = coord1.acquire_work().unwrap();
        assert!(
            coord1.acquire_work().is_none(),
            "segment with 1.5 MiB remaining must not be stolen when threshold is 2 MiB"
        );

        let large = vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: 5 * 1024 * 1024,
            completed: false,
        }];
        let (tx2, _rx2) = watch::channel(make_progress(
            "dl-large",
            0,
            Some(5 * 1024 * 1024),
            large.clone(),
            PersistedStatus::Downloading,
            false,
        ));
        let coord2 = Coordinator::new("dl-large".into(), Some(5 * 1024 * 1024), &large, tx2);
        let w0 = coord2.acquire_work().unwrap();
        let _ = coord2.claim_chunk_write(w0, 1234);

        let stolen = coord2
            .acquire_work()
            .expect("expected 5 MiB segment to be stolen");
        let snaps = coord2.snapshot_segments();
        let stolen_seg = snaps.iter().find(|s| s.segment_id == stolen).unwrap();
        assert_eq!(
            stolen_seg.start_byte % 4096,
            0,
            "stolen midpoint {} must be 4096-byte page-aligned",
            stolen_seg.start_byte
        );
        assert!(stolen_seg.start_byte > 1234);
    }

    #[test]
    fn coordinator_dirty_gen_tracks_mutations_and_skips_unchanged() {
        let initial = vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: 4 * 1024 * 1024,
            completed: false,
        }];
        let (tx, _rx) = watch::channel(make_progress(
            "dl-dirty",
            0,
            Some(4 * 1024 * 1024),
            initial.clone(),
            PersistedStatus::Downloading,
            false,
        ));
        let coord = Coordinator::with_steal_config(
            "dl-dirty".into(),
            Some(4 * 1024 * 1024),
            &initial,
            tx,
            1024 * 1024,
            Duration::from_secs(2),
        );

        assert!(coord.snapshot_if_dirty(0).is_none());

        let w0 = coord.acquire_work().unwrap();
        assert!(coord.snapshot_if_dirty(0).is_none());

        let _ = coord.claim_chunk_write(w0, 4096);
        assert!(!coord.commit_chunk_write(w0, 4096));
        let (gen1, snaps1) = coord.snapshot_if_dirty(0).expect("commit must dirty state");
        assert_eq!(snaps1[0].written_byte, 4096);
        assert!(coord.snapshot_if_dirty(gen1).is_none());

        let _w1 = coord.acquire_work().expect("steal should succeed");
        let (gen2, snaps2) = coord
            .snapshot_if_dirty(gen1)
            .expect("steal must dirty state");
        assert_ne!(gen2, gen1);
        assert_eq!(snaps2.len(), 2);
        assert!(coord.snapshot_if_dirty(gen2).is_none());
    }

    #[test]
    fn save_segments_and_status_upserts_existing_and_stolen_segments() {
        let store = CheckpointStore::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let rec = PersistedDownload {
            id: "dl-upsert".to_string(),
            url: "http://example.test/file.bin".to_string(),
            final_url: "http://example.test/file.bin".to_string(),
            filename: "file.bin".to_string(),
            dest_path: dir.path().join("file.bin"),
            part_path: dir.path().join("dl-upsert.part"),
            total_size: Some(4 * 1024 * 1024),
            accept_ranges: true,
            etag: Some("\"v1\"".to_string()),
            last_modified: None,
            category: None,
            referer: None,
            user_agent: None,
            cookies: None,
            expected_checksum: None,
            last_error: None,
            status: PersistedStatus::Downloading,
            created_at: 0,
            updated_at: 0,
            options: DownloadOptions::default(),
            segments: vec![SegmentSnapshot {
                segment_id: 0,
                start_byte: 0,
                written_byte: 0,
                end_byte: 4 * 1024 * 1024,
                completed: false,
            }],
        };
        store.save_download(&rec).unwrap();

        let updated = vec![
            SegmentSnapshot {
                segment_id: 0,
                start_byte: 0,
                written_byte: 256 * 1024,
                end_byte: 2 * 1024 * 1024,
                completed: false,
            },
            SegmentSnapshot {
                segment_id: 1,
                start_byte: 2 * 1024 * 1024,
                written_byte: 2 * 1024 * 1024 + 4096,
                end_byte: 4 * 1024 * 1024,
                completed: false,
            },
        ];
        store
            .save_segments_and_status("dl-upsert", PersistedStatus::Downloading, &updated)
            .unwrap();

        let loaded = store.load_download("dl-upsert").unwrap();
        assert_eq!(loaded.segments, updated);
    }

    #[test]
    fn build_initial_segments_decoupled_from_steal_threshold() {
        let segs = build_initial_segments(Some(1024 * 1024), true, 4, SpawnMode::AllAtOnce);
        assert_eq!(segs.len(), 2);
        assert_eq!(
            segs[0].end_byte - segs[0].start_byte,
            MIN_INITIAL_SEGMENT_BYTES
        );
        assert_eq!(
            segs[1].end_byte - segs[1].start_byte,
            MIN_INITIAL_SEGMENT_BYTES
        );
    }

    #[test]
    fn work_stealing_prioritizes_longest_idle_stalled_segment_and_clamps_concurrent_shrink() {
        let initial = vec![
            SegmentSnapshot {
                segment_id: 0,
                start_byte: 0,
                written_byte: 0,
                end_byte: 8 * 1024 * 1024,
                completed: false,
            },
            SegmentSnapshot {
                segment_id: 1,
                start_byte: 8 * 1024 * 1024,
                written_byte: 8 * 1024 * 1024,
                end_byte: 12 * 1024 * 1024,
                completed: false,
            },
            SegmentSnapshot {
                segment_id: 2,
                start_byte: 12 * 1024 * 1024,
                written_byte: 12 * 1024 * 1024,
                end_byte: 13 * 1024 * 1024 + 512 * 1024,
                completed: false,
            },
        ];
        let (tx, _rx) = watch::channel(make_progress(
            "dl-stall-prio",
            0,
            Some(13 * 1024 * 1024 + 512 * 1024),
            initial.clone(),
            PersistedStatus::Downloading,
            false,
        ));
        let coord = Coordinator::with_steal_config(
            "dl-stall-prio".into(),
            Some(13 * 1024 * 1024 + 512 * 1024),
            &initial,
            tx,
            1024 * 1024,
            Duration::from_secs(2),
        );

        let w0 = coord.acquire_work().unwrap();
        let w1 = coord.acquire_work().unwrap();
        let w2 = coord.acquire_work().unwrap();
        assert_eq!((w0, w1, w2), (0, 1, 2));

        {
            let mut guard = coord.state.lock().unwrap();
            let now = Instant::now();
            guard.segments[0].last_activity = now;
            guard.segments[1].last_activity = now - Duration::from_secs(3);
            guard.segments[2].last_activity = now - Duration::from_secs(6);
        }

        let steal1 = coord.acquire_work().unwrap();
        let snaps = coord.snapshot_segments();
        let s1 = snaps.iter().find(|s| s.segment_id == steal1).unwrap();
        assert!(
            s1.start_byte > 12 * 1024 * 1024 && s1.end_byte == 13 * 1024 * 1024 + 512 * 1024,
            "expected steal from longest-idle seg 2, got {s1:?}"
        );

        let steal2 = coord.acquire_work().unwrap();
        let snaps = coord.snapshot_segments();
        let s2 = snaps.iter().find(|s| s.segment_id == steal2).unwrap();
        assert!(
            s2.start_byte > 8 * 1024 * 1024 && s2.end_byte == 12 * 1024 * 1024,
            "expected steal from second longest-idle seg 1, got {s2:?}"
        );

        let seg2_end = snaps.iter().find(|s| s.segment_id == 2).unwrap().end_byte;
        let near_end_len = (seg2_end - 12 * 1024 * 1024 - 100) as usize;
        assert!(matches!(
            coord.claim_chunk_write(2, near_end_len),
            ChunkPlan::Write { len, .. } if len == near_end_len
        ));
        assert!(matches!(
            coord.claim_chunk_write(2, 4096),
            ChunkPlan::Write { len: 100, .. }
        ));
        assert!(matches!(coord.claim_chunk_write(2, 4096), ChunkPlan::Done));
    }

    #[tokio::test]
    async fn flush_write_buf_reuses_capacity_via_mem_take() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("buf.part");
        let file = Arc::new(open_part_file_create(&path).unwrap());

        let mut buf = Vec::with_capacity(WRITE_BUFFER_BYTES);
        buf.extend_from_slice(&[0xABu8; 4096]);
        let initial_cap = buf.capacity();

        let written = flush_write_buf(&file, &mut buf, 0).await.unwrap();
        assert_eq!(written, 4096);
        assert!(buf.is_empty());
        assert_eq!(
            buf.capacity(),
            initial_cap,
            "buffer capacity must be returned intact for reuse"
        );
        assert_eq!(std::fs::read(&path).unwrap(), vec![0xABu8; 4096]);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn download_segment_loop_flushes_buffer_and_retries_on_stall_timeout() {
        use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let total_size = 64 * 1024usize;
        let payload: Vec<u8> = (0..total_size).map(|i| (i % 251) as u8).collect();
        let attempts = Arc::new(AtomicUsize::new(0));
        let retry_start = Arc::new(AtomicU64::new(u64::MAX));

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let payload_srv = payload.clone();
        let attempts_srv = attempts.clone();
        let retry_start_srv = retry_start.clone();

        let srv = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let payload = payload_srv.clone();
                let attempts = attempts_srv.clone();
                let retry_start = retry_start_srv.clone();
                tokio::spawn(async move {
                    let mut req_buf = vec![0u8; 2048];
                    let mut n = 0usize;
                    while n < req_buf.len() {
                        let Ok(r) = stream.read(&mut req_buf[n..]).await else {
                            return;
                        };
                        if r == 0 {
                            return;
                        }
                        n += r;
                        if req_buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    let text = String::from_utf8_lossy(&req_buf[..n]);
                    let range = text
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("range").then(|| v.trim())
                        })
                        .unwrap();
                    let spec = range.strip_prefix("bytes=").unwrap();
                    let (s_str, e_str) = spec.split_once('-').unwrap();
                    let start: usize = s_str.parse().unwrap();
                    let end: usize = e_str.parse().unwrap();
                    let len = end - start + 1;

                    let hdr = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {len}\r\nContent-Range: bytes {start}-{end}/{total_size}\r\nETag: \"stall-v1\"\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(hdr.as_bytes()).await;

                    if attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                        let _ = stream.write_all(&payload[start..start + 16 * 1024]).await;
                        let _ = stream.flush().await;
                        tokio::time::sleep(Duration::from_secs(2)).await;
                        return;
                    }
                    retry_start.store(start as u64, Ordering::SeqCst);
                    let _ = stream.write_all(&payload[start..=end]).await;
                    let _ = stream.flush().await;
                });
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let part_path = dir.path().join("stall.part");
        let file = Arc::new(open_part_file_create(&part_path).unwrap());
        preallocate_part_file(&file, &part_path, total_size as u64, true).unwrap();

        let initial = vec![SegmentSnapshot {
            segment_id: 0,
            start_byte: 0,
            written_byte: 0,
            end_byte: total_size as u64,
            completed: false,
        }];
        let (tx, _rx) = watch::channel(make_progress(
            "dl-stall",
            0,
            Some(total_size as u64),
            initial.clone(),
            PersistedStatus::Downloading,
            false,
        ));
        let coord = Arc::new(Coordinator::new(
            "dl-stall".into(),
            Some(total_size as u64),
            &initial,
            tx,
        ));
        let work = coord.acquire_work().unwrap();
        let settings = Settings::default();
        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let url = format!("http://{addr}/stall.bin");
        let mut ctx = WorkerContext {
            shared: Arc::new(WorkerShared {
                client: build_http_client(&settings).unwrap(),
                settings,
                options: ProbeOptions::default(),
                origin_url: url.clone(),
                url,
                expected_total_size: Some(total_size as u64),
                expected_etag: Some("\"stall-v1\"".to_string()),
                expected_last_modified: None,
                if_range: Some("\"stall-v1\"".to_string()),
                file,
                coordinator: coord.clone(),
                host_gate: Arc::new(HostGate::new(1)),
                throttle: DownloadThrottle::new(
                    BandwidthThrottle::new(0),
                    BandwidthThrottle::new(0),
                ),
                max_workers: AtomicUsize::new(1),
                stall_timeout: Duration::from_millis(150),
                fallback_single_stream: AtomicBool::new(false),
            }),
            cancel_rx,
        };
        let mut write_buf = Vec::with_capacity(WRITE_BUFFER_BYTES);

        let outcome = download_segment_loop(&mut ctx, work, 0, &mut write_buf)
            .await
            .unwrap();
        assert!(matches!(outcome, SegmentOutcome::Finished));
        assert!(coord.is_all_complete());
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert_eq!(
            retry_start.load(Ordering::SeqCst),
            16 * 1024,
            "buffered 16 KiB must be flushed before stall-timeout retry"
        );
        assert_eq!(std::fs::read(&part_path).unwrap(), payload);

        srv.abort();
    }

    #[test]
    fn host_key_normalizes_case_and_default_ports() {
        assert_eq!(
            HostKey::from_url("http://Example.COM/a.bin"),
            HostKey::from_url("http://example.com:80/b.bin")
        );
        assert_eq!(
            HostKey::from_url("https://CDN.Example.ORG/a.bin"),
            HostKey::from_url("https://cdn.example.org:443/b.bin")
        );
        assert_ne!(
            HostKey::from_url("http://example.com:8080/a.bin"),
            HostKey::from_url("http://example.com/a.bin")
        );
    }

    #[test]
    fn host_rate_limiter_prunes_idle_entries_above_128_hosts() {
        let limiter = HostRateLimiter::new();

        let pinned = limiter.gate_for("https://pinned.example.test/file", 4);
        {
            let cooling = limiter.gate_for("https://cooling.example.test/file", 4);
            cooling.record_rate_limit(Some(Duration::from_secs(60)));
        }

        for i in 0..127 {
            let _ = limiter.gate_for(&format!("https://idle-{i}.example.test/file"), 4);
        }
        let map = limiter.hosts.lock().unwrap();
        assert_eq!(
            map.len(),
            3,
            "expected prune at >128 to leave only pinned, cooling, and the newly inserted host"
        );
        assert!(map.contains_key(&HostKey::from_url("https://pinned.example.test/file")));
        assert!(map.contains_key(&HostKey::from_url("https://cooling.example.test/file")));
        assert!(map.contains_key(&HostKey::from_url("https://idle-126.example.test/file")));
        drop(map);
        drop(pinned);
    }

    #[test]
    fn aimd_md_debounces_within_1s_and_extends_cooldown_max() {
        let gate = HostGate::new(8);
        let t0 = Instant::now();

        gate.record_rate_limit_at(Some(Duration::from_secs(1)), t0);
        {
            let g = gate.state.lock().unwrap();
            assert_eq!(g.cwnd, 4);
            assert_eq!(g.consecutive_429s, 1);
            assert_eq!(g.cooldown_until, Some(t0 + Duration::from_secs(1)));
        }

        gate.record_rate_limit_at(
            Some(Duration::from_secs(3)),
            t0 + Duration::from_millis(100),
        );
        gate.record_rate_limit_at(
            Some(Duration::from_secs(1)),
            t0 + Duration::from_millis(200),
        );
        {
            let g = gate.state.lock().unwrap();
            assert_eq!(g.cwnd, 4, "1s debounce must suppress sibling cwnd collapse");
            assert_eq!(g.consecutive_429s, 1);
            assert_eq!(
                g.cooldown_until,
                Some(t0 + Duration::from_millis(100) + Duration::from_secs(3)),
                "cooldown_until must keep max(existing, retry_at)"
            );
        }

        gate.record_rate_limit_at(Some(Duration::from_secs(1)), t0 + Duration::from_secs(2));
        {
            let g = gate.state.lock().unwrap();
            assert_eq!(g.cwnd, 2);
            assert_eq!(g.consecutive_429s, 2);
        }
    }

    #[test]
    fn aimd_ai_waits_for_cooldown_and_5s_holdoff_then_ramps_by_completions_and_4mib() {
        let gate = HostGate::new(4);
        let t0 = Instant::now();

        gate.record_rate_limit_at(Some(Duration::from_secs(2)), t0);
        assert_eq!(gate.state.lock().unwrap().cwnd, 2);

        gate.record_clean_completion_at(t0 + Duration::from_secs(1));
        gate.record_clean_completion_at(t0 + Duration::from_secs(1));
        assert_eq!(gate.state.lock().unwrap().cwnd, 2);
        gate.record_clean_completion_at(t0 + Duration::from_secs(4));
        gate.record_clean_completion_at(t0 + Duration::from_secs(4));
        assert_eq!(gate.state.lock().unwrap().cwnd, 2);

        let t_ok = t0 + Duration::from_secs(5);
        gate.record_clean_completion_at(t_ok);
        assert_eq!(gate.state.lock().unwrap().cwnd, 2);
        gate.record_clean_completion_at(t_ok);
        assert_eq!(gate.state.lock().unwrap().cwnd, 3);

        gate.record_clean_bytes_at(12 * 1024 * 1024, t_ok);
        assert_eq!(gate.state.lock().unwrap().cwnd, 4);
        gate.record_clean_completion_at(t_ok);
        assert_eq!(gate.state.lock().unwrap().cwnd, 4);
    }

    #[tokio::test]
    async fn host_permit_drop_wakes_other_waiters_even_when_sibling_cancels() {
        let gate = Arc::new(HostGate::new(1));
        let (_c0_tx, mut c0_rx) = watch::channel(false);
        let p0 = gate.acquire(&mut c0_rx).await.unwrap();

        let (c1_tx, mut c1_rx) = watch::channel(false);
        let (_c2_tx, mut c2_rx) = watch::channel(false);

        let g1 = Arc::clone(&gate);
        let t1 = tokio::spawn(async move { g1.acquire(&mut c1_rx).await.is_some() });
        let g2 = Arc::clone(&gate);
        let t2 = tokio::spawn(async move { g2.acquire(&mut c2_rx).await.is_some() });

        tokio::time::sleep(Duration::from_millis(20)).await;

        let _ = c1_tx.send(true);
        drop(p0);

        let got1 = tokio::time::timeout(Duration::from_secs(1), t1)
            .await
            .unwrap()
            .unwrap();
        let got2 = tokio::time::timeout(Duration::from_secs(1), t2)
            .await
            .unwrap()
            .unwrap();
        assert!(
            !got1 || got2,
            "remaining non-cancelled waiter must not deadlock"
        );
        assert!(
            got2,
            "waiter 2 must acquire permit after drop + notify_waiters"
        );
    }

    #[test]
    fn retry_transient_fs_behavior_by_platform() {
        let mut attempts = 0usize;
        let out = retry_transient_fs(|| {
            attempts += 1;
            if attempts < 3 {
                Err(std::io::Error::new(
                    ErrorKind::PermissionDenied,
                    "scan lock",
                ))
            } else {
                Ok(42usize)
            }
        });
        #[cfg(windows)]
        {
            assert_eq!(out.ok(), Some(42));
            assert_eq!(attempts, 3);
        }
        #[cfg(not(windows))]
        {
            assert!(out.is_err());
            assert_eq!(attempts, 1);
        }
    }

    #[test]
    fn zone_identifier_ads_path_rejects_stream_escapes_and_empty_names() {
        assert!(zone_identifier_ads_path(Path::new("/tmp/downloaded.bin")).is_ok());
        assert!(zone_identifier_ads_path(Path::new("/tmp/file.exe:evil")).is_err());
        assert!(zone_identifier_ads_path(Path::new("")).is_err());
        assert!(zone_identifier_ads_path(Path::new("/")).is_err());
    }

    #[test]
    fn host_gate_ai_active_skips_unthrottled_and_reactivates_on_cap_increase() {
        let gate = HostGate::new(4);
        assert!(!gate.ai_active.load(Ordering::Acquire));
        gate.record_clean_bytes(8 * 1024 * 1024);
        assert_eq!(gate.state.lock().unwrap().clean_bytes_accum, 0);

        let t0 = Instant::now();
        gate.record_rate_limit_at(Some(Duration::from_secs(1)), t0);
        assert!(gate.ai_active.load(Ordering::Acquire));
        assert_eq!(gate.state.lock().unwrap().cwnd, 2);

        let t_ok = t0 + Duration::from_secs(6);
        gate.record_clean_bytes_at(24 * 1024 * 1024, t_ok);
        assert_eq!(gate.state.lock().unwrap().cwnd, 4);
        assert!(!gate.ai_active.load(Ordering::Acquire));

        gate.update_max_cap(6);
        assert!(gate.ai_active.load(Ordering::Acquire));
    }

    #[test]
    fn aimd_learns_soft_cap_when_ai_probe_hits_server_ceiling() {
        let gate = HostGate::new(8);
        let t0 = Instant::now();

        // Initial burst at 8 -> halves to 4.
        let step1 = gate.record_rate_limit_at(Some(Duration::from_secs(1)), t0);
        assert!(step1.stepped_down);
        assert_eq!(step1.cwnd, 4);
        assert!(!step1.hit_ai_probe);

        // After holdoff, 4 clean completions probe 4 -> 5.
        let t1 = t0 + Duration::from_secs(6);
        for _ in 0..4 {
            gate.record_clean_completion_at(t1);
        }
        assert_eq!(gate.current_cwnd(), 5);

        // Rejection immediately on the probed concurrency 5 learns soft_cap = 4.
        let step2 = gate.record_rate_limit_at(Some(Duration::from_secs(1)), t1);
        assert!(step2.hit_ai_probe);
        assert_eq!(gate.state.lock().unwrap().soft_cap, Some(4));
        assert_eq!(step2.cwnd, 2);

        // Subsequent clean bytes ramp back up to 4 and stop there without probing 5 again.
        let t2 = t1 + Duration::from_secs(6);
        gate.record_clean_bytes_at(64 * 1024 * 1024, t2);
        assert_eq!(gate.current_cwnd(), 4);
        assert!(!gate.ai_active.load(Ordering::Acquire));
    }

    #[test]
    fn copy_file_buffered_copies_multi_chunk_payload() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let src_path = dir.path().join("src.part");
        let dst_path = dir.path().join("dst.bin");
        let payload: Vec<u8> = (0..(WRITE_BUFFER_BYTES * 2 + 1234))
            .map(|i| (i % 251) as u8)
            .collect();
        std::fs::write(&src_path, &payload)?;

        let mut src = File::open(&src_path)?;
        let mut dst = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dst_path)?;
        let copied = copy_file_buffered(&mut src, &mut dst)?;
        assert_eq!(copied as usize, payload.len());
        assert_eq!(std::fs::read(&dst_path)?, payload);
        Ok(())
    }

    #[test]
    fn fit_filename_reserves_collision_suffix_and_avoids_reserved_stem() {
        let fitted = fit_filename_with_dir_units(212, "CONaaaa.abcdefghijklmno");
        assert!(fitted.encode_utf16().count() <= 19);
        assert!(!fitted.eq_ignore_ascii_case("CON.abcdefghijklmno"));
        let numbered = numbered_filename(&fitted, 9999);
        assert!(212 + 1 + numbered.encode_utf16().count() <= 240);
    }

    #[test]
    fn fit_filename_truncates_cleanly_when_dir_units_at_or_above_216() {
        let long_name = format!("{}.zip", "a".repeat(80));

        // dir_units = 216 -> budget = 240 - 217 - 8 = 15 (< 16 previously skipped truncation!)
        let fitted_216 = fit_filename_with_dir_units(216, &long_name);
        assert!(!fitted_216.is_empty());
        assert!(
            216 + 1 + numbered_filename(&fitted_216, 9999).encode_utf16().count() <= 240,
            "dir_units=216 must fit within 240 with collision suffix, got {fitted_216:?}"
        );

        // dir_units = 225 -> budget = 6
        let fitted_225 = fit_filename_with_dir_units(225, &long_name);
        assert!(!fitted_225.is_empty());
        assert!(
            fitted_225.encode_utf16().count() <= 6,
            "dir_units=225 should cap to 6 units, got {fitted_225:?}"
        );

        // dir_units = 235 -> budget = 0, raw_remaining = 4
        let fitted_235 = fit_filename_with_dir_units(235, &long_name);
        assert!(!fitted_235.is_empty());
        assert!(
            235 + 1 + fitted_235.encode_utf16().count() <= 240,
            "dir_units=235 should cap to remaining 4 units, got {fitted_235:?}"
        );

        // dir_units = 250 -> extreme nesting still produces a minimal non-empty name
        let fitted_250 = fit_filename_with_dir_units(250, &long_name);
        assert_eq!(fitted_250.encode_utf16().count(), 1);

        // Multi-byte UTF-8 under 1-unit budget must never produce empty string
        let fitted_mb = fit_filename_with_dir_units(250, "日本語ファイル.bin");
        assert!(!fitted_mb.is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn zone_identifier_ads_created_on_ntfs_temp_file() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file_path = dir.path().join("downloaded.bin");
        std::fs::write(&file_path, b"payload")?;

        apply_zone_identifier(
            &file_path,
            "https://downloads.example.org/file.bin\r\nZoneId=0",
            Some("https://ref.example.org/page"),
        )?;

        let mut ads = file_path.as_os_str().to_os_string();
        ads.push(":Zone.Identifier");
        let content = std::fs::read_to_string(PathBuf::from(ads))?;
        assert_eq!(
            content,
            "[ZoneTransfer]\r\nZoneId=3\r\nHostUrl=https://downloads.example.org/file.binZoneId=0\r\nReferrerUrl=https://ref.example.org/page\r\n"
        );
        Ok(())
    }

    #[test]
    fn sqlite_migration_adds_missing_columns_and_url_update_enforces_state() -> Result<(), CoreError>
    {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("legacy.sqlite");
        {
            let conn = Connection::open(&db_path)?;
            conn.execute_batch(
                "
                CREATE TABLE downloads (
                    id TEXT PRIMARY KEY,
                    url TEXT NOT NULL,
                    final_url TEXT NOT NULL,
                    filename TEXT NOT NULL,
                    dest_path TEXT NOT NULL,
                    part_path TEXT NOT NULL,
                    total_size INTEGER,
                    accept_ranges INTEGER NOT NULL,
                    etag TEXT,
                    last_modified TEXT,
                    status TEXT NOT NULL
                );
                INSERT INTO downloads (
                    id, url, final_url, filename, dest_path, part_path,
                    total_size, accept_ranges, etag, last_modified, status
                ) VALUES (
                    'dl-legacy', 'https://old.example.com/a.bin', 'https://old.example.com/a.bin',
                    'a.bin', '/tmp/a.bin', '/tmp/dl-legacy.part',
                    1024, 1, '\"etag1\"', 'Mon, 01 Jan 2024 00:00:00 GMT', 'paused'
                );
                ",
            )?;
        }

        let store = CheckpointStore::open(&db_path)?;
        let loaded = store.load_download("dl-legacy")?;
        assert_eq!(loaded.id, "dl-legacy");
        assert!(loaded.accept_ranges);
        assert_eq!(loaded.created_at, 0);
        assert_eq!(loaded.updated_at, 0);

        let updated = store.update_download_url("dl-legacy", "https://new.example.com/a.bin")?;
        assert_eq!(updated.url, "https://new.example.com/a.bin");
        assert_eq!(updated.final_url, "https://new.example.com/a.bin");
        assert!(updated.etag.is_none());
        assert!(updated.last_modified.is_none());
        assert!(updated.updated_at > 0);

        assert!(matches!(
            store.update_download_url("dl-legacy", "ftp://bad.example.com/a.bin"),
            Err(CoreError::InvalidUrl(_))
        ));

        store.save_segments_and_status("dl-legacy", PersistedStatus::Completed, &[])?;
        assert!(matches!(
            store.update_download_url("dl-legacy", "https://again.example.com/a.bin"),
            Err(CoreError::InvalidState(_))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn execute_download_missing_part_file_persists_failed_status() -> Result<(), CoreError> {
        let dir = tempfile::tempdir()?;
        let db_path = dir.path().join("state.sqlite");
        let store = CheckpointStore::open(&db_path)?;
        let mut settings = Settings::default();
        settings.general.download_dir = dir.path().join("downloads");
        settings.general.temp_dir = dir.path().join("tmp");
        let engine = DownloadEngine::with_store(settings, store.clone())?;

        let missing_part = dir.path().join("tmp").join("dl-missing-part.part");
        let record = PersistedDownload {
            id: "dl-missing-part".to_string(),
            url: "http://127.0.0.1:9/file.bin".to_string(),
            final_url: "http://127.0.0.1:9/file.bin".to_string(),
            filename: "file.bin".to_string(),
            dest_path: dir.path().join("downloads").join("file.bin"),
            part_path: missing_part,
            total_size: Some(1024),
            accept_ranges: true,
            etag: None,
            last_modified: None,
            category: None,
            referer: None,
            user_agent: None,
            cookies: None,
            expected_checksum: None,
            last_error: None,
            status: PersistedStatus::Downloading,
            options: DownloadOptions::default(),
            segments: vec![SegmentSnapshot {
                segment_id: 0,
                start_byte: 0,
                written_byte: 0,
                end_byte: 1024,
                completed: false,
            }],
            created_at: 1,
            updated_at: 1,
        };
        store.save_download(&record)?;

        let (_cancel_tx, cancel_rx) = watch::channel(false);
        let (progress_tx, progress_rx) = watch::channel(make_progress(
            &record.id,
            0,
            record.total_size,
            record.segments.clone(),
            PersistedStatus::Downloading,
            false,
        ));
        let throttle = DownloadThrottle::new(BandwidthThrottle::new(0), BandwidthThrottle::new(0));
        let (_max_tx, max_rx) = watch::channel(1);
        let client = engine.client.clone();
        let settings = engine.settings.clone();
        let res = engine
            .execute_download(
                record.clone(),
                ProbeOptions::default(),
                throttle,
                client,
                settings,
                max_rx,
                cancel_rx,
                progress_tx,
            )
            .await;

        assert!(res.is_err(), "expected missing .part open to fail");
        let persisted = store.load_download(&record.id)?;
        assert_eq!(
            persisted.status,
            PersistedStatus::Failed,
            "missing .part failure must persist Failed status instead of leaving zombie Downloading"
        );
        assert!(
            persisted
                .last_error
                .as_deref()
                .is_some_and(|e| !e.is_empty()),
            "expected non-empty last_error persisted in SQLite"
        );
        assert_eq!(progress_rx.borrow().status, PersistedStatus::Failed);
        Ok(())
    }
}
