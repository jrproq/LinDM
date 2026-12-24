use std::io::Cursor;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use ksni::TrayMethods;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    ToggleWindow,
    ShowAddUrl,
    ShowSettings,
    PauseAll,
    ResumeAll,
    QuitUi,
}

#[derive(Debug)]
pub struct LindmTray {
    tx: mpsc::UnboundedSender<TrayCommand>,
    active_downloads: usize,
    tray_online: Arc<AtomicBool>,
    watcher_ever_offline: AtomicBool,
}

impl LindmTray {
    pub fn new(tx: mpsc::UnboundedSender<TrayCommand>, tray_online: Arc<AtomicBool>) -> Self {
        Self {
            tx,
            active_downloads: 0,
            tray_online,
            watcher_ever_offline: AtomicBool::new(false),
        }
    }

    pub fn set_active_downloads(&mut self, count: usize) {
        self.active_downloads = count;
    }

    pub fn mark_initial_online_if_not_offline(&self) {
        if !self.watcher_ever_offline.load(Ordering::Acquire) {
            self.tray_online.store(true, Ordering::Release);
        }
    }
}

impl ksni::Tray for LindmTray {
    fn id(&self) -> String {
        "lindm".to_string()
    }

    fn category(&self) -> ksni::Category {
        ksni::Category::ApplicationStatus
    }

    fn icon_name(&self) -> String {
        "lindm".to_string()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        tray_icon_pixmaps()
    }

    fn title(&self) -> String {
        if self.active_downloads == 0 {
            "LinDM".to_string()
        } else {
            format!("LinDM ({} active)", self.active_downloads)
        }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(TrayCommand::ToggleWindow);
    }

    fn watcher_online(&self) {
        self.tray_online.store(true, Ordering::Release);
    }

