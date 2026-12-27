<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/lindm_dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/lindm_light.svg" />
    <img alt="LinDM logo" src="docs/assets/lindm_light.svg" width="128" height="128" />
  </picture>
  <h1>LinDM</h1>
  <p>A fast, native download manager for Linux and Windows built in Rust with GTK4 and <code>egui</code>, paired with Firefox and Chromium browser extensions.</p>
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
    <img alt="LinDM desktop window on Linux showing an active transfer, a paused download, and a completed file" src="docs/assets/lindm-linux-light.png" width="980" height="560" />
  </picture>
</p>

## Features

- Multi-connection HTTP downloads with pause, resume, speed limits, HTTP/SOCKS5 proxy support, and optional category folders.
- Crash-safe local queue backed by SQLite so interrupted transfers pick up where they left off after a reboot.
- Native desktop apps with Light, Dark, and System themes: GTK4 with a system tray on Linux, and `egui` with a tray companion on Windows 10 and 11.
- Browser handoff for Firefox (including Zen) and Chromium-based browsers (Chrome, Brave, Chromium, Edge), preserving session cookies and referers.
- Runs on pure-Rust `rustls` with no Electron or Node.js runtime required.

## Installation

### Linux (.deb)

```bash
curl -fsSL https://raw.githubusercontent.com/jrproq/LinDM/main/install.sh | bash
```

Supports 64-bit Debian-based distributions. The script verifies the `.deb` against `SHA256SUMS.txt`, installs it, registers the Firefox native messaging host (and Zen Browser if `~/.zen` exists), and enables `lindm.service`.

### Windows (64-bit)

```powershell
irm https://raw.githubusercontent.com/jrproq/LinDM/main/install.ps1 | iex
```

Verifies the setup executable against `SHA256SUMS.txt` and runs a per-user Inno Setup install (no admin prompt required). For portable copies, extract the ZIP from Releases and run `.\register-native-host.ps1` if you want automatic Firefox pairing.

For manual `.deb` packages, portable ZIPs, and checksum verification, download from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest) or see the [Install Guide](docs/guide.html#install).

## Browser Extension

- **Firefox (including Zen):** Install [LinDM Companion from Firefox Add-ons](https://addons.mozilla.org/en-US/firefox/addon/lindm-companion/). It pairs automatically through the `com.lindm.host` native messaging host registered during install. For temporary loading, open `about:debugging#/runtime/this-firefox`, click **Load Temporary Add-on...**, and pick `/usr/share/lindm/extensions/firefox/manifest.json` on Linux or `lindm-firefox.zip` from Releases.
- **Chromium (Chrome, Brave, Chromium, Edge):** Unzip `lindm-chrome.zip` from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest) (already unpacked at `/usr/share/lindm/extensions/chrome/` on Linux), open `chrome://extensions`, enable **Developer mode**, and click **Load unpacked**. Then open LinDM, click the toolbar icon, select **Connect to LinDM**, confirm the 6-digit code, and click **Approve**.
- **Manual token fallback:** Copy the scoped token from **Settings > Copy Extension Token** in LinDM and paste it into the extension Options page. When `lindm-daemon` is stopped, browser downloads fall back to normal browser handling.

See [docs/guide.html](docs/guide.html#browser-extension) for the full extension setup guide.

## Usage & Shortcuts

Both Linux and Windows desktop apps share the same keyboard shortcuts:

| Action | Shortcut |
| --- | --- |
| Add download URL | `Ctrl+N` |
| Paste URL from clipboard | `Ctrl+V` |
| Search downloads | `Ctrl+F` |
| Pause / resume selected | `Space` |
| Select all / clear selection | `Ctrl+A` / `Ctrl+Shift+A` |
| Remove from list / delete file | `Delete` / `Shift+Delete` |
| Open Settings | `Ctrl+,` |
| Close search, selection, or dialog | `Escape` |

**CLI options** (accepted by `lindm-daemon` and the desktop apps):

- `--check`: Test connectivity to the running daemon (`lindm-ui --check` on Linux, `lindm-ui-win.exe --check` on Windows).
- `--port <port>` / `LINDM_PORT`: Override the default localhost port (`47291`).
- `--config-dir <path>` / `LINDM_CONFIG_DIR`: Override the config, database, and token directory.

## Security & Privacy

- `lindm-daemon` binds exclusively to `127.0.0.1` (default port `47291`).
- Full desktop authentication is kept separate from the scoped browser extension token.
- Finished Windows downloads are tagged with NTFS Mark of the Web.
- Zero telemetry, analytics, or accounts. The optional startup update check fetches only public GitHub release metadata and can be turned off in Settings.

Read the full [Privacy Policy](docs/privacy.html).

## Architecture, Build & Testing

```text
crates/
  lindm-core/     Segmented HTTP download engine, SQLite store, settings
  lindm-daemon/   Localhost HTTP/WebSocket daemon, auth, native messaging host
  lindm-client/   Shared daemon client, queue model, formatting
  lindm-ui/       Linux GTK4 app and system tray
  lindm-ui-win/   Windows eframe/egui app and tray companion
extension/        TypeScript browser extension (Firefox MV2 & Chrome MV3)
packaging/        Debian packaging, systemd unit, native host, Inno Setup scripts
docs/             Static website and guides (GitHub Pages)
install.sh        Linux installer script
install.ps1       Windows PowerShell installer script
```

**Prerequisites:** Rust `1.89+` and Node.js `22` (or `20+`) for the extension. Linux also needs `libgtk-4-dev`, `pkg-config`, and `xvfb` (for headless GTK4 tests). Windows packaging needs the MSVC toolchain and Inno Setup 6 (`ISCC.exe`). See [packaging/README.md](packaging/README.md) for packaging details.

### Build & Package

Linux (extensions and `.deb` package):

```bash
npm --prefix extension ci
npm --prefix extension run build:all
./packaging/build-deb.sh
```

Windows (PowerShell; outputs installer, portable ZIP, and `SHA256SUMS.txt` into `dist\windows`):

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

## Troubleshooting & Uninstall

- **Extension reports LinDM unreachable:** Check `systemctl --user status lindm.service` on Linux (or open LinDM on Windows), and run `lindm-ui --check` or `lindm-ui-win.exe --check` to test port `47291`.
- **No `systemd` user session during Linux install:** Run `systemctl --user daemon-reload && systemctl --user enable --now lindm.service` inside your desktop session.
- **Chromium pairing popup does not appear:** Open the LinDM desktop window first, or paste the scoped token from **Settings > Copy Extension Token** into the extension Options page.

**Uninstall on Linux:**

```bash
systemctl --user disable --now lindm.service
sudo apt remove lindm
```

Delete `~/.config/lindm` to clear saved settings, history, and tokens. If you used Zen Browser, also remove `~/.zen/native-messaging-hosts/com.lindm.host.json`.

**Uninstall on Windows:**

Remove LinDM from **Settings > Apps > Installed apps** (or run `unins000.exe` in the install folder). For portable copies where you registered Firefox pairing, run `.\register-native-host.ps1 -Uninstall` before deleting the folder. Delete `%LOCALAPPDATA%\lindm` to clear saved settings, history, and tokens.

## License

MIT. See [LICENSE](LICENSE).
