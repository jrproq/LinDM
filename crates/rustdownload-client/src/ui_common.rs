use chrono::{Datelike, Local, TimeZone, Timelike};
use rustdownload_core::{PersistedStatus, SegmentSnapshot};

use crate::{
    DownloadItem, DownloadTableModel, DownloadView, RemoveMode, SortColumn, SortDirection,
};

/// Shared semantic palette hex constants consumed identically by GTK4 Cairo and egui themes.
pub mod palette {
    pub const DARK_CANVAS: u32 = 0x0F_13_1A;
    pub const DARK_PROGRESS_TRACK: u32 = 0x22_29_38;
    pub const DARK_PROGRESS_PAUSED: u32 = 0x90_9E_B2;
    pub const DARK_SUCCESS: u32 = 0x4A_DE_80;
    pub const DARK_SEGMENT_ACTIVE: u32 = 0x60_A5_FA;
    pub const DARK_ACCENT: u32 = 0xF1_89_2D;
    pub const DARK_WARNING: u32 = 0xFB_BF_24;
    pub const DARK_ERROR: u32 = 0xF8_71_71;

    pub const LIGHT_CANVAS: u32 = 0xFF_FF_FF;
    pub const LIGHT_PROGRESS_TRACK: u32 = 0xDC_E2_EC;
    pub const LIGHT_PROGRESS_PAUSED: u32 = 0x5A_67_7A;
    pub const LIGHT_SUCCESS: u32 = 0x13_75_38;
    pub const LIGHT_SEGMENT_ACTIVE: u32 = 0x25_63_EB;
    pub const LIGHT_ACCENT: u32 = 0xB5_4D_04;
    pub const LIGHT_WARNING: u32 = 0x9A_45_06;
    pub const LIGHT_ERROR: u32 = 0xB9_1C_1C;

    pub const fn hex_rgb_u8(hex: u32) -> (u8, u8, u8) {
        (
            ((hex >> 16) & 0xFF) as u8,
            ((hex >> 8) & 0xFF) as u8,
            (hex & 0xFF) as u8,
        )
    }

    pub const fn hex_rgb_f64(hex: u32) -> (f64, f64, f64) {
        let (r, g, b) = hex_rgb_u8(hex);
        (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0)
    }
}

pub const QUEUE_SORT_OPTIONS: [(SortColumn, &str); 5] = [
    (SortColumn::LastTry, "Recent"),
    (SortColumn::FileName, "Name"),
    (SortColumn::Size, "Size"),
    (SortColumn::Status, "Status"),
    (SortColumn::Bandwidth, "Speed"),
];

pub fn sort_option_index(col: SortColumn) -> usize {
    QUEUE_SORT_OPTIONS
        .iter()
        .position(|(c, _)| *c == col)
        .unwrap_or(0)
}

pub fn sort_option_column(idx: usize) -> SortColumn {
    QUEUE_SORT_OPTIONS
        .get(idx)
        .map_or(SortColumn::LastTry, |(c, _)| *c)
}

pub fn sort_option_label(col: SortColumn) -> &'static str {
    QUEUE_SORT_OPTIONS
        .iter()
        .find(|(c, _)| *c == col)
        .map_or("Recent", |(_, lbl)| *lbl)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum QueueFilter {
    #[default]
    All,
    Active,
    Paused,
    Completed,
    Failed,
}

