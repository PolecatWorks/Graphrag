# Architecture, Contracts & Platform Standards (`Graphrag`)

This directory holds cross-cutting technical architecture documents, backend chassis standards, CI/CD pipelines, and service-specific IAM bindings for **Graphrag**. Product capabilities belong in [`spec/prds/`](../prds/README.md); ephemeral TDD implementation plans live in [`spec/specs/`](../specs/README.md).

## Architecture & Platform Documents

| Document | Scope |
| :--- | :--- |
| [backend-foundations.md](./backend-foundations.md) | Rust backend chassis, `clap` derive CLI, fail-fast `AppConfig` (`GRAPHRAG_BE__`), `thiserror` domain error enums, HaMS health/metrics (`:8079`), and PostgreSQL migrations. |
| [ci-cd-container-integration.md](./ci-cd-container-integration.md) | Multi-arch Docker publishing, Helm OCI packaging, Istio `VirtualService` routing, and ephemeral Kubernetes Robot Framework + Ragas integration pipelines. |
| [keycloak-service-auth-contract.md](./keycloak-service-auth-contract.md) | `graphrag-api` JWKS verification, domain client roles, and `graphrag-sa` M2M credentials. |
| [secret-hot-reload-contract.md](./secret-hot-reload-contract.md) | **Canonical**: Zero-`subPath` Kubernetes secret/config mounts, `PolecatWorks/hams` (`hams::watcher`) file watcher, and live `PgPool` / `LlmClient` / `M2mTokenClient` credential rotation. |

## Canonical Cross-Repo Contracts (Owned Elsewhere)
- **Keycloak OIDC & Realm Claims**: Owned by `PolecatWorks/Mfe-shell` (`spec/architecture/keycloak-oidc-and-claims-contract.md`).
- **Local Development Port Registry & Dev-Server Topology**: Owned by `PolecatWorks/Mfe-shell` (`spec/architecture/local-dev-port-registry.md`).
- **Shared Secret Watcher Crate (`hams::watcher`)**: Implemented by `PolecatWorks/hams`.
