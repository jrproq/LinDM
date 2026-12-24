# `lindm` Linux Packaging

This directory contains distribution assets for **Kali Linux** (Debian testing/rolling) and **Zorin OS** (Ubuntu LTS).

## Portability Notes

- All Rust binaries (`lindm-daemon`, `lindm-ui`) are built with pure-Rust `rustls` rather than system OpenSSL (`libssl`), avoiding ABI drift between Kali Linux and Zorin OS.
- Neither `lindm-daemon` nor `lindm-ui` depends on Electron or Node.js.

## Contents

- `lindm.service`: Canonical user `systemd` service unit installed to `/usr/lib/systemd/user/lindm.service`.
- `desktop/lindm.desktop`: Freedesktop application entry installed to `/usr/share/applications/lindm.desktop`.
- `icons/hicolor/scalable/apps/lindm.svg`: Application icon installed to `/usr/share/icons/hicolor/scalable/apps/lindm.svg`.
- `debian/postinst`: Post-install hook refreshing desktop/icon caches and printing extension setup paths.
- `debian/postrm`: Post-remove hook refreshing desktop/icon caches and cleaning up on uninstall/purge.
- `native-messaging/`: Native messaging wrapper (`lindm-native-host`) and Firefox host manifest (`com.lindm.host.json`).
- `windows/`: Inno Setup installer script (`lindm.iss`), Windows build script (`build-windows.ps1`), and smoke test (`smoke-test.ps1`).
- `build-deb.sh`: Local `.deb` builder wrapping `cargo-deb` (with a `dpkg-deb` fallback).