impl QueueFilter {
    pub const ALL: [Self; 5] = [
        Self::All,
        Self::Active,
        Self::Paused,
        Self::Completed,
        Self::Failed,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All Downloads",
            Self::Active => "Active",
            Self::Paused => "Paused",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
        }
    }

    pub fn matches(self, view: &DownloadView) -> bool {
        match self {
            Self::All => true,
            Self::Active => matches!(
                view.item.status,
                PersistedStatus::Downloading | PersistedStatus::Queued
            ),
            Self::Paused => view.item.status == PersistedStatus::Paused,
            Self::Completed => view.item.status == PersistedStatus::Completed,
            Self::Failed => view.item.status == PersistedStatus::Failed,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueueCounts {
    pub all: usize,
    pub active: usize,
    pub paused: usize,
    pub completed: usize,
    pub failed: usize,
}

impl QueueCounts {
    pub fn from_model(model: &DownloadTableModel) -> Self {
        let mut counts = Self::default();
        for view in model.iter() {
            counts.all += 1;
            match view.item.status {
                PersistedStatus::Downloading | PersistedStatus::Queued => counts.active += 1,
                PersistedStatus::Paused => counts.paused += 1,
                PersistedStatus::Completed => counts.completed += 1,
                PersistedStatus::Failed => counts.failed += 1,
            }
        }
        counts
    }

    pub const fn for_filter(self, filter: QueueFilter) -> usize {
        match filter {
            QueueFilter::All => self.all,
            QueueFilter::Active => self.active,
            QueueFilter::Paused => self.paused,
            QueueFilter::Completed => self.completed,
            QueueFilter::Failed => self.failed,
        }
    }
}

pub fn matches_queue_and_search(
    view: &DownloadView,
    filter: QueueFilter,
    query_lower: &str,
) -> bool {
    filter.matches(view) && matches_search(view, query_lower)
}

fn contains_ignore_case(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let h = haystack.as_bytes();
        let n = needle_lower.as_bytes();
        if n.len() > h.len() {
            return false;
        }
        let first_lo = n[0].to_ascii_lowercase();
        let first_hi = first_lo.to_ascii_uppercase();
        let limit = h.len() - n.len();
        let mut i = 0;
        while i <= limit {
            let b = h[i];
            if (b == first_lo || b == first_hi) && h[i..i + n.len()].eq_ignore_ascii_case(n) {
                return true;
            }
            i += 1;
        }
        return false;
    }
    haystack.to_lowercase().contains(needle_lower)
}

pub fn matches_search(view: &DownloadView, query_lower: &str) -> bool {
    query_lower.is_empty()
        || contains_ignore_case(&view.item.filename, query_lower)
        || contains_ignore_case(&view.item.url, query_lower)
}

pub fn count_label(base: &str, count: usize, total: usize) -> String {
    if total > 1 && count > 0 {
        format!("{base} ({count})")
    } else {
        base.to_string()
    }
}

pub fn format_batch_status(verb: &str, ok: usize, failed: usize, suffix: &str) -> String {
    let noun = if ok == 1 { "download" } else { "downloads" };
    match (ok, failed) {
        (0, f) => format!("{verb} failed ({f} failed)"),
        (n, 0) => format!("{verb} {n} {noun}{suffix}"),
        (n, f) => format!("{verb} {n} {noun}{suffix} ({f} failed)"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    DiskImage,
    Archive,
    Video,
    Audio,
    Image,
    Document,
    Executable,
    Generic,
}

pub fn classify_filename(filename: &str) -> FileKind {
    let Some((_, ext)) = filename.rsplit_once('.') else {
        return FileKind::Generic;
    };
    if ext.eq_ignore_ascii_case("iso")
        || ext.eq_ignore_ascii_case("img")
        || ext.eq_ignore_ascii_case("dmg")
    {
        FileKind::DiskImage
    } else if ext.eq_ignore_ascii_case("zip")
        || ext.eq_ignore_ascii_case("tar")
        || ext.eq_ignore_ascii_case("gz")
        || ext.eq_ignore_ascii_case("xz")
        || ext.eq_ignore_ascii_case("bz2")
        || ext.eq_ignore_ascii_case("zst")
        || ext.eq_ignore_ascii_case("7z")
        || ext.eq_ignore_ascii_case("rar")
        || ext.eq_ignore_ascii_case("deb")
        || ext.eq_ignore_ascii_case("rpm")
    {
        FileKind::Archive
    } else if ext.eq_ignore_ascii_case("mp4")
        || ext.eq_ignore_ascii_case("mkv")
        || ext.eq_ignore_ascii_case("webm")
        || ext.eq_ignore_ascii_case("mov")
        || ext.eq_ignore_ascii_case("avi")
    {
        FileKind::Video
    } else if ext.eq_ignore_ascii_case("mp3")
        || ext.eq_ignore_ascii_case("flac")
        || ext.eq_ignore_ascii_case("wav")
        || ext.eq_ignore_ascii_case("ogg")
        || ext.eq_ignore_ascii_case("m4a")
    {
        FileKind::Audio
    } else if ext.eq_ignore_ascii_case("png")
        || ext.eq_ignore_ascii_case("jpg")
        || ext.eq_ignore_ascii_case("jpeg")
        || ext.eq_ignore_ascii_case("webp")
        || ext.eq_ignore_ascii_case("svg")
        || ext.eq_ignore_ascii_case("gif")
    {
        FileKind::Image
    } else if ext.eq_ignore_ascii_case("pdf")
        || ext.eq_ignore_ascii_case("doc")
        || ext.eq_ignore_ascii_case("docx")
        || ext.eq_ignore_ascii_case("odt")
        || ext.eq_ignore_ascii_case("epub")
    {
        FileKind::Document
    } else if ext.eq_ignore_ascii_case("exe")
        || ext.eq_ignore_ascii_case("msi")
        || ext.eq_ignore_ascii_case("appimage")
        || ext.eq_ignore_ascii_case("bin")
        || ext.eq_ignore_ascii_case("sh")
    {
        FileKind::Executable
    } else {
        FileKind::Generic
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SegmentBarSlice {
    pub start_frac: f64,
    pub span_frac: f64,
    pub fill_frac: f64,
    pub completed: bool,
}

pub fn segment_bar_slices(
    segs: &[SegmentSnapshot],
    total_bytes: Option<u64>,
) -> Vec<SegmentBarSlice> {
    if segs.is_empty() || total_bytes == Some(0) {
        return Vec::new();
    }
    let Some(total) = total_bytes
        .filter(|&t| t > 0)
        .or_else(|| segs.iter().map(|s| s.end_byte).max().filter(|&m| m > 0))
    else {
        return Vec::new();
    };
    let total_f = total as f64;
    let mut slices: Vec<SegmentBarSlice> = segs
        .iter()
        .filter(|seg| seg.end_byte > seg.start_byte)
        .map(|seg| {
            let start_frac = (seg.start_byte as f64 / total_f).clamp(0.0, 1.0);
            let span_frac = ((seg.end_byte - seg.start_byte) as f64 / total_f)
                .clamp(0.0, (1.0 - start_frac).max(0.0));
            let fill_frac = (span_frac * segment_fraction(seg)).clamp(0.0, span_frac);
            SegmentBarSlice {
                start_frac,
                span_frac,
                fill_frac,
                completed: seg.completed,
            }
        })
        .collect();
    slices.sort_by(|a, b| a.start_frac.total_cmp(&b.start_frac));
    slices
}

pub fn segment_fraction(seg: &SegmentSnapshot) -> f64 {
    if seg.completed {
        return 1.0;
    }
    let span = seg.end_byte.saturating_sub(seg.start_byte);
    if span == 0 {
        return 0.0;
    }
    let done = seg.written_byte.saturating_sub(seg.start_byte);
    (done as f64 / span as f64).clamp(0.0, 1.0)
}

pub fn progress_window_determinate_fraction(view: &DownloadView) -> Option<f64> {
    if view.verifying {
        return None;
    }
    if view.item.total_bytes.is_none_or(|t| t == 0) {
        return None;
    }
    view.progress_fraction()
}

fn format_bytes_with(bytes: u64, sub_gb_decimals: usize) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.2} GB", b / GB)
    } else if b >= MB {
        format!("{:.*} MB", sub_gb_decimals, b / MB)
    } else if b >= KB {
        format!("{:.*} KB", sub_gb_decimals, b / KB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_bytes(bytes: u64) -> String {
    format_bytes_with(bytes, 1)
}

pub fn format_bytes_precise(bytes: u64) -> String {
    format_bytes_with(bytes, 2)
}

pub fn format_with_commas(value: u64) -> String {
    let digits = value.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out.chars().rev().collect()
}

pub fn format_exact_bytes(bytes: u64) -> String {
    format!(
        "{} bytes ({})",
        format_with_commas(bytes),
        format_bytes_precise(bytes)
    )
}

pub fn sanitize_progress_fraction(frac: f64) -> Option<f64> {
    frac.is_finite().then(|| frac.clamp(0.0, 1.0))
}

pub fn format_speed(bps: u64) -> String {
    if bps == 0 {
        "-".to_string()
    } else {
        format!("{}/s", format_bytes(bps))
    }
}

pub fn format_speed_precise(bps: u64) -> String {
    if bps == 0 {
        "-".to_string()
    } else {
        format!("{}/s", format_bytes_precise(bps))
    }
}

pub fn format_eta_verbose(eta_seconds: Option<u64>) -> String {
    let Some(secs) = eta_seconds else {
        return "-".to_string();
    };
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rem = secs % 60;
    if hours > 0 {
        format!("{hours} hr {mins} min")
    } else if mins > 0 {
        format!("{mins} min {rem} sec")
    } else {
        format!("{rem} sec")
    }
}

pub fn format_progress_window_title(view: &DownloadView) -> String {
    match view.progress_fraction() {
        Some(frac) => format!(
            "{:.0}% {}",
            (frac * 100.0).clamp(0.0, 100.0),
            view.item.filename
        ),
        None => view.item.filename.clone(),
    }
}

fn civil_datetime_from_unix(unix_secs: i64) -> (i64, u64, u64, i64, i64, i64) {
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    (year, m, d, hour, minute, second)
}

pub fn format_timestamp_utc(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return "-".to_string();
    }
    let (year, m, d, hour, minute, second) = civil_datetime_from_unix(unix_secs);
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02}:{second:02} UTC")
}

pub fn format_timestamp_local(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return "-".to_string();
    }
    if let Some(dt) = Local.timestamp_opt(unix_secs, 0).earliest() {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        )
    } else {
        format_timestamp_utc(unix_secs)
    }
}

fn cmp_case_insensitive(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        for (&ba, &bb) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
            match ba.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase()) {
                std::cmp::Ordering::Equal => continue,
                ord => return ord,
            }
        }
        return a.len().cmp(&b.len()).then_with(|| a.cmp(b));
    }
    let mut ia = a.chars().flat_map(char::to_lowercase);
    let mut ib = b.chars().flat_map(char::to_lowercase);
    loop {
        match (ia.next(), ib.next()) {
            (Some(ca), Some(cb)) => match ca.cmp(&cb) {
                std::cmp::Ordering::Equal => continue,
                ord => return ord,
            },
            (None, Some(_)) => return std::cmp::Ordering::Less,
            (Some(_), None) => return std::cmp::Ordering::Greater,
            (None, None) => return a.cmp(b),
        }
    }
}

