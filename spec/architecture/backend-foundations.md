# Backend Foundations Product Requirements Document (PRD)

## Overview
This PRD outlines the architectural foundations and standard patterns for the Rust backend microservice based on the `agent-as-data` model. The purpose of this architecture is to provide a robust, observable, and fail-fast backend service utilizing Rust, Axum, PostgreSQL (with pgvector), and a dedicated health monitoring sidecar (HaMS).

## System Architecture

```mermaid
flowchart TD
    subgraph "External"
        Client[Web Client / API Consumers]
        LLM[LLM API Services]
    end

    subgraph "Backend Container"
        ConfigLoader[AppConfig Loader\n(YAML + Env)]

        subgraph "Application Core (Rust)"
            Axum[Axum REST API]
            LLMTools[LLM Tools / Integrations]
            State[App State\n(Connection Pools & Config)]
        end

        HaMS[HaMS\n(Health Monitoring Sidecar)]
    end

    subgraph "Data Storage"
        Postgres[(PostgreSQL)]
        PgVector[pgvector Extension]
        Postgres --- PgVector
    end

    Client -->|HTTP Requests| Axum
    Axum <--> State
    State <--> LLMTools
    LLMTools <-->|External Calls| LLM
    State <-->|SQLx Connection Pool| Postgres
    HaMS -->|Metrics / Health Probes| Client
    ConfigLoader -->|Injects Validated Config| State
```

## Core Components & Requirements

### 0. Developer Tooling (Make)
**Objective:** Provide ergonomic syntactic sugar for common development actions.
- A root-level `Makefile` exposes targets to simplify the build, test, and run cycles.
- Targets should include:
  - `make dev`: Starts server with port cleanup, passing configuration file path via the clap argument (`-c $(CONFIG_FILE)`).
  - `make watch` / `make gr-be-watch`: Starts server with hot-reloading via cargo watch, passing the configuration file path via the clap argument (`cargo watch -x "run -- -c $(CONFIG_FILE)"`). In watch mode, logging is configured to DEBUG level via config / environment variable override (`GRAPHRAG_BE__LOGGING__LEVEL=debug` or `GRAPHRAG_BE__LOGGING__FILTER="debug,app=debug,tower_http=debug"`) to surface trace logs of API requests and MCP operations.
  - `make migrate`: Runs database migrations via `sqlx database create` and `sqlx migrate run` using `$(DATABASE_URL)`.
  - `make test`: Runs unit tests with `--test-threads=1`.
  - `make test-robot`: Executes Robot Framework integration tests via `./integration-tests/run-tests-local.sh` against the already-running Graphrag service.
- A default `config.yaml` file is provided at repository root for local development.

### 1. Configuration Loading & Typed Error Hierarchy
**Objective:** Guarantee that the application operates only with valid, well-formed configuration and structured, inspectable error types, failing immediately upon startup if any properties are missing or invalid.
- **CLI Argument Parsing (`clap` Derive):** Command-line arguments (`-c` / `--config <FILE>`, `-s` / `--secrets-dir <DIR>`) must be defined in `src/cli.rs` using `clap` with the `derive` feature (`#[derive(clap::Parser)]`, `#[derive(clap::Subcommand)]`, `#[derive(clap::Args)]`) rather than manual argument parsing or imperative builder chains.
- **Centralized Loader with Secrets Directory:** All application configuration must be loaded into strongly typed structs at startup (e.g., via `config`, `figment`, or `figment_file_provider_adapter`), taking the optional config path and optional secrets directory parsed by `Cli::parse()`. If file-based credential paths (`username_file`, `password_file`) are configured, the loader reads them relative to `secrets_dir` without embedding plaintext credentials into config files or environment variables.
- **Configurable Service Prefix (`api_prefix`):** `AppConfig` includes a top-level `api_prefix: String` field defaulting to `"/api/graphrag/v1"`, overridable via YAML `api_prefix` or environment variable `GRAPHRAG_BE__API_PREFIX`. `AppConfig::validate()` enforces that `api_prefix` is non-empty, starts with `'/'`, and does not end with `'/'` when length > 1, returning `ConfigError::InvalidApiPrefix(String)` on violation.
- **Modular Config Ownership & Delegated Validation:** Each domain module (`db`, `llm_tools`, `mcp`, `logging`, etc.) defines and owns its specific configuration struct (`DatabaseConfig`, `LlmConfig`, `McpConfig`, `LoggingConfig`), implements its own `.validate()` method returning its domain `thiserror::Error` enum (`DatabaseError`, `LlmError`, `McpError`, `LoggingError`), and maintains unit tests covering its field-level validation rules. The central `AppConfig` composes these domain structs, validates top-level server properties (`server_port`, `api_prefix`), and delegates domain validation to each subsystem (`self.database.validate()?`, `self.llm.validate()?`, `self.mcp.validate()?`, `self.logging.validate()?`) into `ConfigError` via `#[error(transparent)]`.
- **No Stringly-Typed Errors (`Result<_, String>`):** All modules (`config`, `db`, `llm_tools`, `hams_tools`, `mcp`, `logging`) must use strongly typed `thiserror::Error` enums (`ConfigError`, `DatabaseError`, `LlmError`, `HamsError`, `McpError`, `LoggingError`) instead of `String` errors.
- **Fail-Fast Validation:** The system must validate the configuration scheme before establishing database connections or binding network listeners.
- **Zero Direct Runtime Environment Variables:** Accessing environment variables directly in business logic (e.g., `std::env::var`) is strictly prohibited. All environment variables must be loaded and merged into the central `AppConfig` at startup.
- **No Hardcoded Defaults in Logic:** Hardcoded fallback values in handlers or execution paths are not allowed.

