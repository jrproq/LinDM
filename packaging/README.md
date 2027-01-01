# `rustdownload` Packaging

Distribution assets for Debian-based Linux (`.deb`) and 64-bit Windows (Inno Setup `.exe` installer and portable `.zip`).

## Portability Notes

- `rustdownload-daemon` uses pure-Rust TLS (`rustls`), avoiding system OpenSSL (`libssl`) ABI drift across Linux distributions.
- `rustdownload` (`rustdownload-ui`) renders natively with GPUI (Vulkan on Linux, DirectX on Windows) with no Electron, GTK, or Node.js runtime dependency.

## Contents

- `rustdownload.service`: User `systemd` service unit installed to `/usr/lib/systemd/user/rustdownload.service`.
- `desktop/rustdownload.desktop`: Freedesktop application entry installed to `/usr/share/applications/rustdownload.desktop`.
- `icons/hicolor/`: Lanczos-resampled `{16,24,32,48,64,128,256,512}` PNG icons generated from root `rustdownload.png` via `scripts/generate-icons.py`.
- `debian/postinst` & `debian/postrm`: Debian maintainer hooks refreshing desktop/icon caches and cleaning up legacy launchers.
- `native-messaging/`: Native messaging wrapper (`rustdownload-native-host`) and Firefox host manifest (`com.rustdownload.host.firefox.json`, installed as `com.rustdownload.host.json`).
- `windows/`: Multi-resolution Windows icon (`rustdownload.ico`), Inno Setup installer script (`rustdownload.iss`), native host registration script (`register-native-host.ps1`), build script (`build-windows.ps1`), and smoke test (`smoke-test.ps1`).
- `build-deb.sh`: Local `.deb` builder wrapping `cargo-deb` (`--deb-revision=""`, producing `rustdownload_<version>_<arch>.deb`) with a `dpkg-deb` fallback.