    fn watcher_offline(&self, _reason: ksni::OfflineReason) -> bool {
        self.watcher_ever_offline.store(true, Ordering::Release);
        self.tray_online.store(false, Ordering::Release);
        true
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::{MenuItem, StandardItem};
        vec![
            StandardItem {
                label: "Show / Hide LinDM".to_string(),
                icon_name: "view-restore".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayCommand::ToggleWindow);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Add URL…".to_string(),
                icon_name: "list-add".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayCommand::ShowAddUrl);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Settings…".to_string(),
                icon_name: "preferences-system".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayCommand::ShowSettings);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Pause All".to_string(),
                icon_name: "media-playback-pause".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayCommand::PauseAll);
                }),
                ..Default::default()
            }
            .into(),
            StandardItem {
                label: "Resume All".to_string(),
                icon_name: "media-playback-start".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayCommand::ResumeAll);
                }),
                ..Default::default()
            }
            .into(),
            MenuItem::Separator,
            StandardItem {
                label: "Quit LinDM UI (keep daemon running)".to_string(),
                icon_name: "application-exit".to_string(),
                activate: Box::new(|this: &mut Self| {
                    let _ = this.tx.send(TrayCommand::QuitUi);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

const TRAY_ICON_PNGS: [(i32, &[u8]); 3] = [
    (
        24,
        include_bytes!("../../../packaging/icons/hicolor/24x24/apps/lindm.png"),
    ),
    (
        32,
        include_bytes!("../../../packaging/icons/hicolor/32x32/apps/lindm.png"),
    ),
    (
        48,
        include_bytes!("../../../packaging/icons/hicolor/48x48/apps/lindm.png"),
    ),
];

fn tray_icon_pixmaps() -> Vec<ksni::Icon> {
    static PIXMAPS: OnceLock<Vec<ksni::Icon>> = OnceLock::new();
    PIXMAPS
        .get_or_init(|| {
            TRAY_ICON_PNGS
                .into_iter()
                .filter_map(|(expected_size, bytes)| {
                    decode_png_as_argb32_tray_icon(expected_size, bytes)
                })
                .collect()
        })
        .clone()
}

// StatusNotifierItem IconPixmap requires big-endian ARGB32 ([a, r, g, b]) per pixel.
fn decode_png_as_argb32_tray_icon(expected_size: i32, png_bytes: &[u8]) -> Option<ksni::Icon> {
    let mut decoder = png::Decoder::new(Cursor::new(png_bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut raw = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut raw).ok()?;
    let width = i32::try_from(info.width).ok()?;
    let height = i32::try_from(info.height).ok()?;
    if width != expected_size || height != expected_size {
        return None;
    }

    let bytes = &raw[..info.buffer_size()];
    let pixel_count = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;
    let mut argb = Vec::with_capacity(pixel_count.checked_mul(4)?);
    match info.color_type {
        png::ColorType::Rgba => {
            for px in bytes.as_chunks::<4>().0 {
                argb.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
            }
        }
        png::ColorType::Rgb => {
            for px in bytes.as_chunks::<3>().0 {
                argb.extend_from_slice(&[255, px[0], px[1], px[2]]);
            }
        }
        _ => return None,
    }
    if argb.len() != pixel_count * 4 {
        return None;
    }

    Some(ksni::Icon {
        width,
        height,
        data: argb,
    })
}

pub async fn spawn_tray(
    tx: mpsc::UnboundedSender<TrayCommand>,
    tray_online: Arc<AtomicBool>,
) -> Option<ksni::Handle<LindmTray>> {
    match LindmTray::new(tx, tray_online)
        .assume_sni_available(true)
        .spawn()
        .await
    {
        Ok(handle) => {
            // ksni only invokes `watcher_online` after a prior `watcher_offline`, so promote
            // `tray_online` on the service task if initial registration succeeded without error.
            handle
                .update(|tray: &mut LindmTray| {
                    tray.mark_initial_online_if_not_offline();
                })
                .await;
            Some(handle)
        }
        Err(err) => {
            eprintln!("lindm-ui: system tray unavailable ({err}); continuing without tray icon");
            None
        }
    }
}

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

pub fn completion_notification_args(filename: &str, dest_path: &Path) -> [String; 5] {
    let safe_filename = escape_pango_markup(filename);
    let safe_dest = escape_pango_markup(&dest_path.display().to_string());
    [
        "--app-name=LinDM".to_string(),
        "--icon=lindm".to_string(),
        "--".to_string(),
        "Download Complete".to_string(),
        format!("{safe_filename}\nSaved to {safe_dest}"),
    ]
}

pub async fn send_completion_notification(filename: &str, dest_path: &Path) {
    let _ = tokio::process::Command::new("notify-send")
        .args(completion_notification_args(filename, dest_path))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

pub use lindm_client::is_safe_open_path;

pub async fn open_with_default_app(path: &Path) {
    if !is_safe_open_path(path) {
        return;
    }
    let _ = tokio::process::Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

pub async fn open_http_url(raw_url: &str) {
    let trimmed = raw_url.trim();
    if lindm_core::validate_download_url(trimmed).is_err() {
        return;
    }
    let _ = tokio::process::Command::new("xdg-open")
        .arg(trimmed)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksni::Tray;

    #[test]
    fn tray_online_defaults_false_and_tracks_watcher_callbacks() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let online = Arc::new(AtomicBool::new(false));
        let tray = LindmTray::new(tx, Arc::clone(&online));

        assert!(!online.load(Ordering::Acquire));

        // Simulate missing StatusNotifierWatcher during spawn (stock GNOME / Sway / i3).
        assert!(tray.watcher_offline(ksni::OfflineReason::No));
        assert!(!online.load(Ordering::Acquire));
        tray.mark_initial_online_if_not_offline();
        assert!(
            !online.load(Ordering::Acquire),
            "tray_online must remain false after watcher_offline"
        );

        // Watcher comes online later.
        tray.watcher_online();
        assert!(online.load(Ordering::Acquire));

        // Watcher disappears again.
        assert!(tray.watcher_offline(ksni::OfflineReason::No));
        assert!(!online.load(Ordering::Acquire));

        // Simulate desktop with active StatusNotifierWatcher at initial spawn.
        let (tx2, _rx2) = mpsc::unbounded_channel();
        let online2 = Arc::new(AtomicBool::new(false));
        let tray2 = LindmTray::new(tx2, Arc::clone(&online2));
        tray2.mark_initial_online_if_not_offline();
        assert!(online2.load(Ordering::Acquire));
    }

    #[test]
    fn tray_title_and_menu_use_lindm_casing_and_pause_resume_all() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let online = Arc::new(AtomicBool::new(false));
        let mut tray = LindmTray::new(tx, online);

        assert_eq!(tray.title(), "LinDM");
        tray.set_active_downloads(2);
        assert_eq!(tray.title(), "LinDM (2 active)");

        let mut labels = Vec::new();
        for item in tray.menu() {
            if let ksni::MenuItem::Standard(std_item) = item {
                labels.push(std_item.label.clone());
                if std_item.label == "Pause All" || std_item.label == "Resume All" {
                    (std_item.activate)(&mut tray);
                }
            }
        }
        assert!(labels.iter().any(|l| l == "Show / Hide LinDM"));
        assert!(labels.iter().any(|l| l == "Pause All"));
        assert!(labels.iter().any(|l| l == "Resume All"));
        assert_eq!(rx.try_recv().ok(), Some(TrayCommand::PauseAll));
        assert_eq!(rx.try_recv().ok(), Some(TrayCommand::ResumeAll));
    }

    #[test]
    fn tray_icon_pixmap_returns_valid_argb32_buffers() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let online = Arc::new(AtomicBool::new(false));
        let tray = LindmTray::new(tx, online);

        assert_eq!(tray.icon_name(), "lindm");
        let icons = tray.icon_pixmap();
        assert_eq!(icons.len(), TRAY_ICON_PNGS.len());

        for (icon, (expected_size, _)) in icons.iter().zip(TRAY_ICON_PNGS) {
            assert_eq!(icon.width, expected_size);
            assert_eq!(icon.height, expected_size);
            assert_eq!(
                icon.data.len(),
                (expected_size as usize) * (expected_size as usize) * 4
            );

            // Outer corner is transparent; interior contains canonical Tux/arrow ARGB32 pixels.
            assert_eq!(&icon.data[0..4], &[0, 0, 0, 0]);
            let chunks = icon.data.as_chunks::<4>().0;
            assert!(chunks.contains(&[255, 255, 255, 255]));
            assert!(chunks
                .iter()
                .any(|&[a, r, g, b]| a == 255 && r < 24 && g < 32 && b < 56));
            assert!(chunks.iter().any(|&[a, r, g, b]| a == 255
                && r > 200
                && g > 100
                && g < 170
                && b < 80));
        }
    }

    #[test]
    fn completion_notification_escapes_pango_xml_markup() {
        let args = completion_notification_args(
            "<b>a&b<c>.zip",
            Path::new("/tmp/dir&1/<script>/<b>a&b<c>.zip"),
        );
        assert_eq!(args[0], "--app-name=LinDM");
        assert_eq!(args[1], "--icon=lindm");
        assert_eq!(args[2], "--");
        assert_eq!(args[3], "Download Complete");
        assert_eq!(
            args[4],
            "&lt;b&gt;a&amp;b&lt;c&gt;.zip\nSaved to /tmp/dir&amp;1/&lt;script&gt;/&lt;b&gt;a&amp;b&lt;c&gt;.zip"
        );
    }
}
