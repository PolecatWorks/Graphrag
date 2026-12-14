# Specification 28: Graphrag Secret Hot-Reload & Mount Hygiene

- **Status**: `complete`
- **Repository**: `PolecatWorks/Graphrag`
- **Derived From**: [Architecture Contract: Hot-Reloadable Kubernetes Secrets & `hams::watcher`](../architecture/secret-hot-reload-contract.md)
- **Depends On**: [Spec 21 (File-Based Database Secrets)](./21-file-based-secrets-config-spec.md), [Spec 26 (Keycloak JWKS Auth & M2M)](./26-keycloak-jwks-auth-and-claims-spec.md), [Spec 27 (`hams::watcher`)](./27-hams-secret-watcher-spec.md)

---

## 1. Overview & Operational Outcomes

Enable zero-restart credential rotation in `Graphrag` (`graphrag-container`) using `hams::watcher::SecretWatcher` (`hams >= 0.4.0`) and eliminate `subPath` and secret-name defects in the Helm chart and FluxCD release.

### Operational Outcomes
1. **Fix Live Secret Name Bug**: `fluxcd-dev/graphrag.yaml` mounts `db0-graphrag-user` (not `db0-agent-as-data-user`) to match CloudNativePG `db0_graphrag` and `home-k8s/base/data-agent-dev/push-db0-secret.yaml`.
2. **Eliminate `subPath` on ConfigMap**: `charts/graphrag/templates/deployment.yaml` mounts the ConfigMap as a directory (`/etc/graphrag/config`) instead of `subPath: config.yaml` on `/app/config.yaml`, passing `-c /etc/graphrag/config/config.yaml -s /etc/graphrag/secrets`.
3. **Whitespace-Safe Secret Resolution**: `DatabaseUrlConfig::connection_url()` trims leading/trailing whitespace from resolved `username` and `password` before assembling `Url`.
4. **Live `PgPool` Rotation**: When `hams::watcher::SecretWatcher` detects a digest change in `secrets_dir`, Graphrag re-loads and validates `AppConfig`, probes a single `PgConnection`, and updates the live `sqlx::PgPool` via `pool.set_connect_options(new_opts)` with zero Axum handler changes.
5. **Live `LlmClient` & `M2mTokenClient` Rotation**:
   - `AppState.llm` wraps `LlmClient` in `Arc<ArcSwap<LlmClient>>` so rotated `llm.api_key` values take effect immediately.
   - `M2mTokenClient` stores `client_secret` behind `Arc<ArcSwap<String>>` and clears its cached bearer token upon secret rotation.
6. **Observability & Safe Failure Handling**: Reload failures retain existing working credentials, log structured errors without secret values, retry with bounded exponential backoff (`2s` → `30s`), and report status to `SecretWatcherHandle::record_reload_result(...)` for `/hams/metrics`.

---

## 2. Architecture & Component Flow

```mermaid
flowchart TD
    Mount["Projected Volume\n/etc/graphrag/secrets\n(db0-graphrag-user)"] --> Watcher["hams::watcher::SecretWatcher\n(registered on Hams)"]
    Watcher -->|"watch::Receiver<SecretSnapshot>"| Loop["App Reload Task\n(main.rs / reload.rs)"]
    Loop --> ReloadCfg["AppConfig::load(config_path, secrets_dir)\n+ validate()"]
    ReloadCfg --> Probe["PgConnection::connect_with(&new_opts)\n+ SELECT 1"]
    Probe -->|OK| SwapDB["pool.set_connect_options(new_opts)"]
    Probe -->|Err| Backoff["Keep old opts + record failure\nExponential backoff (2s..30s)"]
    ReloadCfg --> SwapLLM["llm_swap.store(Arc::new(LlmClient::new(&cfg.llm)?))"]
    ReloadCfg --> SwapM2M["m2m.update_client_secret(new_secret)"]
    SwapDB --> MetricOK["handle.record_reload_result(Ok(()))"]
```

---

## 3. Code, Chart & Manifest Changes

### 3.1 Helm Chart & FluxCD
- **`charts/graphrag/templates/deployment.yaml`**:
  - Replace `mountPath: /app/config.yaml` + `subPath: config.yaml` with directory mount `mountPath: /etc/graphrag/config` (`readOnly: true`).
  - Update container `command` to pass `["/usr/local/bin/app", "-c", "/etc/graphrag/config/config.yaml"]` plus `"-s", "/etc/graphrag/secrets"` when `.Values.volumeMounts` is configured (avoiding fail-fast missing-dir failures in ephemeral Garden runs that pass inline test credentials).
