# Architecture Contract: Hot-Reloadable Kubernetes Secrets & `hams::watcher`

> [!NOTE]
> **Canonical Ecosystem Contract**: This document defines the ecosystem-wide standard for mounting Kubernetes Secrets without `subPath`, detecting live rotations via `PolecatWorks/hams` (`hams::watcher`), and hot-reloading database, LLM, and M2M credentials in Rust backend services (`Graphrag`, `agent-as-data`, `Angry-agent`, and `data-engine`). Service-specific TDD build specs live in each repository's `spec/specs/` directory.

## Metadata
- **Status**: `active`
- **Canonical Owner**: `PolecatWorks/Graphrag` (ecosystem chassis contract) & `PolecatWorks/hams` (crate implementation)
- **Last Updated**: `2026-12-12`
- **Consumers**: `Graphrag`, `agent-as-data`, `Angry-agent`, `data-engine`

---

## 1. Problem & Architectural Goals

Rotating credentials (PostgreSQL passwords managed by CloudNativePG + External Secrets Operator, LLM API keys, and Keycloak `*-sa` OAuth2 client secrets) by mutating Kubernetes `Secret` objects must propagate automatically into running pods **without requiring manual pod restarts or dropping in-flight traffic** (especially critical for single-replica dev pods, active SSE chat streams, and warm in-memory caches).

To achieve this reliably across all Rust services:
1. **Kubernetes Volume Mounts** must allow kubelet to atomically swap projected files (zero `subPath`, zero `secretKeyRef` env vars for rotatable credentials).
2. **`PolecatWorks/hams`** (`hams::watcher`) must own the reusable, Kubernetes-aware file watcher (`..data` atomic symlink swap detection + periodic fallback poll + SHA-256 content diff + HaMS Prometheus telemetry).
3. **Backend Services** must consume change notifications on their application Tokio runtime, validate new credentials before cutover, and atomically update live clients (`sqlx::PgPool::set_connect_options`, `ArcSwap<LlmClient>`, dynamic `M2mTokenClient`).

---

## 2. End-to-End Architecture & Threading Boundary

```mermaid
sequenceDiagram
    participant ESO as ExternalSecret / PushSecret
    participant CNPG as CloudNativePG (cnpg-db0)
    participant Kubelet as Kubelet Projected Volume
    participant HamsWatch as hams::watcher::SecretWatcher
    participant AppLoop as App Reload Task (App Tokio Pool)
    participant Clients as PgPool / LlmClient / M2mTokenClient

    ESO->>CNPG: Secret updated in `dbs` (label cnpg.io/reload=true)
    CNPG->>CNPG: ALTER ROLE password updated
    ESO->>Kubelet: PushSecret syncs Secret to app namespace
    Kubelet->>Kubelet: Atomic rename `..data_tmp` -> `..data` in secrets_dir
    Kubelet-->>HamsWatch: inotify MOVED_TO on secrets_dir (or 30s fallback poll)
    HamsWatch->>HamsWatch: Debounce (300ms) -> Walk leaf files -> SHA-256 digest diff
    HamsWatch->>AppLoop: watch::Sender notifies new SecretSnapshot (digest changed)
    AppLoop->>AppLoop: Re-load AppConfig + FileAdapter (trim file secrets)
    AppLoop->>CNPG: Pre-swap probe: PgConnection::connect_with(&new_opts) + SELECT 1
    CNPG-->>AppLoop: Probe OK
    AppLoop->>Clients: pool.set_connect_options(new_opts)
    AppLoop->>Clients: ArcSwap::store(new LlmClient / M2m client_secret)
    AppLoop->>HamsWatch: record_reload_result(Ok(())) -> updates HaMS metrics
```

### Runtime Isolation Rule (HaMS vs. Application Runtime)
`Hams::start()` executes on a dedicated OS thread with a **single-threaded** Tokio runtime (`new_current_thread`) serving `/hams/alive`, `/hams/ready`, and `/hams/metrics`. Network I/O such as PostgreSQL probe connections **MUST NEVER** execute on HaMS's single-threaded runtime.

