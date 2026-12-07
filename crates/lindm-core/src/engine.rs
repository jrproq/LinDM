use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use reqwest::header::{ETAG, IF_RANGE, RANGE};
use reqwest::{Client, StatusCode};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::JoinSet;
use uuid::Uuid;

use crate::config::{Settings, SpawnMode};
use crate::error::CoreError;
use crate::probe::{
    apply_request_settings, build_http_client, probe_url, sanitize_filename, ProbeOptions,
    ProbeResult,
};
use crate::throttle::BandwidthThrottle;
use crate::validate_download_url;

/// Minimum remaining bytes an active segment must have before another worker can split it.
pub const MIN_SPLIT_REMAINING_BYTES: u64 = 512 * 1024;

const CHECKPOINT_INTERVAL: Duration = Duration::from_millis(200);
const ONE_BY_ONE_RAMP_INTERVAL: Duration = Duration::from_millis(25);
const MAX_SEGMENT_RETRIES: usize = 3;

/// Specification for starting a new download task.
#[derive(Debug, Clone, Default)]
pub struct DownloadTaskSpec {
    /// Optional caller-provided identifier (UUID v4 is generated when `None`).
    pub id: Option<String>,
    pub url: String,
    /// Optional explicit destination filename overriding `Content-Disposition` / URL.
    pub filename: Option<String>,
    /// Optional per-request User-Agent (ignored when `settings.general.force_default_ua` is true).
    pub user_agent: Option<String>,
    pub referer: Option<String>,
    /// Optional HTTP `Cookie` header value.
    pub cookies: Option<String>,
    /// Optional extra HTTP request headers.
    pub headers: BTreeMap<String, String>,
    /// Optional category subfolder name under `settings.general.download_dir`.
    pub category: Option<String>,
    /// Optional per-download bandwidth limit in KB/s (`None` uses `settings.general.bandwidth_limit_kbps`).
    pub bandwidth_limit_kbps: Option<u64>,
}

/// Persisted lifecycle state stored in SQLite for a download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedStatus {
    Downloading,
    Paused,
    Completed,
    Failed,
}

impl PersistedStatus {
    fn as_str(self) -> &'static str {
        match self {
            Self::Downloading => "downloading",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    fn parse(raw: &str) -> Result<Self, CoreError> {
        match raw {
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

/// Serializable snapshot of a byte range `[start_byte, end_byte)` and its durable progress.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentSnapshot {
    pub segment_id: u32,
    pub start_byte: u64,
    pub written_byte: u64,
    pub end_byte: u64,
    pub completed: bool,
}

/// Full checkpoint record persisted in SQLite.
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
    pub status: PersistedStatus,
    pub segments: Vec<SegmentSnapshot>,
}

/// Live progress snapshot broadcast via `tokio::sync::watch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadProgress {
    pub download_id: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub active_workers: usize,
    pub segment_count: usize,
    pub segments: Vec<SegmentSnapshot>,
    pub status: PersistedStatus,
}

/// Summary returned when a download finishes and is finalized to disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompletedDownload {
    pub download_id: String,
    pub final_path: PathBuf,
    pub total_bytes: u64,
    pub segmented: bool,
    pub peak_connections: usize,
    pub work_steals: usize,
}

/// Terminal result of a download run (either completed or gracefully paused).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadOutcome {
    Completed(CompletedDownload),
    Paused(DownloadProgress),
}

/// Control handle for an in-flight download task.
#[derive(Clone, Debug)]
pub struct DownloadHandle {
    download_id: String,
    cancel_tx: watch::Sender<bool>,
    progress_rx: watch::Receiver<DownloadProgress>,
    throttle: BandwidthThrottle,
}

impl DownloadHandle {
    /// Returns the unique download identifier.
    pub fn download_id(&self) -> &str {
        &self.download_id
    }

    /// Signals the download workers to pause cleanly and persist exact SQLite checkpoints.
    pub fn pause(&self) {
        let _ = self.cancel_tx.send(true);
    }

    /// Returns the latest observed progress snapshot.
    pub fn progress(&self) -> DownloadProgress {
        self.progress_rx.borrow().clone()
    }

    /// Returns a cloned watch receiver to await progress updates asynchronously.
    pub fn subscribe_progress(&self) -> watch::Receiver<DownloadProgress> {
        self.progress_rx.clone()
    }

    /// Dynamically updates the bandwidth limit in KB/s (`0` = unlimited).
    pub fn set_bandwidth_limit_kbps(&self, limit_kbps: u64) {
        self.throttle.set_limit_kbps(limit_kbps);
    }
}

/// SQLite-backed checkpoint store for download metadata and exact segment byte ranges.
#[derive(Clone, Debug)]
pub struct CheckpointStore {
    conn: Arc<Mutex<Connection>>,
}

impl CheckpointStore {
    /// Opens (or initializes) a SQLite checkpoint database at `db_path`.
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

