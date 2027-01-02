<div align="center">
  <img alt="rustdownload logo" src="docs/assets/rustdownload-icon.png" width="112" height="112" />
  <h1>rustdownload</h1>
  <p>Cross-platform desktop download manager in Rust (`v1.0.0`), with a unified GPUI interface for Linux (Vulkan) and Windows (DirectX) and companion extensions for Firefox and Chromium browsers.</p>
  <p>
    <a href="https://jrproq.github.io/rustdownload/">Website</a>
    &middot;
    <a href="https://github.com/jrproq/rustdownload/releases/latest">Releases</a>
    &middot;
    <a href="https://jrproq.github.io/rustdownload/guide.html">Install Guide</a>
    &middot;
    <a href="https://jrproq.github.io/rustdownload/privacy.html">Privacy</a>
    &middot;
    <a href="https://github.com/jrproq/rustdownload/issues">Issues</a>
  </p>
</div>

## Overview

`rustdownload` separates transfer execution from the desktop interface. A local background daemon (`rustdownload-daemon`) runs multi-segment HTTP downloads and persists queue state and segment checkpoints in SQLite, while a unified native GPUI desktop app (`rustdownload`, rendering on Vulkan on Linux and DirectX on Windows) and browser extensions talk to it over `127.0.0.1:47291`. Closing the main window leaves transfers running in the system tray, and interrupted jobs resume cleanly after restarts.

- **Multi-segment HTTP engine**: Splits range-capable files across parallel connections with pause/resume, adaptive rate-limit handling, per-download or global speed limits, HTTP/SOCKS5 proxy support, and SHA-256/SHA-512 checksum verification.
- **Customizable category folders & arbitrary save paths**: Route completed files into configurable category folders by extension, or pick any directory on disk per download.
- **3-tab Progress window**: Dedicated transfer window showing live Status (aggregate progress bar, per-segment map, speed, ETA), Speed Limiter, and Options on completion.
- **Standalone Completion window & OS notifications**: Notifies when transfers finish or fail with one-click `Open File` and `Open Folder` actions, even while the main window is closed to the tray.
- **System tray & single-instance activation**: Linux StatusNotifierItem (`ksni`) and Windows Win32 (`tray-icon`) tray menus (`Show`, `Add URL`, `Pause All`, `Resume All`, `Quit`), with automatic focus of the running instance on relaunch.
- **Browser extension**: Intercepts downloads and page media from Firefox (including Zen Browser) and Chromium-based browsers (Chrome, Brave, Chromium, Edge), forwarding session cookies and referers in memory.
- **Pure-Rust TLS & strict safety**: `rustls` in the daemon, zero TLS/database/GTK crates in the desktop UI, `#![forbid(unsafe_code)]` across all workspace crates, and no Electron or Node.js runtime dependency.

## Installation

### Linux (64-bit `.deb`)

```bash
curl -fsSL https://raw.githubusercontent.com/jrproq/rustdownload/main/install.sh | bash
```

Supports 64-bit Debian-based distributions (Ubuntu, Debian, Zorin OS, Kali Linux). The script downloads `rustdownload_<version>_amd64.deb` from GitHub Releases, verifies it against `SHA256SUMS.txt`, installs the package, registers the Firefox native messaging host (`com.rustdownload.host`, plus Zen Browser if `~/.zen` exists), and enables `rustdownload.service`.

### Windows (64-bit)

```powershell
irm https://raw.githubusercontent.com/jrproq/rustdownload/main/install.ps1 | iex
```

Downloads `rustdownload-setup-<version>-x64.exe`, verifies its SHA-256 checksum against `SHA256SUMS.txt`, and runs a per-user Inno Setup install with no administrator prompt. For portable use, extract `rustdownload-portable-<version>-x64.zip` from Releases and run `.\register-native-host.ps1` if you want automatic Firefox pairing.

