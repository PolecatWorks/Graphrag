# Specification 27: `PolecatWorks/hams` Secret File Watcher (`hams::watcher`)

- **Status**: `draft`
- **Target Repository**: `PolecatWorks/hams` (`hams` crate `0.4.0`, `edition = "2024"`)
- **Derived From**: [Architecture Contract: Hot-Reloadable Kubernetes Secrets & `hams::watcher`](../architecture/secret-hot-reload-contract.md)
- **Canonical Implementation Spec**: `PolecatWorks/hams` (`spec/specs/12-secret-watcher-spec.md`)

---

## 1. Overview & Operational Outcomes

Implement a reusable, Kubernetes-aware secret directory watcher (`hams::watcher`) inside `PolecatWorks/hams` and integrate its lifecycle and Prometheus telemetry directly with `Hams`.

### Operational Outcomes
1. **Fail-Fast Initialization**: `SecretWatcher::new(config)` validates configuration (`watch_dir` exists and is a readable directory, non-empty `name`, non-zero `debounce` and `poll_interval`) and computes the initial baseline SHA-256 `SecretSnapshot` before HaMS or HTTP listeners start.
2. **Kubernetes `..data` Atomic Symlink Swap Detection**: Detects kubelet updates to directory-mounted `Secret` / `projected` volumes (where kubelet atomically `rename()`s `..data -> ..YYYY_MM_DD_...`) as well as direct file edits in local development.
3. **Resilient Fallback Polling & Debouncing**: Combines OS `notify` events with a periodic fallback poll (`poll_interval`) and event debouncing (`debounce`) so missed `inotify` events still converge and bursty writes trigger a single reload.
4. **Content-Addressable Change Filtering**: Only publishes a new `SecretSnapshot` on `tokio::sync::watch::Sender` when the deterministic SHA-256 digest over logical secret files changes — suppressing spurious reloads on no-op writes or unrelated metadata touches.
5. **Zero Secret Leakage**: Logs, error strings, and Prometheus labels NEVER contain secret file contents (only `watcher` name, `generation`, `file_count`, and the 8-char hex prefix of `digest_sha256`).
6. **Non-Blocking Runtime Boundary**: `SecretWatcher` performs only local filesystem hashing and notifies subscribers over `tokio::sync::watch`; network-heavy reload work (e.g., PostgreSQL connection probes, `set_connect_options`, `ArcSwap` updates) executes on the consumer application's Tokio runtime so `/hams/alive` and `/hams/ready` never stall.
7. **HaMS Lifecycle & Prometheus Integration**: `Hams::register_secret_watcher(...)` runs the watcher inside `Hams::start_async`, cancels it cleanly via `CancellationToken` on `SIGTERM` / `SIGINT` / `/hams/shutdown`, and appends `hams_secret_watcher_*` metrics to `/hams/metrics`.

---

## 2. Module Layout & Dependencies (`PolecatWorks/hams`)

### Cargo Dependencies (`hams/Cargo.toml`)
- Bump `version` from `"0.3.0"` to `"0.4.0"`.
- Add:
  ```toml
  notify = "8"
  sha2 = "0.10"
  ```
- Dev-dependencies:
  ```toml
  tempfile = "3"
  ```

