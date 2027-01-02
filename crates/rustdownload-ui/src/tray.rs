use std::io::Cursor;
use std::sync::Arc;

use tokio::sync::mpsc;

const TRAY_ICON_64_PNG: &[u8] = include_bytes!("../assets/icons/rustdownload-64.png");

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    Show,
    AddUrl,
    PauseAll,
    ResumeAll,
    Quit,
}

#[derive(Debug, Clone)]
pub struct DecodedRgbaIcon {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

pub fn decode_embedded_tray_rgba() -> Option<DecodedRgbaIcon> {
    let mut decoder = png::Decoder::new(Cursor::new(TRAY_ICON_64_PNG));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut raw = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut raw).ok()?;
    let width = info.width;
    let height = info.height;
    let bytes = &raw[..info.buffer_size()];
    let pixel_count = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?;

    let mut rgba = Vec::with_capacity(pixel_count.checked_mul(4)?);
    match info.color_type {
        png::ColorType::Rgba => rgba.extend_from_slice(bytes),
        png::ColorType::Rgb => {
            for px in bytes.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        }
        _ => return None,
    }
    if rgba.len() != pixel_count * 4 {
        return None;
    }
    Some(DecodedRgbaIcon {
        width,
        height,
        rgba,
    })
}

pub fn format_tray_tooltip(active_downloads: usize) -> String {
    if active_downloads == 0 {
        "rustdownload".to_string()
    } else {
        format!("rustdownload ({active_downloads} active)")
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, OnceLock};

    use ksni::TrayMethods;
    use tokio::sync::mpsc;

    use super::{decode_embedded_tray_rgba, format_tray_tooltip, TrayCommand};

    #[derive(Debug)]
    pub struct RustdownloadTray {
        tx: mpsc::UnboundedSender<TrayCommand>,
        active_downloads: usize,
        tray_online: Arc<AtomicBool>,
        watcher_ever_offline: AtomicBool,
    }

    impl RustdownloadTray {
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

    // StatusNotifierItem IconPixmap requires big-endian ARGB32 ([a, r, g, b]) per pixel.
    fn tray_icon_pixmaps() -> Vec<ksni::Icon> {
        static PIXMAPS: OnceLock<Vec<ksni::Icon>> = OnceLock::new();
        PIXMAPS
            .get_or_init(|| {
                let Some(decoded) = decode_embedded_tray_rgba() else {
                    return Vec::new();
                };
                let (Ok(width), Ok(height)) =
                    (i32::try_from(decoded.width), i32::try_from(decoded.height))
                else {
                    return Vec::new();
                };
                let mut argb = Vec::with_capacity(decoded.rgba.len());
                for px in decoded.rgba.as_chunks::<4>().0 {
                    argb.extend_from_slice(&[px[3], px[0], px[1], px[2]]);
                }
                vec![ksni::Icon {
                    width,
                    height,
                    data: argb,
                }]
            })
            .clone()
    }

    impl ksni::Tray for RustdownloadTray {
        fn id(&self) -> String {
            "rustdownload".to_string()
        }

        fn category(&self) -> ksni::Category {
            ksni::Category::ApplicationStatus
        }

        fn icon_name(&self) -> String {
            "rustdownload".to_string()
        }

        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            tray_icon_pixmaps()
        }

        fn title(&self) -> String {
            format_tray_tooltip(self.active_downloads)
        }

        fn activate(&mut self, _x: i32, _y: i32) {
            let _ = self.tx.send(TrayCommand::Show);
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
                    label: "Show rustdownload".to_string(),
                    icon_name: "view-restore".to_string(),
                    activate: Box::new(|this: &mut Self| {
                        let _ = this.tx.send(TrayCommand::Show);
                    }),
                    ..Default::default()
                }
                .into(),
                StandardItem {
                    label: "Add URL...".to_string(),
                    icon_name: "list-add".to_string(),
                    activate: Box::new(|this: &mut Self| {
                        let _ = this.tx.send(TrayCommand::AddUrl);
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
                    label: "Quit".to_string(),
                    icon_name: "application-exit".to_string(),
                    activate: Box::new(|this: &mut Self| {
                        let _ = this.tx.send(TrayCommand::Quit);
                    }),
                    ..Default::default()
                }
                .into(),
            ]
        }
    }

    pub struct TrayController {
        runtime: Arc<tokio::runtime::Runtime>,
        handle: Arc<tokio::sync::Mutex<Option<ksni::Handle<RustdownloadTray>>>>,
        online: Arc<AtomicBool>,
        shutdown_requested: Arc<AtomicBool>,
    }

    impl TrayController {
        pub fn start(
            runtime: Arc<tokio::runtime::Runtime>,
            tx: mpsc::UnboundedSender<TrayCommand>,
        ) -> Self {
            let online = Arc::new(AtomicBool::new(false));
            let shutdown_requested = Arc::new(AtomicBool::new(false));
            let handle_slot = Arc::new(tokio::sync::Mutex::new(None));
            let spawn_online = Arc::clone(&online);
            let spawn_shutdown = Arc::clone(&shutdown_requested);
            let spawn_slot = Arc::clone(&handle_slot);

            runtime.spawn(async move {
                match RustdownloadTray::new(tx, spawn_online)
                    .assume_sni_available(true)
                    .spawn()
                    .await
                {
                    Ok(handle) => {
                        if spawn_shutdown.load(Ordering::Acquire) {
                            handle.shutdown().await;
                            return;
                        }
                        handle
                            .update(|tray: &mut RustdownloadTray| {
                                tray.mark_initial_online_if_not_offline();
                            })
                            .await;
                        let mut slot = spawn_slot.lock().await;
                        if spawn_shutdown.load(Ordering::Acquire) {
                            drop(slot);
                            handle.shutdown().await;
                        } else {
                            *slot = Some(handle);
                        }
                    }
                    Err(err) => {
                        eprintln!(
                            "rustdownload: system tray unavailable ({err}); continuing without tray icon"
                        );
                    }
                }
            });

            Self {
                runtime,
                handle: handle_slot,
                online,
                shutdown_requested,
            }
        }

        pub fn is_online(&self) -> bool {
            self.online.load(Ordering::Acquire)
        }

        pub fn set_active_downloads(&self, count: usize) {
            let slot = Arc::clone(&self.handle);
            self.runtime.spawn(async move {
                let guard = slot.lock().await;
                if let Some(handle) = guard.as_ref() {
                    handle
                        .update(move |tray: &mut RustdownloadTray| {
                            tray.set_active_downloads(count);
                        })
                        .await;
                }
            });
        }

        pub fn shutdown(&self) {
            let slot = Arc::clone(&self.handle);
            self.shutdown_requested.store(true, Ordering::Release);
            self.online.store(false, Ordering::Release);
            let fut = async move {
                if let Some(handle) = slot.lock().await.take() {
                    handle.shutdown().await;
                }
            };
            // Synchronously unregister the StatusNotifierItem on exit when called from the UI
            // thread so panels do not keep a stale icon after the process terminates.
            if tokio::runtime::Handle::try_current().is_err() {
                let _ = self.runtime.block_on(tokio::time::timeout(
                    std::time::Duration::from_millis(250),
                    fut,
                ));
            } else {
                self.runtime.spawn(fut);
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use ksni::Tray;

        #[test]
        fn linux_tray_menu_and_argb_icon_are_valid() {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let online = Arc::new(AtomicBool::new(false));
            let mut tray = RustdownloadTray::new(tx, Arc::clone(&online));

            assert_eq!(tray.id(), "rustdownload");
            assert_eq!(tray.icon_name(), "rustdownload");
            assert_eq!(tray.title(), "rustdownload");
            tray.set_active_downloads(3);
            assert_eq!(tray.title(), "rustdownload (3 active)");

            let icons = tray.icon_pixmap();
            assert_eq!(icons.len(), 1);
            assert_eq!(icons[0].width, 64);
            assert_eq!(icons[0].height, 64);
            assert_eq!(icons[0].data.len(), 64 * 64 * 4);

            let mut labels = Vec::new();
            for item in tray.menu() {
                if let ksni::MenuItem::Standard(std_item) = item {
                    labels.push(std_item.label.clone());
                    (std_item.activate)(&mut tray);
                }
            }
            assert_eq!(
                labels,
                vec![
                    "Show rustdownload",
                    "Add URL...",
                    "Pause All",
                    "Resume All",
                    "Quit",
                ]
            );
            assert_eq!(rx.try_recv().ok(), Some(TrayCommand::Show));
            assert_eq!(rx.try_recv().ok(), Some(TrayCommand::AddUrl));
            assert_eq!(rx.try_recv().ok(), Some(TrayCommand::PauseAll));
            assert_eq!(rx.try_recv().ok(), Some(TrayCommand::ResumeAll));
            assert_eq!(rx.try_recv().ok(), Some(TrayCommand::Quit));
        }

        #[test]
        fn linux_tray_tracks_watcher_online_and_offline() {
            let (tx, _rx) = mpsc::unbounded_channel();
            let online = Arc::new(AtomicBool::new(false));
            let tray = RustdownloadTray::new(tx, Arc::clone(&online));

            assert!(!online.load(Ordering::Acquire));
            assert!(tray.watcher_offline(ksni::OfflineReason::No));
            tray.mark_initial_online_if_not_offline();
            assert!(!online.load(Ordering::Acquire));

            tray.watcher_online();
            assert!(online.load(Ordering::Acquire));
        }
    }
}

#[cfg(windows)]
mod platform {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use tokio::sync::mpsc;
    use tray_icon::menu::{Menu, MenuEvent, MenuId, MenuItem, PredefinedMenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    use super::{decode_embedded_tray_rgba, format_tray_tooltip, TrayCommand};

    pub struct TrayController {
        tray: Option<TrayIcon>,
        online: Arc<AtomicBool>,
    }

    impl TrayController {
        pub fn start(
            _runtime: Arc<tokio::runtime::Runtime>,
            tx: mpsc::UnboundedSender<TrayCommand>,
        ) -> Self {
            let online = Arc::new(AtomicBool::new(false));
            let tray = build_win32_tray(tx);
            if tray.is_some() {
                online.store(true, Ordering::Release);
            }
            Self { tray, online }
        }

        pub fn is_online(&self) -> bool {
            self.online.load(Ordering::Acquire)
        }

        pub fn set_active_downloads(&self, count: usize) {
            if let Some(tray) = &self.tray {
                let _ = tray.set_tooltip(Some(format_tray_tooltip(count)));
            }
        }

        pub fn shutdown(&mut self) {
            self.online.store(false, Ordering::Release);
            self.tray = None;
        }
    }

    fn build_win32_tray(tx: mpsc::UnboundedSender<TrayCommand>) -> Option<TrayIcon> {
        let menu = Menu::new();
        let show_item = MenuItem::new("Show rustdownload", true, None);
        let add_url_item = MenuItem::new("Add URL...", true, None);
        let sep1 = PredefinedMenuItem::separator();
        let pause_item = MenuItem::new("Pause All", true, None);
        let resume_item = MenuItem::new("Resume All", true, None);
        let sep2 = PredefinedMenuItem::separator();
        let quit_item = MenuItem::new("Quit", true, None);

        menu.append_items(&[
            &show_item,
            &add_url_item,
            &sep1,
            &pause_item,
            &resume_item,
            &sep2,
            &quit_item,
        ])
        .ok()?;

        let actions: HashMap<MenuId, TrayCommand> = [
            (show_item.id().clone(), TrayCommand::Show),
            (add_url_item.id().clone(), TrayCommand::AddUrl),
            (pause_item.id().clone(), TrayCommand::PauseAll),
            (resume_item.id().clone(), TrayCommand::ResumeAll),
            (quit_item.id().clone(), TrayCommand::Quit),
        ]
        .into_iter()
        .collect();

        let click_tx = tx.clone();
        TrayIconEvent::set_event_handler(Some(move |ev| {
            if matches!(
                ev,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                let _ = click_tx.send(TrayCommand::Show);
            }
        }));

        MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
            if let Some(&cmd) = actions.get(ev.id()) {
                let _ = tx.send(cmd);
            }
        }));

        let decoded = decode_embedded_tray_rgba()?;
        let icon = Icon::from_rgba(decoded.rgba, decoded.width, decoded.height).ok()?;
        TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("rustdownload")
            .with_icon(icon)
            .build()
            .ok()
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod platform {
    use std::sync::Arc;

    use tokio::sync::mpsc;

    use super::TrayCommand;

    pub struct TrayController;

    impl TrayController {
        pub fn start(
            _runtime: Arc<tokio::runtime::Runtime>,
            _tx: mpsc::UnboundedSender<TrayCommand>,
        ) -> Self {
            Self
        }

        pub fn is_online(&self) -> bool {
            false
        }

        pub fn set_active_downloads(&self, _count: usize) {}

        pub fn shutdown(&mut self) {}
    }
}

#[cfg(test)]
enum TrayInner {
    Platform(platform::TrayController),
    Mock {
        online: Arc<std::sync::atomic::AtomicBool>,
        shutdown: Arc<std::sync::atomic::AtomicBool>,
    },
}

pub struct SystemTray {
    #[cfg(not(test))]
    inner: platform::TrayController,
    #[cfg(test)]
    inner: TrayInner,
}

impl SystemTray {
    pub fn start(
        runtime: Arc<tokio::runtime::Runtime>,
        tx: mpsc::UnboundedSender<TrayCommand>,
    ) -> Self {
        #[cfg(not(test))]
        {
            Self {
                inner: platform::TrayController::start(runtime, tx),
            }
        }
        #[cfg(test)]
        {
            Self {
                inner: TrayInner::Platform(platform::TrayController::start(runtime, tx)),
            }
        }
    }

    #[cfg(test)]
    pub fn new_mock_for_test(
        online: Arc<std::sync::atomic::AtomicBool>,
        shutdown: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self {
            inner: TrayInner::Mock { online, shutdown },
        }
    }

    pub fn is_online(&self) -> bool {
        #[cfg(not(test))]
        {
            self.inner.is_online()
        }
        #[cfg(test)]
        {
            match &self.inner {
                TrayInner::Platform(inner) => inner.is_online(),
                TrayInner::Mock { online, .. } => online.load(std::sync::atomic::Ordering::Acquire),
            }
        }
    }

    pub fn set_active_downloads(&self, count: usize) {
        #[cfg(not(test))]
        {
            self.inner.set_active_downloads(count);
        }
        #[cfg(test)]
        {
            if let TrayInner::Platform(inner) = &self.inner {
                inner.set_active_downloads(count);
            }
        }
    }

    pub fn shutdown(&mut self) {
        #[cfg(not(test))]
        {
            self.inner.shutdown();
        }
        #[cfg(test)]
        {
            match &mut self.inner {
                TrayInner::Platform(inner) => inner.shutdown(),
                TrayInner::Mock { online, shutdown } => {
                    online.store(false, std::sync::atomic::Ordering::Release);
                    shutdown.store(true, std::sync::atomic::Ordering::Release);
                }
            }
        }
    }
}

impl Drop for SystemTray {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_tray_png_decodes_to_64x64_rgba() {
        let icon = decode_embedded_tray_rgba().expect("decode rustdownload-64.png");
        assert_eq!(icon.width, 64);
        assert_eq!(icon.height, 64);
        assert_eq!(icon.rgba.len(), 64 * 64 * 4);
    }

    #[test]
    fn tray_tooltip_reflects_active_count() {
        assert_eq!(format_tray_tooltip(0), "rustdownload");
        assert_eq!(format_tray_tooltip(1), "rustdownload (1 active)");
        assert_eq!(format_tray_tooltip(4), "rustdownload (4 active)");
    }
}
