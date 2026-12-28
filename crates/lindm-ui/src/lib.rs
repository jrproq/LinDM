pub use lindm_client as client;
pub mod settings_dialog;
pub mod tray;
pub mod window;

pub use lindm_client::{
    default_config_dir, segment_fraction, DaemonClient, DaemonEndpoint, DaemonEvent, DownloadItem,
    DownloadTableModel, DownloadView, PairingQueue, PairingRequest, ProgressFrame,
    DEFAULT_DAEMON_PORT,
};
pub use window::{run_ui, run_ui_with_options};

#[cfg(test)]
pub(crate) fn run_on_gtk_thread<F>(f: F) -> anyhow::Result<()>
where
    F: FnOnce() -> anyhow::Result<()> + Send + 'static,
{
    use std::sync::{mpsc, OnceLock};

    type Job = Box<dyn FnOnce(Result<bool, String>) + Send + 'static>;
    static GTK_TX: OnceLock<Result<mpsc::Sender<Job>, String>> = OnceLock::new();

    let tx = GTK_TX
        .get_or_init(|| {
            let (tx, rx) = mpsc::channel::<Job>();
            std::thread::Builder::new()
                .name("gtk-unit-test-main".to_string())
                .spawn(move || {
                    let has_display = std::env::var_os("DISPLAY").is_some()
                        || std::env::var_os("WAYLAND_DISPLAY").is_some();
                    let gtk_ready: Result<bool, String> = match gtk4::init() {
                        Ok(()) => Ok(true),
                        Err(err) if has_display => Err(format!(
                            "gtk4::init() failed despite display being available: {err}"
                        )),
                        Err(_) => Ok(false),
                    };
                    while let Ok(job) = rx.recv() {
                        job(gtk_ready.clone());
                    }
                })
                .map(|_| tx)
                .map_err(|err| err.to_string())
        })
        .as_ref()
        .map_err(|err| anyhow::anyhow!("failed to spawn gtk test thread: {err}"))?;

    let (done_tx, done_rx) = mpsc::channel();
    tx.send(Box::new(move |gtk_ready| {
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match gtk_ready {
            Ok(true) => f(),
            Ok(false) => Ok(()),
            Err(msg) => Err(anyhow::anyhow!(msg)),
        }));
        let res = match caught {
            Ok(inner) => inner,
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("unknown panic");
                Err(anyhow::anyhow!("GTK test panicked: {msg}"))
            }
        };
        let _ = done_tx.send(res);
    }))
    .map_err(|_| anyhow::anyhow!("gtk test thread terminated unexpectedly"))?;
    done_rx
        .recv()
        .map_err(|_| anyhow::anyhow!("gtk test thread dropped response"))?
}
