# LinDM

<<<<<<< HEAD
LinDM is an open-source lightweight Linux download manager inspired by Neat Download Manager (NDM).
It pairs a pure Rust background daemon and GTK4 desktop window with a Manifest V3 browser extension for Chrome and Firefox.
The desktop app uses `rustls` with no Electron or Node.js runtime, so one Debian package works across Zorin OS 18, Ubuntu 24.04+, Debian, and Kali Linux.
=======
LinDM is a Linux download manager inspired by Neat Download Manager (NDM). It has a Rust background daemon, a GTK4 desktop app, and a Manifest V3 browser extension for Chrome and Firefox. Because the desktop app uses `rustls` with no Electron or Node.js runtime, a single `.deb` package runs on Zorin OS 18, Ubuntu 24.04+, Debian, and Kali Linux.
>>>>>>> ae99441 (update README.md)

## Quick Setup

### 1. Install LinDM

Run the install script to download the latest `.deb` from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest), verify its SHA-256 checksum, install the package, and enable `lindm.service`:

```bash
curl -fsSL https://raw.githubusercontent.com/jrproq/LinDM/main/install.sh | bash
```

If you prefer a manual install, `.deb` packages, standalone extension archives, and `SHA256SUMS.txt` are on the [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest) page.

### 2. Load the browser extension

- **Chrome, Brave, Chromium, or Edge**: open `chrome://extensions`, turn on Developer mode, click **Load unpacked**, and select `/usr/share/lindm/extensions/chrome/`.
- **Firefox**: install the signed `.xpi` from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest) if available, or open `about:debugging#/runtime/this-firefox`, click **Load Temporary Add-on...**, and select `/usr/share/lindm/extensions/firefox/manifest.json`.

### 3. Connect the extension

1. Open LinDM from your application menu (or run `lindm-ui`).
2. Click the LinDM icon in your browser toolbar, then click **Connect to LinDM**.
3. Check the 6-digit code in the popup and click **Approve** in the LinDM window.

If you need to connect manually, copy the token from **Settings > Copy Auth Token** in LinDM and paste it into the extension's Options page.

## Using the Extension

Matching downloads go to LinDM automatically, and you can pause or resume them from the popup toggle or the active downloads list. If the daemon is stopped, your browser downloads files normally.

To send a specific item, right-click any link, PDF, image, video, or audio element and choose **Download with LinDM**. The extension forwards it to the daemon along with your browser cookies and referer.

## Build from Source

Install `libgtk-4-dev`, `pkg-config`, Rust (via `rustup`), and Node.js 20+, then build the extension and `.deb` package:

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

## Uninstall

Stop the background service and remove the package:

```bash
systemctl --user disable --now lindm.service
sudo apt remove lindm
```

To also clear your saved settings, download history, and auth token, delete `~/.config/lindm`.