```mermaid
flowchart LR
    subgraph HamsRuntime ["HaMS Thread (single-threaded Tokio)"]
        Warp["Warp HTTP (:8079)\n/hams/alive, /ready, /metrics"]
        Metrics["WatcherMetrics\n(AtomicU64 + LastReloadStatus)"]
        Warp --> Metrics
    end

    subgraph WatcherTask ["hams::watcher::SecretWatcher"]
        Notify["notify Watcher\n(root + recursive)"]
        Poll["Periodic Fallback Poll\n(default 30s)"]
        Hasher["Debounce + SHA-256 Snapshot"]
        Notify --> Hasher
        Poll --> Hasher
    end

    subgraph AppRuntime ["Application Tokio Runtime (multi-threaded)"]
        ReloadLoop["App Secret Reload Task\n(awaits watch::Receiver)"]
        Probe["Pre-Swap DB Probe\n(PgConnection::connect_with)"]
        Pool["sqlx::PgPool\n(set_connect_options)"]
        Llm["ArcSwap<LlmClient>"]
        M2m["M2mTokenClient\n(ArcSwap client_secret)"]
        ReloadLoop --> Probe --> Pool
        ReloadLoop --> Llm
        ReloadLoop --> M2m
    end

    Hasher -->|"watch::Sender<SecretSnapshot>"| ReloadLoop
    ReloadLoop -->|"record_reload_result()"| Metrics
```

---

## 3. Kubernetes Secret & ConfigMap Mounting Rules

### 3.1 Mandatory Invariants
1. **Zero `subPath` on Secrets or ConfigMaps**: Mounting a volume with `subPath` binds a single file inode at container creation time and **permanently disables** kubelet's atomic `..data` symlink updates.
   - Secrets MUST be mounted via a directory-level `projected` volume (`readOnly: true`).
   - ConfigMaps MUST be mounted into their own dedicated directory (e.g., `/etc/<service>/config/config.yaml` or `/opt/app/configs/config.yaml`), never overlaid onto `/app/config.yaml` via `subPath`.
2. **Zero `secretKeyRef` Environment Variables for Rotatable Credentials**: Container environment variables are immutable after process start. In `Figment`-based services, `Env` providers also take precedence over `FileAdapter`, which would silently mask rotated secret files.
3. **Standard Projected Secret Tree Layout** (relative to `--secrets-dir` / `-s`):

| Logical Credential | Relative Path under `secrets_dir` | Consumer(s) |
| :--- | :--- | :--- |
| PostgreSQL username | `persistence/db/connection/username` | `Graphrag`, `agent-as-data`, `Angry-agent`, `data-engine` |
| PostgreSQL password | `persistence/db/connection/password` | `Graphrag`, `agent-as-data`, `Angry-agent`, `data-engine` |
| LLM API key (optional) | `llm/api_key` | `Graphrag` (and any authenticated LLM provider) |
| Keycloak M2M client secret | `auth/m2m/client_secret` | Services invoking downstream APIs via `*-sa` |

### 3.2 Canonical Projected Volume Manifest Pattern
```yaml
volumes:
  - name: config
    configMap:
      name: <service>-config
  - name: secrets
    projected:
      sources:
        - secret:
            name: db0-<service>-user
            items:
              - key: username
                path: persistence/db/connection/username
              - key: password
                path: persistence/db/connection/password
volumeMounts:
  - name: config
    mountPath: /etc/<service>/config
    readOnly: true
  - name: secrets
    mountPath: /etc/<service>/secrets
    readOnly: true
```

---

## 4. `PolecatWorks/hams` Watcher Contract (`hams::watcher`)

The shared watcher module lives in **`PolecatWorks/hams`** (`hams >= 0.4.0`, module `hams::watcher`) so all Rust backends share one battle-tested Kubernetes file-watching implementation.

