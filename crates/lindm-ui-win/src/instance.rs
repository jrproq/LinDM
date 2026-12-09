use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::Context;

pub const UI_INSTANCE_FILE: &str = "ui.instance";
pub const TRAY_INSTANCE_FILE: &str = "tray.instance";

const CONNECT_TIMEOUT: Duration = Duration::from_millis(200);
const IO_TIMEOUT: Duration = Duration::from_millis(300);
const MAX_REQUEST_LINE_BYTES: u64 = 256;
const MAX_REPLY_LINE_BYTES: u64 = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceCommand {
    Ping,
    Focus,
    OpenAddUrl,
    OpenSettings,
}

impl InstanceCommand {
    fn as_wire(self) -> &'static str {
        match self {
            Self::Ping => "PING",
            Self::Focus => "FOCUS",
            Self::OpenAddUrl => "OPEN_ADD_URL",
            Self::OpenSettings => "OPEN_SETTINGS",
        }
    }

    fn from_wire(raw: &str) -> Option<Self> {
        match raw {
            "PING" => Some(Self::Ping),
            "FOCUS" => Some(Self::Focus),
            "OPEN_ADD_URL" => Some(Self::OpenAddUrl),
            "OPEN_SETTINGS" => Some(Self::OpenSettings),
            _ => None,
        }
    }
}

pub struct InstanceGuard {
    path: PathBuf,
    expected_content: String,
    port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for InstanceGuard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let addr = SocketAddr::from(([127, 0, 0, 1], self.port));
        let _ = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        if let Ok(current) = fs::read_to_string(&self.path) {
            if current == self.expected_content {
                let _ = fs::remove_file(&self.path);
            }
        }
    }
}

pub fn send_instance_command(config_dir: &Path, filename: &str, cmd: InstanceCommand) -> bool {
    let path = config_dir.join(filename);
    let Ok(raw) = fs::read_to_string(&path) else {
        return false;
    };
    let mut parts = raw.split_whitespace();
    let Some(port) = parts.next().and_then(|p| p.parse::<u16>().ok()) else {
        return false;
    };
    let Some(nonce) = parts.next() else {
        return false;
    };
    if nonce.is_empty() {
        return false;
    }

    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    if writeln!(stream, "{nonce} {}", cmd.as_wire()).is_err() {
        return false;
    }
    let _ = stream.flush();

    let mut reply = String::new();
    let mut reader = BufReader::new(stream).take(MAX_REPLY_LINE_BYTES);
    reader.read_line(&mut reply).is_ok() && reply.trim() == "OK"
}

pub fn is_instance_running(config_dir: &Path, filename: &str) -> bool {
    send_instance_command(config_dir, filename, InstanceCommand::Ping)
}

pub fn focus_existing_ui(config_dir: &Path) -> bool {
    send_instance_command(config_dir, UI_INSTANCE_FILE, InstanceCommand::Focus)
}

pub fn send_ui_command(config_dir: &Path, cmd: InstanceCommand) -> bool {
    send_instance_command(config_dir, UI_INSTANCE_FILE, cmd)
}

pub fn bind_instance<F>(
    config_dir: &Path,
    filename: &str,
    on_focus: F,
) -> anyhow::Result<InstanceGuard>
where
    F: Fn() + Send + 'static,
{
    bind_instance_with_commands(config_dir, filename, move |cmd| {
        if cmd == InstanceCommand::Focus {
            on_focus();
        }
    })
}

pub fn bind_instance_with_commands<F>(
    config_dir: &Path,
    filename: &str,
    on_command: F,
) -> anyhow::Result<InstanceGuard>
where
    F: Fn(InstanceCommand) + Send + 'static,
{
    lindm_core::ensure_private_dir(config_dir).with_context(|| {
        format!(
            "failed to create instance config directory {}",
            config_dir.display()
        )
    })?;

    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .context("failed to bind local instance listener")?;
    let port = listener
        .local_addr()
        .context("failed to determine instance listener address")?
        .port();
    let nonce = random_hex_16()?;
    let expected_content = format!("{port} {nonce}\n");
    let path = config_dir.join(filename);
    write_private_instance_file(&path, expected_content.as_bytes())?;

    let stop = Arc::new(AtomicBool::new(false));
    let stop_flag = stop.clone();
    let expected_nonce = nonce;
    let thread = thread::spawn(move || {
        for stream in listener.incoming() {
            if stop_flag.load(Ordering::SeqCst) {
                break;
            }
            let Ok(mut conn) = stream else {
                continue;
            };
            let _ = conn.set_read_timeout(Some(IO_TIMEOUT));
            let _ = conn.set_write_timeout(Some(IO_TIMEOUT));
            let mut line = String::new();
            let read_ok = {
                let mut reader = BufReader::new(&conn).take(MAX_REQUEST_LINE_BYTES);
                reader.read_line(&mut line).is_ok()
            };
            if !read_ok {
                continue;
            }
            let mut parts = line.split_whitespace();
            let (Some(got_nonce), Some(cmd), None) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            if !constant_time_eq(got_nonce.as_bytes(), expected_nonce.as_bytes()) {
                continue;
            }
            match InstanceCommand::from_wire(cmd) {
                Some(InstanceCommand::Ping) => {
                    let _ = conn.write_all(b"OK\n");
                }
                Some(other) => {
                    on_command(other);
                    let _ = conn.write_all(b"OK\n");
                }
                None => {}
            }
        }
    });

    Ok(InstanceGuard {
        path,
        expected_content,
        port,
        stop,
        thread: Some(thread),
    })
}

fn random_hex_16() -> anyhow::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::getrandom(&mut bytes)
        .map_err(|err| anyhow::anyhow!("failed to generate instance nonce: {err}"))?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= std::hint::black_box(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

fn write_private_instance_file(path: &Path, contents: &[u8]) -> anyhow::Result<()> {
    let suffix = random_hex_16()?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("instance");
    let tmp_path = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => {
            parent.join(format!(".{file_name}.{suffix}.tmp"))
        }
        _ => PathBuf::from(format!(".{file_name}.{suffix}.tmp")),
    };

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp_path)
        .with_context(|| format!("failed to open temp instance file {}", tmp_path.display()))?;
    let write_res = (|| -> anyhow::Result<()> {
        file.write_all(contents)
            .with_context(|| format!("failed to write instance file {}", tmp_path.display()))?;
        file.sync_data()
            .with_context(|| format!("failed to sync instance file {}", tmp_path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))
                .with_context(|| format!("failed to chmod 0600 {}", tmp_path.display()))?;
        }
        Ok(())
    })();
    drop(file);

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = lindm_core::retry_transient_fs(|| fs::rename(&tmp_path, path)) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err).with_context(|| {
            format!(
                "failed to atomically replace instance file {} from {}",
                path.display(),
                tmp_path.display()
            )
        });
    }
    Ok(())
}
