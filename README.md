<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/lindm_dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/lindm_light.svg" />
    <img alt="LinDM logo" src="docs/assets/lindm_light.svg" width="128" height="128" />
  </picture>
  <h1>LinDM</h1>
  <p>Native download manager for Linux and Windows written in Rust (GTK4 and <code>egui</code>), with companion extensions for Firefox and Chromium browsers.</p>
  <p>
    <a href="https://jrproq.github.io/LinDM/">Website</a>
    &middot;
    <a href="https://github.com/jrproq/LinDM/releases/latest">Releases</a>
    &middot;
    <a href="https://jrproq.github.io/LinDM/guide.html">Install Guide</a>
    &middot;
    <a href="https://jrproq.github.io/LinDM/privacy.html">Privacy</a>
    &middot;
    <a href="https://github.com/jrproq/LinDM/issues">Issues</a>
  </p>
</div>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/lindm-linux-dark.png" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/lindm-linux-light.png" />
    <img alt="LinDM desktop window on Linux showing the split navigation rail with queue filter counts, an active segmented download with progress bar and live speed, a paused transfer, completed files, and the Ready status bar" src="docs/assets/lindm-linux-light.png" width="980" height="580" />
  </picture>
</p>

## Overview

LinDM separates transfer execution from the desktop interface. A background Rust daemon (`lindm-daemon`) runs segmented HTTP downloads and stores queue and segment checkpoints in SQLite, while native desktop clients (`lindm-ui` on Linux GTK4, `lindm-ui-win` on Windows `eframe`/`egui`) and browser extensions talk to it over localhost. Closing the window leaves active transfers running in the system tray, and interrupted jobs resume after a restart.

- Segmented HTTP downloads for range-capable servers, with pause, resume, bandwidth caps, HTTP/SOCKS5 proxy support, and optional category folders.
- Split-rail desktop interface with queue filters (`All Downloads`, `Active`, `Paused`, `Completed`, `Failed`), inline transfer rows, expandable per-segment details, inline Settings, and Light, Dark, and System themes on both Linux (GTK4) and Windows (`egui`).
- Browser handoff for Firefox (including Zen Browser) and Chromium-based browsers (Chrome, Brave, Chromium, Edge), passing session cookies and referers in memory.
- Pure-Rust TLS via `rustls` with `#![forbid(unsafe_code)]` across all workspace crates and no Electron or Node.js runtime dependency.

## Installation

### Linux (64-bit `.deb`)

```bash
curl -fsSL https://raw.githubusercontent.com/jrproq/LinDM/main/install.sh | bash
```

Supports 64-bit Debian-based distributions (tested on Ubuntu, Debian, Zorin OS, and Kali Linux). The script fetches the latest `.deb` from GitHub Releases, verifies it against `SHA256SUMS.txt`, installs the package, registers the Firefox native messaging host (plus Zen Browser if `~/.zen` exists), and enables `lindm.service`.

### Windows (64-bit)

```powershell
irm https://raw.githubusercontent.com/jrproq/LinDM/main/install.ps1 | iex
```

Downloads the latest `LinDM-Setup-<version>-x64.exe`, verifies it against `SHA256SUMS.txt`, and runs a per-user Inno Setup install (no UAC admin prompt). For portable use, extract `LinDM-portable-<version>-x64.zip` from Releases and run `.\register-native-host.ps1` if you want automatic Firefox pairing.