    /// Opens an in-memory SQLite checkpoint database (useful for tests).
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
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Persists or updates a complete download record and all its segments atomically.
    pub fn save_download(&self, record: &PersistedDownload) -> Result<(), CoreError> {
        let now = unix_timestamp_secs();
        let mut guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let tx = guard.transaction()?;

        tx.execute(
            "
            INSERT INTO downloads (
                id, url, final_url, filename, dest_path, part_path,
                total_size, accept_ranges, etag, last_modified, status,
                created_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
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
                record.status.as_str(),
                now,
                now,
            ],
        )?;

        tx.execute(
            "DELETE FROM segments WHERE download_id = ?1",
            params![record.id],
        )?;

        {
            let mut stmt = tx.prepare(
                "
                INSERT INTO segments (
                    download_id, segment_id, start_byte, written_byte, end_byte, completed
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                ",
            )?;
            for seg in &record.segments {
                stmt.execute(params![
                    record.id,
                    i64::from(seg.segment_id),
                    seg.start_byte as i64,
                    seg.written_byte as i64,
                    seg.end_byte as i64,
                    i64::from(seg.completed),
                ])?;
            }
        }

        tx.commit()?;
        Ok(())
    }

    /// Atomically updates status and segment byte ranges for an existing download.
    pub fn save_segments_and_status(
        &self,
        download_id: &str,
        status: PersistedStatus,
        segments: &[SegmentSnapshot],
    ) -> Result<(), CoreError> {
        let now = unix_timestamp_secs();
        let mut guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let tx = guard.transaction()?;

        tx.execute(
            "UPDATE downloads SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![status.as_str(), now, download_id],
        )?;

        tx.execute(
            "DELETE FROM segments WHERE download_id = ?1",
            params![download_id],
        )?;

        {
            let mut stmt = tx.prepare(
                "
                INSERT INTO segments (
                    download_id, segment_id, start_byte, written_byte, end_byte, completed
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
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
        }

        tx.commit()?;
        Ok(())
    }

    /// Loads a persisted download and its segments from SQLite.
    pub fn load_download(&self, download_id: &str) -> Result<PersistedDownload, CoreError> {
        let guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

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
            status_raw: String,
        }

        let row_opt = guard
            .query_row(
                "
                SELECT id, url, final_url, filename, dest_path, part_path,
                       total_size, accept_ranges, etag, last_modified, status
                FROM downloads
                WHERE id = ?1
                ",
                params![download_id],
                |row| {
                    Ok(DownloadRowRecord {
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
                        status_raw: row.get(10)?,
                    })
                },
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

        Ok(PersistedDownload {
            id: rec.id,
            url: rec.url,
            final_url: rec.final_url,
            filename: rec.filename,
            dest_path: PathBuf::from(rec.dest_path),
            part_path: PathBuf::from(rec.part_path),
            total_size: rec.total_size.map(|v| v.max(0) as u64),
            accept_ranges: rec.accept_ranges != 0,
            etag: rec.etag,
            last_modified: rec.last_modified,
            status: PersistedStatus::parse(&rec.status_raw)?,
            segments,
        })
    }

    /// Lists all persisted downloads ordered by most recently updated first.
    pub fn list_downloads(&self) -> Result<Vec<PersistedDownload>, CoreError> {
        let ids: Vec<String> = {
            let guard = self
                .conn
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut stmt =
                guard.prepare("SELECT id FROM downloads ORDER BY created_at DESC, id ASC")?;
            let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            out
        };

        let mut downloads = Vec::with_capacity(ids.len());
        for id in ids {
            downloads.push(self.load_download(&id)?);
        }
        Ok(downloads)
    }

    /// Deletes a persisted download and its segments from SQLite, returning `true` if removed.
    pub fn delete_download(&self, download_id: &str) -> Result<bool, CoreError> {
        let guard = self
            .conn
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let deleted = guard.execute("DELETE FROM downloads WHERE id = ?1", params![download_id])?;
        Ok(deleted > 0)
    }
}

/// Multi-connection HTTP/HTTPS download engine with dynamic work-stealing, `pwrite` I/O,
/// token-bucket throttling, and SQLite pause/resume persistence.
#[derive(Clone, Debug)]
pub struct DownloadEngine {
    settings: Settings,
    client: Client,
    store: CheckpointStore,
}

impl DownloadEngine {
    /// Constructs a new `DownloadEngine` backed by the SQLite database at `db_path`.
    pub fn new(settings: Settings, db_path: impl AsRef<Path>) -> Result<Self, CoreError> {
        let client = build_http_client(&settings)?;
        let store = CheckpointStore::open(db_path)?;
        Ok(Self {
            settings,
            client,
            store,
        })
    }

    /// Constructs a new `DownloadEngine` using an already opened `CheckpointStore`.
    pub fn with_store(settings: Settings, store: CheckpointStore) -> Result<Self, CoreError> {
        let client = build_http_client(&settings)?;
        Ok(Self {
            settings,
            client,
            store,
        })
    }

    /// Returns the engine settings.
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Returns a reference to the SQLite checkpoint store.
    pub fn store(&self) -> &CheckpointStore {
        &self.store
    }

    /// Probes `spec.url`, initializes the `.part` file and SQLite state, and starts the
    /// download in the background, returning a `DownloadHandle` and completion task handle.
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
        validate_download_url(&spec.url)?;

        let options = ProbeOptions {
            user_agent: spec.user_agent.clone(),
            referer: spec.referer.clone(),
            cookies: spec.cookies.clone(),
            headers: spec.headers.clone(),
        };

        let probe = probe_url(&self.client, &spec.url, &self.settings, &options).await?;

        let download_id = spec
            .id
            .clone()
            .filter(|id| !id.trim().is_empty())
            .unwrap_or_else(|| format!("dl-{}", Uuid::new_v4()));

        let filename = spec
            .filename
            .as_deref()
            .and_then(sanitize_filename)
            .unwrap_or_else(|| probe.suggested_filename());

        let target_dir = match spec.category.as_deref().and_then(sanitize_filename) {
            Some(category) => self.settings.general.download_dir.join(category),
            None => self.settings.general.target_directory_for(&filename),
        };
        let dest_path = target_dir.join(&filename);
        let part_path = self
            .settings
            .general
            .temp_dir
            .join(format!("{download_id}.part"));

        let temp_dir = self.settings.general.temp_dir.clone();
        let target_dir_clone = target_dir.clone();
        let part_path_clone = part_path.clone();
        let total_size = probe.content_length;

        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            std::fs::create_dir_all(&temp_dir)?;
            std::fs::create_dir_all(&target_dir_clone)?;
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .read(true)
                .truncate(true)
                .open(&part_path_clone)?;
            if let Some(size) = total_size {
                file.set_len(size)?;
            }
            Ok(())
        })
        .await
        .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;

        let segments = build_initial_segments(
            total_size,
            probe.accept_ranges,
            self.settings.general.max_connections,
            self.settings.general.spawn_mode,
        );

        let record = PersistedDownload {
            id: download_id.clone(),
            url: spec.url.clone(),
            final_url: probe.final_url.clone(),
            filename,
            dest_path,
            part_path,
            total_size,
            accept_ranges: probe.accept_ranges,
            etag: probe.etag.clone(),
            last_modified: probe.last_modified.clone(),
            status: PersistedStatus::Downloading,
            segments,
        };

        let store_clone = self.store.clone();
        let record_for_save = record.clone();
        tokio::task::spawn_blocking(move || store_clone.save_download(&record_for_save))
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;

        let limit_kbps = spec
            .bandwidth_limit_kbps
            .unwrap_or(self.settings.general.bandwidth_limit_kbps);

        Ok(self.spawn_run(record, options, limit_kbps))
    }

