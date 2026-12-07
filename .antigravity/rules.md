# `lindm` Engineering Rules & Constraints

All contributions to the `lindm` monorepo must strictly adhere to the following non-negotiable engineering constraints.

## 1. Pure Rust Desktop Stack (Zero Electron, Zero Node.js)

- **Zero Electron and zero Node.js runtime** in the desktop application (`lindm-core`, `lindm-daemon`, `lindm-ui`).
- Core engine, background daemon, and desktop UI must be implemented in **pure Rust**.
- TypeScript / Node.js tooling is strictly confined to `extension/` for building and testing the browser WebExtension.

## 2. Prefer `rustls` Over OpenSSL

- All TLS networking in Rust crates must use **`rustls`** (for example, `reqwest` with `default-features = false` and `rustls-tls`, or `tokio-rustls`) rather than OpenSSL / `native-tls`.
- Avoid linking against system `libssl` / `libcrypto` so release binaries remain statically portable across both **Kali Linux** (Debian rolling/testing) and **Zorin OS** (Ubuntu LTS).

## 3. No `.unwrap()` in Production Daemon Code

- **Zero `.unwrap()` (and `.expect()`) calls in production `lindm-daemon` code.**
- Enforce this via Cargo/Clippy lints (`clippy::unwrap_used = "deny"`, `clippy::expect_used = "deny"`).
- Model domain errors with `thiserror` and propagate application/boundary errors cleanly with `anyhow` and contextual error messages.

## 4. Mandatory Automated Integration Tests

- Every crate/module must include **automated integration tests** under its `tests/` directory.
- Execute `cargo test` across the workspace (and extension tests for `extension/`) and verify all tests pass before marking any phase complete.

## 5. Stateless MV3 Extension Service Worker

- The WebExtension background service worker (`extension/src/background.ts`) must be **completely stateless across service worker restarts**.
- Never rely on long-lived in-memory module globals (maps, queues, connection flags, caches) to preserve state between events.
- Persist ephemeral runtime/session state in `chrome.storage.session` and durable user configuration/history in `chrome.storage.local`.
