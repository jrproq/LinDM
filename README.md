# lindm

`lindm` is a pure-Rust Linux download manager monorepo paired with a Manifest V3 TypeScript browser extension, designed for portability across **Kali Linux** and **Zorin OS**.

## Monorepo Layout

- [`crates/lindm-core`](crates/lindm-core): Core pure-Rust library (configuration, TLS backend policy, error types, and versioned IPC/native-messaging protocol).
- [`crates/lindm-daemon`](crates/lindm-daemon): Pure-Rust background download daemon binary (strictly zero `.unwrap()`, structured error propagation with `thiserror` and `anyhow`).
- [`crates/lindm-ui`](crates/lindm-ui): Pure-Rust desktop UI binary (zero Electron, zero Node.js runtime).
- [`extension/`](extension): Manifest V3 TypeScript WebExtension with a stateless service worker backed by `storage.session` and `storage.local`.
- [`packaging/`](packaging): Linux desktop entry, user `systemd` unit, and browser Native Messaging manifests for Kali Linux and Zorin OS.
- [`.antigravity/rules.md`](.antigravity/rules.md): Project-wide engineering constraints.

## Development Commands

### Rust Workspace

```bash
cargo test --workspace
cargo clippy --workspace --all-targets
```

### Browser Extension

```bash
cd extension
npm run typecheck
npm run build
npm test
```