    /// Convenience helper that starts a download and awaits its completion or pause.
    pub async fn download(&self, spec: DownloadTaskSpec) -> Result<DownloadOutcome, CoreError> {
        let (_handle, join_handle) = self.start_download(spec).await?;
        join_handle
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))?
    }

    /// Resumes a previously persisted download by ID from SQLite state, validating `ETag`
    /// and `Last-Modified` before continuing incomplete byte ranges.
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
        let store_clone = self.store.clone();
        let id_owned = download_id.to_string();
        let mut record =
            tokio::task::spawn_blocking(move || store_clone.load_download(&id_owned))
                .await
                .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;

        let options = ProbeOptions {
            user_agent: override_spec.as_ref().and_then(|s| s.user_agent.clone()),
            referer: override_spec.as_ref().and_then(|s| s.referer.clone()),
            cookies: override_spec.as_ref().and_then(|s| s.cookies.clone()),
            headers: override_spec
                .as_ref()
                .map(|s| s.headers.clone())
                .unwrap_or_default(),
        };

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
            let initial_progress = DownloadProgress {
                download_id: record.id.clone(),
                downloaded_bytes: total,
                total_bytes: Some(total),
                active_workers: 0,
                segment_count: record.segments.len(),
                segments: record.segments.clone(),
                status: PersistedStatus::Completed,
            };
            let (_progress_tx, progress_rx) = watch::channel(initial_progress);
            let handle = DownloadHandle {
                download_id: record.id.clone(),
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
            return Ok((handle, join));
        }

        // Re-probe to verify remote ETag / Last-Modified / Content-Length before resuming.
        let fresh_probe =
            probe_url(&self.client, &record.final_url, &self.settings, &options).await?;
        validate_resume_probe(&record, &fresh_probe)?;

        if !record.accept_ranges {
            // Non-range server: restart cleanly from byte 0.
            let part_path = record.part_path.clone();
            let total_size = fresh_probe.content_length;
            tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
                let file = OpenOptions::new()
                    .create(true)
                    .write(true)
                    .read(true)
                    .truncate(true)
                    .open(&part_path)?;
                if let Some(size) = total_size {
                    file.set_len(size)?;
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
            // Ensure existing .part file is still present and matches total_size.
            let part_path = record.part_path.clone();
            let expected_size = record.total_size;
            tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
                if !part_path.exists() {
                    return Err(CoreError::InvalidState(format!(
                        "missing partial file at {}",
                        part_path.display()
                    )));
                }
                if let Some(size) = expected_size {
                    let meta = std::fs::metadata(&part_path)?;
                    if meta.len() < size {
                        let file = OpenOptions::new().write(true).open(&part_path)?;
                        file.set_len(size)?;
                    }
                }
                Ok(())
            })
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;
        }

        record.status = PersistedStatus::Downloading;
        let store_clone = self.store.clone();
        let record_for_save = record.clone();
        tokio::task::spawn_blocking(move || store_clone.save_download(&record_for_save))
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;

        Ok(self.spawn_run(record, options, limit_kbps))
    }

    /// Convenience helper that resumes a download by ID and awaits completion or pause.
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

        let initial_progress = DownloadProgress {
            download_id: record.id.clone(),
            downloaded_bytes: initial_downloaded,
            total_bytes: record.total_size,
            active_workers: 0,
            segment_count: record.segments.len(),
            segments: record.segments.clone(),
            status: PersistedStatus::Downloading,
        };
        let (progress_tx, progress_rx) = watch::channel(initial_progress);
        let throttle = BandwidthThrottle::new(limit_kbps);

        let handle = DownloadHandle {
            download_id: record.id.clone(),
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

    async fn execute_download(
        self,
        record: PersistedDownload,
        options: ProbeOptions,
        throttle: BandwidthThrottle,
        cancel_rx: watch::Receiver<bool>,
        progress_tx: watch::Sender<DownloadProgress>,
    ) -> Result<DownloadOutcome, CoreError> {
        // Fast path for empty 0-byte files.
        if record.total_size == Some(0) {
            finalize_part_file(&record, self.settings.general.preserve_server_mtime).await?;
            let store = self.store.clone();
            let id = record.id.clone();
            let segments = record.segments.clone();
            tokio::task::spawn_blocking(move || {
                store.save_segments_and_status(&id, PersistedStatus::Completed, &segments)
            })
            .await
            .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;

            let done = CompletedDownload {
                download_id: record.id.clone(),
                final_path: record.dest_path.clone(),
                total_bytes: 0,
                segmented: false,
                peak_connections: 0,
                work_steals: 0,
            };
            progress_tx.send_replace(DownloadProgress {
                download_id: record.id,
                downloaded_bytes: 0,
                total_bytes: Some(0),
                active_workers: 0,
                segment_count: 0,
                segments: Vec::new(),
                status: PersistedStatus::Completed,
            });
            return Ok(DownloadOutcome::Completed(done));
        }

        let part_path = record.part_path.clone();
        let file = tokio::task::spawn_blocking(move || {
            OpenOptions::new().read(true).write(true).open(&part_path)
        })
        .await
        .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;
        let shared_file = Arc::new(file);

        let result = if record.accept_ranges && record.total_size.is_some() {
            self.run_segmented(
                &record,
                shared_file.clone(),
                &options,
                throttle,
                cancel_rx,
                &progress_tx,
            )
            .await
        } else {
            self.run_single_stream(
                &record,
                shared_file.clone(),
                &options,
                throttle,
                cancel_rx,
                &progress_tx,
            )
            .await
        };

        // Sync data before closing or finalizing.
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
                sync_res?;
                finalize_part_file(&record, self.settings.general.preserve_server_mtime).await?;

                let store = self.store.clone();
                let id = record.id.clone();
                let segs_for_db = segments.clone();
                tokio::task::spawn_blocking(move || {
                    store.save_segments_and_status(&id, PersistedStatus::Completed, &segs_for_db)
                })
                .await
                .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;

                progress_tx.send_replace(DownloadProgress {
                    download_id: record.id.clone(),
                    downloaded_bytes: total_bytes,
                    total_bytes: Some(total_bytes),
                    active_workers: 0,
                    segment_count: segments.len(),
                    segments,
                    status: PersistedStatus::Completed,
                });

                Ok(DownloadOutcome::Completed(CompletedDownload {
                    download_id: record.id,
                    final_path: record.dest_path,
                    total_bytes,
                    segmented,
                    peak_connections,
                    work_steals,
                }))
            }
            Ok(RunResult::Paused {
                downloaded_bytes,
                segments,
            }) => {
                sync_res?;

                let store = self.store.clone();
                let id = record.id.clone();
                let segs_for_db = segments.clone();
                tokio::task::spawn_blocking(move || {
                    store.save_segments_and_status(&id, PersistedStatus::Paused, &segs_for_db)
                })
                .await
                .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;

                let progress = DownloadProgress {
                    download_id: record.id,
                    downloaded_bytes,
                    total_bytes: record.total_size,
                    active_workers: 0,
                    segment_count: segments.len(),
                    segments,
                    status: PersistedStatus::Paused,
                };
                progress_tx.send_replace(progress.clone());

                Ok(DownloadOutcome::Paused(progress))
            }
            Err((err, segments)) => {
                let store = self.store.clone();
                let id = record.id.clone();
                let segs_for_db = segments.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    store.save_segments_and_status(&id, PersistedStatus::Failed, &segs_for_db)
                })
                .await;

                let downloaded: u64 = segments
                    .iter()
                    .map(|s| s.written_byte.saturating_sub(s.start_byte))
                    .sum();
                progress_tx.send_replace(DownloadProgress {
                    download_id: record.id,
                    downloaded_bytes: downloaded,
                    total_bytes: record.total_size,
                    active_workers: 0,
                    segment_count: segments.len(),
                    segments,
                    status: PersistedStatus::Failed,
                });

                Err(err)
            }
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

        let coordinator = Arc::new(Coordinator::new(
            record.id.clone(),
            Some(total_size),
            &record.segments,
            progress_tx.clone(),
        ));

        let if_range = record
            .etag
            .clone()
            .or_else(|| record.last_modified.clone());

        let max_workers = usize::from(self.settings.general.max_connections).max(1);
        let spawn_mode = self.settings.general.spawn_mode;

        // Periodic background SQLite checkpointer while download is running.
        let (ckpt_stop_tx, mut ckpt_stop_rx) = watch::channel(false);
        let ckpt_coord = coordinator.clone();
        let ckpt_store = self.store.clone();
        let ckpt_id = record.id.clone();
        let checkpoint_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(CHECKPOINT_INTERVAL);
            interval.tick().await;
            loop {
                tokio::select! {
                    _ = interval.tick() => {
                        let snaps = ckpt_coord.snapshot_segments();
                        let store = ckpt_store.clone();
                        let id = ckpt_id.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            store.save_segments_and_status(&id, PersistedStatus::Downloading, &snaps)
                        }).await;
                    }
                    _ = ckpt_stop_rx.changed() => {
                        break;
                    }
                }
            }
        });

        let mut workers = JoinSet::new();
        let initial_workers = match spawn_mode {
            SpawnMode::AllAtOnce => max_workers,
            SpawnMode::OneByOne => 1,
        };

        for _ in 0..initial_workers {
            let Some(assignment) = coordinator.acquire_work() else {
                break;
            };
            spawn_segment_worker(
                &mut workers,
                WorkerContext {
                    client: self.client.clone(),
                    settings: self.settings.clone(),
                    options: options.clone(),
                    url: record.final_url.clone(),
                    expected_etag: record.etag.clone(),
                    if_range: if_range.clone(),
                    file: file.clone(),
                    coordinator: coordinator.clone(),
                    throttle: throttle.clone(),
                    cancel_rx: cancel_rx.clone(),
                },
                assignment,
            );
        }

        let mut first_error: Option<CoreError> = None;

        if spawn_mode == SpawnMode::OneByOne && max_workers > 1 {
            let mut ramp_interval = tokio::time::interval(ONE_BY_ONE_RAMP_INTERVAL);
            ramp_interval.tick().await;

            while !workers.is_empty() {
                if workers.len() < max_workers && !*cancel_rx.borrow() && first_error.is_none() {
                    tokio::select! {
                        _ = ramp_interval.tick() => {
                            if let Some(assignment) = coordinator.acquire_work() {
                                spawn_segment_worker(
                                    &mut workers,
                                    WorkerContext {
                                        client: self.client.clone(),
                                        settings: self.settings.clone(),
                                        options: options.clone(),
                                        url: record.final_url.clone(),
                                        expected_etag: record.etag.clone(),
                                        if_range: if_range.clone(),
                                        file: file.clone(),
                                        coordinator: coordinator.clone(),
                                        throttle: throttle.clone(),
                                        cancel_rx: cancel_rx.clone(),
                                    },
                                    assignment,
                                );
                            }
                        }
                        Some(joined) = workers.join_next() => {
                            handle_worker_join(joined, &mut first_error);
                        }
                    }
                } else if let Some(joined) = workers.join_next().await {
                    handle_worker_join(joined, &mut first_error);
                }
            }
        } else {
            while let Some(joined) = workers.join_next().await {
                handle_worker_join(joined, &mut first_error);
            }
        }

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
        let req = apply_request_settings(
            self.client.get(&record.final_url),
            &record.final_url,
            &self.settings,
            options,
        );

        let resp_res = tokio::select! {
            res = req.send() => res,
            _ = wait_for_cancel(&mut cancel_rx) => {
                return Ok(RunResult::Paused {
                    downloaded_bytes: 0,
                    segments: vec![SegmentSnapshot {
                        segment_id: 0,
                        start_byte: 0,
                        written_byte: 0,
                        end_byte: record.total_size.unwrap_or(0),
                        completed: false,
                    }],
                });
            }
        };

        let mut resp = match resp_res {
            Ok(r) => r,
            Err(err) => return Err((CoreError::from(err), record.segments.clone())),
        };

        if !resp.status().is_success() {
            return Err((
                CoreError::HttpStatus {
                    url: record.final_url.clone(),
                    status: resp.status().as_u16(),
                },
                record.segments.clone(),
            ));
        }

        let mut offset: u64 = 0;

        loop {
            let chunk_opt = tokio::select! {
                res = resp.chunk() => {
                    match res {
                        Ok(opt) => opt,
                        Err(err) => {
                            let snap = single_segment_snapshot(offset, record.total_size, false);
                            return Err((CoreError::from(err), vec![snap]));
                        }
                    }
                }
                _ = wait_for_cancel(&mut cancel_rx) => {
                    let snap = single_segment_snapshot(offset, record.total_size, false);
                    return Ok(RunResult::Paused {
                        downloaded_bytes: offset,
                        segments: vec![snap],
                    });
                }
            };

            let Some(chunk) = chunk_opt else {
                break;
            };

            if chunk.is_empty() {
                continue;
            }

            if !throttle.acquire_or_cancel(chunk.len(), &cancel_rx).await {
                let snap = single_segment_snapshot(offset, record.total_size, false);
                return Ok(RunResult::Paused {
                    downloaded_bytes: offset,
                    segments: vec![snap],
                });
            }

            let write_len = chunk.len() as u64;
            let write_file = file.clone();
            let write_offset = offset;
            let write_res = tokio::task::spawn_blocking(move || {
                write_all_at(&write_file, &chunk, write_offset)
            })
            .await;

            match write_res {
                Ok(Ok(())) => {
                    offset += write_len;
                    progress_tx.send_replace(DownloadProgress {
                        download_id: record.id.clone(),
                        downloaded_bytes: offset,
                        total_bytes: record.total_size,
                        active_workers: 1,
                        segment_count: 1,
                        segments: vec![single_segment_snapshot(offset, record.total_size, false)],
                        status: PersistedStatus::Downloading,
                    });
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

fn single_segment_snapshot(offset: u64, total_size: Option<u64>, completed: bool) -> SegmentSnapshot {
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
}

#[derive(Debug, Clone, Copy)]
struct WorkAssignment {
    segment_id: u32,
}

enum ChunkPlan {
    Done,
    Write { offset: u64, len: usize },
}

struct CoordinatorInner {
    segments: Vec<LiveSegment>,
    next_segment_id: u32,
    active_workers: usize,
    peak_connections: usize,
    work_steals: usize,
}

struct Coordinator {
    download_id: String,
    total_bytes: Option<u64>,
    state: Mutex<CoordinatorInner>,
    progress_tx: watch::Sender<DownloadProgress>,
}

impl Coordinator {
    fn new(
        download_id: String,
        total_bytes: Option<u64>,
        initial: &[SegmentSnapshot],
        progress_tx: watch::Sender<DownloadProgress>,
    ) -> Self {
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
                }
            })
            .collect();

        Self {
            download_id,
            total_bytes,
            state: Mutex::new(CoordinatorInner {
                segments,
                next_segment_id: max_id,
                active_workers: 0,
                peak_connections: 0,
                work_steals: 0,
            }),
            progress_tx,
        }
    }

    fn acquire_work(&self) -> Option<WorkAssignment> {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        // 1. Prefer any Pending incomplete segment.
        if let Some(seg) = guard
            .segments
            .iter_mut()
            .find(|s| s.status == SegmentStatus::Pending && s.written < s.end)
        {
            seg.status = SegmentStatus::Active;
            seg.cursor = seg.written;
            let assignment = WorkAssignment { segment_id: seg.id };
            guard.active_workers += 1;
            guard.peak_connections = guard.peak_connections.max(guard.active_workers);
            self.publish_locked(&guard);
            return Some(assignment);
        }

        // 2. Dynamic work-stealing: split the largest active segment with > 512KB remaining.
        let largest_idx = guard
            .segments
            .iter()
            .enumerate()
            .filter(|(_, s)| s.status == SegmentStatus::Active)
            .map(|(idx, s)| (idx, s.end.saturating_sub(s.cursor)))
            .filter(|(_, remaining)| *remaining > MIN_SPLIT_REMAINING_BYTES)
            .max_by_key(|(_, remaining)| *remaining)
            .map(|(idx, _)| idx);

        let idx = largest_idx?;
        let (midpoint, old_end) = {
            let victim = &mut guard.segments[idx];
            let remaining = victim.end.saturating_sub(victim.cursor);
            let midpoint = victim.cursor + remaining / 2;
            let old_end = victim.end;
            victim.end = midpoint;
            (midpoint, old_end)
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
        });
        guard.work_steals += 1;
        guard.active_workers += 1;
        guard.peak_connections = guard.peak_connections.max(guard.active_workers);
        self.publish_locked(&guard);

        Some(WorkAssignment { segment_id: new_id })
    }

    fn peek_remaining(&self, segment_id: u32) -> u64 {
        let guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard
            .segments
            .iter()
            .find(|s| s.id == segment_id)
            .map(|s| s.end.saturating_sub(s.cursor))
            .unwrap_or(0)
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
            seg.status = SegmentStatus::Completed;
            return ChunkPlan::Done;
        }

        let to_write = (chunk_len as u64).min(allowed) as usize;
        let offset = seg.cursor;
        seg.cursor += to_write as u64;
        ChunkPlan::Write {
            offset,
            len: to_write,
        }
    }

    /// Commits a completed `pwrite` and returns `true` if the segment is now finished.
    fn commit_chunk_write(&self, segment_id: u32, written_len: usize) -> bool {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());

        let mut finished = false;
        if let Some(seg) = guard.segments.iter_mut().find(|s| s.id == segment_id) {
            seg.written += written_len as u64;
            if seg.written >= seg.end {
                seg.written = seg.end;
                seg.cursor = seg.end;
                seg.status = SegmentStatus::Completed;
                finished = true;
            }
        }
        self.publish_locked(&guard);
        finished
    }

    /// Releases a worker's active hold on `segment_id` (marking `Completed` if finished,
    /// otherwise `Pending` with `cursor` rewound to durable `written`).
    fn release_segment(&self, segment_id: u32) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(seg) = guard.segments.iter_mut().find(|s| s.id == segment_id) {
            seg.cursor = seg.written;
            if seg.written >= seg.end {
                seg.status = SegmentStatus::Completed;
            } else {
                seg.status = SegmentStatus::Pending;
            }
        }
        guard.active_workers = guard.active_workers.saturating_sub(1);
        self.publish_locked(&guard);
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
        guard
            .segments
            .iter()
            .map(|s| SegmentSnapshot {
                segment_id: s.id,
                start_byte: s.start,
                written_byte: s.written,
                end_byte: s.end,
                completed: s.status == SegmentStatus::Completed || s.written >= s.end,
            })
            .collect()
    }

    fn publish_locked(&self, guard: &CoordinatorInner) {
        let downloaded: u64 = guard
            .segments
            .iter()
            .map(|s| s.written.saturating_sub(s.start))
            .sum();
        let segments = guard
            .segments
            .iter()
            .map(|s| SegmentSnapshot {
                segment_id: s.id,
                start_byte: s.start,
                written_byte: s.written,
                end_byte: s.end,
                completed: s.status == SegmentStatus::Completed || s.written >= s.end,
            })
            .collect();
        self.progress_tx.send_replace(DownloadProgress {
            download_id: self.download_id.clone(),
            downloaded_bytes: downloaded,
            total_bytes: self.total_bytes,
            active_workers: guard.active_workers,
            segment_count: guard.segments.len(),
            segments,
            status: PersistedStatus::Downloading,
        });
    }
}