fn status_sort_key(view: &DownloadView) -> (u8, i64) {
    let group = if view.verifying {
        0
    } else {
        match view.item.status {
            PersistedStatus::Downloading => 1,
            PersistedStatus::Queued => 2,
            PersistedStatus::Paused => 3,
            PersistedStatus::Failed => 4,
            PersistedStatus::Completed if view.item.file_missing => 5,
            PersistedStatus::Completed => 6,
        }
    };
    let progress_bps = view
        .progress_fraction()
        .map_or(-1, |frac| (frac * 10_000.0).round() as i64);
    (group, progress_bps)
}

fn effective_speed_bps(view: &DownloadView) -> u64 {
    if view.item.status == PersistedStatus::Downloading && !view.verifying {
        view.speed_bps
    } else {
        0
    }
}

fn effective_eta_seconds(view: &DownloadView) -> Option<u64> {
    if view.item.status == PersistedStatus::Downloading && !view.verifying {
        view.eta_seconds
    } else {
        None
    }
}

pub fn compare_download_views(
    va: &DownloadView,
    vb: &DownloadView,
    column: SortColumn,
    direction: SortDirection,
) -> std::cmp::Ordering {
    // Keep downloads without an active ETA at the bottom regardless of sort direction.
    if column == SortColumn::RemainingTime {
        return match (effective_eta_seconds(va), effective_eta_seconds(vb)) {
            (Some(a), Some(b)) => match direction {
                SortDirection::Asc => a.cmp(&b),
                SortDirection::Desc => b.cmp(&a),
            },
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        };
    }

    let asc_ord = match column {
        SortColumn::FileName => cmp_case_insensitive(&va.item.filename, &vb.item.filename),
        SortColumn::Size => va
            .item
            .total_bytes
            .unwrap_or(va.item.downloaded_bytes)
            .cmp(&vb.item.total_bytes.unwrap_or(vb.item.downloaded_bytes))
            .then_with(|| va.item.downloaded_bytes.cmp(&vb.item.downloaded_bytes)),
        SortColumn::Status => status_sort_key(va).cmp(&status_sort_key(vb)),
        SortColumn::Bandwidth => effective_speed_bps(va).cmp(&effective_speed_bps(vb)),
        SortColumn::RemainingTime => std::cmp::Ordering::Equal,
        SortColumn::LastTry => last_try_timestamp(&va.item)
            .cmp(&last_try_timestamp(&vb.item))
            .then_with(|| va.item.created_at.cmp(&vb.item.created_at)),
    };

    match direction {
        SortDirection::Asc => asc_ord,
        SortDirection::Desc => asc_ord.reverse(),
    }
}