```mermaid
classDiagram
    class ConfigError {
        <<enumeration>>
        ZeroServerPort
        InvalidApiPrefix(String)
        Database(DatabaseError)
        Llm(LlmError)
        Mcp(McpError)
        Logging(LoggingError)
    }
    class DatabaseError {
        <<enumeration>>
        EmptyUrl
        ZeroPoolSize
        ZeroTimeout
        ConnectionFailed(sqlx::Error)
        ExtensionQueryFailed(sqlx::Error)
        PgVectorNotEnabled
        MigrationFailed(MigrateError)
    }
    class LlmError {
        <<enumeration>>
        EmptyProvider
        EmptyBaseUrl
        EmptyModel
        ZeroTimeout
        ClientInit(http_client::Error)
    }
    class HamsError {
        <<enumeration>>
        RegisterShutdownClosure(hams::error::HamsError)
        StartFailed(hams::error::HamsError)
    }

    ConfigError --> DatabaseError : #[from] / #[error(transparent)]
    ConfigError --> LlmError : #[from] / #[error(transparent)]
```

### 2. Async Runtime Execution (Tokio)
**Objective:** Control the execution environment of the application deterministically via configuration.
- **Configurable Runtime:** The Tokio runtime must be initialized using parameters loaded from the centralized `AppConfig` (e.g., under a `runtime` key).
- **Thread Management:** The number of worker threads must be configurable.
  - Setting threads to `0` configures a single-threaded runtime (`new_current_thread`).
  - Setting threads to `> 0` configures a multi-threaded runtime (`new_multi_thread`) with the specified number of workers.
- **Additional Parameters:** Configuration should also support defining:
  - `stack_size`: Thread stack size in bytes.
  - `name`: Name prefix assigned to worker threads (e.g., for debugging and tracing).
  - `metrics_interval`: Interval for Tokio metrics reporting.
- **Fail-Fast Initialization:** If the runtime fails to build (e.g., due to invalid thread parameters), the application must fail-fast and panic immediately upon startup.
- **Isolation:** All long-running async tasks, including migrations and the main web service, must run within this explicitly configured runtime.

### 3. Database & Storage Layer
**Objective:** Manage structured relational data and high-dimensional vector embeddings safely and predictably.
- **Domain Configuration & Error Type (`DatabaseConfig`, `DatabaseError`):** The `db` module (`src/db.rs`) owns `DatabaseConfig`, `DatabaseError` (`thiserror::Error`), its `.validate() -> Result<(), DatabaseError>` implementation, and unit tests for database configuration validation.
- **File-Based Secrets & Structured Database URL (`DatabaseUrlConfig` / `DatabaseUrlHelper`):** `DatabaseConfig.url` supports either a simple direct connection string (`url: "postgres://..."`) or structured connection settings with file-based secret resolution:
  ```yaml
  database:
    url:
      url: "postgres://localhost:5432/graphrag"
      username_file: "persistence/db/connection/username"
      password_file: "persistence/db/connection/password"
  ```
  When `secrets_dir` (CLI `--secrets-dir <DIR>`, defaulting to `"config"` or `"."`) is provided, file-based secrets referenced by `username_file` and `password_file` are resolved relative to the secrets directory and merged into the active connection URL.
- **PostgreSQL Connection Pool:** Application state must maintain a connection pool (via `sqlx`) to PostgreSQL (`init_db(&DatabaseConfig) -> Result<PgPool, DatabaseError>`).
- **pgvector Integration:** The backend must support vector operations (e.g., semantic search) and must explicitly verify the existence of the `pgvector` extension during the application startup process.
- **Automatic Migrations:** Database schema definitions are represented as `.up.sql` migration scripts. The application must run these migrations automatically and sequentially upon startup before serving traffic.