### Module Structure
```text
hams/src/
├── lib.rs              # Export `pub mod watcher;`
├── error.rs            # Add `HamsError::Watcher(#[from] WatcherError)`
├── hams/
│   ├── mod.rs          # Store registered watchers, spawn in `start_async`, cancel via `ct`
│   └── webservice.rs   # Handle `HamsError::Watcher`, append watcher Prometheus metrics to `/hams/metrics`
└── watcher/
    ├── mod.rs          # Public API: `SecretWatcherConfig`, `SecretSnapshot`, `SecretWatcher`, `SecretWatcherHandle`, `WatcherError`, `WatcherMetricsSnapshot`
    └── snapshot.rs     # Deterministic symlink-following directory walk & SHA-256 digest computation
```

---

## 3. Lifecycle & State Flow

```mermaid
flowchart TD
    New["SecretWatcher::new(config)"] --> Validate{"Config & watch_dir valid?"}
    Validate -->|No| Err["Return Err(WatcherError)"]
    Validate -->|Yes| Baseline["Compute initial SecretSnapshot (gen=0)"]
    Baseline --> Run["watcher.run(ct)"]
    Run --> Loop{"tokio::select!"}
    Loop -->|notify event on watch_dir| Debounce["Wait config.debounce\n(drain burst events)"]
    Loop -->|poll_interval tick| Rescan["Compute SecretSnapshot"]
    Debounce --> Rescan
    Rescan --> Diff{"digest_sha256 changed?"}
    Diff -->|No| Loop
    Diff -->|Yes| Publish["Increment generation\nwatch::Sender::send(snapshot)\nchanges_total += 1"]
    Publish --> Loop
    Loop -->|ct.cancelled()| Stop["Drop notify watcher & return Ok(())"]
```

---

## 4. Public Rust Contracts & Struct Definitions

### 4.1 Typed Errors (`hams/src/watcher/mod.rs`)
```rust
#[derive(Debug, thiserror::Error)]
pub enum WatcherError {
    #[error("watcher name must not be empty")]
    EmptyName,
    #[error("watch_dir does not exist or is not a directory: {path}")]
    InvalidWatchDir { path: PathBuf },
    #[error("watcher debounce duration must be greater than zero")]
    ZeroDebounce,
    #[error("watcher poll_interval duration must be greater than zero")]
    ZeroPollInterval,
    #[error("watcher max_walk_depth must be greater than zero")]
    ZeroMaxWalkDepth,
    #[error("watcher transient_retry_delay duration must be greater than zero")]
    ZeroTransientRetryDelay,
    #[error("failed to scan secret directory {path}: {source}")]
    ScanFailed {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to initialize filesystem watcher for {path}: {source}")]
    NotifyInit {
        path: PathBuf,
        #[source]
        source: notify::Error,
    },
    #[error("system clock error computing reload timestamp: {0}")]
    SystemTime(#[from] std::time::SystemTimeError),
    #[error("failed to encode watcher Prometheus metrics: {0}")]
    Metrics(#[from] prometheus::Error),
    #[error("integer conversion error exporting watcher metrics: {0}")]
    IntegerConversion(#[from] std::num::TryFromIntError),
    #[error("secret watcher scan task join error: {0}")]
    TaskJoin(#[from] tokio::task::JoinError),
}
```
`HamsError` in `hams/src/error.rs` wraps this via:
```rust
#[error(transparent)]
Watcher(#[from] crate::watcher::WatcherError),
#[error("Prometheus metrics error: {0}")]
Metrics(#[from] prometheus::Error),
```

### 4.2 Configuration (`SecretWatcherConfig`)
```rust
#[derive(Debug, Clone, serde::Deserialize)]
pub struct SecretWatcherConfig {
    pub name: String,
    pub watch_dir: PathBuf,
    pub debounce: Duration,
    pub poll_interval: Duration,
    pub max_walk_depth: usize,
    pub transient_retry_delay: Duration,
}
```
All fields are required and explicitly configured by the parent application (zero `#[serde(default)]`, zero hardcoded defaults). `validate()` rejects empty `name`, non-existent/non-directory `watch_dir`, `debounce.is_zero()`, `poll_interval.is_zero()`, `max_walk_depth == 0`, or `transient_retry_delay.is_zero()`.

### 4.3 Snapshot & Metrics (`SecretSnapshot`, `SecretWatcherHandle`)
```rust
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretSnapshot {
    pub generation: u64,
    pub digest_sha256: [u8; 32],
    pub file_count: usize,
    pub observed_at: SystemTime,
}

impl SecretSnapshot {
    /// Returns the first 8 lowercase hex characters of `digest_sha256` (safe for logging).
    pub fn digest_prefix(&self) -> String;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WatcherMetricsSnapshot {
    pub name: String,
    pub generation: u64,
    pub changes_total: u64,
    pub reloads_succeeded_total: u64,
    pub reloads_failed_total: u64,
    pub last_reload_ok: bool,
    pub last_reload_unix_secs: u64,
}

#[derive(Clone, Debug)]
pub struct SecretWatcherHandle { /* Arc<WatcherState> + watch::Sender<SecretSnapshot> */ }

impl SecretWatcherHandle {
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<SecretSnapshot>;
    pub fn latest(&self) -> SecretSnapshot;
    pub fn record_reload_result<E: std::error::Error>(
        &self,
        result: Result<(), E>,
    ) -> Result<(), WatcherError>;
    pub fn metrics(&self) -> WatcherMetricsSnapshot;
    pub fn render_prometheus(&self) -> Result<String, WatcherError>;
}
```

### 4.4 Directory Hashing Rules (`hams/src/watcher/snapshot.rs`)
1. Walk `watch_dir` starting at depth `0` up to caller-configured `max_walk_depth` (`> 0`), tracking canonicalized directory paths in a `HashSet<PathBuf>` to prevent symlink cycles.
2. **Skip any entry whose file name starts with `".."`** (e.g., Kubernetes internal `..data`, `..data_tmp`, `..2026_12_12_*` entries). All projected logical symlinks (e.g., `persistence -> ..data/persistence`) do **not** start with `".."` and are followed normally.
3. Collect `(relative_path_utf8, raw_bytes)` for every regular file (resolving symlinks via `std::fs::metadata`).
4. If a transient `io::ErrorKind::NotFound` occurs while reading a file (possible during a concurrent rename), retry the full walk once after caller-configured `transient_retry_delay` (`> 0`).
5. Sort entries lexicographically by `relative_path_utf8`.
6. Compute `Sha256` over: `relative_path.as_bytes()`, `b"\0"`, `trim_ascii(&raw_bytes)`, `b"\0"` for each entry.

### 4.5 `Hams` Registration & `/hams/metrics` Integration
In `hams/src/hams/mod.rs`:
```rust
impl Hams {
    /// Registers a `SecretWatcher` to run under HaMS lifecycle supervision and
    /// automatically export `hams_secret_watcher_*` Prometheus metrics on `/hams/metrics`.
    /// Must be called before `hams.start()`.
    pub fn register_secret_watcher(
        &mut self,
        watcher: crate::watcher::SecretWatcher,
    ) -> Result<crate::watcher::SecretWatcherHandle, HamsError>;
}
```
- Inside `Hams::start_async`, each registered `SecretWatcher` is spawned onto the HaMS Tokio runtime with `ct.clone()` and awaited/drained cleanly upon cancellation.
- In `hams/src/hams/metrics.rs` and `Hams::render_builtin_metrics() -> Result<String, HamsError>`, drain, probe, and secret watcher metrics are registered into a unified `prometheus::Registry` and encoded via `prometheus::TextEncoder` (zero hand-built `writeln!` output), then merged with optional host `prometheus_cb` output on `GET /hams/metrics` (`prometheus::TEXT_FORMAT`).
- Structured logging uses `tracing` (`features = ["log", "release_max_level_info"]`) so both Rust `tracing-subscriber` hosts and FFI `ffi-log2` callers receive all events.
- `cbindgen` / `cdylib` compatibility: keep `hams::watcher` pure Rust (`#[cfg]` or non-`extern "C"` types not exposed in C headers), ensuring `cargo build` and `cbindgen` continue succeeding with zero warnings.

---

## 5. Test Strategy (Strict TDD)

### Unit & Filesystem Tests (`hams/src/watcher/`)
1. **Fail-Fast Config Validation**:
   - Missing `watch_dir` → `Err(WatcherError::InvalidWatchDir { .. })`.
   - Regular file passed as `watch_dir` → `Err(WatcherError::InvalidWatchDir { .. })`.
   - Empty `name`, zero `debounce`, zero `poll_interval`, zero `max_walk_depth`, zero `transient_retry_delay` → exact `WatcherError` variants.
2. **Deterministic Snapshot Hashing**:
   - Nested directory tree (`persistence/db/connection/{username,password}`) yields identical `digest_sha256` across runs.
   - Trailing newline (`"secret\n"` vs `"secret"`) produces identical trimmed digest.
   - Hidden Kubernetes `..data` and `..2026_12_12_00_00_00.123/` directories are ignored while logical symlinks (`persistence -> ..data/persistence`) are followed and hashed.
   - Symlink cycle inside `watch_dir` terminates safely without infinite recursion.
3. **Kubernetes Atomic `..data` Symlink Swap Simulation (Critical Integration Test)**:
   - Construct a temp dir mirroring kubelet's exact layout:
     - `..v1/persistence/db/connection/password` = `"old-pass"`
     - `..data -> ..v1`
     - `persistence -> ..data/persistence`
   - Start `SecretWatcher::run(ct.clone())` and subscribe via `handle.subscribe()`.
   - Create `..v2/persistence/db/connection/password` = `"new-pass"`, create temp symlink `..data_tmp -> ..v2`, and atomically `std::fs::rename("..data_tmp", "..data")`.
   - Assert `rx.changed()` resolves within `< 2s`, `generation == 1`, `digest_sha256` changed, and `metrics().changes_total == 1`.
4. **Local Development Direct File Edit**:
   - Overwrite a non-symlinked file directly in `watch_dir`; assert `rx.changed()` fires with `generation == 1`.
5. **No-Op Content Rewrite Suppression**:
   - Re-write identical bytes (or touch mtime / swap `..data` to identical content); assert `rx.changed()` does NOT fire and `generation` remains `0`.
6. **Fallback Poll Convergence**:
   - Configure short `poll_interval` (e.g., `100ms`), verify snapshot updates even when change occurs via fallback poll path.
7. **Graceful Cancellation**:
   - Cancel `CancellationToken`; assert `watcher.run(ct)` exits cleanly with `Ok(())` within `< 500ms`.
8. **Metrics & HaMS `/hams/metrics` Integration**:
   - Register `SecretWatcher` with `Hams::new(...)`, call `handle.record_reload_result(...)` with a typed `thiserror::Error` enum (`Ok(())` and `Err(...)`), start HaMS on ephemeral port `0` (`hams.bound_port()`), HTTP `GET /hams/metrics`, and assert `hams_secret_watcher_reloads_total{status="success",watcher="..."} 1` and `status="failure"` are present and NO secret content appears anywhere in the metrics output.
9. **FFI / `cbindgen` Build Verification**:
   - `cargo test --workspace` and `cargo build --release` pass cleanly with zero `cbindgen` regressions.
