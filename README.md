<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/lindm_dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/lindm_light.svg" />
    <img alt="LinDM logo" src="docs/assets/lindm_light.svg" width="144" height="144" />
  </picture>
  <h1>LinDM</h1>
  <p>Open-source native download manager for Linux and Windows.</p>
  <p>
    <a href="https://jrproq.github.io/LinDM/">Website &amp; Docs</a>
    &middot;
    <a href="https://github.com/jrproq/LinDM/releases/latest">Releases (v0.6.0)</a>
    &middot;
    <a href="https://addons.mozilla.org/en-US/firefox/addon/lindm-companion/">Firefox Add-on</a>
    &middot;
    <a href="https://jrproq.github.io/LinDM/privacy.html">Privacy Policy</a>
    &middot;
    <a href="https://github.com/jrproq/LinDM/issues">Issues</a>
  </p>
</div>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/lindm-linux-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/lindm-linux-light.png" />
    <img alt="LinDM v0.6.0 desktop window on Linux showing an active transfer, a paused download, and a completed file" src="docs/assets/lindm-linux-light.png" width="980" height="560" />
  </picture>
</p>

LinDM pairs a Rust background daemon (`lindm-daemon`) with a native desktop window and browser extensions for Firefox (Manifest V2) and Chromium-based browsers (Manifest V3). It uses `rustls` with no Electron or Node.js runtime, keeps all download data on your machine, and ships as a `.deb` package on Linux and a per-user installer or portable ZIP on 64-bit Windows 10 and 11.

## Supported Platforms

| Platform | Desktop UI | Background Service | Packaging |
| --- | --- | --- | --- |
| **Linux** (Zorin OS 18, Ubuntu 24.04+, Debian, Kali Linux) | GTK4 (`lindm-ui`) | `systemd` user service (`lindm.service`) | `.deb` package (`lindm_<version>_amd64.deb`) |
| **Windows 10 / 11** (64-bit) | `eframe`/`egui` (`lindm-ui-win.exe`) + tray (`lindm-tray.exe`) | `lindm-daemon.exe` (starts with tray or window) | Per-user Inno Setup `.exe` (no admin prompt) &amp; portable `.zip` |

## What v0.6.0 Includes

- **Segmented transfers and queue control:** Splits downloads across 1 to 32 connections (default 8), runs 1 to 16 concurrent transfers (default 3), supports pause/resume, bandwidth throttling, HTTP/SOCKS5 proxies, and optional file-category folders.
- **Crash-safe state:** Persists transfer progress to a local SQLite database with WAL checkpoints so active and paused downloads pick up where they left off after a restart.
- **Native desktop experience:** Supports Light, Dark, and System themes, keeps active downloads running in the system tray when the window closes (`close_to_tray`, on by default), and shows an optional completion dialog with a "Never show this again" checkbox.
- **Browser handoff:** Catches downloads automatically from Firefox (including Zen) and Chromium-based browsers (Chrome, Brave, Chromium, Edge), or sends any link, PDF, image, video, or audio item via the right-click **Download with LinDM** menu with cookies and referer preserved.
- **Local-only security model:** Listens on `127.0.0.1` only (default port `47291`), separates full desktop authentication (`auth.token`) from the scoped browser token (`extension.token`), tags finished Windows downloads with NTFS Mark of the Web (`Zone.Identifier`), and sends zero telemetry. The optional startup update check fetches only public GitHub release metadata and can be disabled in Settings.

## Installation

Full setup guides and checksum notes are also available on the [documentation site](https://jrproq.github.io/LinDM/#guides).

### Linux

Run the install script to download the latest `.deb` from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest), verify its SHA-256 checksum against `SHA256SUMS.txt`, install the package, register Firefox native messaging (and Zen Browser if `~/.zen` exists), and enable `lindm.service`:

```bash
curl -fsSL https://raw.githubusercontent.com/jrproq/LinDM/main/install.sh | bash
```

For manual installation, download `lindm_<version>_amd64.deb` and `SHA256SUMS.txt` from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest).

### Windows

Run the PowerShell installer to download the latest 64-bit setup executable, verify its SHA-256 checksum, and launch installation (per-user, no administrator prompt required):

```powershell
irm https://raw.githubusercontent.com/jrproq/LinDM/main/install.ps1 | iex
```

Manual downloads on [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest):

- **Installer (`LinDM-Setup-<version>-x64.exe`):** Installs for your user account, registers Firefox native messaging, and optionally starts LinDM at sign-in.
- **Portable ZIP (`LinDM-portable-<version>-x64.zip`):** Extract all files into one folder and launch `lindm-daemon.exe` and `lindm-tray.exe` (or open `lindm-ui-win.exe` directly). To register Firefox auto-pairing for a portable copy, run:

```powershell
.\register-native-host.ps1
```

## Browser Extension Setup

### 1. Install the extension