### 4. Axum Web Service & Zero-Rewrite Istio VirtualService Composition
**Objective:** Serve scalable and performant REST and MCP APIs under a configurable service prefix for Kubernetes/Istio ingress composition without URI path rewrites.
- **Framework:** The primary webservice utilizes `Axum` built on top of the Tokio async runtime.
- **App State Injection:** The webservice receives a shared `AppState` containing the database connection pool, LLM client, `GraphStore`, MCP server, and read-only `AppConfig`.
- **Configurable Prefix Nesting (`create_router_with_prefix`):** The Axum router nests all REST and MCP endpoints under `app_state.config.api_prefix` (default `"/api/graphrag/v1"`, e.g. `/api/graphrag/v1/hello`, `/api/graphrag/v1/ingest`, `/api/graphrag/v1/query`, `/api/graphrag/v1/documents`, `/api/graphrag/v1/nodes`, `/api/graphrag/v1/edges`, `/api/graphrag/v1/communities`, `/api/graphrag/v1/mcp`) so that an Istio `VirtualService` can route traffic matching `prefix: /api/graphrag/v1` directly to the service **without URI path rewrites**. Root-level route aliases (`/hello`, `/ingest`, `/query`, `/documents`, `/nodes`, `/edges`, `/communities`, `/mcp`, `/api/v1/mcp`) remain mounted at `/` for backward-compatible local development and test harness execution, while HaMS probes remain isolated on `:8079` (`/hams/*` / `/health/*`).
- **Routing & Handlers:** Routes are declarative and well-separated into functional domain modules.

### 5. Health Monitoring Sidecar (HaMS)
**Objective:** Decouple application health reporting and metric telemetry from the primary business logic webservice.
- **Sidecar Process & Typed Errors (`HamsError`):** The backend utilizes the external `hams` crate to run a separate sidecar listener (typically on a dedicated port like `8079`), configured via a nested `hams` block in the YAML config. `HamsHarness::init` in `src/hams_tools.rs` returns a typed `Result<Self, HamsError>` derived via `thiserror::Error` rather than `Result<Self, String>`.
- **Telemetry & Probes:** HaMS provides out-of-the-box endpoints for Kubernetes-style liveness and readiness probes, and exposes Prometheus metrics.
- **Lifecycle Integration:** Following the fail-fast boot sequence in `AGENTS.md`, configuration validation, database connectivity, migrations, and domain client initialization all complete **before** starting HaMS (`/hams/alive`, `/hams/ready`) and marking ready.
- **Graceful Shutdown:** The system integrates a `CancellationToken` that HaMS triggers on shutdown. The primary Axum server listens for this token cancellation to perform a graceful HTTP server shutdown.

### 6. LLM Tools Integration
**Objective:** Provide internal abstractions for connecting to, prompting, and orchestrating Large Language Models.
- **Interfaces:** The backend must include tools (`llm_tools`) that abstract API requests to LLMs (e.g., OpenAI, Anthropic, or local models).
- **Domain Configuration & Error Type (`LlmConfig`, `LlmError`):** The `llm_tools` module (`src/llm_tools.rs`) owns `LlmConfig` (`provider`, `base_url`, `api_key`, `model`, `timeout_seconds`), `LlmError` (`thiserror::Error`), its `.validate() -> Result<(), LlmError>` implementation, and unit tests for LLM configuration validation. `AppConfig` composes `LlmConfig` and delegates validation to `self.llm.validate()?`.
- **Fail-Fast Client Initialization:** `LlmClient::new(&config.llm) -> Result<Self, LlmError>` must be initialized during startup without `.unwrap()`. Any client initialization error must be logged via `tracing::error!` and terminate startup with a non-zero exit code (`process::exit(1)`) before starting HaMS or binding the HTTP listener.

### 7. Integration Testing (`make test-robot` / Robot Framework + Ragas)
**Objective:** Validate end-to-end service behavior, API contracts, health/metrics probes, markdown ingestion, and AI query responses against the already-running Graphrag service using Robot Framework and **Ragas**.
- **Pre-Running Service Assumption:** When `make test-robot` is invoked, the Graphrag backend (and its backing PostgreSQL + LLM endpoints) is expected to already be running (e.g. via `make watch` / `make dev` or in a container environment). The Robot Framework runner does not boot the Rust server itself; it verifies readiness via HaMS (`/hams/ready`) and then executes tests directly against the live HTTP APIs.
- **Integration Test Suite (`integration-tests/`):** All integration and end-to-end journey tests are provided as Robot Framework suites (`integration-tests/tests/*.robot`), invoked via `make test-robot` (`./integration-tests/run-tests-local.sh`) and outputting HTML/XML reports to `integration-tests/reports/`.
- **End-to-End Ingestion & Ragas AI Response Evaluation:**
  - The Robot tests load the baseline `.md` files (`integration-tests/data/*.md`) into Graphrag via its ingestion API.
  - The tests then issue natural-language and multi-hop queries against the Graphrag query APIs and evaluate the responses using **Ragas** wrapped in a custom Robot Framework keyword library (`integration-tests/lib/RagasEvalLibrary.py`), asserting on RAG metrics such as **Faithfulness**, **Factual Correctness**, **Response Relevancy**, and **Context Recall**.
  - Every test case cleans up its ingested test data in `[Teardown]` hooks so the database remains clean across runs.