struct WorkerContext {
    client: Client,
    settings: Settings,
    options: ProbeOptions,
    url: String,
    expected_etag: Option<String>,
    if_range: Option<String>,
    file: Arc<File>,
    coordinator: Arc<Coordinator>,
    throttle: BandwidthThrottle,
    cancel_rx: watch::Receiver<bool>,
}

fn spawn_segment_worker(
    workers: &mut JoinSet<Result<(), CoreError>>,
    mut ctx: WorkerContext,
    initial: WorkAssignment,
) {
    workers.spawn(async move {
        let mut current = Some(initial);
        while let Some(assignment) = current {
            let outcome = download_segment_loop(&mut ctx, assignment).await;
            ctx.coordinator.release_segment(assignment.segment_id);

            match outcome {
                Ok(SegmentOutcome::Finished) => {
                    if *ctx.cancel_rx.borrow() {
                        return Ok(());
                    }
                    // Work-stealing / claim next pending segment!
                    current = ctx.coordinator.acquire_work();
                }
                Ok(SegmentOutcome::Paused) => {
                    return Ok(());
                }
                Err(err) => {
                    return Err(err);
                }
            }
        }
        Ok(())
    });
}

enum SegmentOutcome {
    Finished,
    Paused,
}

async fn download_segment_loop(
    ctx: &mut WorkerContext,
    assignment: WorkAssignment,
) -> Result<SegmentOutcome, CoreError> {
    let mut retries = 0usize;

    loop {
        if *ctx.cancel_rx.borrow() {
            return Ok(SegmentOutcome::Paused);
        }

        let Some((written, end)) = ctx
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
            ctx.client.get(&ctx.url).header(RANGE, range_header),
            &ctx.url,
            &ctx.settings,
            &ctx.options,
        );
        if let Some(ref validator) = ctx.if_range {
            req = req.header(IF_RANGE, validator);
        }

        let resp = tokio::select! {
            res = req.send() => res?,
            _ = wait_for_cancel(&mut ctx.cancel_rx) => return Ok(SegmentOutcome::Paused),
        };

        let status = resp.status();
        if status == StatusCode::OK {
            // Per RFC 9110, 200 OK in response to Range + If-Range signals validator mismatch
            // or that the server stopped supporting byte ranges.
            let actual = resp
                .headers()
                .get(ETAG)
                .and_then(|v| v.to_str().ok())
                .map(ToOwned::to_owned);
            return Err(CoreError::ValidatorMismatch {
                expected: ctx
                    .if_range
                    .clone()
                    .unwrap_or_else(|| "206 Partial Content".to_string()),
                actual,
            });
        }

        if status != StatusCode::PARTIAL_CONTENT {
            return Err(CoreError::HttpStatus {
                url: ctx.url.clone(),
                status: status.as_u16(),
            });
        }

        if let Some(ref expected) = ctx.expected_etag {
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
        let mut stream_completed = false;

        loop {
            if *ctx.cancel_rx.borrow() {
                return Ok(SegmentOutcome::Paused);
            }

            let remaining = ctx.coordinator.peek_remaining(assignment.segment_id);
            if remaining == 0 {
                stream_completed = true;
                break;
            }

            let chunk_opt = tokio::select! {
                res = resp.chunk() => res?,
                _ = wait_for_cancel(&mut ctx.cancel_rx) => return Ok(SegmentOutcome::Paused),
            };

            let Some(chunk) = chunk_opt else {
                break;
            };

            if chunk.is_empty() {
                continue;
            }

            let est_len = (chunk.len() as u64).min(remaining) as usize;
            if !ctx
                .throttle
                .acquire_or_cancel(est_len, &ctx.cancel_rx)
                .await
            {
                return Ok(SegmentOutcome::Paused);
            }

            match ctx
                .coordinator
                .claim_chunk_write(assignment.segment_id, chunk.len())
            {
                ChunkPlan::Done => {
                    stream_completed = true;
                    break;
                }
                ChunkPlan::Write { offset, len } => {
                    let file = ctx.file.clone();
                    let data: Bytes = chunk;
                    tokio::task::spawn_blocking(move || write_all_at(&file, &data[..len], offset))
                        .await
                        .map_err(|err| CoreError::WorkerJoin(err.to_string()))??;

                    if ctx
                        .coordinator
                        .commit_chunk_write(assignment.segment_id, len)
                    {
                        stream_completed = true;
                        break;
                    }
                }
            }
        }

        if stream_completed {
            return Ok(SegmentOutcome::Finished);
        }

        // Stream closed early before reaching `end`: retry if bytes remain.
        if let Some((now_written, now_end)) = ctx
            .coordinator
            .current_segment_bounds(assignment.segment_id)
        {
            if now_written >= now_end {
                return Ok(SegmentOutcome::Finished);
            }
        }

        retries += 1;
        if retries > MAX_SEGMENT_RETRIES {
            return Err(CoreError::InvalidState(format!(
                "segment {} terminated prematurely after {} retries",
                assignment.segment_id, MAX_SEGMENT_RETRIES
            )));
        }
    }
}