Manual `.deb` packages, Windows installers, portable ZIPs, and `SHA256SUMS.txt` are published on [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest). See the [Install Guide](https://jrproq.github.io/LinDM/guide.html#install) for manual checksum verification.

## Browser Extension

### Firefox and Zen Browser

Install [LinDM Companion from Firefox Add-ons](https://addons.mozilla.org/en-US/firefox/addon/lindm-companion/). It pairs automatically through the `com.lindm.host` native messaging host registered during installation.

To load the extension temporarily for local testing, open `about:debugging#/runtime/this-firefox`, click **Load Temporary Add-on...**, and select `/usr/share/lindm/extensions/firefox/manifest.json` on Linux or `lindm-firefox.zip` from Releases.

### Chrome, Brave, Edge, and Chromium

1. Download and unzip `lindm-chrome.zip` from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest) (on Linux, the `.deb` already unpacks it to `/usr/share/lindm/extensions/chrome/`).
2. Open `chrome://extensions`, enable **Developer mode**, and click **Load unpacked**.
3. Open the LinDM desktop window, click the LinDM toolbar icon, select **Connect to LinDM**, confirm the 6-digit code, and click **Approve**.

If automatic or code pairing is unavailable, copy the scoped token from **Settings > Copy Extension Token** in LinDM and paste it into the extension Options page. When `lindm-daemon` is stopped, browser downloads fall back to normal browser handling. Full steps are in the [Browser Extension Guide](https://jrproq.github.io/LinDM/guide.html#browser-extension).

## Usage

### Keyboard Shortcuts

Shared bindings on Linux and Windows:

| Action | Shortcut |
| --- | --- |
| Add download URL | `Ctrl+N` |
| Paste URL from clipboard | `Ctrl+V` |
| Search downloads | `Ctrl+F` |
| Pause / resume selected | `Space` |
| Select all / clear selection | `Ctrl+A` / `Ctrl+Shift+A` |
| Remove from list / delete file | `Delete` / `Shift+Delete` |
| Toggle Settings view | `Ctrl+,` |
| Close settings, search, selection, or drawer | `Escape` |

On Linux (`lindm-ui`), `Ctrl+I` toggles the details drawer, `Ctrl+O` opens the folder for a selected item, and `Ctrl+Q` quits the window.

### CLI Options

Accepted by `lindm-daemon` and the desktop apps:

- `--check`: Test connectivity to the running daemon (`lindm-ui --check` on Linux, `lindm-ui-win.exe --check` on Windows).
- `--port <port>` or `LINDM_PORT`: Override the default loopback port (`47291`).
- `--config-dir <path>` or `LINDM_CONFIG_DIR`: Override the config, SQLite database, and token directory.

On Windows, `lindm-ui-win.exe` also accepts `--add-url` and `--settings` to open directly on those actions.

## Security and Privacy

- `lindm-daemon` binds only to `127.0.0.1` (default port `47291`).
- Desktop clients authenticate with a full local token (`auth.token`), separate from the scoped browser extension token (`extension.token`).
- Completed Windows downloads are tagged with NTFS Mark of the Web (`Zone.Identifier`).
- No telemetry, analytics, or user accounts. The optional startup update check requests public GitHub Releases metadata and can be disabled in Settings.

See the [Privacy Policy](https://jrproq.github.io/LinDM/privacy.html) for details on extension data handling.

## Architecture and Development

```text
crates/
  lindm-core/     Segmented HTTP download engine, SQLite store, settings
  lindm-daemon/   Localhost HTTP/WebSocket daemon, auth, native messaging host
  lindm-client/   Shared daemon client, queue model, theme & layout prefs
  lindm-ui/       Linux GTK4 app and system tray
  lindm-ui-win/   Windows eframe/egui app and tray companion
extension/        TypeScript browser extension (Firefox MV2 & Chrome MV3)
packaging/        Debian packaging, systemd unit, native host, Inno Setup scripts
docs/             Static website and guides (GitHub Pages)
install.sh        Linux installer script
install.ps1       Windows PowerShell installer script
```

**Prerequisites:** Rust `1.89+` and Node.js `20+` (CI uses `22`) for the browser extension. Linux builds also require `libgtk-4-dev`, `pkg-config`, and `xvfb` (for headless GTK4 tests). Windows packaging requires the MSVC toolchain and Inno Setup 6 (`ISCC.exe`). See [packaging/README.md](packaging/README.md) for packaging layout.

### Build and Package

Linux (extensions and `.deb` package):

```bash
npm --prefix extension ci
npm --prefix extension run build:all
./packaging/build-deb.sh
```

Windows (PowerShell; outputs installer, portable ZIP, and `SHA256SUMS.txt` under `dist\windows`):

```powershell
pwsh -File packaging/windows/build-windows.ps1
```

### Verification Commands

```bash
# Formatting and Clippy (Linux workspace)
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings

# Full Rust workspace tests (headless GTK4)
xvfb-run -a cargo test --workspace -- --test-threads=2

# Windows crates only (excludes Linux-only GTK4 crate)
cargo clippy -p lindm-core -p lindm-daemon -p lindm-client -p lindm-ui-win --all-targets -- -D warnings
cargo test -p lindm-core -p lindm-daemon -p lindm-client -p lindm-ui-win -- --test-threads=2

# Browser extension lint and tests
npm --prefix extension run lint
npm --prefix extension test
```

## Troubleshooting and Uninstall

- If the extension reports LinDM as unreachable, check `systemctl --user status lindm.service` on Linux (or launch LinDM on Windows), then run `lindm-ui --check` or `lindm-ui-win.exe --check` to verify port `47291`.
- If `install.sh` ran without an active `systemd` user session, enable the service inside your desktop session: `systemctl --user daemon-reload && systemctl --user enable --now lindm.service`.
- If the Chromium pairing popup does not appear, open the LinDM desktop window first, or paste the scoped token from **Settings > Copy Extension Token** into the extension Options page.

### Uninstall on Linux

```bash
systemctl --user disable --now lindm.service
sudo apt remove lindm
```

Delete `~/.config/lindm` to remove saved settings, history, and tokens. If you used Zen Browser, also delete `~/.zen/native-messaging-hosts/com.lindm.host.json`.

### Uninstall on Windows

Remove LinDM from **Settings > Apps > Installed apps** or run `unins000.exe` in the install folder. For portable copies where you registered Firefox pairing, run `.\register-native-host.ps1 -Uninstall` before deleting the folder. Delete `%LOCALAPPDATA%\lindm` to clear saved settings, history, and tokens.

## License

MIT. See [LICENSE](LICENSE).
