# `lindm` Linux Packaging

This directory contains distribution assets for **Kali Linux** (Debian testing/rolling) and **Zorin OS** (Ubuntu LTS).

## Portability Notes

- All Rust binaries (`lindm-daemon`, `lindm-ui`) are built with pure-Rust `rustls` rather than system OpenSSL (`libssl`), avoiding ABI drift between Kali Linux and Zorin OS.
- Neither `lindm-daemon` nor `lindm-ui` depends on Electron or Node.js.

## Contents

- `lindm.service`: Canonical user `systemd` service unit installed to `/usr/lib/systemd/user/lindm.service`.
- `desktop/lindm.desktop`: Freedesktop application entry installed to `/usr/share/applications/io.github.lindm.ui.desktop` (`StartupWMClass=io.github.lindm.ui`).
- `icons/hicolor/`: Canonical `scalable/apps/lindm.svg` and pre-rendered `{16x16,24x24,32x32,48x48,64x64,128x128,256x256}/apps/lindm.png` icons installed to `/usr/share/icons/hicolor/`.
- `debian/postinst`: Post-install hook removing legacy `/usr/share/applications/lindm.desktop`, refreshing desktop/icon caches, and printing extension setup paths.
- `debian/postrm`: Post-remove hook refreshing desktop/icon caches and cleaning up on uninstall/purge.
- `native-messaging/`: Native messaging wrapper (`lindm-native-host`) and Firefox host manifest (`com.lindm.host.firefox.json`, installed as `com.lindm.host.json`).
- `windows/`: Multi-resolution Windows icon (`lindm.ico`), Inno Setup installer script (`lindm.iss`), Windows build script (`build-windows.ps1`), and smoke test (`smoke-test.ps1`).
- `build-deb.sh`: Local `.deb` builder wrapping `cargo-deb` (with a `dpkg-deb` fallback).
