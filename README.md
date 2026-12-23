<div align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/lindm_dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/lindm_light.svg" />
    <img alt="LinDM logo" src="docs/assets/lindm_light.svg" width="192" height="192" />
  </picture>
  <h1>LinDM</h1>
</div>

LinDM is an open-source download manager for Linux and Windows. It pairs a Rust background service with a native desktop window and browser extensions for Chrome (Manifest V3) and Firefox (Manifest V2). Because it uses `rustls` with no Electron or Node.js runtime, it stays small and installs cleanly across Linux distributions and Windows 10/11.

## Supported Platforms

- Linux (Zorin OS 18, Ubuntu 24.04+, Debian, and Kali Linux): GTK4 desktop app (`lindm-ui`), `systemd` user service or XDG autostart, and a single `.deb` package.
- Windows 10 and 11 (64-bit): desktop window (`eframe`/`egui`) that starts only when you open it, a lightweight system tray icon (`tray-icon`), a per-user Inno Setup installer (no admin rights required), and a portable ZIP.

## Features

- Splits downloads across multiple connections (default 8, up to 32) with pause and resume, a concurrent download queue, and optional speed limits.
- Saves progress to a local SQLite database with WAL checkpoints so active and paused downloads pick up where they left off after a restart.
- Tags finished Windows files with NTFS Mark of the Web (`Zone.Identifier`) so Windows knows they came from the internet.
- Listens on `127.0.0.1` only with token authentication, keeping the browser extension's scoped `extension.token` separate from full app access.
- Pairs automatically with Firefox over Native Messaging and with Chromium-based browsers via a 6-digit pairing code popup, with manual token copy as a fallback.
- Keeps downloads running in the system tray when you close the window (`close_to_tray`, on by default).
- Shows a completion dialog when a download finishes, with a "Never show this again" checkbox.
- Includes an optional desktop update check that only fetches public release metadata from GitHub with no user identifiers and can be disabled in Settings.

## Quick Setup

### 1. Install LinDM

#### Linux

Run the install script to download the latest `.deb` from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest), verify its SHA-256 checksum, install the package, register Firefox auto-pairing, and enable `lindm.service`:

```bash
curl -fsSL https://raw.githubusercontent.com/jrproq/LinDM/main/install.sh | bash
```

If you prefer a manual install, `.deb` packages, standalone extension archives, and `SHA256SUMS.txt` are on the [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest) page.

#### Windows

Run the PowerShell installer to download the latest 64-bit installer from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest), verify its SHA-256 checksum, and launch setup:

```powershell
irm https://raw.githubusercontent.com/jrproq/LinDM/main/install.ps1 | iex
```

You can also download `LinDM-Setup-<version>-x64.exe` (per-user installer) or `LinDM-portable-<version>-x64.zip` manually from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest) or the Windows CI artifacts.

- Installer: installs LinDM for your user account without an admin prompt, sets up Firefox auto-pairing, and optionally starts LinDM when you sign in.
- Portable ZIP: extract all files into one folder and run `lindm-daemon.exe` and `lindm-tray.exe` (or open `lindm-ui-win.exe` directly).

To enable Firefox auto-pairing with the portable ZIP, run the bundled script from the LinDM folder:

```powershell
.\register-native-host.ps1
```

### 2. Load the browser extension

- **Firefox**: install [LinDM Companion on Firefox Add-ons](https://addons.mozilla.org/en-US/firefox/addon/lindm-companion/). For manual or temporary loading, open `about:debugging#/runtime/this-firefox`, click **Load Temporary Add-on...**, and select `/usr/share/lindm/extensions/firefox/manifest.json` on Linux or `lindm-firefox.zip` from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest).
- **Chromium-based browsers (Chrome, Brave, Chromium, Edge)**: download `lindm-chrome.zip` from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest) and unzip it (on Linux, `/usr/share/lindm/extensions/chrome/` is already included), then open `chrome://extensions`, turn on Developer mode, and click **Load unpacked**.

### 3. Connect the extension

If you use Firefox, the installer registers native messaging so the extension connects automatically using `extension.token`.

For Chromium-based browsers:

1. Open LinDM from your application menu or system tray (`lindm-ui` on Linux, `lindm-ui-win.exe` on Windows).
2. Click the LinDM icon in your browser toolbar, then click **Connect to LinDM**.
3. Check the 6-digit code in the popup and click **Approve** in the LinDM window.

If you need to connect manually, copy the token from **Settings > Copy Extension Token** in LinDM and paste it into the extension's Options page.

## Using the Extension

Matching downloads go to LinDM automatically, and you can pause or resume them from the popup toggle or the active downloads list. If the background service is stopped, your browser downloads files normally.

To send a specific item, right-click any link, PDF, image, video, or audio element and choose **Download with LinDM**. The extension forwards it to LinDM along with your browser cookies and referer.

## Build from Source

### Linux

Install `libgtk-4-dev`, `pkg-config`, Rust 1.89+ (via `rustup`), and Node.js 20+, then build the extension and `.deb` package:

```bash
npm --prefix extension ci
npm --prefix extension run build:all
./packaging/build-deb.sh
```

Run the tests:

```bash
cargo test --workspace
npm --prefix extension run lint
npm --prefix extension test
```

### Windows (PowerShell)

Install Rust 1.89+ (MSVC toolchain) and Inno Setup 6 (`ISCC.exe`), plus Node.js 20+ if you also want to build the browser extension.

Build the binaries, per-user installer, portable ZIP, and `SHA256SUMS.txt` into `dist\windows`:

```powershell
pwsh -File packaging/windows/build-windows.ps1
```

Run the tests:

```powershell
cargo test -p lindm-core -p lindm-daemon -p lindm-client -p lindm-ui-win -- --test-threads=2
```

## Uninstall

### Linux

Stop the background service and remove the package:

```bash
systemctl --user disable --now lindm.service
sudo apt remove lindm
```

To also clear your saved settings, download history, and auth tokens, delete `~/.config/lindm`.

### Windows

- Installed version: uninstall LinDM from Windows Settings (Installed Apps) or run `unins000.exe` in the install folder. This stops running LinDM processes and removes shortcuts, sign-in autostart, and Firefox pairing.
- Portable version: if you ran `register-native-host.ps1`, remove the browser entries with `.\register-native-host.ps1 -Uninstall`, then delete the folder.

To also clear your saved settings, download history, and auth tokens, delete `%LOCALAPPDATA%\lindm`.

## License

LinDM is licensed under the [MIT License](LICENSE).
