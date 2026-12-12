use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use reqwest::header::{CONTENT_RANGE, ETAG, IF_RANGE, RANGE};
use reqwest::{Client, StatusCode};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256, Sha512};
use tokio::sync::{watch, Notify};
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::config::{Settings, SpawnMode, MAX_CONNECTIONS};
use crate::error::CoreError;
#[cfg(any(windows, test))]
use crate::probe::cap_filename_bytes_to;
use crate::probe::{
    apply_request_settings, build_http_client, exponential_backoff_with_jitter,
    is_rate_limit_status, probe_url, retry_after_from_headers, sanitize_filename, ProbeOptions,
    ProbeResult,
};
use crate::throttle::BandwidthThrottle;
use crate::{ensure_private_dir, retry_transient_fs, validate_download_url};

pub const MIN_INITIAL_SEGMENT_BYTES: u64 = 512 * 1024;

pub const MIN_STEAL_REMAINING_BYTES: u64 = 2 * 1024 * 1024;

const CHECKPOINT_INTERVAL: Duration = Duration::from_millis(1000);
const PROGRESS_PUBLISH_INTERVAL: Duration = Duration::from_millis(50);
const ONE_BY_ONE_RAMP_INTERVAL: Duration = Duration::from_millis(25);
const WRITE_BUFFER_BYTES: usize = 256 * 1024;
const SEGMENT_STALL_TIMEOUT: Duration = Duration::from_secs(10);
const STEAL_STALL_IDLE_THRESHOLD: Duration = Duration::from_secs(2);
const MAX_SEGMENT_RETRIES: usize = 3;
const MAX_RATE_LIMIT_RETRIES: usize = 5;
const HOST_LIMITER_PRUNE_THRESHOLD: usize = 128;
const AIMD_MD_DEBOUNCE: Duration = Duration::from_secs(1);
const AIMD_AI_HOLDOFF: Duration = Duration::from_secs(5);
const AIMD_AI_CLEAN_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Default)]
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

    pub checksum: Option<String>,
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
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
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

    fn parse(raw: &str) -> Result<Self, CoreError> {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    pub segments: Vec<SegmentSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadProgress {
    pub download_id: Arc<str>,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub active_workers: usize,
    pub segment_count: usize,
    pub segments: Vec<SegmentSnapshot>,
    pub status: PersistedStatus,
    pub verifying: bool,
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
pub struct DownloadHandle {
    download_id: Arc<str>,
    cancel_tx: watch::Sender<bool>,
    progress_rx: watch::Receiver<DownloadProgress>,
    throttle: BandwidthThrottle,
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
        Self::init_connection(conn)
    }

    pub fn open_in_memory() -> Result<Self, CoreError> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(conn)
    }

    fn init_connection(conn: Connection) -> Result<Self, CoreError> {
        conn.execute_batch(
            "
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
                updated_at INTEGER NOT NULL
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
            let rows = stmt.query_map([], |row| row.get::<_, String>(1))?;
            let mut cols = HashSet::new();
            for item in rows {
                cols.insert(item?);
            }
            cols
        };
        for col in [
            "category",
            "referer",
            "user_agent",
            "cookies",
            "expected_checksum",
            "last_error",
        ] {
            if !existing_cols.contains(col) {
                conn.execute(&format!("ALTER TABLE downloads ADD COLUMN {col} TEXT"), [])?;
            }
        }
        for col in ["created_at", "updated_at"] {
            if !existing_cols.contains(col) {
                conn.execute(
                    &format!("ALTER TABLE downloads ADD COLUMN {col} INTEGER NOT NULL DEFAULT 0"),
                    [],
                )?;
            }
        }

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
        segments: &[SegmentSnapshot],
    ) -> Result<(), CoreError> {
        let now = unix_timestamp_secs();
        let mut guard = self.lock_conn();
        let tx = guard.transaction()?;

        tx.execute(
            "
            UPDATE downloads
            SET filename = ?1, dest_path = ?2, status = 'completed', cookies = NULL, last_error = NULL, updated_at = ?3
            WHERE id = ?4
            ",
            params![filename, dest_path.to_string_lossy().as_ref(), now, download_id],
        )?;

        upsert_segments_tx(&tx, download_id, segments)?;
        tx.commit()?;
        Ok(())
    }

    pub fn load_download(&self, download_id: &str) -> Result<PersistedDownload, CoreError> {
        let guard = self.lock_conn();

        let row_opt = guard
            .query_row(
                "
                SELECT id, url, final_url, filename, dest_path, part_path,
                       total_size, accept_ranges, etag, last_modified,
                       category, referer, user_agent, cookies,
                       expected_checksum, last_error, status, created_at, updated_at
                FROM downloads
                WHERE id = ?1
                ",
                params![download_id],
                DownloadRowRecord::from_row,
            )
            .optional()?;

        let Some(rec) = row_opt else {
            return Err(CoreError::DownloadNotFound(download_id.to_string()));
        };

        let mut stmt = guard.prepare(
            "
            SELECT segment_id, start_byte, written_byte, end_byte, completed
            FROM segments
            WHERE download_id = ?1
            ORDER BY segment_id ASC
            ",
        )?;

        let rows = stmt.query_map(params![download_id], |row| {
            let segment_id: i64 = row.get(0)?;
            let start_byte: i64 = row.get(1)?;
            let written_byte: i64 = row.get(2)?;
            let end_byte: i64 = row.get(3)?;
            let completed: i64 = row.get(4)?;
            Ok(SegmentSnapshot {
                segment_id: segment_id.max(0) as u32,
                start_byte: start_byte.max(0) as u64,
                written_byte: written_byte.max(0) as u64,
                end_byte: end_byte.max(0) as u64,
                completed: completed != 0,
            })
        })?;

        let mut segments = Vec::new();
        for item in rows {
            segments.push(item?);
        }

        rec.into_persisted(segments)
    }

    pub fn list_downloads(&self) -> Result<Vec<PersistedDownload>, CoreError> {
        let guard = self.lock_conn();

        let mut dl_stmt = guard.prepare(
            "
            SELECT id, url, final_url, filename, dest_path, part_path,
                   total_size, accept_ranges, etag, last_modified,
                   category, referer, user_agent, cookies,
                   expected_checksum, last_error, status, created_at, updated_at
            FROM downloads
            ORDER BY created_at DESC, id ASC
            ",
        )?;
        let dl_rows = dl_stmt.query_map([], DownloadRowRecord::from_row)?;
        let mut records = Vec::new();
        for item in dl_rows {
            records.push(item?);
        }

        let mut seg_stmt = guard.prepare(
            "
            SELECT download_id, segment_id, start_byte, written_byte, end_byte, completed
            FROM segments
            ORDER BY download_id ASC, segment_id ASC
            ",
        )?;
        let seg_rows = seg_stmt.query_map([], |row| {
            let download_id: String = row.get(0)?;
            let segment_id: i64 = row.get(1)?;
            let start_byte: i64 = row.get(2)?;
            let written_byte: i64 = row.get(3)?;
            let end_byte: i64 = row.get(4)?;
            let completed: i64 = row.get(5)?;
            Ok((
                download_id,
                SegmentSnapshot {
                    segment_id: segment_id.max(0) as u32,
                    start_byte: start_byte.max(0) as u64,
                    written_byte: written_byte.max(0) as u64,
                    end_byte: end_byte.max(0) as u64,
                    completed: completed != 0,
                },
            ))
        })?;

        let mut segments_by_id: HashMap<String, Vec<SegmentSnapshot>> = HashMap::new();
        for item in seg_rows {
            let (download_id, seg) = item?;
            segments_by_id.entry(download_id).or_default().push(seg);
        }

        let mut downloads = Vec::with_capacity(records.len());
        for rec in records {
            let segments = segments_by_id.remove(&rec.id).unwrap_or_default();
            downloads.push(rec.into_persisted(segments)?);
        }
        Ok(downloads)
    }

    pub fn list_queued_ids(&self) -> Result<Vec<String>, CoreError> {
        let guard = self.lock_conn();
        let mut stmt = guard.prepare(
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
            let status_raw: Option<String> = tx
                .query_row(
                    "SELECT status FROM downloads WHERE id = ?1",
                    params![download_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(status_raw) = status_raw else {
                return Err(CoreError::DownloadNotFound(download_id.to_string()));
            };
            let status = PersistedStatus::parse(&status_raw)?;
            if !matches!(status, PersistedStatus::Paused | PersistedStatus::Failed) {
                return Err(CoreError::InvalidState(
                    "URL can only be edited when download is paused or failed".to_string(),
                ));
            }
            tx.execute(
                "
                UPDATE downloads
                SET url = ?1, final_url = ?1, etag = NULL, last_modified = NULL, last_error = NULL, updated_at = ?2
                WHERE id = ?3
                ",
                params![trimmed, unix_timestamp_secs(), download_id],
            )?;
            tx.commit()?;
        }
        self.load_download(download_id)
    }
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
        })
    }

    fn into_persisted(
        self,
        segments: Vec<SegmentSnapshot>,
    ) -> Result<PersistedDownload, CoreError> {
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
            segments,
        })
    }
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
    tx.execute(
        "
        INSERT INTO downloads (
            id, url, final_url, filename, dest_path, part_path,
            total_size, accept_ranges, etag, last_modified,
            category, referer, user_agent, cookies,
            expected_checksum, last_error, status,
            created_at, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)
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
            updated_at = excluded.updated_at
        ",
        params![
            record.id,
            record.url,
            record.final_url,
            record.filename,
            record.dest_path.to_string_lossy().as_ref(),
            record.part_path.to_string_lossy().as_ref(),
            record.total_size.map(|v| v as i64),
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
            seg.start_byte as i64,
            seg.written_byte as i64,
            seg.end_byte as i64,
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
    let mut stmt =
        conn.prepare("SELECT dest_path FROM downloads WHERE status != 'completed' AND id != ?1")?;
    let rows = stmt.query_map(params![exclude_id], |row| row.get::<_, String>(0))?;
    let mut reserved = HashSet::new();
    for item in rows {
        reserved.insert(normalize_reserved_key(&item?));
    }
    Ok(reserved)
}

#[derive(Clone, Debug)]
pub struct DownloadEngine {
    settings: Settings,
    client: Client,
    store: CheckpointStore,
    host_limiter: Arc<HostRateLimiter>,
}

impl DownloadEngine {
    pub fn new(settings: Settings, db_path: impl AsRef<Path>) -> Result<Self, CoreError> {
        let client = build_http_client(&settings)?;
        let store = CheckpointStore::open(db_path)?;
        Ok(Self {
            settings,
            client,
            store,
            host_limiter: Arc::new(HostRateLimiter::new()),
        })
    }

    pub fn with_store(settings: Settings, store: CheckpointStore) -> Result<Self, CoreError> {
        let client = build_http_client(&settings)?;
        Ok(Self {
            settings,
            client,
            store,
            host_limiter: Arc::new(HostRateLimiter::new()),
        })
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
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
        let fallback_probe = ProbeResult {
            final_url: spec.url.clone(),
            status_code: 0,
            content_length: None,
            accept_ranges: false,
            etag: None,
            last_modified: None,
            filename: None,
        };
        let p = probe.unwrap_or(&fallback_probe);
        let filename = spec
            .filename
            .as_deref()
            .and_then(sanitize_filename)
            .unwrap_or_else(|| p.suggested_filename());
        let target_dir = match spec.category.as_deref().and_then(sanitize_filename) {
            Some(category) => self.settings.general.download_dir.join(category),
            None => self.settings.general.target_directory_for(&filename),
        };
        let segments = probe.map_or_else(Vec::new, |pr| {
            build_initial_segments(
                pr.content_length,
                pr.accept_ranges,
                self.settings.general.max_connections,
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
            final_url: p.final_url.clone(),
            filename,
            total_size: p.content_length,
            accept_ranges: p.accept_ranges,
            etag: p.etag.clone(),
            last_modified: p.last_modified.clone(),
            category: spec.category.clone(),
            referer: spec.referer.clone(),
            user_agent: spec.user_agent.clone(),
            cookies: spec.cookies.clone(),
            expected_checksum,
            last_error: None,
            status,
            created_at: 0,
            updated_at: 0,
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
        tokio::task::spawn_blocking(move || -> Result<PersistedDownload, CoreError> {
            store.save_new_download_with_unique_dest(&mut record, &target_dir)?;
            Ok(record)
        })
        .await
        .map_err(|err| CoreError::WorkerJoin(err.to_string()))?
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
        validate_download_url(&spec.url)?;
        let expected_checksum = spec
            .checksum
            .as_deref()
            .map(ExpectedChecksum::parse)
            .transpose()?
            .map(|c| c.to_canonical());

        let options = ProbeOptions {
            user_agent: spec.user_agent.clone(),
            referer: spec.referer.clone(),
            cookies: spec.cookies.clone(),
            headers: spec.headers.clone(),
        };
        let probe = probe_url(&self.client, &spec.url, &self.settings, &options).await?;
        if is_cancelled() {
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
        if is_cancelled() {
            let _ = tokio::fs::remove_file(&record.part_path).await;
            return Ok(None);
        }
        let record = self.persist_new_record(record, target_dir).await?;
        let limit_kbps = spec
            .bandwidth_limit_kbps
            .unwrap_or(self.settings.general.bandwidth_limit_kbps);

        Ok(Some(self.spawn_run(record, options, limit_kbps)))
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
        let store_clone = self.store.clone();
        let id_owned = download_id.to_string();
        let mut record = tokio::task::spawn_blocking(move || store_clone.load_download(&id_owned))
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;

        if record.status == PersistedStatus::Completed
            || !record.segments.is_empty()
            || record.total_size.is_some()
        {
            return self
                .resume_download_with_cancel(download_id, override_spec, is_cancelled)
                .await;
        }

        let options = probe_options_for_record(&record, override_spec.as_ref());
        let limit_kbps = override_spec
            .as_ref()
            .and_then(|s| s.bandwidth_limit_kbps)
            .unwrap_or(self.settings.general.bandwidth_limit_kbps);

        let probe = probe_url(&self.client, &record.url, &self.settings, &options).await?;
        if is_cancelled() {
            let _ = tokio::fs::remove_file(&record.part_path).await;
            return Ok(None);
        }
        let mut target_dir = record
            .dest_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(&self.settings.general.download_dir)
            .to_path_buf();
        let probed_filename = probe
            .filename
            .as_deref()
            .and_then(sanitize_filename)
            .filter(|_| is_url_fallback_filename(&record.url, &target_dir, &record.filename));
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
        if is_cancelled() {
            let _ = tokio::fs::remove_file(&record.part_path).await;
            return Ok(None);
        }

        record.final_url = probe.final_url;
        record.total_size = probe.content_length;
        record.accept_ranges = probe.accept_ranges;
        record.etag = probe.etag;
        record.last_modified = probe.last_modified;
        record.last_error = None;
        record.status = PersistedStatus::Downloading;
        record.segments = build_initial_segments(
            record.total_size,
            record.accept_ranges,
            self.settings.general.max_connections,
            self.settings.general.spawn_mode,
        );

        let store_clone = self.store.clone();
        if let Some(new_name) = probed_filename {
            record.filename = new_name;
            let mut record_for_save = record;
            record = tokio::task::spawn_blocking(move || {
                store_clone
                    .save_new_download_with_unique_dest(&mut record_for_save, &target_dir)?;
                Ok::<PersistedDownload, CoreError>(record_for_save)
            })
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;
        } else {
            let record_for_save = record.clone();
            tokio::task::spawn_blocking(move || store_clone.save_download(&record_for_save))
                .await
                .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;
        }

        Ok(Some(self.spawn_run(record, options, limit_kbps)))
    }

    pub async fn download(&self, spec: DownloadTaskSpec) -> Result<DownloadOutcome, CoreError> {
        let (_handle, join_handle) = self.start_download(spec).await?;
        join_handle
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))?
    }

    pub async fn resume_download(
        &self,
        download_id: &str,
        override_spec: Option<DownloadTaskSpec>,
    ) -> Result<
        (
            DownloadHandle,
            tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
        ),
        CoreError,
    > {
        self.resume_download_with_cancel(download_id, override_spec, || false)
            .await?
            .ok_or_else(|| CoreError::InvalidState("download cancelled".to_string()))
    }

    async fn resume_download_with_cancel<F: Fn() -> bool + Send + Sync>(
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
        let store_clone = self.store.clone();
        let id_owned = download_id.to_string();
        let mut record = tokio::task::spawn_blocking(move || store_clone.load_download(&id_owned))
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;

        let options = probe_options_for_record(&record, override_spec.as_ref());

        let limit_kbps = override_spec
            .as_ref()
            .and_then(|s| s.bandwidth_limit_kbps)
            .unwrap_or(self.settings.general.bandwidth_limit_kbps);

        if record.status == PersistedStatus::Completed {
            let total = record.total_size.unwrap_or_else(|| {
                record
                    .segments
                    .iter()
                    .map(|s| s.written_byte.saturating_sub(s.start_byte))
                    .sum()
            });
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
            let handle = DownloadHandle {
                download_id: download_id_arc,
                cancel_tx,
                progress_rx,
                throttle: BandwidthThrottle::new(limit_kbps),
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

        let fresh_probe = probe_url(&self.client, &record.url, &self.settings, &options).await?;
        if is_cancelled() {
            let _ = tokio::fs::remove_file(&record.part_path).await;
            return Ok(None);
        }
        validate_resume_probe(&record, &fresh_probe)?;
        record.final_url = fresh_probe.final_url;

        if !record.accept_ranges {
            let part_path = record.part_path.clone();
            let total_size = fresh_probe.content_length;
            tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
                if let Some(parent) = part_path.parent() {
                    if !parent.as_os_str().is_empty() {
                        ensure_private_dir(parent)?;
                    }
                }
                let file = open_part_file_create(&part_path)?;
                if let Some(size) = total_size {
                    preallocate_part_file(&file, &part_path, size, true)?;
                }
                Ok(())
            })
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;

            record.total_size = fresh_probe.content_length;
            record.segments = build_initial_segments(
                record.total_size,
                false,
                self.settings.general.max_connections,
                self.settings.general.spawn_mode,
            );
        } else {
            let part_path = record.part_path.clone();
            let expected_size = record.total_size;
            tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
                let file = match open_part_file_existing(&part_path, false, true) {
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
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;
        }

        if is_cancelled() {
            let _ = tokio::fs::remove_file(&record.part_path).await;
            return Ok(None);
        }

        record.last_error = None;
        record.status = PersistedStatus::Downloading;
        let store_clone = self.store.clone();
        let record_for_save = record.clone();
        tokio::task::spawn_blocking(move || store_clone.save_download(&record_for_save))
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;

        Ok(Some(self.spawn_run(record, options, limit_kbps)))
    }

    pub async fn resume(&self, download_id: &str) -> Result<DownloadOutcome, CoreError> {
        let (_handle, join_handle) = self.resume_download(download_id, None).await?;
        join_handle
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))?
    }

    fn spawn_run(
        &self,
        record: PersistedDownload,
        options: ProbeOptions,
        limit_kbps: u64,
    ) -> (
        DownloadHandle,
        tokio::task::JoinHandle<Result<DownloadOutcome, CoreError>>,
    ) {
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let initial_downloaded: u64 = record
            .segments
            .iter()
            .map(|s| s.written_byte.saturating_sub(s.start_byte))
            .sum();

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
        let throttle = BandwidthThrottle::new(limit_kbps);

        let handle = DownloadHandle {
            download_id: download_id_arc,
            cancel_tx,
            progress_rx,
            throttle: throttle.clone(),
        };

        let engine = self.clone();
        let join = tokio::spawn(async move {
            engine
                .execute_download(record, options, throttle, cancel_rx, progress_tx)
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
        let _ =
            tokio::task::spawn_blocking(move || store.save_failed_download(&id, &segs, &msg)).await;
        let downloaded: u64 = segments
            .iter()
            .map(|s| s.written_byte.saturating_sub(s.start_byte))
            .sum();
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
        tokio::task::spawn_blocking(move || {
            store.save_segments_and_status(&id, PersistedStatus::Paused, &segs)
        })
        .await
        .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;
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
            Err(err) => Err(self
                .persist_failure(record, segs_backup, progress_tx, err)
                .await),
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
        let (store, id, segs, path_db) = (
            self.store.clone(),
            record.id.clone(),
            done.segments.clone(),
            final_path.clone(),
        );
        tokio::task::spawn_blocking(move || {
            store.save_completed_download(&id, &final_name, &path_db, &segs)
        })
        .await
        .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;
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

    async fn execute_download(
        self,
        record: PersistedDownload,
        options: ProbeOptions,
        throttle: BandwidthThrottle,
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
        let file =
            tokio::task::spawn_blocking(move || open_part_file_existing(&part_path, true, true))
                .await
                .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;
        let shared_file = Arc::new(file);

        let result = if record.accept_ranges && record.total_size.is_some() {
            self.run_segmented(
                &record,
                shared_file.clone(),
                &options,
                throttle,
                cancel_rx.clone(),
                &progress_tx,
            )
            .await
        } else {
            self.run_single_stream(
                &record,
                shared_file.clone(),
                &options,
                throttle,
                cancel_rx.clone(),
                &progress_tx,
            )
            .await
        };

        let file_for_sync = shared_file.clone();
        let sync_res = tokio::task::spawn_blocking(move || file_for_sync.sync_data())
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))?;
        drop(shared_file);

        match result {
            Ok(RunResult::Completed {
                total_bytes,
                segmented,
                peak_connections,
                work_steals,
                segments,
            }) => {
                if let Err(io_err) = sync_res {
                    return Err(self
                        .persist_failure(&record, segments, &progress_tx, CoreError::from(io_err))
                        .await);
                }
                let done = RunCompleted {
                    total_bytes,
                    segmented,
                    peak_connections,
                    work_steals,
                    segments,
                };
                self.verify_and_finalize(&record, done, cancel_rx, &progress_tx)
                    .await
            }
            Ok(RunResult::Paused {
                downloaded_bytes,
                segments,
            }) => {
                if let Err(io_err) = sync_res {
                    return Err(self
                        .persist_failure(&record, segments, &progress_tx, CoreError::from(io_err))
                        .await);
                }
                self.persist_paused(&record, downloaded_bytes, segments, &progress_tx)
                    .await
            }
            Err((err, segments)) => Err(self
                .persist_failure(&record, segments, &progress_tx, err)
                .await),
        }
    }

    async fn run_segmented(
        &self,
        record: &PersistedDownload,
        file: Arc<File>,
        options: &ProbeOptions,
        throttle: BandwidthThrottle,
        cancel_rx: watch::Receiver<bool>,
        progress_tx: &watch::Sender<DownloadProgress>,
    ) -> Result<RunResult, (CoreError, Vec<SegmentSnapshot>)> {
        let total_size = match record.total_size {
            Some(sz) => sz,
            None => {
                return Err((
                    CoreError::InvalidState("segmented download missing total_size".to_string()),
                    record.segments.clone(),
                ));
            }
        };

        let download_id: Arc<str> = Arc::from(record.id.as_str());
        let coordinator = Arc::new(Coordinator::new(
            Arc::clone(&download_id),
            Some(total_size),
            &record.segments,
            progress_tx.clone(),
        ));

        let if_range = record.etag.clone().or_else(|| record.last_modified.clone());

        let max_workers = usize::from(self.settings.general.max_connections).max(1);
        let spawn_mode = self.settings.general.spawn_mode;
        let host_gate = self.host_limiter.gate_for(&record.final_url, max_workers);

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
                        let res = tokio::task::spawn_blocking(move || {
                            store.save_segments_and_status(&id, PersistedStatus::Downloading, &snaps)
                        }).await;
                        if matches!(res, Ok(Ok(()))) {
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
        let initial_workers = match spawn_mode {
            SpawnMode::AllAtOnce => max_workers,
            SpawnMode::OneByOne => 1,
        };

        let worker_shared = Arc::new(WorkerShared {
            client: self.client.clone(),
            settings: self.settings.clone(),
            options: options.clone(),
            origin_url: record.url.clone(),
            url: record.final_url.clone(),
            expected_total_size: Some(total_size),
            expected_etag: record.etag.clone(),
            if_range,
            file,
            coordinator: coordinator.clone(),
            host_gate: Arc::clone(&host_gate),
            throttle,
            stall_timeout: SEGMENT_STALL_TIMEOUT,
        });

        let make_worker_ctx = || WorkerContext {
            shared: Arc::clone(&worker_shared),
            cancel_rx: abort_rx.clone(),
        };

        for _ in 0..initial_workers {
            spawn_segment_worker(&mut workers, make_worker_ctx(), abort_tx.clone());
        }

        let mut first_error: Option<CoreError> = None;

        if spawn_mode == SpawnMode::OneByOne && max_workers > 1 {
            let mut ramp_interval = tokio::time::interval(ONE_BY_ONE_RAMP_INTERVAL);
            ramp_interval.tick().await;

            while !workers.is_empty() {
                if workers.len() < max_workers && !*abort_rx.borrow() && first_error.is_none() {
                    tokio::select! {
                        _ = ramp_interval.tick() => {
                            if coordinator.has_acquirable_work() {
                                spawn_segment_worker(&mut workers, make_worker_ctx(), abort_tx.clone());
                            }
                        }
                        Some(joined) = workers.join_next() => {
                            handle_worker_join(joined, &mut first_error, &abort_tx);
                        }
                    }
                } else if let Some(joined) = workers.join_next().await {
                    handle_worker_join(joined, &mut first_error, &abort_tx);
                }
            }
        } else {
            while let Some(joined) = workers.join_next().await {
                handle_worker_join(joined, &mut first_error, &abort_tx);
            }
        }

        cancel_bridge.abort();
        let _ = ckpt_stop_tx.send(true);
        let _ = checkpoint_task.await;

        let segments = coordinator.snapshot_segments();

        if let Some(err) = first_error {
            return Err((err, segments));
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

        Ok(RunResult::Completed {
            total_bytes: total_size,
            segmented: true,
            peak_connections: coordinator.peak_connections(),
            work_steals: coordinator.work_steals(),
            segments,
        })
    }

    async fn run_single_stream(
        &self,
        record: &PersistedDownload,
        file: Arc<File>,
        options: &ProbeOptions,
        throttle: BandwidthThrottle,
        mut cancel_rx: watch::Receiver<bool>,
        progress_tx: &watch::Sender<DownloadProgress>,
    ) -> Result<RunResult, (CoreError, Vec<SegmentSnapshot>)> {
        let max_cap = usize::from(self.settings.general.max_connections).max(1);
        let host_gate = self.host_limiter.gate_for(&record.final_url, max_cap);
        let mut rate_limit_retries = 0usize;

        let (mut resp, _permit) = loop {
            let Some(permit) = host_gate.acquire(&mut cancel_rx).await else {
                return Ok(RunResult::Paused {
                    downloaded_bytes: 0,
                    segments: vec![single_segment_snapshot(0, record.total_size, false)],
                });
            };

            let req = apply_request_settings(
                self.client.get(&record.final_url),
                &record.url,
                &record.final_url,
                &self.settings,
                options,
            );

            let resp_res = tokio::select! {
                res = req.send() => res,
                _ = wait_for_cancel(&mut cancel_rx) => {
                    return Ok(RunResult::Paused {
                        downloaded_bytes: 0,
                        segments: vec![single_segment_snapshot(0, record.total_size, false)],
                    });
                }
            };

            let resp = match resp_res {
                Ok(r) => r,
                Err(err) => return Err((CoreError::from(err), record.segments.clone())),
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
                total_bytes: record.total_size,
                active_workers: 1,
                segment_count: 1,
                segments: vec![single_segment_snapshot(offset, record.total_size, false)],
                status: PersistedStatus::Downloading,
                verifying: false,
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
                            let snap = single_segment_snapshot(offset, record.total_size, false);
                            return Err((CoreError::from(err), vec![snap]));
                        }
                    }
                }
                _ = wait_for_cancel(&mut cancel_rx) => {
                    match flush_write_buf(&file, &mut write_buf, offset).await {
                        Ok(flushed) => {
                            offset += flushed as u64;
                            let snap = single_segment_snapshot(offset, record.total_size, false);
                            return Ok(RunResult::Paused {
                                downloaded_bytes: offset,
                                segments: vec![snap],
                            });
                        }
                        Err(err) => {
                            let snap = single_segment_snapshot(offset, record.total_size, false);
                            return Err((err, vec![snap]));
                        }
                    }
                }
            };

            let Some(chunk) = chunk_opt else {
                break;
            };

            if chunk.is_empty() {
                continue;
            }

            if let Some(expected) = record.total_size {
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
                match flush_write_buf(&file, &mut write_buf, offset).await {
                    Ok(flushed) => {
                        offset += flushed as u64;
                        let snap = single_segment_snapshot(offset, record.total_size, false);
                        return Ok(RunResult::Paused {
                            downloaded_bytes: offset,
                            segments: vec![snap],
                        });
                    }
                    Err(err) => {
                        let snap = single_segment_snapshot(offset, record.total_size, false);
                        return Err((err, vec![snap]));
                    }
                }
            }

            if !write_buf.is_empty() && write_buf.len() + chunk.len() > WRITE_BUFFER_BYTES {
                match flush_write_buf(&file, &mut write_buf, offset).await {
                    Ok(flushed) => {
                        offset += flushed as u64;
                        host_gate.record_clean_bytes(flushed as u64);
                        publish_single(offset, &mut last_publish, false);
                    }
                    Err(err) => {
                        let snap = single_segment_snapshot(offset, record.total_size, false);
                        return Err((err, vec![snap]));
                    }
                }
            }

            if write_buf.is_empty() && chunk.len() >= WRITE_BUFFER_BYTES {
                let write_len = chunk.len() as u64;
                let write_file = Arc::clone(&file);
                let write_offset = offset;
                let write_res = tokio::task::spawn_blocking(move || {
                    write_all_at(&write_file, &chunk, write_offset)
                })
                .await;

                match write_res {
                    Ok(Ok(())) => {
                        offset += write_len;
                        host_gate.record_clean_bytes(write_len);
                        publish_single(offset, &mut last_publish, false);
                    }
                    Ok(Err(io_err)) => {
                        let snap = single_segment_snapshot(offset, record.total_size, false);
                        return Err((CoreError::from(io_err), vec![snap]));
                    }
                    Err(join_err) => {
                        let snap = single_segment_snapshot(offset, record.total_size, false);
                        return Err((CoreError::WorkerJoin(join_err.to_string()), vec![snap]));
                    }
                }
            } else {
                write_buf.extend_from_slice(&chunk);
                if write_buf.len() >= WRITE_BUFFER_BYTES {
                    match flush_write_buf(&file, &mut write_buf, offset).await {
                        Ok(flushed) => {
                            offset += flushed as u64;
                            host_gate.record_clean_bytes(flushed as u64);
                            publish_single(offset, &mut last_publish, false);
                        }
                        Err(err) => {
                            let snap = single_segment_snapshot(offset, record.total_size, false);
                            return Err((err, vec![snap]));
                        }
                    }
                }
            }
        }

        match flush_write_buf(&file, &mut write_buf, offset).await {
            Ok(flushed) => {
                if flushed > 0 {
                    offset += flushed as u64;
                    host_gate.record_clean_bytes(flushed as u64);
                    publish_single(offset, &mut last_publish, true);
                }
            }
            Err(err) => {
                let snap = single_segment_snapshot(offset, record.total_size, false);
                return Err((err, vec![snap]));
            }
        }

        if let Some(expected) = record.total_size {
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

        Ok(RunResult::Completed {
            total_bytes: offset,
            segmented: false,
            peak_connections: 1,
            work_steals: 0,
            segments: vec![snap],
        })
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
        segment_count: segments.len(),
        segments,
        status,
        verifying,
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
    let res = tokio::task::spawn_blocking(move || -> Result<bool, CoreError> {
        let mut file = open_part_file_existing(&part_path, true, false)?;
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
    .await
    .map_err(|err| CoreError::WorkerJoin(err.to_string()))?;
    bridge.abort();
    res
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
    Completed {
        total_bytes: u64,
        segmented: bool,
        peak_connections: usize,
        work_steals: usize,
        segments: Vec<SegmentSnapshot>,
    },
    Paused {
        downloaded_bytes: u64,
        segments: Vec<SegmentSnapshot>,
    },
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

#[derive(Debug, Clone, Copy)]
struct WorkAssignment {
    segment_id: u32,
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
}

impl Coordinator {
    fn new(
        download_id: Arc<str>,
        total_bytes: Option<u64>,
        initial: &[SegmentSnapshot],
        progress_tx: watch::Sender<DownloadProgress>,
    ) -> Self {
        Self::with_steal_config(
            download_id,
            total_bytes,
            initial,
            progress_tx,
            MIN_STEAL_REMAINING_BYTES,
            STEAL_STALL_IDLE_THRESHOLD,
        )
    }

    fn with_steal_config(
        download_id: Arc<str>,
        total_bytes: Option<u64>,
        initial: &[SegmentSnapshot],
        progress_tx: watch::Sender<DownloadProgress>,
        min_steal_remaining_bytes: u64,
        stall_steal_threshold: Duration,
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
                peak_connections: 0,
                work_steals: 0,
                dirty_gen: 0,
                last_publish: None,
            }),
            progress_tx,
        }
    }

    fn acquire_work(&self) -> Option<WorkAssignment> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();

        if let Some(seg) = guard
            .segments
            .iter_mut()
            .find(|s| s.status == SegmentStatus::Pending && s.written < s.end)
        {
            seg.status = SegmentStatus::Active;
            seg.cursor = seg.written;
            seg.last_activity = now;
            let assignment = WorkAssignment { segment_id: seg.id };
            guard.active_workers += 1;
            guard.peak_connections = guard.peak_connections.max(guard.active_workers);
            self.publish_locked(&mut guard, true);
            return Some(assignment);
        }

        let (idx, midpoint) = guard
            .segments
            .iter()
            .enumerate()
            .filter(|(_, s)| s.status == SegmentStatus::Active)
            .filter_map(|(idx, s)| {
                let remaining = s.end.saturating_sub(s.cursor);
                if remaining < self.min_steal_remaining_bytes {
                    return None;
                }
                let midpoint = (s.cursor + remaining / 2) & !4095u64;
                if midpoint <= s.cursor || midpoint >= s.end {
                    return None;
                }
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

        Some(WorkAssignment { segment_id: new_id })
    }

    fn claim_chunk_write(&self, segment_id: u32, chunk_len: usize) -> ChunkPlan {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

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
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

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

    fn release_segment(&self, segment_id: u32) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(seg) = guard.segments.iter_mut().find(|s| s.id == segment_id) {
            seg.cursor = seg.written;
            if seg.status != SegmentStatus::Completed {
                seg.status = SegmentStatus::Pending;
            }
        }
        guard.active_workers = guard.active_workers.saturating_sub(1);
        self.publish_locked(&mut guard, true);
    }

    fn current_segment_bounds(&self, segment_id: u32) -> Option<(u64, u64)> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .segments
            .iter()
            .find(|s| s.id == segment_id)
            .map(|s| (s.written, s.end))
    }

    fn is_all_complete(&self) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        !guard.segments.is_empty()
            && guard
                .segments
                .iter()
                .all(|s| s.status == SegmentStatus::Completed && s.written >= s.end)
    }

    fn has_acquirable_work(&self) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard
            .segments
            .iter()
            .any(|s| s.status == SegmentStatus::Pending && s.written < s.end)
        {
            return true;
        }
        guard.segments.iter().any(|s| {
            if s.status != SegmentStatus::Active {
                return false;
            }
            let remaining = s.end.saturating_sub(s.cursor);
            if remaining < self.min_steal_remaining_bytes {
                return false;
            }
            let midpoint = (s.cursor + remaining / 2) & !4095u64;
            midpoint > s.cursor && midpoint < s.end
        })
    }

    fn downloaded_bytes(&self) -> u64 {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .segments
            .iter()
            .map(|s| s.written.saturating_sub(s.start))
            .sum()
    }

    fn peak_connections(&self) -> usize {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.peak_connections
    }

    fn work_steals(&self) -> usize {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.work_steals
    }

    fn snapshot_segments(&self) -> Vec<SegmentSnapshot> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        snapshot_segments_locked(&guard)
    }

    fn snapshot_if_dirty(&self, last_persisted_gen: u64) -> Option<(u64, Vec<SegmentSnapshot>)> {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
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
            segment_count: guard.segments.len(),
            segments,
            status: PersistedStatus::Downloading,
            verifying: false,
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
                let port = parsed
                    .port_or_known_default()
                    .unwrap_or(match parsed.scheme() {
                        "http" => 80,
                        "https" => 443,
                        _ => 0,
                    });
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

    fn gate_for(&self, raw_url: &str, max_cap: usize) -> Arc<HostGate> {
        let key = HostKey::from_url(raw_url);
        let clamped_cap = max_cap.clamp(1, usize::from(MAX_CONNECTIONS));
        let mut map = self
            .hosts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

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

#[derive(Debug)]
struct AimdState {
    cwnd: usize,
    max_cap: usize,
    in_flight: usize,
    cooldown_until: Option<Instant>,
    last_decrease_at: Option<Instant>,
    clean_completions: usize,
    clean_bytes_accum: u64,
    consecutive_429s: u32,
    jitter_seq: u64,
}

#[derive(Debug)]
struct HostGate {
    ai_active: AtomicBool,
    state: Mutex<AimdState>,
    notify: Notify,
}

struct HostPermit {
    gate: Arc<HostGate>,
}

impl Drop for HostPermit {
    fn drop(&mut self) {
        {
            let mut guard = self
                .gate
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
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

    fn has_active_cooldown(&self, now: Instant) -> bool {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.cooldown_until.is_some_and(|until| until > now)
    }

    fn update_max_cap(&self, max_cap: usize) {
        let mut notify = false;
        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let cap = max_cap.clamp(1, usize::from(MAX_CONNECTIONS));
            if cap > guard.max_cap {
                guard.max_cap = cap;
                if guard.last_decrease_at.is_none() {
                    guard.cwnd = cap;
                    notify = true;
                } else if guard.cwnd < guard.max_cap {
                    self.ai_active.store(true, Ordering::Release);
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
                let mut guard = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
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
                    return Some(HostPermit {
                        gate: Arc::clone(self),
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

    fn record_rate_limit(&self, retry_after: Option<Duration>) {
        self.record_rate_limit_at(retry_after, Instant::now());
    }

    fn record_rate_limit_at(&self, retry_after: Option<Duration>, now: Instant) {
        {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let within_debounce = guard
                .last_decrease_at
                .is_some_and(|last| now.saturating_duration_since(last) < AIMD_MD_DEBOUNCE);

            let backoff_exp = if within_debounce {
                guard.consecutive_429s.saturating_sub(1)
            } else {
                guard.cwnd = (guard.cwnd / 2).max(1);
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
            self.ai_active.store(true, Ordering::Release);
        }
        self.notify.notify_waiters();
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
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !Self::ai_eligible_locked(&mut guard, now) {
                return;
            }
            let inc = Self::advance_ai_locked(&mut guard);
            if guard.cwnd >= guard.max_cap {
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
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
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
            if guard.cwnd >= guard.max_cap {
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
        if guard.cwnd >= guard.max_cap {
            guard.clean_completions = 0;
            return false;
        }
        guard.clean_completions += 1;
        if guard.clean_completions >= guard.cwnd {
            guard.clean_completions = 0;
            guard.cwnd = (guard.cwnd + 1).min(guard.max_cap);
            return true;
        }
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
    if_range: Option<String>,
    file: Arc<File>,
    coordinator: Arc<Coordinator>,
    host_gate: Arc<HostGate>,
    throttle: BandwidthThrottle,
    stall_timeout: Duration,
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

        loop {
            if *ctx.cancel_rx.borrow() || ctx.shared.coordinator.is_all_complete() {
                return Ok(());
            }

            let Some(permit) = ctx.shared.host_gate.acquire(&mut ctx.cancel_rx).await else {
                return Ok(());
            };

            let Some(assignment) = ctx.shared.coordinator.acquire_work() else {
                drop(permit);
                return Ok(());
            };

            let outcome = download_segment_loop(&mut ctx, assignment, &mut write_buf).await;
            ctx.shared
                .coordinator
                .release_segment(assignment.segment_id);

            match outcome {
                Ok(SegmentOutcome::Finished) => {
                    rate_limit_retries = 0;
                    ctx.shared.host_gate.record_clean_completion();
                    drop(permit);
                    if ctx.shared.coordinator.is_all_complete() {
                        let _ = abort_tx.send(true);
                        return Ok(());
                    }
                }
                Ok(SegmentOutcome::RateLimited { retry_after }) => {
                    drop(permit);
                    rate_limit_retries += 1;
                    if rate_limit_retries > MAX_RATE_LIMIT_RETRIES {
                        return Err(CoreError::RateLimited {
                            url: ctx.shared.url.clone(),
                            retry_after,
                            reason: format!("exceeded {MAX_RATE_LIMIT_RETRIES} rate-limit retries"),
                        });
                    }
                }
                Ok(SegmentOutcome::Paused) => {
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
    RateLimited { retry_after: Option<Duration> },
}

enum ChunkLoopStop {
    Completed,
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
    if err.is_timeout() || err.is_connect() || err.is_body() {
        return true;
    }

    let mut source = std::error::Error::source(err);
    while let Some(cause) = source {
        if let Some(req_err) = cause.downcast_ref::<reqwest::Error>() {
            if req_err.is_timeout() || req_err.is_connect() || req_err.is_body() {
                return true;
            }
        }
        source = cause.source();
    }
    false
}

async fn download_segment_loop(
    ctx: &mut WorkerContext,
    assignment: WorkAssignment,
    write_buf: &mut Vec<u8>,
) -> Result<SegmentOutcome, CoreError> {
    write_buf.clear();
    let mut retries = 0usize;

    loop {
        if *ctx.cancel_rx.borrow() {
            return Ok(SegmentOutcome::Paused);
        }

        let Some((written, end)) = ctx
            .shared
            .coordinator
            .current_segment_bounds(assignment.segment_id)
        else {
            return Ok(SegmentOutcome::Finished);
        };

        if written >= end {
            return Ok(SegmentOutcome::Finished);
        }

        let range_header = format!("bytes={written}-{}", end - 1);
        let mut req = apply_request_settings(
            ctx.shared
                .client
                .get(&ctx.shared.url)
                .header(RANGE, range_header),
            &ctx.shared.origin_url,
            &ctx.shared.url,
            &ctx.shared.settings,
            &ctx.shared.options,
        );
        if let Some(ref validator) = ctx.shared.if_range {
            req = req.header(IF_RANGE, validator);
        }

        let resp = tokio::select! {
            res = tokio::time::timeout(ctx.shared.stall_timeout, req.send()) => {
                match res {
                    Ok(Ok(r)) => r,
                    Ok(Err(err)) if is_retryable_http_error(&err) => {
                        retries += 1;
                        if retries > MAX_SEGMENT_RETRIES {
                            return Err(CoreError::from(err));
                        }
                        continue;
                    }
                    Ok(Err(err)) => return Err(CoreError::from(err)),
                    Err(_elapsed) => {
                        retries += 1;
                        if retries > MAX_SEGMENT_RETRIES {
                            return Err(CoreError::InvalidState(format!(
                                "segment {} timed out connecting after {} retries",
                                assignment.segment_id, MAX_SEGMENT_RETRIES
                            )));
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
            ctx.shared.host_gate.record_rate_limit(retry_after);
            return Ok(SegmentOutcome::RateLimited { retry_after });
        }

        if status == StatusCode::OK {
            let actual = resp
                .headers()
                .get(ETAG)
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned);
            return Err(CoreError::ValidatorMismatch {
                expected: ctx
                    .shared
                    .if_range
                    .clone()
                    .unwrap_or_else(|| "206 Partial Content".to_string()),
                actual,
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
        let (cr_start, _cr_end, cr_total) =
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
        }

        let mut resp = resp;
        let mut buf_offset: Option<u64> = None;
        let mut remaining = end.saturating_sub(written);

        let stop = loop {
            if *ctx.cancel_rx.borrow() {
                flush_segment_buf(ctx, assignment.segment_id, write_buf, &mut buf_offset).await?;
                return Ok(SegmentOutcome::Paused);
            }

            if remaining == 0 {
                break ChunkLoopStop::Completed;
            }

            let chunk_opt = tokio::select! {
                res = tokio::time::timeout(ctx.shared.stall_timeout, resp.chunk()) => {
                    match res {
                        Ok(Ok(opt)) => opt,
                        Ok(Err(err)) if is_retryable_http_error(&err) => {
                            break ChunkLoopStop::RetryableHttp(err);
                        }
                        Ok(Err(err)) => {
                            break ChunkLoopStop::FatalHttp(err);
                        }
                        Err(_elapsed) => {
                            break ChunkLoopStop::StallTimeout;
                        }
                    }
                }
                _ = wait_for_cancel(&mut ctx.cancel_rx) => {
                    flush_segment_buf(ctx, assignment.segment_id, write_buf, &mut buf_offset)
                        .await?;
                    return Ok(SegmentOutcome::Paused);
                }
            };

            let Some(chunk) = chunk_opt else {
                break ChunkLoopStop::Eof;
            };

            if chunk.is_empty() {
                continue;
            }

            let est_len = (chunk.len() as u64).min(remaining) as usize;
            if !ctx
                .shared
                .throttle
                .acquire_or_cancel(est_len, &ctx.cancel_rx)
                .await
            {
                flush_segment_buf(ctx, assignment.segment_id, write_buf, &mut buf_offset).await?;
                return Ok(SegmentOutcome::Paused);
            }

            match ctx
                .shared
                .coordinator
                .claim_chunk_write(assignment.segment_id, chunk.len())
            {
                ChunkPlan::Done => {
                    break ChunkLoopStop::Completed;
                }
                ChunkPlan::Write {
                    offset,
                    len,
                    remaining_after,
                } => {
                    remaining = remaining_after;
                    if !write_buf.is_empty()
                        && (write_buf.len() + len > WRITE_BUFFER_BYTES
                            || buf_offset.map(|b| b + write_buf.len() as u64) != Some(offset))
                        && flush_segment_buf(ctx, assignment.segment_id, write_buf, &mut buf_offset)
                            .await?
                    {
                        break ChunkLoopStop::Completed;
                    }

                    if write_buf.is_empty() && len >= WRITE_BUFFER_BYTES {
                        let file = Arc::clone(&ctx.shared.file);
                        let data: Bytes = chunk;
                        tokio::task::spawn_blocking(move || {
                            write_all_at(&file, &data[..len], offset)
                        })
                        .await
                        .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;

                        let finished = ctx
                            .shared
                            .coordinator
                            .commit_chunk_write(assignment.segment_id, len);
                        ctx.shared.host_gate.record_clean_bytes(len as u64);
                        if finished {
                            break ChunkLoopStop::Completed;
                        }
                    } else {
                        if write_buf.is_empty() {
                            buf_offset = Some(offset);
                        }
                        write_buf.extend_from_slice(&chunk[..len]);
                        if (write_buf.len() >= WRITE_BUFFER_BYTES
                            || remaining == 0
                            || len < chunk.len())
                            && flush_segment_buf(
                                ctx,
                                assignment.segment_id,
                                write_buf,
                                &mut buf_offset,
                            )
                            .await?
                        {
                            break ChunkLoopStop::Completed;
                        }
                    }
                }
            }
        };

        let flushed_complete =
            flush_segment_buf(ctx, assignment.segment_id, write_buf, &mut buf_offset).await?;

        if flushed_complete || matches!(stop, ChunkLoopStop::Completed) {
            return Ok(SegmentOutcome::Finished);
        }

        if let Some((now_written, now_end)) = ctx
            .shared
            .coordinator
            .current_segment_bounds(assignment.segment_id)
        {
            if now_written >= now_end {
                return Ok(SegmentOutcome::Finished);
            }
        }

        match stop {
            ChunkLoopStop::FatalHttp(err) => return Err(CoreError::from(err)),
            ChunkLoopStop::RetryableHttp(err) => {
                retries += 1;
                if retries > MAX_SEGMENT_RETRIES {
                    return Err(CoreError::from(err));
                }
            }
            ChunkLoopStop::StallTimeout => {
                retries += 1;
                if retries > MAX_SEGMENT_RETRIES {
                    return Err(CoreError::InvalidState(format!(
                        "segment {} stalled after {} retries",
                        assignment.segment_id, MAX_SEGMENT_RETRIES
                    )));
                }
            }
            ChunkLoopStop::Eof => {
                retries += 1;
                if retries > MAX_SEGMENT_RETRIES {
                    return Err(CoreError::InvalidState(format!(
                        "segment {} terminated prematurely after {} retries",
                        assignment.segment_id, MAX_SEGMENT_RETRIES
                    )));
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
    let budget = WINDOWS_SAFE_PATH_UNITS
        .saturating_sub(dir_units.saturating_add(1))
        .saturating_sub(COLLISION_SUFFIX_RESERVE);
    if budget >= 16 && filename.encode_utf16().count() > budget {
        return cap_filename_bytes_to(filename, budget);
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
    let fallback = ProbeResult {
        final_url: url.to_string(),
        status_code: 0,
        content_length: None,
        accept_ranges: false,
        etag: None,
        last_modified: None,
        filename: None,
    }
    .suggested_filename();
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
    for n in 0..MAX_COLLISION_ATTEMPTS {
        let name = if n == 0 {
            fitted.clone()
        } else {
            numbered_filename(&fitted, n)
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

    tokio::task::spawn_blocking(move || -> Result<(String, PathBuf), CoreError> {
        let target_dir = dest_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        std::fs::create_dir_all(&target_dir)?;

        let mtime = last_modified
            .as_deref()
            .and_then(|lm| httpdate::parse_http_date(lm).ok());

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

        const MAX_COLLISION_ATTEMPTS: usize = 10_000;
        for n in 0..MAX_COLLISION_ATTEMPTS {
            let candidate_name = if n == 0 {
                fitted_base.clone()
            } else {
                numbered_filename(&fitted_base, n)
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
                    remove_part_file_with_retry(&part_path)?;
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
                    remove_part_file_with_retry(&part_path)?;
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
    .map_err(|err| CoreError::WorkerJoin(err.to_string()))?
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

async fn prepare_part_file_async(
    temp_dir: PathBuf,
    target_dir: PathBuf,
    part_path: PathBuf,
    total_size: Option<u64>,
) -> Result<(), CoreError> {
    tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
        ensure_private_dir(&temp_dir)?;
        std::fs::create_dir_all(&target_dir)?;
        let file = open_part_file_create(&part_path)?;
        if let Some(size) = total_size {
            preallocate_part_file(&file, &part_path, size, true)?;
        }
        Ok(())
    })
    .await
    .map_err(|err| CoreError::WorkerJoin(err.to_string()))?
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
        let (tx, mut rx) = watch::channel(DownloadProgress {
            download_id: "dl-throttle-pub".into(),
            downloaded_bytes: 0,
            total_bytes: Some(1024 * 1024),
            active_workers: 0,
            segment_count: 1,
            segments: initial.clone(),
            status: PersistedStatus::Downloading,
            verifying: false,
        });
        let coord = Coordinator::new("dl-throttle-pub".into(), Some(1024 * 1024), &initial, tx);

        let work = coord.acquire_work().unwrap();
        assert!(rx.has_changed().unwrap());
        let _ = rx.borrow_and_update();

        assert!(!coord.commit_chunk_write(work.segment_id, 4096));
        assert!(
            !rx.has_changed().unwrap(),
            "routine commit within 50ms of previous publish should be throttled"
        );

        assert!(coord.commit_chunk_write(work.segment_id, 1024 * 1024 - 4096));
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
        let (tx, _rx) = watch::channel(DownloadProgress {
            download_id: "dl-claim".into(),
            downloaded_bytes: 0,
            total_bytes: Some(64 * 1024),
            active_workers: 0,
            segment_count: 1,
            segments: initial.clone(),
            status: PersistedStatus::Downloading,
            verifying: false,
        });
        let coord = Coordinator::new("dl-claim".into(), Some(64 * 1024), &initial, tx);
        let work = coord.acquire_work().unwrap();

        match coord.claim_chunk_write(work.segment_id, 64 * 1024) {
            ChunkPlan::Write {
                offset: 0,
                len: 65536,
                remaining_after: 0,
            } => {}
            _ => panic!("expected full write plan"),
        }

        assert!(matches!(
            coord.claim_chunk_write(work.segment_id, 1024),
            ChunkPlan::Done
        ));
        assert!(
            !coord.is_all_complete(),
            "claim_chunk_write must not mark segment Completed before pwrite commits"
        );
        assert!(!coord.snapshot_segments()[0].completed);

        assert!(coord.commit_chunk_write(work.segment_id, 64 * 1024));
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
        let (tx1, _rx1) = watch::channel(DownloadProgress {
            download_id: "dl-small".into(),
            downloaded_bytes: 0,
            total_bytes: Some(1536 * 1024),
            active_workers: 0,
            segment_count: 1,
            segments: small.clone(),
            status: PersistedStatus::Downloading,
            verifying: false,
        });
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
        let (tx2, _rx2) = watch::channel(DownloadProgress {
            download_id: "dl-large".into(),
            downloaded_bytes: 0,
            total_bytes: Some(5 * 1024 * 1024),
            active_workers: 0,
            segment_count: 1,
            segments: large.clone(),
            status: PersistedStatus::Downloading,
            verifying: false,
        });
        let coord2 = Coordinator::new("dl-large".into(), Some(5 * 1024 * 1024), &large, tx2);
        let w0 = coord2.acquire_work().unwrap();
        let _ = coord2.claim_chunk_write(w0.segment_id, 1234);

        let stolen = coord2
            .acquire_work()
            .expect("expected 5 MiB segment to be stolen");
        let snaps = coord2.snapshot_segments();
        let stolen_seg = snaps
            .iter()
            .find(|s| s.segment_id == stolen.segment_id)
            .unwrap();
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
        let (tx, _rx) = watch::channel(DownloadProgress {
            download_id: "dl-dirty".into(),
            downloaded_bytes: 0,
            total_bytes: Some(4 * 1024 * 1024),
            active_workers: 0,
            segment_count: 1,
            segments: initial.clone(),
            status: PersistedStatus::Downloading,
            verifying: false,
        });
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

        let _ = coord.claim_chunk_write(w0.segment_id, 4096);
        assert!(!coord.commit_chunk_write(w0.segment_id, 4096));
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
        let (tx, _rx) = watch::channel(DownloadProgress {
            download_id: "dl-stall-prio".into(),
            downloaded_bytes: 0,
            total_bytes: Some(13 * 1024 * 1024 + 512 * 1024),
            active_workers: 0,
            segment_count: 3,
            segments: initial.clone(),
            status: PersistedStatus::Downloading,
            verifying: false,
        });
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
        assert_eq!((w0.segment_id, w1.segment_id, w2.segment_id), (0, 1, 2));

        {
            let mut guard = coord.state.lock().unwrap();
            let now = Instant::now();
            guard.segments[0].last_activity = now;
            guard.segments[1].last_activity = now - Duration::from_secs(3);
            guard.segments[2].last_activity = now - Duration::from_secs(6);
        }

        let steal1 = coord.acquire_work().unwrap();
        let snaps = coord.snapshot_segments();
        let s1 = snaps
            .iter()
            .find(|s| s.segment_id == steal1.segment_id)
            .unwrap();
        assert!(
            s1.start_byte > 12 * 1024 * 1024 && s1.end_byte == 13 * 1024 * 1024 + 512 * 1024,
            "expected steal from longest-idle seg 2, got {s1:?}"
        );

        let steal2 = coord.acquire_work().unwrap();
        let snaps = coord.snapshot_segments();
        let s2 = snaps
            .iter()
            .find(|s| s.segment_id == steal2.segment_id)
            .unwrap();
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
        let (tx, _rx) = watch::channel(DownloadProgress {
            download_id: "dl-stall".into(),
            downloaded_bytes: 0,
            total_bytes: Some(total_size as u64),
            active_workers: 0,
            segment_count: 1,
            segments: initial.clone(),
            status: PersistedStatus::Downloading,
            verifying: false,
        });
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
                if_range: Some("\"stall-v1\"".to_string()),
                file,
                coordinator: coord.clone(),
                host_gate: Arc::new(HostGate::new(1)),
                throttle: BandwidthThrottle::unlimited(),
                stall_timeout: Duration::from_millis(150),
            }),
            cancel_rx,
        };
        let mut write_buf = Vec::with_capacity(WRITE_BUFFER_BYTES);

        let outcome = download_segment_loop(&mut ctx, work, &mut write_buf)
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
    fn retry_transient_fs_retries_permission_denied_then_succeeds() {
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
        assert_eq!(out.ok(), Some(42));
        assert_eq!(attempts, 3);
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
}