### 4.1 Kubernetes `..data` Symlink Mechanics
When kubelet updates a `Secret` or `projected` volume mounted at `<secrets_dir>`:
```text
<secrets_dir>/
├── ..data -> ..2026_12_12_09_15_00.123456789/
├── ..2026_12_12_09_15_00.123456789/persistence/db/connection/{username,password}
└── persistence -> ..data/persistence
```
Kubelet writes a new timestamped directory and atomically `rename()`s `..data`. Leaf-file `inotify` watches **do not fire**. Therefore, `hams::watcher::SecretWatcher` MUST:
1. Watch `watch_dir` root (captures `..data` `Rename`/`Create` events in Kubernetes) **and** recursively watch subdirectories (captures direct edits in local development).
2. Run a caller-configured periodic fallback poll (`poll_interval > 0`) inside the watcher loop so missed `inotify` events (e.g., overlayFS/FUSE/symlink edge cases) still self-heal deterministically.
3. Debounce filesystem event bursts (`debounce > 0`, configured by the parent application) before rescanning.
4. Walk `watch_dir` up to caller-configured `max_walk_depth > 0` following symlinks while **ignoring** Kubernetes internal entries starting with `..` (`..data`, `..data_tmp`, `..2026_*`), retrying once after caller-configured `transient_retry_delay > 0` on transient `NotFound`, sorting relative paths lexicographically, reading each file, and computing a single **SHA-256 digest** over `(relative_path, trimmed_bytes)`.
5. Emit a new `SecretSnapshot` on `tokio::sync::watch::Sender` **only when `digest_sha256` differs** from the previous snapshot.
6. **Never log file contents** — logs and metrics may only emit the first 8 hex chars of `digest_sha256`, `generation`, and `file_count`.
7. **Fail fast on construction (zero defaults)**: `SecretWatcher::new(config)` MUST require the parent application to explicitly provide `name`, `watch_dir`, `debounce`, `poll_interval`, `max_walk_depth`, and `transient_retry_delay`, returning a typed `WatcherError` if `watch_dir` does not exist / is not a directory / is unreadable, or if any numeric/duration setting is zero.
8. Respect `CancellationToken` for clean shutdown on `SIGTERM` / `SIGINT` / `/hams/shutdown`.

### 4.2 HaMS Observability & Metrics Contract
`SecretWatcher` exposes lock-free counters (`WatcherMetrics`) and a Prometheus text formatter (`render_prometheus_metrics()`) so `Hams` automatically includes secret-reload telemetry on `/hams/metrics`:
- `hams_secret_watcher_generation{watcher="<name>"}` (gauge)
- `hams_secret_watcher_changes_total{watcher="<name>"}` (counter)
- `hams_secret_watcher_reloads_total{watcher="<name>",status="success|failure"}` (counter)
- `hams_secret_watcher_last_reload_ok{watcher="<name>"}` (gauge: `1` or `0`)
- `hams_secret_watcher_last_reload_timestamp_seconds{watcher="<name>"}` (gauge: Unix seconds)

*(Note: A transient reload failure MUST NOT flip `/hams/alive` to unhealthy, as the pod may still be serving traffic on valid warm connections while waiting for DB/secret propagation to converge.)*

---

## 5. Backend Service Reload Rules

### 5.1 Whitespace Trimming Invariant
Every backend MUST `.trim()` file-backed credential values (`username`, `password`, `api_key`, `client_secret`) before injecting them into URLs (`Url::set_username`/`Url::set_password`) or HTTP headers. Trailing `\n` characters in Kubernetes Secrets would otherwise percent-encode as `%0A` and fail authentication.

### 5.2 PostgreSQL Pool Rotation (`sqlx::PgPool`) & Dual-Role Ownership (`SET ROLE`)
- Both `sqlx 0.8` and `sqlx 0.9` provide `PgPool::set_connect_options(PgConnectOptions)`.
- **Dual-Role Ownership (`database.role`)**: To support zero-downtime dual-slot PostgreSQL credentials (`db0_<app>_a` and `db0_<app>_b` inheriting from owner group role `db0_<app>`), every backend `DatabaseConfig` accepts an optional `role: Option<String>` (validated non-empty when present). When configured, `PgConnectOptions` applies `.options([("role", role)])` so every connection (runtime pool AND `sqlx::migrate!`) automatically executes `SET ROLE <role>` during connection startup. Tables, indexes, and sequences created during migrations are therefore always owned by `db0_<app>`, never stranded on `_a` or `_b`. (Note: `SET ROLE db0_<app>` is also a valid no-op when authenticated directly as `db0_<app>` prior to dual-slot cutover.)
- On receiving a new `SecretSnapshot`:
  1. Re-load `AppConfig` from `(config_path, secrets_dir)` and run `.validate()`.
  2. Build `new_opts: PgConnectOptions` from the validated connection URL and optional `database.role`.
  3. **Pre-Swap Verification**: Open one test connection (`PgConnection::connect_with(&new_opts).await`), execute `SELECT 1`, and close it.
  4. **Atomic Swap**: Only after the probe succeeds, call `pool.set_connect_options(new_opts)` and report `handle.record_reload_result(Ok::<(), &ReloadError>(()))`.
  5. **Failure & Retry**: If reload or probe fails, keep existing live pool options intact, report `handle.record_reload_result(Err(&err))`, and retry with bounded exponential backoff (`retry_initial_backoff_seconds` → `retry_max_backoff_seconds`, configured explicitly in `secrets_watcher`). A newer `SecretSnapshot` immediately cancels any pending backoff sleep and starts a fresh attempt.
