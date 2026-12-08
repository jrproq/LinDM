# LinDM

LinDM is an open-source lightweight Linux download manager inspired by Neat Download Manager (NDM).
It pairs a pure Rust background daemon and GTK4 desktop window with a Manifest V3 browser extension for Chrome and Firefox.
The desktop app uses `rustls` with no Electron or Node.js runtime, so one Debian package works across Zorin OS 18, Ubuntu 24.04+, Debian, and Kali Linux.

## Quick Setup (3 Steps)

### 1. Install LinDM

Run the one-line installer to download the latest `.deb` from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest), verify its SHA-256 checksum, install it, and enable `lindm.service`:

```bash
curl -fsSL https://raw.githubusercontent.com/jrproq/LinDM/main/install.sh | bash
```

Manual `.deb` packages, standalone extension archives, and `SHA256SUMS.txt` are also available on the [GitHub Releases page](https://github.com/jrproq/LinDM/releases/latest).

### 2. Load the browser extension

- **Chrome, Brave, Chromium, or Edge**: open `chrome://extensions`, enable **Developer mode**, click **Load unpacked**, and select `/usr/share/lindm/extensions/chrome/`.
- **Firefox**: install the signed `.xpi` from [GitHub Releases](https://github.com/jrproq/LinDM/releases/latest) if provided, or open `about:debugging#/runtime/this-firefox`, click **Load Temporary Add-on...**, and select `/usr/share/lindm/extensions/firefox/manifest.json`.

### 3. Pair the extension (1-click)

1. Open **LinDM** from your application menu (or run `lindm-ui`).
2. Click the **LinDM** icon in your browser toolbar and click **Connect to LinDM**.
3. Verify the 6-digit code shown in the popup and click **Approve** in the LinDM window.

As a manual fallback, you can copy the token from **LinDM → Settings → Copy Auth Token** and paste it into the extension's **Options** page.

## Using the Extension

- **Automatic interception**: matching downloads hand off to LinDM automatically and can be paused/resumed from the popup toggle or active downloads list. If the daemon is stopped, your browser downloads files normally.
- **Right-click handoff**: right-click any link, PDF, image, video, or audio element and choose **Download with LinDM** to send it straight to the daemon with your browser cookies and referer.

## Build from Source

Install `libgtk-4-dev`, `pkg-config`, Rust (via `rustup`), and Node.js 20+, then build the extension and `.deb` package:

```bash
npm --prefix extension ci
npm --prefix extension run build:all
./packaging/build-deb.sh
```

Run the Rust and extension test suites:

```bash
cargo test --workspace
npm --prefix extension run lint
npm --prefix extension test
```

## Uninstall

Stop the background service and remove the Debian package:

```bash
systemctl --user disable --now lindm.service
sudo apt remove lindm
```

To also remove saved settings, download history, and the auth token, delete `~/.config/lindm`.