- **`fluxcd-dev/graphrag.yaml`**:
  - Fix projected secret name: `db0-agent-as-data-user` → `db0-graphrag-user`.
  - Set `config.database.role: db0_graphrag` (ensuring migrations and tables are owned by the group owner role across dual-slot `_a`/`_b` rotations).
  - Update `volumeMounts` `mountPath` to `/etc/graphrag/secrets` with `readOnly: true`.

### 3.2 Rust Backend (`graphrag-container/`)
- **`Cargo.toml`**:
  - Point `hams` dependency to `main` (`hams::watcher` / `0.4.0`).
  - Add `arc-swap = "1.7"`.
- **`src/db.rs`**:
  - Trim `user` and `pass` in `DatabaseUrlConfig::connection_url()`.
  - Add `role: Option<String>`, `min_connections: u32`, `idle_timeout_seconds: u64`, and `max_lifetime_seconds: u64` to `DatabaseConfig` with fail-fast validation (zero hardcoded defaults).
  - Add `DatabaseConfig::connect_options(&self) -> Result<PgConnectOptions, DatabaseError>` (applying `.options([("role", role)])` when `role` is configured) and `probe_connect_options(opts: &PgConnectOptions, timeout: Duration) -> Result<(), DatabaseError>`.
  - Configure `PgPoolOptions` using `min_connections`, `idle_timeout`, and `max_lifetime`.
- **`src/llm_tools.rs`**:
  - Wrap `LlmClient` internals in `Arc<ArcSwap<LlmClientInner>>` and add `pub fn reload(&self, config: &LlmConfig) -> Result<(), LlmError>` while preserving `AppState.llm: Arc<LlmClient>` ergonomics.
  - Trim `api_key` in `LlmClient::new` / `reload`.
- **`src/auth/mod.rs`**:
  - Change `M2mTokenClient.client_secret` to `Arc<ArcSwap<String>>` and add `pub async fn update_client_secret(&self, new_secret: String)` which trims, swaps the secret, and resets `*self.cached.write().await = None`.
- **`src/reload.rs`, `src/config.rs`, `src/hams_tools.rs`, & `src/main.rs`**:
  - Add explicit `secrets_watcher: SecretsWatcherSettings` section (`name`, `debounce_ms`, `poll_interval_seconds`, `max_walk_depth`, `transient_retry_delay_ms`, `probe_timeout_seconds`, `retry_initial_backoff_seconds`, `retry_max_backoff_seconds`) to `AppConfig` and all YAML configs with fail-fast validation (zero hardcoded defaults).
  - When `cli.secrets_dir` is provided, instantiate `SecretWatcher::new(...)` during fail-fast boot (before `Hams::start()`), register it via `hams.register_secret_watcher(watcher)?`, and spawn `reload::run_reload_loop(...)` onto the main Tokio runtime with `ct.clone()`.

---

## 4. Test Strategy (Strict TDD)

### Unit Tests (`make test`)
1. **Trailing Newline Trimming (`src/db.rs`)**: Verify `DatabaseUrlConfig` with `"user\n"` and `"pass\r\n"` produces `postgres://user:pass@localhost:5432/graphrag` (no `%0A`).
2. **Reloadable `LlmClient` (`src/llm_tools.rs`)**: Verify swapping a new `LlmConfig` atomically updates `model_name` / `api_key` visible to subsequent callers.
3. **Reloadable `M2mTokenClient` (`src/auth/mod.rs`)**: Verify `update_client_secret()` invalidates cached tokens and submits the rotated `client_secret` on the next token fetch.
4. **Reload Backoff & Failure Preservation**: Verify that an unreadable/invalid config or failed DB probe leaves existing pool options untouched, records a failure metric on `SecretWatcherHandle`, and retries until a valid update arrives.

### Integration Tests (`testcontainers` Postgres + Helm Lint)
1. **Live PostgreSQL Password Rotation Test**:
   - Boot a `testcontainers` Postgres container and initialize `PgPool` via `init_db` using a temp `secrets_dir` structured with Kubernetes `..data -> ..v1` symlinks.
   - Execute `ALTER ROLE ... WITH PASSWORD 'rotated-pass'`.
   - Atomically swap `..data -> ..v2` containing `'rotated-pass'`.
   - Assert the reload loop probes cleanly, calls `pool.set_connect_options(...)`, updates `hams_secret_watcher_reloads_total{status="success"}`, and opening a fresh connection from `pool` succeeds with the rotated password.
2. **Chart & Manifest Validation**:
   - `helm lint charts/graphrag` and `helm template charts/graphrag` confirm **zero occurrences of `subPath`**.
   - Verify `fluxcd-dev/graphrag.yaml` references `db0-graphrag-user` and mounts `/etc/graphrag/secrets` with `readOnly: true`.