pub fn last_try_timestamp(item: &DownloadItem) -> i64 {
    item.updated_at.max(item.created_at)
}

pub fn format_table_size(view: &DownloadView) -> String {
    match view.item.total_bytes {
        Some(total) => format_bytes(total),
        None if view.item.downloaded_bytes > 0
            || view.item.status == PersistedStatus::Completed =>
        {
            format_bytes(view.item.downloaded_bytes)
        }
        None => "-".to_string(),
    }
}

pub fn format_table_status(view: &DownloadView) -> String {
    if view.verifying {
        return "Verifying...".to_string();
    }
    match view.item.status {
        PersistedStatus::Completed => {
            if view.item.file_missing {
                "File missing".to_string()
            } else {
                "Complete".to_string()
            }
        }
        PersistedStatus::Downloading => match view.progress_fraction() {
            Some(frac) => format!("Downloading ({:.1}%)", (frac * 100.0).clamp(0.0, 100.0)),
            None => "Downloading".to_string(),
        },
        PersistedStatus::Paused => match view.progress_fraction() {
            Some(frac) => format!("Paused ({:.0}%)", (frac * 100.0).clamp(0.0, 100.0)),
            None => "Paused".to_string(),
        },
        PersistedStatus::Queued => "Queued".to_string(),
        PersistedStatus::Failed => "Failed".to_string(),
    }
}

pub fn format_bandwidth(view: &DownloadView) -> String {
    if view.item.status == PersistedStatus::Downloading && !view.verifying && view.speed_bps > 0 {
        format!("{}/s", format_bytes(view.speed_bps))
    } else {
        String::new()
    }
}