fn handle_worker_join(
    joined: Result<Result<(), CoreError>, tokio::task::JoinError>,
    first_error: &mut Option<CoreError>,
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

    let max_by_size = (size / MIN_SPLIT_REMAINING_BYTES).max(1);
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

fn validate_resume_probe(
    record: &PersistedDownload,
    probe: &ProbeResult,
) -> Result<(), CoreError> {
    if let (Some(saved_size), Some(new_size)) = (record.total_size, probe.content_length) {
        if saved_size != new_size {
            return Err(CoreError::ValidatorMismatch {
                expected: format!("Content-Length {saved_size}"),
                actual: Some(format!("Content-Length {new_size}")),
            });
        }
    }

    if let Some(ref saved_etag) = record.etag {
        if let Some(ref new_etag) = probe.etag {
            if saved_etag != new_etag {
                return Err(CoreError::ValidatorMismatch {
                    expected: saved_etag.clone(),
                    actual: Some(new_etag.clone()),
                });
            }
        }
    } else if let Some(ref saved_lm) = record.last_modified {
        if let Some(ref new_lm) = probe.last_modified {
            if saved_lm != new_lm {
                return Err(CoreError::ValidatorMismatch {
                    expected: saved_lm.clone(),
                    actual: Some(new_lm.clone()),
                });
            }
        }
    }

    Ok(())
}

async fn finalize_part_file(
    record: &PersistedDownload,
    preserve_server_mtime: bool,
) -> Result<(), CoreError> {
    let part_path = record.part_path.clone();
    let dest_path = record.dest_path.clone();
    let last_modified = if preserve_server_mtime {
        record.last_modified.clone()
    } else {
        None
    };

    tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
        if let Some(parent) = dest_path.parent() {
            std::fs::create_dir_all(parent)?;
        }

        if let Some(ref lm) = last_modified {
            if let Ok(mtime) = httpdate::parse_http_date(lm) {
                if let Ok(file) = OpenOptions::new().write(true).open(&part_path) {
                    let _ = file.set_modified(mtime);
                }
            }
        }

        if std::fs::rename(&part_path, &dest_path).is_err() {
            // Cross-device fallback (e.g. /tmp tmpfs -> /home ext4).
            std::fs::copy(&part_path, &dest_path)?;
            std::fs::remove_file(&part_path)?;
            if let Some(ref lm) = last_modified {
                if let Ok(mtime) = httpdate::parse_http_date(lm) {
                    if let Ok(file) = OpenOptions::new().write(true).open(&dest_path) {
                        let _ = file.set_modified(mtime);
                    }
                }
            }
        }

        Ok(())
    })
    .await
    .map_err(|err| CoreError::WorkerJoin(err.to_string()))?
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

#[cfg(not(unix))]
fn write_all_at(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let mut cloned = file.try_clone()?;
    cloned.seek(SeekFrom::Start(offset))?;
    cloned.write_all(buf)
}

fn unix_timestamp_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