- **Pool Lifecycle Settings**: Explicitly configure `min_connections`, `idle_timeout_seconds`, and `max_lifetime_seconds` (e.g., `1`, `300`, `1800`) on `PgPoolOptions` (zero hardcoded defaults) so warm connections ride out propagation windows and old-credential connections recycle cleanly onto the new slot.

### 5.3 LLM & Keycloak M2M Credential Rotation
- **LLM Clients**: Wrap internal client state behind `Arc<ArcSwap<...>>` (from the `arc-swap` crate) with an atomic `.reload(&new_cfg.llm)` method so rotated `llm.api_key` values take effect immediately with zero Axum handler changes.
- **Keycloak M2M (`M2mTokenClient`)**: Store `client_secret` in `Arc<ArcSwap<String>>`. When rotated, swap the secret and clear the cached OAuth2 access token (`*self.cached.write().await = None`) so the next outbound call fetches a token with the updated credential.

---

## 6. CloudNativePG + ESO Dual-Credential Automated Rotation (`home-k8s`, Option B)

In `PolecatWorks/home-k8s`, true zero-downtime PostgreSQL rotation uses a **Group Owner Role (`db0_<app>`)** plus **Two Login Roles (`db0_<app>_a` and `db0_<app>_b`)** with `inRoles: [db0_<app>]` and `inherit: true`:

```mermaid
sequenceDiagram
    autonumber
    participant Job as Rotation CronJob (dbs ns)
    participant ESO as ESO (dbs ns)
    participant CNPG as CloudNativePG (db0)
    participant Push as Active-Slot Pointer + PushSecret
    participant Kubelet as Kubelet Volume Sync
    participant App as Rust App (hams::watcher)

    Job->>ESO: 1. Rotate STANDBY slot (annotate force-sync on db0-<app>-user-<standby>)
    ESO->>CNPG: Updates standby Secret (cnpg.io/reload=true) -> ALTER ROLE db0_<app>_<standby>
    Job->>Push: 2. Flip active slot pointer (_a <-> _b) without Flux drift conflict
    Push->>Kubelet: Replaces <app-ns>/db0-<app>-user (username + password)
    Kubelet->>App: Atomic ..data symlink swap in /etc/<app>/secrets
    App->>CNPG: Probes PgConnection (new slot + role=db0_<app>) -> SELECT 1 OK
    App->>App: pool.set_connect_options(new_opts) + record_reload_result(Ok(()))
    Job->>CNPG: 3. Wait for pool max_lifetime drain & verify 0 sessions on old role
    Job->>ESO: 4. Optional revoke old slot password (or terminate idle sessions on incident)
```

- **Role Hierarchy (`cnpg-db0.yaml`)**: `db0_<app>` owns database `<app>` and all existing objects (`login: false` once cutover finishes); `db0_<app>_a` and `db0_<app>_b` both have `login: true`, `inherit: true`, `inRoles: [db0_<app>]`, backed by separate `ExternalSecret`s (`refreshInterval: "0"`, `cnpg.io/reload: "true"`).
- **Automated `CronJob` Rotation (Option B)**: A Kubernetes `CronJob` in `dbs` drives the 4-step rotation state machine above against a Flux-compatible active-slot pointer (e.g., an active-slot pointer resource excluded from Flux overwrite or GitOps-reconciled), preserving the exact destination Secret name `db0-<app>-user` in consumer namespaces (`data-agent-dev`, `dev`) so app Helm charts never change on rotation.

---

## 7. Cross-Repo Build Spec Map

| Repository | Build Spec | Status |
| :--- | :--- | :--- |
| `PolecatWorks/hams` | `spec/specs/12-secret-watcher-spec.md` (mirror: [27-hams-secret-watcher-spec.md](../specs/27-hams-secret-watcher-spec.md)) | `complete` (PR #66) |
| `PolecatWorks/Graphrag` | [28-secret-hot-reload-and-mount-hygiene-spec.md](../specs/28-secret-hot-reload-and-mount-hygiene-spec.md) | `complete` |
| `PolecatWorks/agent-as-data` | `spec/specs/47-secret-hot-reload-and-mount-hygiene-spec.md` | `draft` |
| `PolecatWorks/Angry-agent` | `spec/specs/05-secret-hot-reload-and-mount-hygiene-spec.md` | `draft` |
| `PolecatWorks/data-engine` | `spec/specs/17-secrets-plumbing-and-hot-reload-spec.md` | `draft` |