pub fn format_remaining_time(view: &DownloadView) -> String {
    if view.item.status != PersistedStatus::Downloading || view.verifying {
        return String::new();
    }
    let Some(secs) = view.eta_seconds else {
        return String::new();
    };
    if secs >= 3600 {
        format!(
            "{:02}:{:02}:{:02}",
            secs / 3600,
            (secs % 3600) / 60,
            secs % 60
        )
    } else {
        format!("{:02}:{:02}", secs / 60, secs % 60)
    }
}

pub fn format_last_try_with_offset(unix_secs: i64, utc_offset_secs: i64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    if unix_secs <= 0 {
        return String::new();
    }
    let adjusted = unix_secs.saturating_add(utc_offset_secs);
    let (_year, m, d, hour, minute, second) = civil_datetime_from_unix(adjusted);
    let month = m
        .checked_sub(1)
        .and_then(|idx| MONTHS.get(idx as usize))
        .copied()
        .unwrap_or("Jan");
    format!("{month} {d:02} {hour:02}:{minute:02}:{second:02}")
}

pub fn format_last_try(unix_secs: i64) -> String {
    if unix_secs <= 0 {
        return String::new();
    }
    format_last_try_with_offset(unix_secs, local_utc_offset_secs(unix_secs))
}

fn local_utc_offset_secs(unix_secs: i64) -> i64 {
    Local
        .timestamp_opt(unix_secs, 0)
        .earliest()
        .map_or(0, |dt| i64::from(dt.offset().local_minus_utc()))
}

pub fn format_short_date(unix_secs: i64) -> String {
    let full = format_last_try(unix_secs);
    // format_last_try produces "Mon DD HH:MM:SS"; keep concise "Mon DD" for clean row scanability.
    let mut parts = full.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some(mon), Some(day)) => format!("{mon} {day}"),
        _ => String::new(),
    }
}

