# Spec 26: Keycloak JWKS Authentication, `graphrag-api` Claims Gatekeeper & `graphrag-sa` Service Auth (`src/auth/`)

- **Status**: `complete`
- **Derived From**: [keycloak-service-auth-contract.md](../architecture/keycloak-service-auth-contract.md)
- **Dependencies**: [04-axum-service-spec.md](./04-axum-service-spec.md), [11-modular-config-validation-spec.md](./11-modular-config-validation-spec.md), [12-typed-error-handling-spec.md](./12-typed-error-handling-spec.md), [17-graph-rag-mcp-service-spec.md](./17-graph-rag-mcp-service-spec.md), [20-configurable-api-prefix-and-virtualservice-spec.md](./20-configurable-api-prefix-and-virtualservice-spec.md)

---

## 1. Objective

Implement OIDC Bearer token verification via Keycloak JWKS and domain-specific claims enforcement for all GraphRAG REST and MCP endpoints (`/api/graphrag/v1/...`), with **zero dev/fake auth bypasses** in any environment.
1. **Resource Server Protection (`graphrag-api`)**: Validates OIDC Bearer tokens against cluster Keycloak JWKS.
2. **Domain-Specific Client Roles**: Enforces `graph:read`, `graph:write`, and `graph:admin` from `resource_access["graphrag-api"].roles`.
3. **Ecosystem Realm Groups Integration**: Compatible with roles granted via `DataAgentAdmins` and `DataAgentUsers` realm groups.
4. **Machine-to-Machine Integration (`graphrag-sa`)**: M2M `client_credentials` token client for downstream service calls.
5. **Reusable Reference Design**: `src/auth/` is intentionally decoupled from GraphRAG domain types so it can be lifted cleanly into a shared `rust-service-kit` crate in Chunk 4.

---

## 2. Request Flow & Middleware Architecture

```mermaid
flowchart LR
    Req["Incoming HTTP / MCP Request\n(Authorization: Bearer <JWT>)"] --> Mw["Axum Auth Middleware\n(src/auth/middleware.rs)"]
    Mw --> Jwks["KeycloakJwksVerifier\n(RS256/RS384/RS512 + TTL Cache)"]
    Jwks -->|"Invalid / Expired / Wrong aud"| R401["401 Unauthorized\n(AuthError)"]
    Jwks -->|"Valid Signature & aud: graphrag-api"| Claims["AuthClaims Extension\n(resource_access['graphrag-api'])"]
    Claims -->|"Missing Required Role"| R403["403 Forbidden\n(AuthError::InsufficientRole)"]
    Claims -->|"Authorized"| Handler["Route Handler\n(/query, /documents, /nodes, /edges, /communities, /ontology/*, /mcp)"]
```

---

## 3. Configuration & Error Handling Contract

### 3.1 Modular Auth Configuration (`AuthConfig`)
Added to GraphRAG's modular configuration (`GRAPHRAG_BE__AUTH__*`, zero hardcoded runtime defaults, fail-fast `.validate()`):
```rust
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AuthConfig {
    pub issuer_url: Url,             // e.g. "http://keycloak-keycloakx-http.auth.svc.cluster.local/auth/realms/dev"
    pub jwks_url: Url,               // e.g. "http://keycloak-keycloakx-http.auth.svc.cluster.local/auth/realms/dev/protocol/openid-connect/certs"
    pub expected_audience: String,   // e.g. "graphrag-api"
    pub client_id: String,           // e.g. "graphrag-api" (resource_access key)
    pub jwks_cache_ttl_seconds: u64, // e.g. 300 (must be > 0)
}
```
Validation rules:
- `issuer_url` must be a valid HTTP/HTTPS `Url`.
- `jwks_url` must be a valid HTTP/HTTPS `Url`.
- `expected_audience` and `client_id` must not be empty.
- `jwks_cache_ttl_seconds` must be `> 0`.
- Zero bypass or disable flags are permitted.

### 3.2 Typed Errors (`AuthError`)
- `AuthError::MissingBearerToken` → `401 Unauthorized`
- `AuthError::InvalidToken(String)` → `401 Unauthorized`
- `AuthError::JwksFetchFailed(String)` → `503 Service Unavailable`
- `AuthError::InsufficientRole { required: String }` → `403 Forbidden`

---

## 4. Claims Structure & Role Mapping

### 4.1 Token Claims Representation (`AuthClaims`)
```rust
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AuthClaims {
    pub sub: String,
    pub iss: String,
    pub aud: Audience, // supports single string or array of strings per RFC 7519
    pub preferred_username: Option<String>,
    pub email: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub resource_access: HashMap<String, ClientRoles>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ClientRoles {
    #[serde(default)]
    pub roles: Vec<String>,
}
```

### 4.2 Endpoint Role Gates
- **`graph:read`**:
  - `GET /documents`, `GET /documents/{id}`, `GET /nodes`, `GET /nodes/{id}`, `GET /edges`, `GET /edges/{s}/{p}/{t}`, `GET /communities`, `GET /communities/{id}`
  - `POST /query`
  - `GET /ontology/subgraph`, `POST /ontology/join-path`
  - `POST /mcp` (read tools: `hello`, `graphrag_query`, `*_browse`, `*_read`, `graphrag_find_join_path`, `graphrag_export_subgraph`)
- **`graph:write`**:
  - `POST /ingest`, `POST /documents`, `PUT /documents/{id}`
  - `POST /nodes`, `PUT /nodes/{id}`, `POST /edges`, `PUT /edges/{s}/{p}/{t}`, `PUT /communities/{id}`, `POST /communities/rebuild`
  - `POST /ontology/sync-dataset`, `POST /ontology/steward-edge`, `POST /ontology/steward-field`
  - `POST /mcp` (write tools: `graphrag_ingest`, `*_add`, `*_edit`, `community_rebuild`, `ontology_sync_dataset`, `ontology_steward_*`)
- **`graph:admin`**:
  - `DELETE /documents/{id}`, `DELETE /nodes/{id}`, `DELETE /edges/{s}/{p}/{t}`, `DELETE /communities/{id}`
  - `POST /mcp` (delete tools: `*_delete`)
- **Unauthenticated**:
  - `GET /hello` (liveness/smoke probe) and HaMS sidecar (`:8079/hams/alive`, `/hams/ready`, `/hams/metrics`).

---

## 5. Test Strategy

### 5.1 Unit Tests (`src/auth/`)
- Test `AuthConfig::validate()` fail-fast validation on malformed URLs or empty fields.
- Test JWKS key parsing (RS256/ES256) and mock token verification.
- Test `GraphragClaims` extraction, verifying roles from `resource_access["graphrag-api"]`.
- Test role enforcement rejection (`InsufficientRole`) when a required role is missing.

### 5.2 Integration Tests (`integration-tests/`)
- Verify that requests without `Authorization` header return `401 Unauthorized`.
- Verify requests with tokens belonging to `DataAgentAdmins` (having `graph:read`, `graph:write`, `graph:admin`) succeed on all endpoints.
- Verify requests with tokens belonging to `DataAgentUsers` (having `graph:read`, `graph:write`) succeed on read/write endpoints and fail with `403 Forbidden` on admin endpoints.
