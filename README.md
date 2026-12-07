# LinDM

LinDM is a lightweight Linux download manager inspired by Neat Download Manager (NDM).
It pairs a pure Rust background daemon and GTK4 desktop window with a Manifest V3 browser extension for Chrome and Firefox.
The desktop app uses rustls with no Electron or Node.js runtime, so one Debian package works across Zorin OS 18, Ubuntu 24.04+, Debian, and Kali Linux.

## Download

Get the latest `.deb` installer, standalone extension archives, and `SHA256SUMS.txt` from the [GitHub Releases page](../../releases/latest).

## Quick Setup (3 Steps)

### 1. Install the package and start the daemon

Download `lindm_*_amd64.deb` from [Releases](../../releases/latest), open a terminal in your Downloads folder, and run:

```bash
sudo apt install ./lindm_*_amd64.deb && systemctl --user enable --now lindm.service
```

### 2. Install the browser extension

For Chrome, Brave, Chromium, or Edge: open `chrome://extensions`, turn on Developer mode, click Load unpacked, and choose `/usr/share/lindm/extensions/chrome/`.

For Firefox: install the signed `.xpi` from Releases if provided, or open `about:debugging#/runtime/this-firefox`, click Load Temporary Add-on, and choose `/usr/share/lindm/extensions/firefox/manifest.json`.

### 3. Paste your Auth Token into the extension

1. Open LinDM from your application menu (or run `lindm-ui`) so the daemon creates `~/.config/lindm/auth.token`.
2. Copy the token by running `cat ~/.config/lindm/auth.token` in a terminal.
3. Click the LinDM Companion icon in your browser toolbar, open Options, paste the token into the Daemon bearer token field, and click Save settings.

Matching downloads now hand off to LinDM automatically. If the daemon is stopped, your browser downloads files normally.

## Build from Source

Install `libgtk-4-dev`, `pkg-config`, Rust (via `rustup`), and Node.js 20+, then build the extension and `.deb` package:

```bash
npm --prefix extension ci
npm --prefix extension run build:all
./packaging/build-deb.sh
```

To run the Rust and extension test suites:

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

If you also want to delete saved settings, download history, and the auth token, remove `~/.config/lindm`.