pub fn extract_url_host(raw_url: &str) -> Option<&str> {
    let rest = raw_url
        .split_once("://")
        .map_or(raw_url, |(_, after)| after);
    let authority = rest.split(['/', '?', '#']).next()?;
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let host = if host_port.starts_with('[') {
        host_port
            .split_once(']')
            .map(|(h, _)| h.trim_start_matches('['))
            .unwrap_or(host_port)
    } else {
        host_port.split(':').next().unwrap_or(host_port)
    };
    let trimmed = host.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub fn format_row_size_slot(view: &DownloadView) -> String {
    match view.item.status {
        PersistedStatus::Completed => format_table_size(view),
        _ => match view.item.total_bytes {
            Some(total) if total > 0 => format!(
                "{} / {}",
                format_bytes(view.item.downloaded_bytes),
                format_bytes(total)
            ),
            _ if view.item.downloaded_bytes > 0 => format_bytes(view.item.downloaded_bytes),
            _ => format_table_size(view),
        },
    }
}

pub fn format_row_primary_metric(view: &DownloadView) -> (String, bool) {
    if view.verifying {
        return ("Verifying".to_string(), false);
    }
    if view.item.status == PersistedStatus::Downloading {
        let speed = format_bandwidth(view);
        let eta = format_remaining_time(view);
        return match (speed.is_empty(), eta.is_empty()) {
            (false, false) => (format!("{speed} · {eta} left"), true),
            (false, true) => (speed, true),
            (true, _) => ("Starting".to_string(), false),
        };
    }
    let date = format_short_date(last_try_timestamp(&view.item));
    if date.is_empty() {
        ("-".to_string(), false)
    } else {
        (date, false)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowMetadataTone {
    Muted,
    Complete,
    Warning,
    Error,
}

pub fn format_row_metadata(view: &DownloadView) -> (String, RowMetadataTone) {
    let host_suffix = extract_url_host(&view.item.url)
        .map(|h| format!(" · {h}"))
        .unwrap_or_default();
    if view.verifying {
        return (format!("Verifying...{host_suffix}"), RowMetadataTone::Muted);
    }
    match view.item.status {
        PersistedStatus::Downloading => match (view.item.total_bytes, view.progress_fraction()) {
            (Some(total), Some(frac)) if total > 0 => (
                format!(
                    "Downloading · {:.1}%{host_suffix}",
                    (frac * 100.0).clamp(0.0, 100.0)
                ),
                RowMetadataTone::Muted,
            ),
            _ => (format!("Downloading{host_suffix}"), RowMetadataTone::Muted),
        },
        PersistedStatus::Paused => match (view.item.total_bytes, view.progress_fraction()) {
            (Some(total), Some(frac)) if total > 0 => (
                format!(
                    "Paused · {:.0}%{host_suffix}",
                    (frac * 100.0).clamp(0.0, 100.0)
                ),
                RowMetadataTone::Muted,
            ),
            _ => (format!("Paused{host_suffix}"), RowMetadataTone::Muted),
        },
        PersistedStatus::Queued => (format!("Queued{host_suffix}"), RowMetadataTone::Muted),
        PersistedStatus::Completed if view.item.file_missing => (
            format!("File missing{host_suffix}"),
            RowMetadataTone::Warning,
        ),
        PersistedStatus::Completed => (format!("Complete{host_suffix}"), RowMetadataTone::Complete),
        PersistedStatus::Failed => {
            let text = if let Some(err) = view
                .item
                .last_error
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                format!("Failed · {err}")
            } else {
                format!("Failed{host_suffix}")
            };
            (text, RowMetadataTone::Error)
        }
    }
}

pub fn format_remove_single_subtitle(view: &DownloadView) -> String {
    let status = if view.verifying {
        "Verifying"
    } else {
        match view.item.status {
            PersistedStatus::Downloading => "Downloading",
            PersistedStatus::Queued => "Queued",
            PersistedStatus::Paused => "Paused",
            PersistedStatus::Completed => "Completed",
            PersistedStatus::Failed => "Failed",
        }
    };
    let size = format_row_size_slot(view);
    if size.is_empty() {
        status.to_string()
    } else {
        format!("{status} · {size}")
    }
}

pub fn remove_consequence_copy(
    mode: RemoveMode,
    total: usize,
    completed_total: usize,
    completed_present: usize,
    has_incomplete: bool,
) -> (&'static str, bool) {
    match mode {
        RemoveMode::RemoveFromList => {
            if !has_incomplete {
                let text = if total == 1 {
                    "Removes the entry from your download list. The downloaded file on disk will be kept."
                } else {
                    "Removes these entries from your download list. Downloaded files on disk will be kept."
                };
                (text, false)
            } else if completed_total == 0 {
                let text = if total == 1 {
                    "Stops any active transfer, deletes partial (.part) data, and removes the entry from your download list."
                } else {
                    "Stops any active transfers, deletes partial (.part) data, and removes these entries from your download list."
                };
                (text, true)
            } else {
                (
                    "Active or paused transfers will be stopped and partial (.part) data deleted. Completed files on disk will be kept.",
                    true,
                )
            }
        }
        RemoveMode::DeleteFileKeepHistory => {
            let text = if has_incomplete {
                "Permanent: deletes completed file(s) from disk while keeping history marked File missing. Active or paused downloads in this selection are not affected."
            } else if completed_present == 1 {
                "Permanent: deletes the completed file from disk. The history entry stays in the list marked File missing."
            } else {
                "Permanent: deletes the completed files from disk. History entries stay in the list marked File missing."
            };
            (text, true)
        }
        RemoveMode::RemoveAndDeleteFile => {
            let text = if has_incomplete {
                "Permanent: removes selected entries from your list and deletes completed file(s) from disk. Active or paused downloads will also be stopped and partial (.part) data deleted."
            } else if total == 1 {
                "Permanent: removes the entry from your list and deletes the completed file from disk."
            } else {
                "Permanent: removes these entries from your list and deletes the completed files from disk."
            };
            (text, true)
        }
    }
}

pub fn completion_dialog_subtitle(item: &DownloadItem) -> String {
    let size = format_bytes(item.total_bytes.unwrap_or(item.downloaded_bytes));
    format!("{size} | Saved to {}", item.dest_path.display())
}

pub fn middle_truncate_with(text: &str, max_chars: usize, ellipsis: &str) -> String {
    let count = text.chars().count();
    if count <= max_chars || max_chars < 5 {
        return text.to_string();
    }
    let ellipsis_len = ellipsis.chars().count();
    let keep = max_chars.saturating_sub(ellipsis_len);
    let head_len = keep / 2;
    let tail_len = keep - head_len;
    let head: String = text.chars().take(head_len).collect();
    let tail: String = text.chars().skip(count.saturating_sub(tail_len)).collect();
    format!("{head}{ellipsis}{tail}")
}

pub fn middle_truncate(text: &str, max_chars: usize) -> String {
    middle_truncate_with(text, max_chars, "...")
}

pub fn middle_truncate_ellipsis(text: &str, max_chars: usize) -> String {
    middle_truncate_with(text, max_chars, "…")
}

/// Maps raw transport/daemon disconnect errors into concise user-facing text
/// without leaking loopback endpoint URLs or repeating "Disconnected".
pub fn sanitize_disconnect_message(reason: &str) -> String {
    let lower = reason.to_ascii_lowercase();
    if lower.contains("127.0.0.1")
        || lower.contains("localhost")
        || lower.contains("http://")
        || lower.contains("https://")
        || lower.contains("ws://")
        || lower.contains("connection refused")
        || lower.contains("error sending request")
    {
        return "Background service unavailable; retrying...".to_string();
    }
    let trimmed = reason.trim();
    if trimmed.is_empty() || trimmed.to_ascii_lowercase().starts_with("disconnected") {
        "Background service unavailable; retrying...".to_string()
    } else {
        format!("{trimmed}; retrying...")
    }
}

pub fn format_progress_status(view: &DownloadView) -> String {
    if view.verifying {
        return "Verifying...".to_string();
    }
    match view.item.status {
        PersistedStatus::Downloading => "Downloading...".to_string(),
        PersistedStatus::Queued => "Queued".to_string(),
        PersistedStatus::Paused => "Paused".to_string(),
        PersistedStatus::Completed => "Completed".to_string(),
        PersistedStatus::Failed => match &view.item.last_error {
            Some(err) => format!("Error: {err}"),
            None => "Error".to_string(),
        },
    }
}

pub fn format_progress_file_size(total_bytes: Option<u64>) -> String {
    match total_bytes {
        Some(total) => format_bytes_precise(total),
        None => "Unknown".to_string(),
    }
}

pub fn format_progress_downloaded(view: &DownloadView) -> String {
    match view.progress_fraction() {
        Some(frac) => format!(
            "{} ({:.2}%)",
            format_bytes_precise(view.item.downloaded_bytes),
            (frac * 100.0).clamp(0.0, 100.0)
        ),
        None => format_bytes_precise(view.item.downloaded_bytes),
    }
}

pub fn format_properties_file_size(item: &DownloadItem) -> String {
    match item.total_bytes {
        Some(total) => format_exact_bytes(total),
        None if item.downloaded_bytes > 0 => format!(
            "Unknown ({} downloaded)",
            format_exact_bytes(item.downloaded_bytes)
        ),
        None => "Unknown".to_string(),
    }
}

pub fn format_properties_status(item: &DownloadItem) -> &'static str {
    match item.status {
        PersistedStatus::Completed if item.file_missing => "File missing",
        PersistedStatus::Completed => "Completed",
        PersistedStatus::Downloading => "Downloading",
        PersistedStatus::Queued => "Queued",
        PersistedStatus::Paused => "Paused",
        PersistedStatus::Failed => "Failed",
    }
}

pub const RESET_DEFAULTS_STAGED_NOTICE: &str =
    "Defaults staged (extension token and saved logins kept). Save to apply.";
pub const RESET_DEFAULTS_TOOLTIP: &str =
    "Reset preferences to defaults (keeps extension token and saved site logins)";
pub const RESET_DEFAULTS_DISABLED_TOOLTIP: &str = "All preferences are already set to defaults";

pub const PROGRESS_WINDOW_MIN_WIDTH: u32 = 560;
pub const PROGRESS_WINDOW_MIN_HEIGHT: u32 = 410;
pub const PROGRESS_WINDOW_DEFAULT_WIDTH: u32 = 660;
pub const PROGRESS_WINDOW_DEFAULT_HEIGHT: u32 = 444;
pub const PROGRESS_WINDOW_MAX_WIDTH: u32 = 960;
pub const PROGRESS_WINDOW_MAX_HEIGHT: u32 = 720;

/// Computes a screen-aware initial progress window size from monitor workarea dimensions.
/// Falls back cleanly to a balanced desktop default when monitor geometry is unavailable.
pub fn compute_progress_window_size(monitor_workarea: Option<(u32, u32)>) -> (u32, u32) {
    let Some((mw, mh)) = monitor_workarea.filter(|&(w, h)| w > 0 && h > 0) else {
        return (
            PROGRESS_WINDOW_DEFAULT_WIDTH,
            PROGRESS_WINDOW_DEFAULT_HEIGHT,
        );
    };
    let max_w = ((f64::from(mw) * 0.85).floor() as u32).max(1);
    let max_h = ((f64::from(mh) * 0.85).floor() as u32).max(1);
    let target_w = ((f64::from(mw) * 0.36).round() as u32).clamp(600, 720);
    let target_h = ((f64::from(mh) * 0.41).round() as u32).clamp(420, 480);
    let w = target_w
        .min(max_w)
        .max(PROGRESS_WINDOW_MIN_WIDTH.min(max_w));
    let h = target_h
        .min(max_h)
        .max(PROGRESS_WINDOW_MIN_HEIGHT.min(max_h));
    (w, h)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rustdownload_core::DownloadOptions;

    use super::*;

    fn sample_item(id: &str, status: PersistedStatus) -> DownloadItem {
        DownloadItem {
            id: id.to_string(),
            url: format!("https://cdn.example.com:8443/files/{id}.iso"),
            filename: format!("{id}.iso"),
            dest_path: PathBuf::from(format!("/tmp/{id}.iso")),
            category: None,
            referer: None,
            resumable: true,
            temp_path: None,
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
            status,
            downloaded_bytes: 512 * 1024,
            total_bytes: Some(1024 * 1024),
            speed_bps: 128 * 1024,
            active_workers: 2,
            segments: Vec::new(),
            last_error: None,
            file_missing: false,
            options: DownloadOptions::default(),
            adaptive_concurrency_cap: None,
        }
    }

    #[test]
    fn palette_hex_helpers_decode_exact_rgb_channels() {
        assert_eq!(
            palette::hex_rgb_u8(palette::DARK_PROGRESS_TRACK),
            (0x22, 0x29, 0x38)
        );
        assert_eq!(
            palette::hex_rgb_u8(palette::LIGHT_SEGMENT_ACTIVE),
            (0x25, 0x63, 0xEB)
        );
        let (r, g, b) = palette::hex_rgb_f64(palette::LIGHT_CANVAS);
        assert_eq!((r, g, b), (1.0, 1.0, 1.0));
    }

    #[test]
    fn extract_url_host_handles_ipv6_userinfo_and_ports() {
        assert_eq!(
            extract_url_host("https://user:pass@cdn.example.com:8443/a"),
            Some("cdn.example.com")
        );
        assert_eq!(
            extract_url_host("http://[2001:db8::1]:8080/file.bin"),
            Some("2001:db8::1")
        );
        assert_eq!(extract_url_host("https:///missing-host"), None);
    }

    #[test]
    fn classify_filename_maps_known_extensions_case_insensitively() {
        assert_eq!(classify_filename("ubuntu.ISO"), FileKind::DiskImage);
        assert_eq!(classify_filename("archive.tar.ZST"), FileKind::Archive);
        assert_eq!(classify_filename("clip.mkv"), FileKind::Video);
        assert_eq!(classify_filename("track.FLAC"), FileKind::Audio);
        assert_eq!(classify_filename("shot.WebP"), FileKind::Image);
        assert_eq!(classify_filename("manual.pdf"), FileKind::Document);
        assert_eq!(classify_filename("setup.AppImage"), FileKind::Executable);
        assert_eq!(classify_filename("README"), FileKind::Generic);
    }

    #[test]
    fn row_formatters_and_middle_truncation_preserve_exact_output() {
        let mut view = DownloadView::from_item(sample_item("dl-1", PersistedStatus::Downloading));
        view.eta_seconds = Some(65);
        assert_eq!(format_row_size_slot(&view), "512.0 KB / 1.0 MB");
        assert_eq!(
            format_row_primary_metric(&view),
            ("128.0 KB/s · 01:05 left".to_string(), true)
        );
        assert_eq!(
            format_row_metadata(&view),
            (
                "Downloading · 50.0% · cdn.example.com".to_string(),
                RowMetadataTone::Muted
            )
        );
        assert_eq!(
            format_remove_single_subtitle(&view),
            "Downloading · 512.0 KB / 1.0 MB"
        );
        assert_eq!(middle_truncate("abcdefghij", 8), "ab...hij");
        assert_eq!(middle_truncate_ellipsis("abcdefghij", 8), "abc…ghij");
    }

    #[test]
    fn sort_options_roundtrip_and_fallback_to_last_try() {
        for (idx, (col, label)) in QUEUE_SORT_OPTIONS.iter().enumerate() {
            assert_eq!(sort_option_index(*col), idx);
            assert_eq!(sort_option_column(idx), *col);
            assert_eq!(sort_option_label(*col), *label);
        }
        assert_eq!(sort_option_index(SortColumn::RemainingTime), 0);
        assert_eq!(sort_option_column(99), SortColumn::LastTry);
        assert_eq!(sort_option_label(SortColumn::RemainingTime), "Recent");
    }

    #[test]
    fn compute_progress_window_size_scales_and_clamps_across_displays() {
        assert_eq!(
            compute_progress_window_size(None),
            (
                PROGRESS_WINDOW_DEFAULT_WIDTH,
                PROGRESS_WINDOW_DEFAULT_HEIGHT
            )
        );
        assert_eq!(
            compute_progress_window_size(Some((0, 1080))),
            (
                PROGRESS_WINDOW_DEFAULT_WIDTH,
                PROGRESS_WINDOW_DEFAULT_HEIGHT
            )
        );
        assert_eq!(compute_progress_window_size(Some((1366, 768))), (600, 420));
        assert_eq!(compute_progress_window_size(Some((1920, 1080))), (691, 443));
        assert_eq!(compute_progress_window_size(Some((2560, 1440))), (720, 480));
        // Tiny screen clamps cleanly to <= 85% of monitor workarea.
        let (tw, th) = compute_progress_window_size(Some((640, 480)));
        assert!(tw <= 544 && th <= 408);
    }
}
