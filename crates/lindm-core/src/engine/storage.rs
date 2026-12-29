use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::{params, Connection, OptionalExtension};

use crate::api::{DownloadOptions, PersistedStatus, SegmentSnapshot};
use crate::config::{ProxyMode, ProxySettings, MAX_CONNECTIONS, MIN_CONNECTIONS};
use crate::error::CoreError;
use crate::probe::same_origin;
use crate::validate_download_url;

use super::recovery::pick_unique_dest_path;
use super::{unix_timestamp_secs, PersistedDownload};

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

    pub(super) fn save_new_download_with_unique_dest(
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

    pub(super) fn reserved_dest_paths(
        &self,
        exclude_id: &str,
    ) -> Result<HashSet<String>, CoreError> {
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
        tx.prepare_cached(sql)?
            .execute(params![status.as_str(), now, download_id])?;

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
        tx.prepare_cached(
            "UPDATE downloads SET status = 'failed', last_error = ?1, updated_at = ?2 WHERE id = ?3",
        )?
        .execute(params![error, unix_timestamp_secs(), download_id])?;
        upsert_segments_tx(&tx, download_id, segments)?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn save_completed_download(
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

        tx.prepare_cached(
            "
            UPDATE downloads
            SET filename = ?1, dest_path = ?2, total_size = COALESCE(total_size, ?3), status = 'completed', cookies = NULL, last_error = NULL, updated_at = ?4
            WHERE id = ?5
            ",
        )?
        .execute(params![
            filename,
            dest_path.to_string_lossy().as_ref(),
            total_size,
            now,
            download_id
        ])?;

        upsert_segments_tx(&tx, download_id, segments)?;
        tx.commit()?;
        Ok(())
    }

    pub fn load_download(&self, download_id: &str) -> Result<PersistedDownload, CoreError> {
        let guard = self.lock_conn();

        let mut dl_stmt = guard.prepare_cached(SQL_SELECT_DOWNLOAD_BY_ID)?;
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

        let mut dl_stmt = guard.prepare_cached(SQL_SELECT_ALL_DOWNLOADS)?;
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

        let mut dl_stmt = guard.prepare_cached(SQL_SELECT_ACTIVE_DOWNLOADS)?;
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

macro_rules! download_select_cols {
    () => {
        "id, url, final_url, filename, dest_path, part_path, \
         total_size, accept_ranges, etag, last_modified, category, referer, user_agent, cookies, \
         expected_checksum, last_error, status, created_at, updated_at, bandwidth_limit_kbps, \
         max_connections, proxy_mode, proxy_host, proxy_port, open_folder_on_complete"
    };
}

const SQL_SELECT_DOWNLOAD_BY_ID: &str = concat!(
    "SELECT ",
    download_select_cols!(),
    " FROM downloads WHERE id = ?1"
);

const SQL_SELECT_ALL_DOWNLOADS: &str = concat!(
    "SELECT ",
    download_select_cols!(),
    " FROM downloads ORDER BY created_at DESC, id ASC"
);

const SQL_SELECT_ACTIVE_DOWNLOADS: &str = concat!(
    "SELECT ",
    download_select_cols!(),
    " FROM downloads WHERE status IN ('downloading', 'queued', 'paused') ORDER BY created_at DESC, id ASC"
);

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

pub(super) fn normalize_reserved_key(path: &str) -> String {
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
