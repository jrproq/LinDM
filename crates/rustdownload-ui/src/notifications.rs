use std::path::Path;

use rustdownload_client::{format_bytes, parent_folder};
use rustdownload_core::DownloadItem;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopNotification {
    pub summary: String,
    pub body: String,
}

#[cfg(target_os = "linux")]
fn escape_pango_markup(input: &str) -> String {
    let mut escaped = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

#[cfg(not(target_os = "linux"))]
fn escape_pango_markup(input: &str) -> String {
    input.to_string()
}

pub fn format_completion_notification(item: &DownloadItem) -> DesktopNotification {
    let folder = parent_folder(&item.dest_path);
    let size_bytes = item.total_bytes.unwrap_or(item.downloaded_bytes);
    let size_str = format_bytes(size_bytes);
    let safe_name = escape_pango_markup(&item.filename);
    let safe_folder = escape_pango_markup(&folder.display().to_string());
    DesktopNotification {
        summary: "Download Complete".to_string(),
        body: format!("{safe_name} ({size_str})\nSaved to {safe_folder}"),
    }
}

pub fn format_failure_notification(item: &DownloadItem) -> DesktopNotification {
    let safe_name = escape_pango_markup(&item.filename);
    let reason = item
        .last_error
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("The download could not be completed.");
    let safe_reason = escape_pango_markup(reason);
    DesktopNotification {
        summary: "Download Failed".to_string(),
        body: format!("{safe_name}\n{safe_reason}"),
    }
}

/// Dispatches a native OS notification on a detached thread so D-Bus / WinRT calls
/// never block the GPUI UI thread and fail silently when no notification daemon exists.
pub fn send_notification_async(notification: DesktopNotification) {
    if cfg!(test) || std::env::var_os("GPUI_KIT_DRIVER").is_some() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("rustdownload-notify".to_string())
        .spawn(move || {
            let _ = notify_rust::Notification::new()
                .appname("rustdownload")
                .summary(&notification.summary)
                .body(&notification.body)
                .icon("rustdownload")
                .timeout(notify_rust::Timeout::Milliseconds(5_000))
                .show();
        });
}

pub fn notify_download_completed(item: &DownloadItem) {
    send_notification_async(format_completion_notification(item));
}

pub fn notify_download_failed(item: &DownloadItem) {
    send_notification_async(format_failure_notification(item));
}

pub fn resolved_folder_display(dest_path: &Path) -> String {
    parent_folder(dest_path).display().to_string()
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use rustdownload_core::{DownloadOptions, PersistedStatus};

    use super::*;

    fn sample_item(status: PersistedStatus, last_error: Option<&str>) -> DownloadItem {
        DownloadItem {
            id: "dl-1".to_string(),
            url: "https://example.org/file.zip".to_string(),
            filename: "<b>a&b</b>.zip".to_string(),
            dest_path: PathBuf::from("/tmp/Archives/<b>a&b</b>.zip"),
            category: None,
            referer: None,
            resumable: true,
            temp_path: None,
            created_at: 0,
            updated_at: 0,
            status,
            downloaded_bytes: 2048,
            total_bytes: Some(2048),
            speed_bps: 0,
            active_workers: 0,
            segments: Vec::new(),
            last_error: last_error.map(str::to_string),
            file_missing: false,
            options: DownloadOptions::default(),
            adaptive_concurrency_cap: None,
        }
    }

    #[test]
    fn completion_and_failure_notifications_format_cleanly() {
        let done = format_completion_notification(&sample_item(PersistedStatus::Completed, None));
        assert_eq!(done.summary, "Download Complete");
        assert!(done.body.contains("2.0 KB"));
        assert!(done.body.contains("/tmp/Archives"));
        #[cfg(target_os = "linux")]
        assert!(done.body.contains("&lt;b&gt;a&amp;b&lt;/b&gt;.zip"));

        let failed = format_failure_notification(&sample_item(
            PersistedStatus::Failed,
            Some("HTTP 404 Not Found"),
        ));
        assert_eq!(failed.summary, "Download Failed");
        assert!(failed.body.contains("HTTP 404 Not Found"));
    }
}
