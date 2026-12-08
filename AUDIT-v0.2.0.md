Analyzed engine.rs:L1601-2400
Analyzed engine.rs:L2401-2550
Analyzed server.rs:L801-1320
Analyzed client.rs:L1-800
Analyzed settings_dialog.rs:L1-634
Analyzed window.rs:L1-800
Analyzed window.rs:L801-1600
Analyzed window.rs:L1601-1633
Analyzed client.rs:L801-821
Analyzed tray.rs:L1-145
Analyzed main.rs:L1-97
Analyzed autostart.rs:L1-228
Analyzed background.ts:L1-800
Analyzed popup.ts:L1-566
Ran check Cargo.lock for digest and fs crates
Ran inspect versions in Cargo.lock
Analyzed messaging.ts:L1-489
Analyzed storage.ts:L1-272
Analyzed engine_tests.rs:L1-800
Analyzed daemon_integration.rs:L1-800
Analyzed ui_integration.rs:L1-365
Analyzed lib.rs:L1-19
Analyzed lib.rs:L1-12
Analyzed clippy.toml:L1-2
Analyzed core_integration.rs:L1-119
Analyzed async-no-lock-await.md:L1-169
Analyzed perf-io-buffering.md:L1-99
Analyzed async-spawn-blocking.md:L1-176
Ran inspect rustix dependency tree
Ran inspect sha2, digest, gtk4 trees
Analyzed mem-zero-copy.md:L1-166
Analyzed async-cancel-safety.md:L1-112
Analyzed conc-atomic-ordering.md:L1-130
Analyzed serde-default-compat.md:L1-71
Analyzed options.ts:L1-229
Analyzed engine_tests.rs:L801-1278
Analyzed daemon_integration.rs:L801-1314

Using `ponytail` discipline (minimal diffs, zero unnecessary dependencies, no speculative abstractions) and `rust-skills` (ownership, Tokio concurrency, zero-copy/buffered I/O) for a read-only audit of the `LinDM` workspace.

---

## 1. Download Engine Algorithm Audit (`lindm-core` & `lindm-daemon`)

### 1.1 Dynamic Work-Stealing (`crates/lindm-core/src/engine.rs`)

**Current state:**
- Basic work-stealing already exists in [engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L1678-L1736): `Coordinator::acquire_work()` claims any `Pending` segment first, then steals the second half of the largest `Active` segment whose `end - cursor > MIN_SPLIT_REMAINING_BYTES` (`512 KiB`, [engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L27)).
- `build_initial_segments()` ([engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L2184-L2235)) shares that same `512 KiB` floor for upfront partitioning.