Manual `.deb` packages (`rustdownload_1.0.0_amd64.deb`), Windows installers, portable ZIPs, extension archives, and `SHA256SUMS.txt` are published on [GitHub Releases](https://github.com/jrproq/rustdownload/releases/latest). See the [Install Guide](https://jrproq.github.io/rustdownload/guide.html#install) for manual checksum verification.

## Browser Extension

### Firefox, Zen Browser, and LibreWolf

Install the signed extension in one click from [Firefox Add-ons (AMO)](https://addons.mozilla.org/en-US/firefox/addon/rustdownloader-companion/). It pairs automatically through the `com.rustdownload.host` native messaging host registered during installation. On sandboxed Flatpak browsers (such as Flatpak Zen), click **Connect** in the extension popup to complete one-time 6-digit pairing in `rustdownload`.

Note: `rustdownload-firefox.zip` in [GitHub Releases](https://github.com/jrproq/rustdownload/releases/latest) is the unsigned build archive; use Firefox Add-ons for normal Firefox and Zen installs.

### Chrome, Brave, Edge, and Chromium

1. Download and unzip `rustdownload-chrome.zip` from [GitHub Releases](https://github.com/jrproq/rustdownload/releases/latest) (on Linux, the `.deb` unpacks it to `/usr/share/rustdownload/extensions/chrome/`).
2. Open `chrome://extensions`, enable **Developer mode**, and click **Load unpacked**.
3. Open `rustdownload`, click the extension toolbar icon, select **Connect to rustdownload**, confirm the 6-digit code, and approve pairing.

When `rustdownload-daemon` is stopped, browser downloads fall back to normal browser handling. Full steps are in the [Browser Extension Guide](https://jrproq.github.io/rustdownload/guide.html#browser-extension).

## Usage

### Keyboard Shortcuts

Shared bindings on Linux and Windows (use `Cmd` instead of `Ctrl` on macOS):

| Action | Shortcut |
| --- | --- |
| Add download URL | `Ctrl+N` |
| Paste URL from clipboard | `Ctrl+V` |
| Focus search downloads | `Ctrl+F` |
| Toggle Settings view | `Ctrl+P` |
| Close dialog, exit Settings, or clear Search | `Escape` |
| Quit rustdownload cleanly | `Ctrl+Q` |

Right-click any download row to pause/resume, open its Progress window, open the file or destination folder, copy the URL, inspect full **Properties**, or remove the entry.

### CLI Options

Accepted by `rustdownload-daemon` and `rustdownload`:

- `--check`: Test connectivity to the running daemon (`rustdownload --check`).
- `--minimized`: Launch `rustdownload` minimized to the system tray (used by autostart).
- `--port <port>` or `RUSTDOWNLOAD_PORT`: Override the default loopback port (`47291`).
- `--config-dir <path>` or `RUSTDOWNLOAD_CONFIG_DIR`: Override the config, SQLite database, and token directory.

## Security and Privacy

- `rustdownload-daemon` binds only to `127.0.0.1` (default port `47291`).
- Desktop clients authenticate with a full local token (`auth.token`), separate from the scoped browser extension token (`extension.token`). Custom save directories (`save_dir`) require desktop authorization.
- Completed Windows downloads are tagged with NTFS Mark of the Web (`Zone.Identifier`).
- No telemetry, analytics, or accounts. The optional update check requests public GitHub Releases metadata through the local daemon and can be disabled in Settings.

See the [Privacy Policy](https://jrproq.github.io/rustdownload/privacy.html) for extension data handling details.

## Architecture and Build from Source

```text
crates/
  rustdownload-core/     Multi-segment HTTP engine, SQLite checkpoints, config, API types
  rustdownload-daemon/   Localhost HTTP/WebSocket daemon, auth, native messaging host
  rustdownload-client/   Headless daemon client, queue model, shared formatting helpers
  rustdownload-ui/       Unified cross-platform GPUI desktop app (Linux Vulkan & Windows DirectX)
extension/               TypeScript browser extension (Firefox MV2 & Chrome MV3)
packaging/               Debian packaging, systemd unit, native host, Inno Setup scripts
scripts/                 Icon generation from root rustdownload.png
docs/                    Static website and guides (GitHub Pages)
install.sh               Linux installer script
install.ps1              Windows PowerShell installer script
```

**Prerequisites:** Rust toolchain (`rust-version = "1.100"` in `Cargo.toml`) and Node.js `22+` for the browser extension. On Debian/Ubuntu Linux, install `pkg-config`, `libfontconfig-dev`, `libwayland-dev`, `libxkbcommon-dev`, `libxcb1-dev`, `libxkbcommon-x11-dev`, `libvulkan1`, and (for headless tests) `mesa-vulkan-drivers` and `xvfb`. Windows packaging requires the MSVC toolchain and Inno Setup 6 (`ISCC.exe`).

### Build and Package

Build release binaries in separate Cargo invocations to keep `rustdownload-core/engine` and TLS crates decoupled from `rustdownload-ui`:

```bash
cargo build --release --locked -p rustdownload-daemon
cargo build --release --locked -p rustdownload-ui
```

Linux extensions and `.deb` package (`target/debian/rustdownload_1.0.0_amd64.deb`):

```bash
npm --prefix extension ci
npm --prefix extension run build:all
./packaging/build-deb.sh
```

Windows installer, portable ZIP, and `SHA256SUMS.txt` under `dist\windows`:

```powershell
pwsh -File packaging/windows/build-windows.ps1
```

### Verification Commands

```bash
# Formatting and Clippy
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings

# Full Rust workspace tests (Linux headless with Lavapipe Vulkan ICD)
VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.json xvfb-run -a cargo test --workspace --all-targets -- --test-threads=1

# Windows tests
cargo nextest run --workspace --all-targets --locked

# Browser extension build, lint, and tests
npm --prefix extension run build:all
npm --prefix extension run lint
npm --prefix extension test
```

## Troubleshooting and Uninstall

- If the extension reports `rustdownload` as unreachable, check `systemctl --user status rustdownload.service` on Linux (or launch `rustdownload` on Windows), then run `rustdownload --check` to verify port `47291`.
- If `install.sh` ran without an active `systemd` user session, enable the service inside your desktop session: `systemctl --user daemon-reload && systemctl --user enable --now rustdownload.service`.

### Uninstall on Linux

```bash
systemctl --user disable --now rustdownload.service
sudo apt remove rustdownload
```

Delete `~/.config/rustdownload` and `~/.cache/rustdownload` to remove saved settings, history, and tokens. If you used Zen Browser, also remove `~/.zen/native-messaging-hosts/com.rustdownload.host.json`.

### Uninstall on Windows

Remove `rustdownload` from **Settings > Apps > Installed apps** or run `unins000.exe` in the install folder. For portable copies where you registered Firefox pairing, run `.\register-native-host.ps1 -Uninstall` before deleting the folder. Delete `%LOCALAPPDATA%\rustdownload` to clear saved settings, history, and tokens.

## License

MIT. See [LICENSE](LICENSE).