- **Firefox (140+):** Install [LinDM Companion from Firefox Add-ons](https://addons.mozilla.org/en-US/firefox/addon/lindm-companion/). For temporary or manual loading, open `about:debugging#/runtime/this-firefox`, click **Load Temporary Add-on...**, and select `/usr/share/lindm/extensions/firefox/manifest.json` on Linux or `lindm-firefox.zip` from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest).
- **Chromium-based browsers (Chrome 123+, Brave, Chromium, Edge):** Unzip `lindm-chrome.zip` from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest) (already unpacked at `/usr/share/lindm/extensions/chrome/` on Linux), open `chrome://extensions`, enable **Developer mode**, and click **Load unpacked**.

### 2. Pair with LinDM

- **Firefox:** Connects automatically through the `com.lindm.host` native messaging host registered during installation.
- **Chromium-based browsers:**
  1. Open LinDM (`lindm-ui` on Linux, `lindm-ui-win.exe` on Windows).
  2. Click the LinDM toolbar icon and select **Connect to LinDM**.
  3. Confirm the 6-digit pairing code and click **Approve** in LinDM.
- **Manual fallback:** Copy the scoped token from **Settings > Copy Extension Token** in LinDM and paste it into the extension's Options page.

When `lindm-daemon` is stopped, browser downloads fall back to normal browser handling.

## Keyboard Shortcuts

| Action | Linux (GTK4) | Windows (`egui`) |
| --- | --- | --- |
| Add download URL | `Ctrl+N` | `Ctrl+N` |
| Paste URL from clipboard | `Ctrl+V` | `Ctrl+V` |
| Search downloads | `Ctrl+F` | `Ctrl+F` |
| Pause / resume selected | `Space` | `Space` |
| Select all / clear selection | `Ctrl+A` / `Ctrl+Shift+A` | `Ctrl+A` / `Ctrl+Shift+A` |
| Remove from list / delete file | `Delete` / `Shift+Delete` | `Delete` / `Shift+Delete` |
| Open Settings | `Ctrl+,` | `Ctrl+,` |
| Close search, selection, or dialog | `Escape` | `Escape` |

## Architecture &amp; Workspace

```text
crates/
  lindm-core/     Download engine, segmented HTTP range worker, SQLite store, settings
  lindm-daemon/   Localhost HTTP + WebSocket API (127.0.0.1:47291), auth, native host
  lindm-client/   Shared daemon HTTP/WS client, table model, formatting, theme persistence
  lindm-ui/       Linux GTK4 desktop window and StatusNotifier system tray
  lindm-ui-win/   Windows eframe/egui desktop window and tray-icon companion
extension/        TypeScript browser extension (Chrome MV3 & Firefox MV2)
packaging/        Debian packaging, systemd unit, native messaging, Inno Setup scripts
docs/             Static documentation website published to GitHub Pages
```

## Build from Source

Requires Rust `1.89+` (`rustup`) and Node.js `20+` (for the browser extension).

### Linux

Install `libgtk-4-dev` and `pkg-config`, then build the extensions and `.deb` package:

```bash
npm --prefix extension ci
npm --prefix extension run build:all
./packaging/build-deb.sh
```

Verify formatting, lints, and tests:

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
npm --prefix extension run lint
npm --prefix extension test
```

### Windows (PowerShell)

Install Rust `1.89+` (MSVC toolchain) and Inno Setup 6 (`ISCC.exe`). Build the binaries, per-user installer, portable ZIP, and `SHA256SUMS.txt` into `dist\windows`:

```powershell
pwsh -File packaging/windows/build-windows.ps1
```

Run the Windows crate tests (excluding the Linux-only GTK4 crate):

```powershell
cargo test -p lindm-core -p lindm-daemon -p lindm-client -p lindm-ui-win -- --test-threads=2
```

## Troubleshooting

- **Extension says LinDM is unreachable:** Check that `lindm-daemon` is running (`systemctl --user status lindm.service` on Linux, or launch LinDM from the Start Menu / tray on Windows) and listening on port `47291` (or your custom `LINDM_PORT`). You can also run `lindm-ui --check` (Linux) or `lindm-ui-win.exe --check` (Windows) to test daemon connectivity.
- **No `systemd` user session during Linux install:** Run `systemctl --user daemon-reload && systemctl --user enable --now lindm.service` from inside your desktop session.
- **Chromium pairing popup does not appear:** Open the LinDM desktop window first, or use **Settings > Copy Extension Token** and paste the token in the extension's Options page.
- **Custom daemon port or config directory:** Both `lindm-daemon` and the desktop apps accept `--port <port>` / `LINDM_PORT` and `--config-dir <path>` / `LINDM_CONFIG_DIR`.

## Uninstall

### Linux

```bash
systemctl --user disable --now lindm.service
sudo apt remove lindm
```

Delete `~/.config/lindm` to remove saved settings, download history, and tokens. If you used Zen Browser, also remove `~/.zen/native-messaging-hosts/com.lindm.host.json`.

### Windows

- **Installed version:** Remove LinDM from **Windows Settings > Apps > Installed apps** or run `unins000.exe` in the install folder. This stops LinDM processes and cleans up shortcuts, autostart, and Firefox native messaging.
- **Portable version:** If you registered Firefox pairing, run `.\register-native-host.ps1 -Uninstall`, then delete the folder.

Delete `%LOCALAPPDATA%\lindm` to remove saved settings, download history, and tokens.

## License

LinDM is released under the [MIT License](LICENSE).