**Findings & flaws:**
1. **Split floor is too small (`512 KiB` → `256 KiB` halves):** Opening a fresh TLS/HTTP range stream for 256 KiB wastes RTT/slow-start and fragments tail segments.
   - *Test compatibility catch:* Raising `MIN_SPLIT_REMAINING_BYTES` to `2 MiB` blindly will break two existing tests in [engine_tests.rs](file:///home/jerome/NDM/crates/lindm-core/tests/engine_tests.rs#L29) (`PAYLOAD_SIZE = 10 MiB` with `max_connections = 8` → `1.25 MiB` per initial segment; both `eight_connection_segmented_download_matches_sha256` and `dynamic_work_stealing_splits_slow_segment_and_matches_sha256` would fail). Keep `MIN_INITIAL_SEGMENT_BYTES = 512 KiB` (or `1 MiB`) separate from `MIN_STEAL_REMAINING_BYTES = 2 MiB` (configurable on `Coordinator` or exercised with a `20 MiB` steal test).
2. **Stalled tail workers abort the whole download instead of recovering:** In [engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L2000-L2003) and [engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L2089-L2092), `req.send()` and `resp.chunk()` propagate `res?` directly. A single transient timeout (30s `read_timeout` in [probe.rs](file:///home/jerome/NDM/crates/lindm-core/src/probe.rs#L75)) or TCP reset hits `handle_worker_join()`, fires `abort_tx`, and fails the entire download. `MAX_SEGMENT_RETRIES` ([engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L2151)) is only reached on clean premature EOF.
3. **Lock & allocation churn on hot path (`own-borrow-over-clone`, `obs-log-overhead`):** Every 8–16 KiB HTTP chunk takes `Coordinator::state` **3 times** (`peek_remaining`, `claim_chunk_write`, `commit_chunk_write`) and `commit_chunk_write` calls `publish_locked()` ([engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L1886-L1912)), cloning `download_id: String` and allocating a full `Vec<SegmentSnapshot>` on every chunk, even though `lindm-daemon` only polls progress every `250 ms` ([server.rs](file:///home/jerome/NDM/crates/lindm-daemon/src/server.rs#L44)).
4. **Premature `Completed` transition hazard (`engine.rs:1762`):** `claim_chunk_write()` currently marks `seg.status = SegmentStatus::Completed` when `cursor == end`. Once buffered writes separate `written` (durable on disk) from `cursor` (claimed in RAM), marking `Completed` before `written == end` would let `snapshot_segments()` persist an incomplete segment as `completed = 1` in SQLite.

**Design (SQLite-compatible, zero schema change):**
- **Schema compatibility:** Existing `segments(download_id, segment_id, start_byte, written_byte, end_byte, completed)` ([engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L240-L249)) already supports arbitrary bisection because `next_segment_id` initializes to `max(segment_id) + 1` on resume and victim `end_byte` shrinks atomically alongside the new child segment `[midpoint, old_end)`.
- **Strict synchronization invariants under `std::sync::Mutex<CoordinatorInner>`** (never held across `.await`, `async-no-lock-await`):
  1. `start <= written <= cursor <= end` at all times.
  2. `midpoint` is page-aligned (`((victim.cursor + remaining / 2) & !4095).max(victim.cursor + 1)`) so thief and victim never contend on the same 4 KiB filesystem block, and `midpoint > victim.cursor` guarantees zero overlap with any in-flight/buffered write `[written, cursor)`.
  3. `claim_chunk_write()` **never** sets `SegmentStatus::Completed`; only `commit_chunk_write()` sets `Completed` when `seg.written >= seg.end` after `pwrite` completes.
  4. On victim shrink, the victim stops reading when `cursor >= end`, flushes its buffer so `written == end`, commits, and drops `reqwest::Response` (closing the unused tail without draining).
  5. **Stall & transient error recovery:** Wrap `resp.chunk()` in a per-chunk stall timeout (`STALL_TIMEOUT = 10s`) alongside `wait_for_cancel`. On timeout or retryable transport error (`is_timeout() || is_connect() || is_body()`), flush buffered bytes, sleep with bounded backoff (cancel-aware), and retry from `written` up to `MAX_SEGMENT_RETRIES` before failing. Prioritize stalled segments (longest idle `last_progress_at`) among active candidates above the `2 MiB` floor when stealing.
  6. Throttle `publish_locked()` to state transitions or `>= 50 ms` intervals (and use `Arc<str>` for `download_id`).

---

### 1.2 AIMD Rate-Limit Resilience (`engine.rs`, `probe.rs`)

**Current state:**
- **No `429`/`503` or `Retry-After` handling exists.**
  - In [engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L2023-L2028) and [engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L1460-L1468), `429` and `503` immediately fail the download with `CoreError::HttpStatus`.
  - In [probe.rs](file:///home/jerome/NDM/crates/lindm-core/src/probe.rs#L187-L209), a `HEAD 429`/`503` silently falls through to an immediate `GET Range: bytes=0-0`, worsening rate-limiting.
  - `SpawnMode::OneByOne` ramps every `25 ms` ([engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L30)), opening 8 connections in 175 ms before observing server pushback.
- `httpdate = "1"` is **already a workspace dependency** ([Cargo.toml](file:///home/jerome/NDM/Cargo.toml#L21)), so RFC 9110 `Retry-After` parsing (delta-seconds + HTTP-date) requires **zero new dependencies**.

**AIMD Per-Host Concurrency Design:**
- Store `host_limiter: Arc<HostRateLimiter>` on `DownloadEngine` (shared across concurrent downloads to the same `(host, port)`):
  - `Mutex<HashMap<HostKey, Arc<HostGate>>>` (locked briefly to look up/insert a gate; never held across `.await`, `async-no-lock-await`).
  - Each `HostGate` has `state: std::sync::Mutex<AimdState>` + `notify: tokio::sync::Notify`:
    - `cwnd: usize` (starts at `max_connections`, clamped to `1..=MAX_CONNECTIONS`).
    - `in_flight: usize` (tracked via an RAII `HostPermit` whose `Drop` decrements `in_flight` and calls `notify.notify_one()`, preventing permit leaks on cancellation/error).
    - `cooldown_until: Option<Instant>` (shared host-wide backoff deadline).
    - `last_decrease_at: Option<Instant>` (**critical anti-collapse guard:** suppresses duplicate halving when 8 sibling workers hit `429` in the same RTT window `< 1s`, while still updating `cooldown_until = max(existing, retry_at)`).
    - `clean_completions: usize` and `consecutive_429s: u32`.
- **Policy:**
  - **Multiplicative decrease (MD):** On `429` or `503`, if outside the 1s debounce window: `cwnd = (cwnd / 2).max(1)`, reset `clean_completions = 0`, set `cooldown_until` from `Retry-After` (clamped to `<= 120s`; if server requests `> 300s`, fail fast with `CoreError::RateLimited`), or exponential backoff `1s * 2^n` capped at `30s` with ±20% jitter.
  - **Additive increase (AI):** Only after `cooldown_until` has elapsed and `>= 5s` since `last_decrease_at`, increment `clean_completions` on each clean segment completion (or every 4 MiB clean transfer); when `clean_completions >= cwnd`, increment `cwnd = (cwnd + 1).min(max_cap)` and `notify.notify_one()`.
- **Worker integration (`async-cancel-safety`):**
  - Acquire `HostPermit` (waiting out `cooldown_until` and `in_flight < cwnd` via `tokio::select!` with `wait_for_cancel`) **before** calling `coordinator.acquire_work()`. Parked workers never split segments unnecessarily while `cwnd` is throttled.
  - On `429`/`503`: record rate-limit, release segment to `Pending`, drop `HostPermit` (never hold a slot while sleeping!), retry up to `MAX_RATE_LIMIT_RETRIES = 5`.
  - In `probe_url()`: retry `429`/`503` up to 3 times honoring `Retry-After`, and do **not** fall back from `HEAD 429`/`503` to `GET Range: 0-0`.

---

### 1.3 Bounded FIFO Queue (`config.rs`, `engine.rs`, `server.rs`, `client.rs`, `extension`)

**Current state:**
- `GeneralSettings` ([config.rs](file:///home/jerome/NDM/crates/lindm-core/src/config.rs#L44-L57)) has **no `max_concurrent_downloads` setting**.
- `PersistedStatus` ([engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L57-L62)) has only `Downloading | Paused | Completed | Failed` — **no `Queued` state**.
- `create_download` ([server.rs](file:///home/jerome/NDM/crates/lindm-daemon/src/server.rs#L345-L405)) and `resume_download` ([server.rs](file:///home/jerome/NDM/crates/lindm-daemon/src/server.rs#L475-L538)) start every request unconditionally.
- *Throttle interaction note:* [throttle.rs](file:///home/jerome/NDM/crates/lindm-core/src/throttle.rs#L67-L181) is strictly per-download (and has a minor bug at lines 144–153: waking on `config_notify` when a user *lowers* the speed limit returns immediately without re-evaluating the tighter rate). Document that `bandwidth_limit_kbps` remains per-download (or fix the `config_notify` loop in Batch A/C).

**Minimal FIFO Scheduler Design:**
1. **Settings (`config.rs`, `serde-default-compat`):**
   - Add `#[serde(default = "default_max_concurrent_downloads")] pub max_concurrent_downloads: u8` (`DEFAULT = 3`, validated `1..=16`). Existing `settings.json` files deserialize without breaking.
   - Add a `SpinButton` row (`Max concurrent downloads:`) in [settings_dialog.rs](file:///home/jerome/NDM/crates/lindm-ui/src/settings_dialog.rs#L233-L325).
2. **Persisted state (`engine.rs`):**
   - Add `PersistedStatus::Queued` (`"queued"`). **Zero SQLite migration needed** (`downloads.status` is `TEXT NOT NULL` with no `CHECK` constraint, [engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L235)).
   - `query_reserved_dest_paths()` ([engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L681)) filters `status != 'completed'`, so queued items automatically reserve unique destination paths.
   - Add `DownloadEngine::enqueue_record()` (persists a `Queued` row without network probing or creating `.part`) and `DownloadEngine::start_persisted()` (probes & creates `.part` if `segments.is_empty() && total_size.is_none()`, otherwise runs `resume_download`).
3. **Scheduler in `DaemonInner` ([server.rs](file:///home/jerome/NDM/crates/lindm-daemon/src/server.rs#L142-L150)):**
   - Add `queue: VecDeque<String>` (`coll-seq-choice`) and rename `resuming: HashSet<String>` → `starting: HashSet<String>`.
   - **Slot accounting (prevents concurrent overshoot):** Effective occupancy is `guard.active.len() + guard.starting.len()`.
   - When `occupancy >= max_concurrent_downloads`:
     - `create_download`: persist `Queued` record, push ID to `queue`, emit WS `ProgressFrame { status: "queued", .. }`, return `201 Created`.
     - `resume_download`: persist `Queued`, push ID to `queue` (deduplicated), emit WS `queued` frame, return `200 OK`.
   - When `pause_download` targets a `Queued` item: remove from `queue`, persist `Paused`, emit WS `paused` frame.
   - When `cancel_download` targets a `Queued` item: remove from `queue`, delete SQLite row (and `.part` if present).
   - **Auto-promotion (`promote_queued(&state)`):** Triggered on (a) download watcher completion/pause/fail after `guard.active.remove(&id)`, (b) `cancel_download` freeing an active slot, (c) `update_settings` raising `max_concurrent_downloads`, and (d) daemon startup (loading persisted `Queued` rows ordered by `created_at ASC, id ASC`). Runs in a detached task without holding `state.inner` across `.await`; if a promoted item fails probe/start, mark it `Failed`, emit WS `failed`, drop its `StartGuard`, and immediately promote the next item so a dead URL cannot stall the queue.
4. **Client & Extension wire-up:**
   - [client.rs](file:///home/jerome/NDM/crates/lindm-ui/src/client.rs#L686-L709): handle `"queued"` in `parse_status_str()` and `format_status_label()`.
   - [background.ts](file:///home/jerome/NDM/extension/src/background.ts#L415-L424): include `"queued"` in `selectActiveDownloads()` (note: `extension/src/background.ts:146` uses a module-level `activePairingPollTimer` only as an in-memory fast poll backed by `chrome.alarms` + `chrome.storage.session`, so MV3 statelessness remains intact).

---

### 1.4 EWMA Speed & ETA (`crates/lindm-daemon/src/server.rs`)

**Current state & bugs:**
- `emit_progress_tick()` ([server.rs](file:///home/jerome/NDM/crates/lindm-daemon/src/server.rs#L1091-L1155)) computes raw 250 ms deltas: `(delta / elapsed)`. Once per-worker 256 KiB write buffering lands, `downloaded_bytes` advances in discrete jumps, making raw 250 ms speed oscillate violently between spikes and `0 B/s` (causing ETA to flicker to `—`).
- **Resume speed bug ([server.rs](file:///home/jerome/NDM/crates/lindm-daemon/src/server.rs#L1060-L1066)):** If a resumed download finishes before the first 250 ms tick, `total_speed_bps` divides total `progress.downloaded_bytes` (including bytes from the prior session!) by `entry.started_at.elapsed()`, producing absurd speeds (e.g., `10 GB/s`).

**EWMA Design:**
- Extend `ActiveDownload` ([server.rs](file:///home/jerome/NDM/crates/lindm-daemon/src/server.rs#L120-L127)) with:
  - `initial_bytes: u64` (fixes completion fallback to `progress.downloaded_bytes.saturating_sub(entry.initial_bytes)`).
  - `ewma_speed_bps: Option<f64>` (starts `None` on every fresh start **and** every resume, giving a guaranteed clean reset).
- **Time-constant EWMA formula** (immune to timer jitter):
  - Ignore ticks with `elapsed < 0.05` s.
  - $\alpha = 1 - e^{-\Delta t / \tau}$ with $\tau = 2.0\text{ s}$ ($\alpha \approx 0.118$ at 250 ms).
  - Warm-start: if `ewma_speed_bps` is `None` and `delta > 0`, seed `ewma = inst_bps` (no artificial ramp-up from 0).
  - Update: `ewma = alpha * inst_bps + (1.0 - alpha) * prev`.
  - Zero floor: clamp `ewma` to `0.0` when `< 1.0` B/s (and guard `inst_bps.is_finite()`, `num-saturating-clamp`) so stalled transfers cleanly decay to `0 B/s` and `eta_seconds: None` instead of `999:59:59`.

---

### 1.5 Disk I/O & Pre-Allocation (`crates/lindm-core/src/engine.rs`)

**Current state:**
1. **Unbuffered per-chunk `spawn_blocking` + `pwrite` (`perf-io-buffering`):** Both `download_segment_loop` ([engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L2120-L2124)) and `run_single_stream` ([engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L1508-L1514)) dispatch a `spawn_blocking` task and `pwrite` syscall per `resp.chunk()` (~8–16 KiB) — ~65k–130k syscalls and thread-pool round-trips per GiB.
2. **Excess SQLite writes:** Background checkpointer ([engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L29), [engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L1278-L1296)) fires every `200 ms`, unconditionally running `DELETE FROM segments` + `N` `INSERT`s ([engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L646-L674)) even when 0 bytes changed.
3. **Sparse `set_len` pre-allocation:** [engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L786-L788), [engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L942-L944), and [engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L977-L981) call `file.set_len(size)`, creating a sparse file (no `ENOSPC` detection up front, out-of-order extent fragmentation across 8 concurrent writers).
4. **Critical workspace lint constraint:** [Cargo.toml](file:///home/jerome/NDM/Cargo.toml#L35) enforces **`unsafe_code = "forbid"`**, so calling `libc::fallocate` directly in `lindm-core` will not compile.

**Design:**
- **Buffered per-worker `pwrite` (`256 KiB`, `perf-io-buffering`, `mem-reuse-collections`, `mem-take-replace`, `mem-zero-copy`):**
  - `std::io::BufWriter` cannot be used because 8 workers write concurrently to disjoint offsets on one `Arc<File>`.
  - Give each worker a reusable `Vec<u8>` (`WRITE_BUFFER_BYTES = 256 * 1024`; 8 workers = 2 MiB RAM, cutting syscalls & `spawn_blocking` calls by 16–32×) with `buf_offset: u64`.
  - Zero-copy bypass: if `buf.is_empty()` and a chunk is already `>= 256 KiB`, move `Bytes` directly to `spawn_blocking` without copying.
  - Otherwise accumulate chunks until `buf.len() >= 256 KiB` (or segment done / pause / retry / EOF), `mem::take` the `Vec<u8>` into `spawn_blocking` for one contiguous `write_all_at(&file, &data, buf_offset)`, return the `Vec<u8>` back, `.clear()`, and reuse it (zero steady-state heap allocations).
  - Always flush before pausing/releasing; call `commit_chunk_write` strictly *after* `write_all_at` returns `Ok(())`.
  - Apply the same 256 KiB buffer to `run_single_stream()`.
- **Dirty-tracked SQLite checkpointer:**
  - Add a monotonic `dirty_gen: u64` to `CoordinatorInner` (bumped on commit/steal/release). Skip SQLite write when `dirty_gen == last_saved_gen`.
  - Raise `CHECKPOINT_INTERVAL` from `200 ms` to `1000 ms` (pause/complete/fail still checkpoints immediately).
  - Replace `DELETE + INSERT` in steady-state checkpointing with `INSERT ... ON CONFLICT(download_id, segment_id) DO UPDATE SET written_byte = excluded.written_byte, end_byte = excluded.end_byte, completed = excluded.completed`.
- **Safe Linux `fallocate` without zero-filling (zero `unsafe`, zero new lockfile crates):**
  - **Verified in `Cargo.lock`:** `rustix v1.1.6` (with feature `"fs"`) is **already resolved in `Cargo.lock`** (via `tempfile` and `zbus`/`ksni`).
  - Add `rustix = { version = "1", default-features = false, features = ["fs"] }` under `[target.'cfg(target_os = "linux")'.dependencies]` in [crates/lindm-core/Cargo.toml](file:///home/jerome/NDM/crates/lindm-core/Cargo.toml#L20-L22).
  - Call `rustix::fs::fallocate(&file, FallocateFlags::empty(), 0, size)` when `size > 0`: allocates real unwritten extents in O(1) without zero-filling and fails fast on `ENOSPC` (`StorageFull`).
  - Catch `Errno::OPNOTSUPP | Errno::NOSYS | Errno::INVAL` (FAT32/exFAT/NFS/some FUSE) and fall back cleanly to `file.set_len(size)?`; propagate `ENOSPC` and other I/O errors immediately.

---

### 1.6 Post-Download Checksum Verification (`lindm-core`, `lindm-daemon`, `lindm-ui`)

**`Cargo.lock` dependency audit (verified):**
- `sha2 v0.10.9` + `digest v0.10.7` are **already in `Cargo.lock`** (`sha2 = "0.10"` is already in `[dev-dependencies]` of [crates/lindm-core/Cargo.toml](file:///home/jerome/NDM/crates/lindm-core/Cargo.toml#L25)). Promoting `sha2` to `[dependencies]` adds **zero new crates** to `Cargo.lock` (and gives SHA-256 + SHA-512 for free).
- `md-5` / `md5` is **not** in `Cargo.lock`. Under `ponytail`, default to SHA-256 (zero lockfile delta); only add `md-5 = "0.10"` (which reuses the existing `digest v0.10.7`, 1 tiny crate) if legacy MD5 mirror support is explicitly desired.
- Format digest hex with 4 lines of `std::fmt::Write` (matching [auth.rs](file:///home/jerome/NDM/crates/lindm-daemon/src/auth.rs#L47-L52)) — do not add `hex` as a direct dependency.

**Design:**
- Add `#[serde(default, skip_serializing_if = "Option::is_none")] pub checksum: Option<String>` to `CreateDownloadRequest` ([api.rs](file:///home/jerome/NDM/crates/lindm-core/src/api.rs#L17-L31)) and `DownloadTaskSpec` ([engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L35-L52)).
- Parse & validate at the boundary into `ExpectedChecksum::Sha256([u8; 32])` (accepting `"sha256:<64-hex>"` or bare 64 hex chars; plus `Md5([u8; 16])` if `md-5` is included) so malformed hashes fail immediately with `400 Bad Request` (`api-parse-dont-validate`).
- Persist `expected_checksum TEXT` in SQLite via the existing additive `ALTER TABLE` loop in [engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L254-L267).
- **Execution (`async-spawn-blocking`, `perf-io-buffering`):**
  - Run after `sync_data()` and **before** `finalize_part_file()` ([engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs#L1141-L1147)) so a corrupt payload never lands in `download_dir`.
  - Emit transient `status: "verifying"` on `ProgressFrame` (keeping SQLite status `downloading` so no extra persisted enum variant is required).
  - Stream `part_path` in `tokio::task::spawn_blocking` using a reusable `256 KiB` buffer (`O(1)` RAM), checking `cancel_flag` (`Ordering::Relaxed`, `conc-atomic-ordering`) between reads so Pause/Cancel interrupts multi-GiB hashing immediately.
  - On mismatch, return `CoreError::ChecksumMismatch { expected, actual }` → marks download `Failed` and keeps `.part` for inspection or retry/deletion.

---

## 2. GTK4 UX, Multi-Selection & Shortcuts Audit (`lindm-ui`)

### 2.1 Multi-Selection & Batch Actions (`crates/lindm-ui/src/window.rs`)

**Actual download list widget hierarchy ([window.rs](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs#L308-L463)):**
```
ApplicationWindow
├── titlebar: HeaderBar (left: Add URL, Pause, Resume, Delete | right: Segments, Settings)
└── child: GtkBox (Vertical)
    ├── Revealer (pair_revealer) → pairing bar
    ├── GtkBox (table_header, aligned via ColumnGroups SizeGroups)
    ├── ScrolledWindow (table_scroller)
    │   └── ListBox (list_box, SelectionMode::Single, activate_on_single_click=false)
    │       ├── placeholder: Label (empty_label)
    │       └── ListBoxRow (widget_name = download_id) → GtkBox → Filename, Size, ProgressBar+Status, Speed, ETA, Conns
    ├── Revealer (drawer_revealer) → segment inspector
    └── GtkBox (status_bar) → status_label, connection_label
```
*(Bonus layout bug found: [window.rs](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs#L920) calls `list_box.append()` for newly inserted rows even though `DownloadTableModel::upsert_item` prepends at index `0` ([client.rs](file:///home/jerome/NDM/crates/lindm-ui/src/client.rs#L544)) — fix with `list_box.insert(&widgets.row, idx as i32)` so new downloads appear at the top consistently. Also, no right-click context menu, no search bar, and no `ShortcutController` currently exist in `window.rs`.)*

**Every single-selection assumption in `window.rs`:**
1. [window.rs:267](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs#L267): `selected_id: RefCell<Option<String>>` — replace with `selected_ids: RefCell<Vec<String>>` (or `HashSet<String>` synced from `list_box.selected_rows()`).
2. [window.rs:384](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs#L384): `list_box.set_selection_mode(SelectionMode::Single)` — switch to `SelectionMode::Multiple`.
3. [window.rs:527-539](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs#L527-L539): `list_box.connect_row_selected(...)` — **must migrate to `connect_selected_rows_changed`** because GTK4 `row-selected` does not reliably cover multi-row toggles, `select_all()`, or `unselect_all()`.
4. [window.rs:545-549](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs#L545-L549): `list_box.connect_row_activated(...)` — assumes a single active row; update to open completed file or inspect segments only when 1 row is selected (no-op on multi-selection).
5. [window.rs:945-948](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs#L945-L948): `update_single_row` checks `selected_id == Some(id)` — update to refresh toolbar whenever `selected_ids.contains(id)` and refresh drawer only when `selected_ids.len() == 1 && selected_ids[0] == id`.
6. [window.rs:955-957](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs#L955-L957): `remove_row_widget` clears a single `selected_id` — retain remaining selected IDs.
7. [window.rs:964-992](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs#L964-L992): `refresh_toolbar_sensitivity` matches one `Option<PersistedStatus>` — replace with a pure-Rust `SelectionSummary::from_views(&selected_views)` helper (unit-testable in `ui_integration.rs`!) computing `total`, `pausable` (`Downloading | Queued`), `resumable` (`Paused | Failed`), `completed`, `single_openable`.
8. [window.rs:994-1041](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs#L994-L1041): `refresh_drawer` — when `selected.len() > 1`, clear segment rows and display `"{n} downloads selected — select a single download to inspect segments."`.
9. [window.rs:1172-1174](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs#L1172-L1174): `list_box.select_row(Some(&row))` after Add URL — in `SelectionMode::Multiple`, `select_row` *adds* to existing selection; call `list_box.unselect_all()` first.
10. [window.rs:1200-1279](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs#L1200-L1279): `action_pause_selected`, `action_resume_selected`, `action_delete_selected` — all assume one ID (and Delete has no confirmation!).

**Multi-selection & batch UX design:**
- **Native GTK4 `SelectionMode::Multiple` gestures:** `Ctrl+Click` (toggle), `Shift+Click` (range), `Shift+Up/Down` (range extend), `Ctrl+Space` (`toggle-cursor-row`) work natively on `ListBox`.
- **Filtered `Ctrl+A` gotcha:** `ListBox::select_all()` in GTK4 selects *filtered-out hidden rows too*! Implement `select_all_visible()` by walking `list_box` children and selecting only rows matching the active search filter (and unselect hidden rows when the search filter narrows).
- **Dynamic toolbar & right-click `PopoverMenu`:**
  - Attach `GestureClick` (button 3) on `list_box`: if the clicked row is already selected, preserve the multi-selection; otherwise `unselect_all()` and select the clicked row before popping up the menu.
  - Toolbar labels: `Pause` / `Resume` / `Delete` when `<= 1` selected; `Pause (K)` / `Resume (M)` / `Delete (N)` when `> 1` selected, with each button sensitive iff its actionable count `> 0`.
  - Context menu actions:
    - Single-item actions (`Open File` [requires `Completed`], `Open Folder`, `Copy URL`, `Inspect Segments`) are **explicitly disabled (`set_sensitive(false)`) whenever `selected.len() != 1`**.
    - Batch actions (`Pause (K)`, `Resume (M)`, `Delete (N)…`) mirror toolbar rules.
- **Batch execution:** Fan out API calls on Tokio with bounded concurrency (`futures_util::stream::iter(ids).buffer_unordered(4)` — `futures-util` is already in [crates/lindm-ui/Cargo.toml](file:///home/jerome/NDM/crates/lindm-ui/Cargo.toml#L11)), then apply all updated/removed items to `DownloadTableModel` and refresh the table once, reporting e.g. `"Paused 3 downloads"` or `"Resumed 2 downloads (1 failed)"`.

---

### 2.2 Safe Delete Confirmation & Daemon `delete_file: bool` Verification

**Daemon verification ([server.rs](file:///home/jerome/NDM/crates/lindm-daemon/src/server.rs#L540-L608)):**
- `POST /api/v1/downloads/:id/cancel` currently accepts **no request body**, always unlinks `rec.part_path`, deletes the SQLite row, and **never touches `rec.dest_path`**.
- **Yes — the daemon endpoint needs an optional `delete_file: bool` parameter.**

**Backward-compatible API & safety design:**
- Add `CancelDownloadRequest { #[serde(default)] pub delete_file: bool }` to [api.rs](file:///home/jerome/NDM/crates/lindm-core/src/api.rs#L51-L56) and accept `body: Option<Json<CancelDownloadRequest>>` on `cancel_download` (exact pattern used by `request_pairing` at [server.rs](file:///home/jerome/NDM/crates/lindm-daemon/src/server.rs#L847) — existing empty-body callers keep working unchanged).
- **Data-loss guardrails when `delete_file == true`:**
  1. **ONLY unlink `rec.dest_path` when `rec.status == PersistedStatus::Completed`.** (In [engine_tests.rs](file:///home/jerome/NDM/crates/lindm-core/tests/engine_tests.rs#L958-L961), an external user file can appear at `rec.dest_path` while a download is paused; unlinking `dest_path` for non-completed downloads would destroy unrelated user data!)
  2. Check `std::fs::symlink_metadata(&rec.dest_path)` is a regular file (`file_type().is_file()` — never follow symlinks, never delete directories).
  3. Keep unlinking `rec.part_path` for incomplete downloads as before.
- **Modal Confirmation Dialog (`window.rs`):**
  - Use a modal `Window` (`transient_for(&self.window)`, `modal(true)`) so it cleanly hosts a `CheckButton` (GTK 4.10 `AlertDialog` cannot embed custom checkboxes) and matches `Add URL` / `Settings` dialogs.
  - **Prompt text:**
    - 1 item: `"Remove \"<filename>\"?"`
    - >1 items: `"Remove N downloads?"` (with concise subtitle e.g. `"2 active, 3 completed"`).
  - **Checkbox:** `"Also delete downloaded file from disk"` / `"Also delete downloaded files from disk"` — **unchecked by default** (pre-checked only when invoked via `Shift+Delete`), hidden/disabled if none of the selected items are `Completed`, and reveals a subtle warning label when checked (`"Files are permanently deleted, not moved to Trash."`).
  - **Default focus:** **`Cancel` receives initial focus (`cancel_btn.grab_focus()`)** and `Esc` closes the dialog; pressing `Enter` without tabbing cancels safely. Confirm button carries `.destructive-action` and updates label between `"Remove"` and `"Delete from Disk"` as the checkbox toggles.

---

### 2.3 Conflict-Free `gtk4::ShortcutController` Keymap (`lindm-ui`)

Attach a `ShortcutController` (`ShortcutScope::Local`, `PropagationPhase::Bubble`) to `ApplicationWindow`, plus a lightweight inline `SearchBar` / `Revealer` + `SearchEntry` above `table_header`.

**Critical GTK4 focus-guard detail:** `Entry` and `SearchEntry` delegate keyboard focus to an internal `gtk4::Text` widget. Checking `window.focus_widget().is_some_and(|w| w.is::<gtk4::Editable>())` accurately detects focus in `Entry`, `SearchEntry`, `PasswordEntry`, and `SpinButton` alike!

| Shortcut | GTK4 Trigger | Scope & Guard | Behavior |
|---|---|---|---|
| `Ctrl+N` | `<Control>n` | Window `Bubble` | Open "Add URL" dialog |
| `Ctrl+V` | `<Control>v` | Window `Bubble`, **`!is_editable_focused()`** | Read clipboard async (`read_text_async`); if trimmed text starts with `http://` or `https://` and passes `validate_download_url()`, open "Add URL" pre-filled with it; inside text entries `gtk4::Text` handles paste natively |
| `Ctrl+F` | `<Control>f` | Window `Bubble` | Reveal search bar, focus & select `SearchEntry` |
| `Ctrl+A` | `<Control>a` | Window `Bubble`, `!is_editable_focused()` | Select all **visible** (filtered) rows; inside `SearchEntry` selects input text |
| `Ctrl+Shift+A` | `<Control><Shift>a` | Window `Bubble`, `!is_editable_focused()` | Unselect all rows |
| `Esc` | `Escape` | Window `Bubble` + per-modal `Esc` | Layered: (1) close active modal dialog → (2) hide/clear search bar & focus `list_box` → (3) clear selection → (4) hide segment drawer |
| `Space` | `space` (no modifiers) | `list_box` `Bubble`, focus inside `list_box` (not a `Button`/`Editable`) | Smart toggle: if any selected item is `Downloading \| Queued`, pause them; else if any is `Paused \| Failed`, resume them. Does **not** intercept `Ctrl+Space` (native `toggle-cursor-row`), focused buttons, or `SearchEntry` |
| `Enter` | `row-activated` (`Return`/`KP_Enter`) | `list_box` native | Single `Completed` row → open file (`xdg-open`); single non-completed row → open Segments drawer; `>1` rows → no-op |
| `Ctrl+O` | `<Control>o` | Window `Bubble`, `!is_editable_focused()` | Open containing folder when `selected.len() == 1` (no-op otherwise) |
| `Delete` | `Delete` / `KP_Delete` | Window `Bubble`, `!is_editable_focused()` & non-empty selection | Open Safe Delete Confirmation with disk-delete **unchecked** |
| `Shift+Delete` | `<Shift>Delete` / `<Shift>KP_Delete` | Window `Bubble`, `!is_editable_focused()` & non-empty selection | Open Safe Delete Confirmation with disk-delete **pre-checked** (when `>=1` completed) and **Cancel** still default-focused |
| `Ctrl+,` | `<Control>comma` | Window `Bubble` | Open Settings dialog |
| `Ctrl+Q` | `<Control>q` | Window `Bubble` | Quit UI cleanly (`hold_guard.take(); app.quit()`), keeping daemon running (distinct from window `X` which hides to tray) |
| `Shift+Up/Down`, `Ctrl+Space` | Native `GtkListBox` | `list_box` native | Standard range-extend & cursor-row toggle when `list_box` has focus |

---

## 3. High-Value Feature Recommendations (Strictly Filtered)

Ranked by **user impact vs. lines of code** (all grounded in actual gaps observed in the workspace):

| Rank | Feature | Est. LOC | Why it earns its keep |
|---|---|---|---|
| **1** | **Persisted Error Reason (`last_error`)** | ~60 | Currently [server.rs:1044](file:///home/jerome/NDM/crates/lindm-daemon/src/server.rs#L1044) discards `CoreError` on failure, showing only `"Failed"`. Storing `last_error: Option<String>` in SQLite + `DownloadItem`/`ProgressFrame` tells users *why* (HTTP 403, `ENOSPC`, ETag changed, checksum mismatch) inline in tooltip/drawer. |
| **2** | **Aggregate Speed in Footer & Tray + Tray Pause/Resume All** | ~50 | Once `max_concurrent_downloads > 1`, users want total throughput in the footer/tray (`"2 active • 14.2 MB/s"`) and one-click `"Pause All"` / `"Resume All"` in [tray.rs](file:///home/jerome/NDM/crates/lindm-ui/src/tray.rs#L61-L102) before video calls/gaming. Zero new daemon endpoints. |
| **3** | **Update URL & Resume (Expired Signed Links)** | ~90 | Paused S3/R2/GitHub signed downloads expire with `403`/`410`, currently stranding multi-GiB `.part` files. `PATCH /api/v1/downloads/:id/url` updates `url`/`cookies`/`referer` and resumes safely through existing `validate_resume_probe()` size/ETag checks. |
| **4** | **Drag-and-Drop & Multi-Line URL Paste Import** | ~75 | `gtk4::DropTarget` on the window + multi-line URL splitting in `Ctrl+V` / `Add URL` feeds batches straight into the bounded FIFO queue with minimal UI surface. |
| **5** | **"Clear Completed" Action (List Only)** | ~45 | One button/menu action to prune finished history rows (`delete_file: false`) without touching files on disk — prevents list clutter without risky multi-select deletes. |

**Explicitly rejected bloat (`ponytail`):** Built-in BitTorrent/DHT, embedded `yt-dlp`/FFmpeg HLS muxer, calendar bandwidth scheduler, scripting/plugin API, custom theming engine.

---

## 4. Phased Implementation Plan (`v0.2.0`)

Each batch is self-contained, compiles cleanly under `unsafe_code = "forbid"` + `unwrap_used = "deny"` + `expect_used = "deny"`, and lands with automated integration tests.

### Batch A — Engine Disk I/O, Pre-Allocation, Checkpointing & Work-Stealing Hardening
- **Files:**
  - [crates/lindm-core/Cargo.toml](file:///home/jerome/NDM/crates/lindm-core/Cargo.toml) (add `rustix` Linux-only `fs` dep — already in `Cargo.lock`)
  - [crates/lindm-core/src/engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs) (256 KiB reusable `pwrite` buffer in segmented + single-stream paths; `rustix::fs::fallocate` with `EOPNOTSUPP`/`ENOSYS`/`EINVAL` fallback; dirty-gen `1000 ms` upsert checkpointer; `50 ms` throttled `watch` publish; page-aligned bisection with `2 MiB` steal floor + `512 KiB` initial floor; stall timeout & retryable error recovery; `Completed`-only-on-`written >= end` invariant)
  - [crates/lindm-core/src/throttle.rs](file:///home/jerome/NDM/crates/lindm-core/src/throttle.rs) (re-check wait when limit is dynamically lowered on `config_notify`)
- **`state.sqlite` migration:** None.
- **Required regression tests ([engine_tests.rs](file:///home/jerome/NDM/crates/lindm-core/tests/engine_tests.rs)):**
  - Existing 10 MiB 8-conn, 40% pause/resume, 500 KB/s throttle, and work-stealing tests remain green (adjust steal test payload to `>= 20 MiB` or expose testable floor).
  - Buffered `pwrite` + pause mid-buffer flushes exact bytes and resumes to matching SHA-256.
  - Transient mid-stream worker reset/timeout retries and completes without aborting sibling workers.
  - Linux `fallocate` allocates non-sparse blocks (`metadata().blocks() > 0`) on supported FS and handles `size == 0` cleanly.

### Batch B — AIMD Per-Host Rate-Limit Resilience
- **Files:**
  - [crates/lindm-core/src/error.rs](file:///home/jerome/NDM/crates/lindm-core/src/error.rs) (`CoreError::RateLimited`)
  - [crates/lindm-core/src/probe.rs](file:///home/jerome/NDM/crates/lindm-core/src/probe.rs) (`Retry-After` parser using existing `httpdate`; `429`/`503` retry in `probe_url` without falling back to `GET Range: 0-0`)
  - [crates/lindm-core/src/engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs) (`HostRateLimiter` + `HostGate` + RAII `HostPermit` integrated before `acquire_work()`)
- **`state.sqlite` migration:** None.
- **Required regression tests ([engine_tests.rs](file:///home/jerome/NDM/crates/lindm-core/tests/engine_tests.rs), [core_integration.rs](file:///home/jerome/NDM/crates/lindm-core/tests/core_integration.rs)):**
  - `Retry-After` unit tests (delta-seconds, HTTP-date, invalid/clamped values).
  - Mock Axum server returning `429` + `Retry-After: 1` whenever concurrent requests `> 2`: verifies AIMD halves concurrency, respects cooldown, completes with exact SHA-256, and cancels immediately if paused during cooldown.

### Batch C — Bounded FIFO Queue & EWMA Speed/ETA Telemetry
- **Files:**
  - [crates/lindm-core/src/config.rs](file:///home/jerome/NDM/crates/lindm-core/src/config.rs) (`max_concurrent_downloads: u8`, default `3`, `#[serde(default)]`)
  - [crates/lindm-core/src/engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs) (`PersistedStatus::Queued`, `enqueue_record`, `start_persisted`)
  - [crates/lindm-daemon/src/server.rs](file:///home/jerome/NDM/crates/lindm-daemon/src/server.rs) (`VecDeque<String>` FIFO queue, `starting: HashSet<String>` slot guard, auto-promotion triggers + startup queue recovery, EWMA speed/ETA with `initial_bytes` resume fix)
  - [crates/lindm-ui/src/client.rs](file:///home/jerome/NDM/crates/lindm-ui/src/client.rs), [crates/lindm-ui/src/settings_dialog.rs](file:///home/jerome/NDM/crates/lindm-ui/src/settings_dialog.rs) (`"queued"` status display + `max_concurrent_downloads` SpinButton)
  - [extension/src/background.ts](file:///home/jerome/NDM/extension/src/background.ts) (include `"queued"` in `selectActiveDownloads`)
- **`state.sqlite` migration:** None (`status` is `TEXT NOT NULL`; old DBs upgrade transparently).
- **Required regression tests ([daemon_integration.rs](file:///home/jerome/NDM/crates/lindm-daemon/tests/daemon_integration.rs), [ui_integration.rs](file:///home/jerome/NDM/crates/lindm-ui/tests/ui_integration.rs), [extension/tests/storage.test.ts](file:///home/jerome/NDM/extension/tests/storage.test.ts)):**
  - Enqueue 4 throttled downloads with `max_concurrent_downloads = 2`: verify 2 `Downloading` + 2 `Queued`, FIFO promotion on completion/cancel, pausing a queued item prevents promotion, raising cap via `PUT /api/v1/settings` promotes immediately.
  - EWMA unit tests: smooths alternating burst/zero ticks, decays to `0` on stall, resets cleanly on resume without counting prior-session bytes.
  - Old `settings.json` without `max_concurrent_downloads` deserializes to default `3`.

### Batch D — Optional Post-Download Checksum Verification (and `last_error` Persistence)
- **Files:**
  - [crates/lindm-core/Cargo.toml](file:///home/jerome/NDM/crates/lindm-core/Cargo.toml) (promote `sha2 = "0.10"` from `[dev-dependencies]` to `[dependencies]`; optionally add `md-5 = "0.10"` if MD5 is approved)
  - [crates/lindm-core/src/api.rs](file:///home/jerome/NDM/crates/lindm-core/src/api.rs), [crates/lindm-core/src/error.rs](file:///home/jerome/NDM/crates/lindm-core/src/error.rs), [crates/lindm-core/src/engine.rs](file:///home/jerome/NDM/crates/lindm-core/src/engine.rs) (`ExpectedChecksum`, streaming `spawn_blocking` verifier pre-finalize, `last_error` persistence)
  - [crates/lindm-daemon/src/server.rs](file:///home/jerome/NDM/crates/lindm-daemon/src/server.rs) (forward `checksum`, map `ChecksumMismatch`, surface `last_error`)
  - [crates/lindm-ui/src/window.rs](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs), [crates/lindm-ui/src/client.rs](file:///home/jerome/NDM/crates/lindm-ui/src/client.rs) (optional checksum field in `Add URL`, `"Verifying…"` status & error tooltip)
- **`state.sqlite` migration:** Additive `ALTER TABLE downloads ADD COLUMN expected_checksum TEXT` (and `last_error TEXT`) inside `CheckpointStore::init_connection` — zero data loss for existing v0.1.1 databases.
- **Required regression tests ([engine_tests.rs](file:///home/jerome/NDM/crates/lindm-core/tests/engine_tests.rs), [daemon_integration.rs](file:///home/jerome/NDM/crates/lindm-daemon/tests/daemon_integration.rs)):**
  - Valid SHA-256 completes and moves to `dest_path`.
  - Mismatched SHA-256 fails with `CoreError::ChecksumMismatch`, leaves `dest_path` absent, and records `last_error`.
  - Invalid checksum syntax returns `400 Bad Request` before probing.
  - Opening a pre-v0.2.0 `state.sqlite` (without new columns) migrates cleanly.

### Batch E — Daemon `delete_file` API & GTK4 Multi-Selection, Safe Delete, Search & Shortcuts
- **Files:**
  - [crates/lindm-core/src/api.rs](file:///home/jerome/NDM/crates/lindm-core/src/api.rs) (`CancelDownloadRequest { delete_file: bool }`, `CancelResponse.deleted_from_disk`)
  - [crates/lindm-daemon/src/server.rs](file:///home/jerome/NDM/crates/lindm-daemon/src/server.rs) (`cancel_download` optional JSON body + `Completed`-only regular-file unlink check)
  - [crates/lindm-ui/src/client.rs](file:///home/jerome/NDM/crates/lindm-ui/src/client.rs) (`cancel_download_with_options(id, delete_file)`)
  - [crates/lindm-ui/src/window.rs](file:///home/jerome/NDM/crates/lindm-ui/src/window.rs) (`SelectionMode::Multiple`, `connect_selected_rows_changed`, `SelectionSummary`, batch actions, right-click `PopoverMenu`, Safe Delete modal, `SearchEntry` filter bar, `ShortcutController` keymap, `Esc` on modals, row-order insert fix)
  - [crates/lindm-ui/src/settings_dialog.rs](file:///home/jerome/NDM/crates/lindm-ui/src/settings_dialog.rs) (`Esc` closes settings dialog)
- **`state.sqlite` migration:** None.
- **Required regression tests ([daemon_integration.rs](file:///home/jerome/NDM/crates/lindm-daemon/tests/daemon_integration.rs), [ui_integration.rs](file:///home/jerome/NDM/crates/lindm-ui/tests/ui_integration.rs)):**
  - `POST /cancel` with empty body or `{"delete_file": false}` removes DB row but keeps completed `dest_path` on disk.
  - `POST /cancel` with `{"delete_file": true}` deletes completed `dest_path` on disk, refuses to unlink symlinks, and **never** deletes an external file at `dest_path` for a `Paused` download.
  - Pure-Rust `SelectionSummary` unit tests (0 / 1 / mixed multi-select counts, single-item `Open File` disabled on multi-select) and clipboard-URL validation guard tests.

---

Skipped running `cargo test` and probing live GTK4 display behavior (read-only audit only); main risks to keep in mind before coding are confirming whether MD5 (`md-5 = "0.10"`) should be added alongside zero-dep SHA-256 and keeping `MIN_INITIAL_SEGMENT_BYTES` (`512 KiB`) decoupled from the `2 MiB` steal floor so existing 10 MiB integration tests stay green.