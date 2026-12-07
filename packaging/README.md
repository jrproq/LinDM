# `lindm` Linux Packaging

This directory contains distribution assets for **Kali Linux** (Debian testing/rolling) and **Zorin OS** (Ubuntu LTS).

## Portability Notes

- All Rust binaries (`lindm-daemon`, `lindm-ui`) are built with pure-Rust `rustls` rather than system OpenSSL (`libssl`), avoiding ABI drift between Kali Linux and Zorin OS.
- Neither `lindm-daemon` nor `lindm-ui` depends on Electron or Node.js.

## Contents

- `desktop/lindm.desktop` — Freedesktop application entry installed to `/usr/share/applications/lindm.desktop`.
- `systemd/lindm-daemon.service` — User `systemd` service unit installed to `/usr/lib/systemd/user/lindm-daemon.service`.
- `native-messaging/chromium.json` — Native Messaging host manifest for Chromium / Chrome / Brave (`/etc/chromium/native-messaging-hosts/com.lindm.daemon.json` or `~/.config/chromium/NativeMessagingHosts/com.lindm.daemon.json`).
- `native-messaging/firefox.json` — Native Messaging host manifest for Firefox (`/usr/lib/mozilla/native-messaging-hosts/com.lindm.daemon.json` or `~/.mozilla/native-messaging-hosts/com.lindm.daemon.json`).