```mermaid
flowchart LR
    Runner["make test-robot\n(integration-tests/run-tests-local.sh)"]
    Suites["Robot Suites\n(integration-tests/tests/*.robot)"]
    MD["Baseline Markdown\n(integration-tests/data/*.md)"]
    AxumAPI["Running Graphrag API\n(localhost:8080)"]
    HaMSProbe["Running HaMS Sidecar\n(localhost:8079)"]
    Ragas["Ragas Evaluator\n(integration-tests/lib/RagasEvalLibrary.py)"]
    Reports["Test Reports\n(integration-tests/reports/)"]

    Runner --> Suites
    Suites -->|1. Pre-flight Readiness Check| HaMSProbe
    MD -->|2. Load .md Files via API| Suites
    Suites -->|3. Ingest & Query APIs| AxumAPI
    AxumAPI -->|4. AI Response + Retrieved Context| Ragas
    Ragas -->|5. Faithfulness & Factual Correctness Scores| Reports
```

### 8. GitHub CI/CD, Multi-Arch Container Publishing & Ephemeral K8s Integration Testing
**Objective:** Automate PR validation, multi-architecture (`linux/amd64` + `linux/arm64`) `cargo-chef` container builds, Helm OCI chart publishing, and ephemeral per-PR Kubernetes integration testing via **Garden** and **Robot Framework + Ragas**:
- **PR Validation (`ci.yml`, `helm-ci-pr.yaml`, `skip-merge-queue.yml`):** Path-filtered `cargo check`, `cargo test` against a `pgvector:pg16` service container, and `helm lint charts/graphrag`, with fast merge-queue status stubs.
- **Multi-Arch Docker Publish (`docker-publish.yml`, `cleanup-dev-packages.yml`):** Content-SHA-addressed Buildx builds pushed to GHCR (`ghcr.io/polecatworks/graphrag:sha-<CONTENT_SHA>`), zero-rebuild retagging to `:main`/`:latest` on merge, automated `kubectl rollout restart` in `graphrag-dev`, and 2-week package retention.
- **Ephemeral K8s Integration Tests (`integration-test.yaml`, `garden.yml`, `integration-tests/run-tests.sh`):** Provisions isolated `graphrag-pr-<PR>` namespaces via Garden, resolves pod IPs for direct HaMS `:8079` telemetry verification, runs all Robot + Ragas suites, deploys HTML logs to `gh-pages`, comments the report link on the PR, and tears down the namespace.
- See the dedicated **[GitHub CI, Multi-Arch Docker Publish & Ephemeral Integration Testing](./ci-cd-container-integration.md)** architecture doc for full workflow sequences and specifications.

## Application Startup Lifecycle


```mermaid
sequenceDiagram
    participant Main as Application Entrypoint
    participant Config as Config Loader
    participant Tokio as Tokio Runtime
    participant DB as Postgres (sqlx)
    participant LLM as LLM Client
    participant HaMS as HaMS Sidecar
    participant Axum as Axum Webservice

    Main->>Config: Request Application Config
    Config-->>Main: Return Validated AppConfig (Fail-fast if error)
    Main->>Tokio: Initialize Runtime based on Config (Fail-fast if error)
    Tokio-->>Main: Runtime Active
    Main->>Main: Initialize Telemetry & Logging
    Main->>DB: Initialize DB Connection Pool
    DB-->>Main: Pool Established
    Main->>DB: Verify pgvector Extension
    Main->>DB: Run Pending Schema Migrations (.up.sql)
    DB-->>Main: Migrations Complete
    Main->>LLM: Initialize LlmClient (Fail-fast if error)
    LLM-->>Main: LlmClient Initialized
    Main->>HaMS: Start Health Sidecar (Port 8079) & Mark Ready
    HaMS-->>Main: /hams/alive & /hams/ready Active
    Main->>Axum: Bind Router and Inject AppState (Config, Pool, LlmClient)
    Axum-->>Main: Listening on HTTP (Port 8080)
    Note over Main, Axum: Application Ready & Serving Traffic
```

## Related Standards
- **Development Conventions & Workflow**: Refer to [`AGENTS.md`](../../AGENTS.md) at the repository root.
- **Hot-Reloadable Kubernetes Secrets & `hams::watcher`**: Refer to [`secret-hot-reload-contract.md`](./secret-hot-reload-contract.md) for zero-`subPath` mount hygiene, `hams::watcher` integration, and live `PgPool` / `LlmClient` / `M2mTokenClient` credential rotation.


