use crate::graph_rag::{GraphRagError, GraphTuple, KnowledgeObject};
use crate::state::AppState;
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use tower_http::trace::TraceLayer;

#[derive(Debug, Deserialize, Serialize)]
pub struct IngestRequest {
    pub filename: String,
    pub content: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct DocumentEditRequest {
    pub content: Option<String>,
    pub filename: Option<String>,
    #[serde(default = "default_true")]
    pub re_extract: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
pub struct BrowseQuery {
    pub q: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default = "default_offset")]
    pub offset: usize,
}

fn default_limit() -> usize {
    50
}

fn default_offset() -> usize {
    0
}

#[derive(Debug, Deserialize)]
pub struct BrowseNodeQuery {
    pub label: Option<String>,
    pub layer: Option<i32>,
    pub document_id: Option<String>,
    pub q: Option<String>,
    pub semantic_query: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default = "default_offset")]
    pub offset: usize,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct NodeEditRequest {
    pub label: Option<String>,
    pub description: Option<String>,
    pub layer: Option<i32>,
    pub document_id: Option<Option<String>>,
}

#[derive(Debug, Deserialize)]
pub struct BrowseEdgeQuery {
    pub source: Option<String>,
    pub predicate: Option<String>,
    pub target: Option<String>,
    pub document_id: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default = "default_offset")]
    pub offset: usize,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct EdgeEditRequest {
    pub predicate: Option<String>,
    pub target: Option<String>,
    pub document_id: Option<Option<String>>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct AddEdgeRequest {
    #[serde(flatten)]
    pub edge: GraphTuple,
    #[serde(default)]
    pub auto_create_nodes: bool,
}

#[derive(Debug, Deserialize)]
pub struct BrowseCommunityQuery {
    pub q: Option<String>,
    pub member: Option<String>,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default = "default_offset")]
    pub offset: usize,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct CommunityEditRequest {
    pub description: Option<String>,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct IngestResponse {
    pub document_id: String,
    pub chunks_processed: usize,
    pub nodes_extracted: usize,
    pub edges_extracted: usize,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct QueryRequest {
    pub question: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct QueryResponse {
    pub answer: String,
    pub contexts: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ErrorResponse {
    pub error: String,
}

#[derive(Debug, Deserialize)]
pub struct OntologySubgraphQuery {
    pub focus_node_id: Option<String>,
    pub hops: Option<u8>,
    pub layers: Option<String>,
    pub dataset_ids: Option<String>,
    pub epistemic_status: Option<String>,
    pub include_forbidden: Option<bool>,
    pub max_nodes: Option<usize>,
    pub max_edges: Option<usize>,
}

fn core_routes(mcp_enabled: bool) -> Router<AppState> {
    let router = Router::new()
        .route("/hello", get(hello))
        .route("/ingest", post(ingest_document))
        .route("/query", post(query_graphrag))
        .route("/documents", get(browse_documents).post(add_document))
        .route(
            "/documents/{id}",
            get(read_document)
                .put(edit_document)
                .delete(delete_document),
        )
        .route("/nodes", get(browse_nodes).post(add_node))
        .route(
            "/nodes/{id}",
            get(read_node).put(edit_node).delete(delete_node),
        )
        .route("/edges", get(browse_edges).post(add_edge))
        .route(
            "/edges/{source}/{predicate}/{target}",
            get(read_edge).put(edit_edge).delete(delete_edge),
        )
        .route("/communities", get(browse_communities))
        .route("/communities/rebuild", post(rebuild_communities))
        .route(
            "/communities/{id}",
            get(read_community)
                .put(edit_community)
                .delete(delete_community),
        )
        .route("/ontology/sync-dataset", post(sync_dataset_ontology))
        .route("/ontology/steward-edge", post(steward_decide_edge))
        .route("/ontology/steward-field", post(steward_decide_field))
        .route("/ontology/join-path", post(find_ontology_join_path))
        .route("/ontology/subgraph", get(export_ontology_subgraph));

    if mcp_enabled {
        router.route("/mcp", post(handle_http_mcp))
    } else {
        router
    }
}

const READ_ROLES: &[&str] = &["graph:read", "graph:write", "graph:admin"];
const WRITE_ROLES: &[&str] = &["graph:write", "graph:admin"];
const ADMIN_ROLES: &[&str] = &["graph:admin"];

/// Builds the production Axum router mounted strictly under `config.api_prefix`
/// with Keycloak JWKS Bearer authentication and role-based access control per Spec 26.
pub fn create_router_with_auth(
    config: &crate::config::AppConfig,
    verifier: std::sync::Arc<crate::auth::JwksVerifier>,
) -> Router<AppState> {
    let public_routes = Router::new().route("/hello", get(hello));

    let mut read_routes = Router::new()
        .route("/query", post(query_graphrag))
        .route("/documents", get(browse_documents))
        .route("/documents/{id}", get(read_document))
        .route("/nodes", get(browse_nodes))
        .route("/nodes/{id}", get(read_node))
        .route("/edges", get(browse_edges))
        .route("/edges/{source}/{predicate}/{target}", get(read_edge))
        .route("/communities", get(browse_communities))
        .route("/communities/{id}", get(read_community))
        .route("/ontology/join-path", post(find_ontology_join_path))
        .route("/ontology/subgraph", get(export_ontology_subgraph));

    if config.mcp.enabled {
        read_routes = read_routes.route("/mcp", post(handle_http_mcp));
    }

    let read_routes = read_routes.layer(axum::middleware::from_fn_with_state(
        (verifier.clone(), READ_ROLES),
        crate::auth::require_any_role_middleware,
    ));

    let write_routes = Router::new()
        .route("/ingest", post(ingest_document))
        .route("/documents", post(add_document))
        .route("/documents/{id}", axum::routing::put(edit_document))
        .route("/nodes", post(add_node))
        .route("/nodes/{id}", axum::routing::put(edit_node))
        .route("/edges", post(add_edge))
        .route(
            "/edges/{source}/{predicate}/{target}",
            axum::routing::put(edit_edge),
        )
        .route("/communities/rebuild", post(rebuild_communities))
        .route("/communities/{id}", axum::routing::put(edit_community))
        .route("/ontology/sync-dataset", post(sync_dataset_ontology))
        .route("/ontology/steward-edge", post(steward_decide_edge))
        .route("/ontology/steward-field", post(steward_decide_field))
        .layer(axum::middleware::from_fn_with_state(
            (verifier.clone(), WRITE_ROLES),
            crate::auth::require_any_role_middleware,
        ));

    let admin_routes = Router::new()
        .route("/documents/{id}", axum::routing::delete(delete_document))
        .route("/nodes/{id}", axum::routing::delete(delete_node))
        .route(
            "/edges/{source}/{predicate}/{target}",
            axum::routing::delete(delete_edge),
        )
        .route("/communities/{id}", axum::routing::delete(delete_community))
        .layer(axum::middleware::from_fn_with_state(
            (verifier.clone(), ADMIN_ROLES),
            crate::auth::require_any_role_middleware,
        ));

    let protected = read_routes.merge(write_routes).merge(admin_routes).layer(
        axum::middleware::from_fn_with_state(verifier, crate::auth::require_auth_middleware),
    );

    let combined = public_routes.merge(protected);
    let normalized = config.api_prefix.trim_end_matches('/');
    let router = if normalized.is_empty() || normalized == "/" {
        combined
    } else {
        Router::new()
            .nest(normalized, combined)
            .route("/hello", get(hello))
    };

    router.layer(TraceLayer::new_for_http())
}

#[allow(dead_code)]
pub fn create_router_with_config(config: &crate::config::AppConfig) -> Router<AppState> {
    create_router_with_prefix_and_mcp(&config.api_prefix, config.mcp.enabled)
}

#[allow(dead_code)]
pub fn create_router_with_prefix_and_mcp(api_prefix: &str, mcp_enabled: bool) -> Router<AppState> {
    let normalized = api_prefix.trim_end_matches('/');
    let prefix = if normalized.is_empty() {
        "/"
    } else {
        normalized
    };

    let router = if prefix != "/" {
        Router::new()
            .nest(prefix, core_routes(mcp_enabled))
            .merge(core_routes(mcp_enabled))
    } else {
        core_routes(mcp_enabled)
    };

    // Ensure /api/v1/mcp backward compatibility when MCP is enabled
    let router = if mcp_enabled {
        router.route("/api/v1/mcp", post(handle_http_mcp))
    } else {
        router
    };

    router.layer(TraceLayer::new_for_http())
}

#[allow(dead_code)]
pub fn create_router_with_prefix(api_prefix: &str) -> Router<AppState> {
    create_router_with_prefix_and_mcp(api_prefix, true)
}

#[allow(dead_code)]
pub fn create_router() -> Router<AppState> {
    create_router_with_prefix("/api/graphrag/v1")
}

async fn handle_http_mcp(
    State(state): State<AppState>,
    Json(payload): Json<serde_json::Value>,
) -> impl IntoResponse {
    let response = crate::mcp::rpc::handle_json_rpc(&state, payload).await;
    match response {
        Some(resp) => (StatusCode::OK, Json(resp)).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    }
}
async fn hello() -> &'static str {
    "Hello, World!"
}

impl IntoResponse for GraphRagError {
    fn into_response(self) -> axum::response::Response {
        let status = map_graph_error_to_status(&self);
        (
            status,
            Json(ErrorResponse {
                error: self.to_string(),
            }),
        )
            .into_response()
    }
}

async fn ingest_document(
    State(state): State<AppState>,
    Json(payload): Json<IngestRequest>,
) -> Result<impl IntoResponse, GraphRagError> {
    let (document_id, chunks_processed, nodes_extracted, edges_extracted) = state
        .graph_store
        .ingest_markdown(&state.pool, &state.llm, &payload.filename, &payload.content)
        .await?;
    Ok((
        StatusCode::OK,
        Json(IngestResponse {
            document_id,
            chunks_processed,
            nodes_extracted,
            edges_extracted,
        }),
    ))
}

async fn query_graphrag(
    State(state): State<AppState>,
    Json(payload): Json<QueryRequest>,
) -> Result<impl IntoResponse, GraphRagError> {
    let (answer, contexts) = state
        .graph_store
        .answer_question(&state.pool, &state.llm, &payload.question)
        .await?;
    Ok((StatusCode::OK, Json(QueryResponse { answer, contexts })))
}

async fn delete_document(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, GraphRagError> {
    state.graph_store.delete_document(&state.pool, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn map_graph_error_to_status(err: &GraphRagError) -> StatusCode {
    match err {
        GraphRagError::DocumentNotFound(_)
        | GraphRagError::NodeNotFound(_)
        | GraphRagError::EdgeNotFound { .. }
        | GraphRagError::CommunityNotFound(_) => StatusCode::NOT_FOUND,
        GraphRagError::EmptyMarkdownContent
        | GraphRagError::EmptyFilename
        | GraphRagError::EmptyQuestion
        | GraphRagError::ZeroMaxChunkChars
        | GraphRagError::EmptyNodeLabel
        | GraphRagError::EmptyNodeId
        | GraphRagError::EmptyPredicate
        | GraphRagError::InvalidExtractionJson(_)
        | GraphRagError::InvalidSubgraphQuery(_) => StatusCode::BAD_REQUEST,
        GraphRagError::Llm(_) | GraphRagError::Database(_) => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

async fn browse_documents(
    State(state): State<AppState>,
    Query(query): Query<BrowseQuery>,
) -> Result<impl IntoResponse, GraphRagError> {
    let resp = state
        .graph_store
        .browse_documents(&state.pool, query.q.as_deref(), query.limit, query.offset)
        .await?;
    Ok((StatusCode::OK, Json(resp)))
}

async fn read_document(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, GraphRagError> {
    let doc = state.graph_store.read_document(&state.pool, &id).await?;
    Ok((StatusCode::OK, Json(doc)))
}

async fn edit_document(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<DocumentEditRequest>,
) -> Result<impl IntoResponse, GraphRagError> {
    state
        .graph_store
        .edit_document(
            &state.pool,
            &state.llm,
            &id,
            payload.content.as_deref(),
            payload.filename.as_deref(),
            payload.re_extract,
        )
        .await?;
    Ok(StatusCode::OK)
}

async fn add_document(
    State(state): State<AppState>,
    Json(payload): Json<IngestRequest>,
) -> Result<impl IntoResponse, GraphRagError> {
    let (document_id, chunks_processed, nodes_extracted, edges_extracted) = state
        .graph_store
        .ingest_markdown(&state.pool, &state.llm, &payload.filename, &payload.content)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(IngestResponse {
            document_id,
            chunks_processed,
            nodes_extracted,
            edges_extracted,
        }),
    ))
}

async fn browse_nodes(
    State(state): State<AppState>,
    Query(query): Query<BrowseNodeQuery>,
) -> Result<impl IntoResponse, GraphRagError> {
    let resp = state
        .graph_store
        .browse_nodes(
            &state.pool,
            query.label.as_deref(),
            query.layer,
            query.document_id.as_deref(),
            query.q.as_deref(),
            query.semantic_query.as_deref(),
            query.limit,
            query.offset,
        )
        .await?;
    Ok((StatusCode::OK, Json(resp)))
}

async fn read_node(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, GraphRagError> {
    let val = state.graph_store.read_node(&state.pool, &id).await?;
    Ok((StatusCode::OK, Json(val)))
}

async fn edit_node(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<NodeEditRequest>,
) -> Result<impl IntoResponse, GraphRagError> {
    state
        .graph_store
        .edit_node(
            &state.pool,
            &id,
            payload.label.as_deref(),
            payload.description.as_deref(),
            payload.layer,
            payload.document_id.as_ref().map(|o| o.as_deref()),
        )
        .await?;
    Ok(StatusCode::OK)
}

async fn add_node(
    State(state): State<AppState>,
    Json(payload): Json<KnowledgeObject>,
) -> Result<impl IntoResponse, GraphRagError> {
    state.graph_store.add_node(&state.pool, payload).await?;
    Ok(StatusCode::CREATED)
}

async fn delete_node(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, GraphRagError> {
    state.graph_store.delete_node(&state.pool, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn browse_edges(
    State(state): State<AppState>,
    Query(query): Query<BrowseEdgeQuery>,
) -> Result<impl IntoResponse, GraphRagError> {
    let resp = state
        .graph_store
        .browse_edges(
            &state.pool,
            query.source.as_deref(),
            query.predicate.as_deref(),
            query.target.as_deref(),
            query.document_id.as_deref(),
            query.limit,
            query.offset,
        )
        .await?;
    Ok((StatusCode::OK, Json(resp)))
}

async fn read_edge(
    State(state): State<AppState>,
    Path((source, predicate, target)): Path<(String, String, String)>,
) -> Result<impl IntoResponse, GraphRagError> {
    let val = state
        .graph_store
        .read_edge(&state.pool, &source, &predicate, &target)
        .await?;
    Ok((StatusCode::OK, Json(val)))
}

async fn edit_edge(
    State(state): State<AppState>,
    Path((source, predicate, target)): Path<(String, String, String)>,
    Json(payload): Json<EdgeEditRequest>,
) -> Result<impl IntoResponse, GraphRagError> {
    state
        .graph_store
        .edit_edge(
            &state.pool,
            &source,
            &predicate,
            &target,
            payload.predicate.as_deref(),
            payload.target.as_deref(),
            payload.document_id.as_ref().map(|o| o.as_deref()),
        )
        .await?;
    Ok(StatusCode::OK)
}

async fn add_edge(
    State(state): State<AppState>,
    Json(payload): Json<AddEdgeRequest>,
) -> Result<impl IntoResponse, GraphRagError> {
    state
        .graph_store
        .add_edge(&state.pool, payload.edge, payload.auto_create_nodes)
        .await?;
    Ok(StatusCode::CREATED)
}

async fn delete_edge(
    State(state): State<AppState>,
    Path((source, predicate, target)): Path<(String, String, String)>,
) -> Result<impl IntoResponse, GraphRagError> {
    state
        .graph_store
        .delete_edge(&state.pool, &source, &predicate, &target)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn browse_communities(
    State(state): State<AppState>,
    Query(query): Query<BrowseCommunityQuery>,
) -> Result<impl IntoResponse, GraphRagError> {
    let resp = state
        .graph_store
        .browse_communities(
            &state.pool,
            query.q.as_deref(),
            query.member.as_deref(),
            query.limit,
            query.offset,
        )
        .await?;
    Ok((StatusCode::OK, Json(resp)))
}

async fn read_community(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, GraphRagError> {
    let val = state.graph_store.read_community(&state.pool, &id).await?;
    Ok((StatusCode::OK, Json(val)))
}

async fn edit_community(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<CommunityEditRequest>,
) -> Result<impl IntoResponse, GraphRagError> {
    state
        .graph_store
        .edit_community(&state.pool, &id, payload.description.as_deref())
        .await?;
    Ok(StatusCode::OK)
}

async fn rebuild_communities(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, GraphRagError> {
    let summaries = state.graph_store.rebuild_communities(&state.pool).await?;
    Ok((StatusCode::OK, Json(summaries)))
}

async fn delete_community(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, GraphRagError> {
    state.graph_store.delete_community(&state.pool, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn sync_dataset_ontology(
    State(state): State<AppState>,
    Json(payload): Json<crate::ontology::OntologySyncDatasetRequest>,
) -> Result<impl IntoResponse, GraphRagError> {
    let resp = state
        .graph_store
        .sync_dataset_ontology(&state.pool, payload)
        .await?;
    Ok((StatusCode::OK, Json(resp)))
}

async fn steward_decide_edge(
    State(state): State<AppState>,
    Json(payload): Json<crate::ontology::StewardEdgeRequest>,
) -> Result<impl IntoResponse, GraphRagError> {
    let resp = state
        .graph_store
        .steward_decide_join_edge(&state.pool, payload)
        .await?;
    Ok((StatusCode::OK, Json(resp)))
}

async fn steward_decide_field(
    State(state): State<AppState>,
    Json(payload): Json<crate::ontology::StewardFieldRequest>,
) -> Result<impl IntoResponse, GraphRagError> {
    let resp = state
        .graph_store
        .steward_decide_field(&state.pool, payload)
        .await?;
    Ok((StatusCode::OK, Json(resp)))
}

async fn find_ontology_join_path(
    State(state): State<AppState>,
    Json(payload): Json<crate::ontology::JoinPathRequest>,
) -> Result<impl IntoResponse, GraphRagError> {
    let resp = state
        .graph_store
        .find_ontology_join_path(&state.pool, payload)
        .await?;
    Ok((StatusCode::OK, Json(resp)))
}

async fn export_ontology_subgraph(
    State(state): State<AppState>,
    Query(query): Query<OntologySubgraphQuery>,
) -> Result<impl IntoResponse, GraphRagError> {
    let layers = match query.layers {
        Some(ref raw) if !raw.trim().is_empty() => {
            let mut parsed = Vec::new();
            for part in raw.split(',') {
                let p = part.trim();
                if p.is_empty() {
                    continue;
                }
                let v = p.parse::<u8>().map_err(|_| {
                    GraphRagError::InvalidSubgraphQuery(format!("invalid layer value: '{}'", p))
                })?;
                parsed.push(v);
            }
            Some(parsed)
        }
        _ => None,
    };

    let dataset_ids = query.dataset_ids.and_then(|raw| {
        let items: Vec<String> = raw
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
        if items.is_empty() { None } else { Some(items) }
    });

    let req = crate::ontology::OntologySubgraphRequest {
        focus_node_id: query.focus_node_id,
        hops: query.hops,
        layers,
        dataset_ids,
        epistemic_status: query.epistemic_status,
        include_forbidden: query.include_forbidden,
        max_nodes: query.max_nodes,
        max_edges: query.max_edges,
    };

    let resp = state
        .graph_store
        .export_ontology_subgraph(&state.pool, &state.config.ontology.subgraph, req)
        .await?;
    Ok((StatusCode::OK, Json(resp)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::db::DatabaseConfig;
    use crate::graph_rag::GraphStore;
    use crate::llm_tools::LlmConfig;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    use http_body_util::BodyExt; // for `collect`
    use std::sync::Arc;
    use tower::ServiceExt; // for `oneshot`

    fn test_auth_config() -> crate::auth::AuthConfig {
        crate::auth::AuthConfig {
            issuer_url: url::Url::parse("http://keycloak.k8s/auth/realms/dev").unwrap(),
            jwks_url: url::Url::parse(
                "http://keycloak.k8s/auth/realms/dev/protocol/openid-connect/certs",
            )
            .unwrap(),
            expected_audience: "graphrag-api".to_string(),
            client_id: "graphrag-api".to_string(),
            jwks_cache_ttl_seconds: 300,
        }
    }

    async fn get_test_app_state() -> AppState {
        let db_url = std::env::var("DATABASE_URL").unwrap_or_else(|_| {
            "postgres://postgres:mysecretpassword@localhost:5432/graphrag".to_string()
        });

        let pool = match sqlx::postgres::PgPoolOptions::new()
            .max_connections(5)
            .acquire_timeout(std::time::Duration::from_secs(2))
            .connect(&db_url)
            .await
        {
            Ok(p) => {
                let _ = sqlx::migrate!("./migrations").run(&p).await;
                p
            }
            Err(_) => sqlx::postgres::PgPoolOptions::new()
                .connect_lazy("postgres://mock:mock@localhost/mock")
                .unwrap(),
        };

        let auth = test_auth_config();
        let auth_verifier = Arc::new(crate::auth::JwksVerifier::new(auth.clone()).unwrap());

        let config = Arc::new(AppConfig {
            api_prefix: "/api/graphrag/v1".to_string(),
            database: DatabaseConfig {
                url: crate::db::DatabaseUrlConfig::new(db_url),
                role: None,
                pool_size: 1,
                min_connections: 1,
                timeout_seconds: 1,
                idle_timeout_seconds: 300,
                max_lifetime_seconds: 1800,
            },
            server_host: "127.0.0.1".to_string(),
            server_port: 8080,
            hams: hams::hams::config::HamsConfig::default(),
            llm: LlmConfig {
                provider: "ollama".to_string(),
                base_url: url::Url::parse("http://127.0.0.1:1/v1").unwrap(),
                api_key: None,
                model: "llama3".to_string(),
                timeout_seconds: 1,
            },
            mcp: crate::mcp::McpConfig::default(),
            logging: crate::logging::LoggingConfig::default(),
            ontology: crate::ontology::OntologyConfig::default(),
            auth,
            secrets_watcher: crate::reload::SecretsWatcherSettings {
                name: "graphrag-secrets".to_string(),
                debounce_ms: 300,
                poll_interval_seconds: 30,
                max_walk_depth: 8,
                transient_retry_delay_ms: 50,
                probe_timeout_seconds: 5,
                retry_initial_backoff_seconds: 2,
                retry_max_backoff_seconds: 30,
            },
        });

        AppState {
            pool,
            config: config.clone(),
            llm: Arc::new(crate::llm_tools::LlmClient::new(&config.llm).unwrap()),
            graph_store: GraphStore::default(),
            mcp_server: Arc::new(crate::mcp::server::GraphRagMcpServer::new()),
            auth_verifier,
        }
    }

    fn mock_app_state() -> AppState {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_secs(1))
            .connect_lazy("postgres://mock:mock@localhost/mock")
            .unwrap();
        let auth = test_auth_config();
        let auth_verifier = Arc::new(crate::auth::JwksVerifier::new(auth.clone()).unwrap());
        let config = Arc::new(AppConfig {
            api_prefix: "/api/graphrag/v1".to_string(),
            database: DatabaseConfig {
                url: crate::db::DatabaseUrlConfig::new("postgres://mock"),
                role: None,
                pool_size: 1,
                min_connections: 1,
                timeout_seconds: 1,
                idle_timeout_seconds: 300,
                max_lifetime_seconds: 1800,
            },
            server_host: "127.0.0.1".to_string(),
            server_port: 8080,
            hams: hams::hams::config::HamsConfig::default(),
            llm: LlmConfig {
                provider: "ollama".to_string(),
                base_url: url::Url::parse("http://127.0.0.1:1/v1").unwrap(),
                api_key: None,
                model: "llama3".to_string(),
                timeout_seconds: 1,
            },
            mcp: crate::mcp::McpConfig::default(),
            logging: crate::logging::LoggingConfig::default(),
            ontology: crate::ontology::OntologyConfig::default(),
            auth,
            secrets_watcher: crate::reload::SecretsWatcherSettings {
                name: "graphrag-secrets".to_string(),
                debounce_ms: 300,
                poll_interval_seconds: 30,
                max_walk_depth: 8,
                transient_retry_delay_ms: 50,
                probe_timeout_seconds: 5,
                retry_initial_backoff_seconds: 2,
                retry_max_backoff_seconds: 30,
            },
        });

        AppState {
            pool,
            config: config.clone(),
            llm: Arc::new(crate::llm_tools::LlmClient::new(&config.llm).unwrap()),
            graph_store: GraphStore::default(),
            mcp_server: Arc::new(crate::mcp::server::GraphRagMcpServer::new()),
            auth_verifier,
        }
    }

    #[tokio::test]
    async fn test_hello() {
        let app = create_router().with_state(mock_app_state());

        let response = app
            .oneshot(
                Request::builder()
                    .uri("/hello")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(response.status(), StatusCode::OK);

        let body = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(&body[..], b"Hello, World!");
    }

    #[tokio::test]
    async fn test_ingest_and_query_and_delete_endpoints() {
        let state = mock_app_state();
        let app = create_router().with_state(state.clone());

        let ingest_body = serde_json::to_vec(&IngestRequest {
            filename: "04_michael_collins.md".to_string(),
            content: "# Michael Collins\n\nMichael Collins flew the Apollo 11 Command Module Columbia in lunar orbit while Neil Armstrong and Buzz Aldrin landed on the Moon.".to_string(),
        })
        .unwrap();

        let ingest_resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ingest")
                    .header("content-type", "application/json")
                    .body(Body::from(ingest_body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(ingest_resp.status(), StatusCode::OK);
        let ingest_bytes = ingest_resp.into_body().collect().await.unwrap().to_bytes();
        let ingest_json: IngestResponse = serde_json::from_slice(&ingest_bytes).unwrap();
        assert_eq!(ingest_json.document_id, "04_michael_collins.md");
        assert!(ingest_json.nodes_extracted >= 1);

        let app_query = create_router().with_state(state.clone());
        let query_body = serde_json::to_vec(&QueryRequest {
            question: "Who flew the Apollo 11 Command Module Columbia in lunar orbit?".to_string(),
        })
        .unwrap();

        let query_resp = app_query
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/query")
                    .header("content-type", "application/json")
                    .body(Body::from(query_body))
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(query_resp.status(), StatusCode::OK);
        let query_bytes = query_resp.into_body().collect().await.unwrap().to_bytes();
        let query_json: QueryResponse = serde_json::from_slice(&query_bytes).unwrap();
        assert!(query_json.answer.contains("Michael Collins"));
        assert!(!query_json.contexts.is_empty());

        // With an unreachable mock DB pool, DELETE propagates the SQL error as 500 instead of swallowing it.
        // Live-DB 204 deletion is verified in `test_bread_document_endpoints`.
        let app_delete = create_router().with_state(state);
        let del_resp = app_delete
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/documents/04_michael_collins.md")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();

        assert_eq!(del_resp.status(), StatusCode::INTERNAL_SERVER_ERROR);
    }

    #[tokio::test]
    async fn test_baseline_markdown_dataset_multi_hop_queries() {
        let state = mock_app_state();
        let baseline_files = [
            "01_apollo_program.md",
            "02_neil_armstrong.md",
            "03_buzz_aldrin.md",
            "04_michael_collins.md",
            "05_john_f_kennedy.md",
        ];

        for filename in baseline_files {
            let path = format!("tests/data/graph_rag_baseline/{}", filename);
            let content =
                std::fs::read_to_string(&path).expect("baseline markdown file should exist");
            let app = create_router().with_state(state.clone());
            let req_body = serde_json::to_vec(&IngestRequest {
                filename: filename.to_string(),
                content,
            })
            .unwrap();

            let resp = app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/ingest")
                        .header("content-type", "application/json")
                        .body(Body::from(req_body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
        }

        // Question 1: Single-hop Command Module Pilot
        let app_q1 = create_router().with_state(state.clone());
        let q1_body = serde_json::to_vec(&QueryRequest {
            question: "Who flew the Apollo 11 command module Columbia in lunar orbit while Neil Armstrong and Buzz Aldrin landed on the Moon?".to_string(),
        })
        .unwrap();
        let r1 = app_q1
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/query")
                    .header("content-type", "application/json")
                    .body(Body::from(q1_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        let j1: QueryResponse =
            serde_json::from_slice(&r1.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(
            j1.answer.contains("Michael Collins"),
            "Expected Michael Collins in answer, got: {}",
            j1.answer
        );

        // Question 2: Multi-hop JFK + Buzz Aldrin MIT doctorate
        let app_q2 = create_router().with_state(state.clone());
        let q2_body = serde_json::to_vec(&QueryRequest {
            question: "Which US President proposed the national goal in May 1961 that was accomplished on July 20, 1969 by Neil Armstrong and Buzz Aldrin, and what university did the Lunar Module Eagle pilot earn his doctorate from?".to_string(),
        })
        .unwrap();
        let r2 = app_q2
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/query")
                    .header("content-type", "application/json")
                    .body(Body::from(q2_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        let j2: QueryResponse =
            serde_json::from_slice(&r2.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(
            j2.answer.contains("Kennedy"),
            "Expected Kennedy in answer, got: {}",
            j2.answer
        );
        assert!(
            j2.answer.contains("Massachusetts Institute of Technology")
                || j2.answer.contains("MIT"),
            "Expected MIT in answer, got: {}",
            j2.answer
        );

        // Question 3: Multi-hop West Point graduates (Buzz Aldrin 1951 & Michael Collins 1952)
        let app_q3 = create_router().with_state(state);
        let q3_body = serde_json::to_vec(&QueryRequest {
            question: "Which Apollo 11 astronauts graduated from the United States Military Academy at West Point, and in what years did they graduate?".to_string(),
        })
        .unwrap();
        let r3 = app_q3
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/query")
                    .header("content-type", "application/json")
                    .body(Body::from(q3_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        let j3: QueryResponse =
            serde_json::from_slice(&r3.into_body().collect().await.unwrap().to_bytes()).unwrap();
        assert!(
            j3.answer.contains("1951") && j3.answer.contains("1952"),
            "Expected 1951 and 1952 in answer, got: {}",
            j3.answer
        );
    }

    #[tokio::test]
    async fn test_bread_document_endpoints() {
        let state = get_test_app_state().await;

        // 1. POST /documents (Add)
        let app = create_router().with_state(state.clone());
        let add_payload = serde_json::to_vec(&IngestRequest {
            filename: "test_doc.md".to_string(),
            content: "# Test Title\nTest content for BREAD document.".to_string(),
        })
        .unwrap();

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/documents")
                    .header("content-type", "application/json")
                    .body(Body::from(add_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        // 2. GET /documents (Browse)
        let app = create_router().with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/documents?limit=10")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 3. GET /documents/{id} (Read)
        let app = create_router().with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/documents/test_doc.md")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 4. PUT /documents/{id} (Edit)
        let app = create_router().with_state(state.clone());
        let edit_payload = serde_json::to_vec(&DocumentEditRequest {
            content: Some("# Test Title Updated\nUpdated content.".to_string()),
            filename: None,
            re_extract: false,
        })
        .unwrap();
        let resp = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/documents/test_doc.md")
                    .header("content-type", "application/json")
                    .body(Body::from(edit_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 5. DELETE /documents/{id} (Delete)
        let app = create_router().with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/documents/test_doc.md")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);

        // Verify 404 after deletion
        let app = create_router().with_state(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/documents/test_doc.md")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_bread_node_endpoints() {
        let state = get_test_app_state().await;

        // 1. POST /nodes (Add)
        let app = create_router().with_state(state.clone());
        let node_payload = serde_json::to_vec(&KnowledgeObject {
            id: "test_astronaut".to_string(),
            label: "Astronaut".to_string(),
            description: "Test astronaut description".to_string(),
            layer: 0,
            document_id: None,
            embedding: vec![],
        })
        .unwrap();

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/nodes")
                    .header("content-type", "application/json")
                    .body(Body::from(node_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        // 2. GET /nodes (Browse)
        let app = create_router().with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/nodes?limit=10")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 3. GET /nodes/{id} (Read)
        let app = create_router().with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/nodes/test_astronaut")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 4. PUT /nodes/{id} (Edit)
        let app = create_router().with_state(state.clone());
        let edit_payload = serde_json::to_vec(&NodeEditRequest {
            label: Some("Commander".to_string()),
            description: Some("Updated astronaut description".to_string()),
            layer: None,
            document_id: None,
        })
        .unwrap();
        let resp = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/nodes/test_astronaut")
                    .header("content-type", "application/json")
                    .body(Body::from(edit_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 5. DELETE /nodes/{id} (Delete)
        let app = create_router().with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/nodes/test_astronaut")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);

        // 6. 404 after delete
        let app = create_router().with_state(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/nodes/test_astronaut")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_bread_edge_endpoints() {
        let state = get_test_app_state().await;

        // 1. POST /edges with auto_create_nodes (Add)
        let app = create_router().with_state(state.clone());
        let edge_payload = serde_json::to_vec(&AddEdgeRequest {
            edge: GraphTuple {
                source: "node_a".to_string(),
                predicate: "CONNECTED_TO".to_string(),
                target: "node_b".to_string(),
                document_id: None,
            },
            auto_create_nodes: true,
        })
        .unwrap();

        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/edges")
                    .header("content-type", "application/json")
                    .body(Body::from(edge_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let body_bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let body_str = String::from_utf8_lossy(&body_bytes);
        assert_eq!(status, StatusCode::CREATED, "Error body: {}", body_str);

        // 2. GET /edges (Browse)
        let app = create_router().with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/edges?limit=10")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 3. GET /edges/{source}/{predicate}/{target} (Read)
        let app = create_router().with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/edges/node_a/CONNECTED_TO/node_b")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 4. PUT /edges/{source}/{predicate}/{target} (Edit)
        let app = create_router().with_state(state.clone());
        let edit_payload = serde_json::to_vec(&EdgeEditRequest {
            predicate: Some("LINKED_WITH".to_string()),
            target: None,
            document_id: None,
        })
        .unwrap();
        let resp = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/edges/node_a/CONNECTED_TO/node_b")
                    .header("content-type", "application/json")
                    .body(Body::from(edit_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 5. DELETE /edges/{source}/{predicate}/{target} (Delete)
        let app = create_router().with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/edges/node_a/LINKED_WITH/node_b")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);

        // 6. 404 after delete
        let app = create_router().with_state(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/edges/node_a/LINKED_WITH/node_b")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_bread_community_endpoints() {
        let state = get_test_app_state().await;

        // 1. Add nodes and edge using add_node and add_edge
        state
            .graph_store
            .add_node(
                &state.pool,
                KnowledgeObject {
                    id: "c_node_1".to_string(),
                    label: "Entity".to_string(),
                    description: "Community member 1".to_string(),
                    layer: 0,
                    document_id: None,
                    embedding: vec![0.1; 64],
                },
            )
            .await
            .unwrap();

        state
            .graph_store
            .add_node(
                &state.pool,
                KnowledgeObject {
                    id: "c_node_2".to_string(),
                    label: "Entity".to_string(),
                    description: "Community member 2".to_string(),
                    layer: 0,
                    document_id: None,
                    embedding: vec![0.1; 64],
                },
            )
            .await
            .unwrap();

        state
            .graph_store
            .add_edge(
                &state.pool,
                GraphTuple {
                    source: "c_node_1".to_string(),
                    predicate: "RELATES_TO".to_string(),
                    target: "c_node_2".to_string(),
                    document_id: None,
                },
                false,
            )
            .await
            .unwrap();

        // 2. POST /communities/rebuild
        let app = create_router().with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/communities/rebuild")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 3. GET /communities
        let app = create_router().with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/communities?limit=10")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 4. GET /communities/{id}
        let app = create_router().with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/communities/community_1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 5. PUT /communities/{id}
        let app = create_router().with_state(state.clone());
        let edit_payload = serde_json::to_vec(&CommunityEditRequest {
            description: Some("Manually updated community summary".to_string()),
        })
        .unwrap();
        let resp = app
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/communities/community_1")
                    .header("content-type", "application/json")
                    .body(Body::from(edit_payload))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 6. DELETE /communities/{id}
        let app = create_router().with_state(state.clone());
        let resp = app
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/communities/community_1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);

        // 7. Verify 404
        let app = create_router().with_state(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/communities/community_1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn test_prefixed_routes_and_backward_compatibility() {
        let state = mock_app_state();

        // 1. Test GET {api_prefix}/hello
        let prefixed_app = create_router_with_prefix("/api/graphrag/v1").with_state(state.clone());
        let resp = prefixed_app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/graphrag/v1/hello")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 2. Test GET /hello (root compatibility)
        let root_app = create_router_with_prefix("/api/graphrag/v1").with_state(state.clone());
        let resp = root_app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/hello")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 3. Test POST {api_prefix}/mcp (ping)
        let mcp_prefixed_app =
            create_router_with_prefix("/api/graphrag/v1").with_state(state.clone());
        let resp = mcp_prefixed_app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/graphrag/v1/mcp")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 4. Test POST /api/v1/mcp (legacy mcp compatibility)
        let legacy_mcp_app =
            create_router_with_prefix("/api/graphrag/v1").with_state(state.clone());
        let resp = legacy_mcp_app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/mcp")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 5. Test POST /mcp (root mcp compatibility)
        let root_mcp_app = create_router_with_prefix("/api/graphrag/v1").with_state(state.clone());
        let resp = root_mcp_app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/mcp")
                    .header("content-type", "application/json")
                    .body(Body::from(r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 6. Test custom prefix
        let custom_app = create_router_with_prefix("/api/custom/v2").with_state(state.clone());
        let resp = custom_app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/custom/v2/hello")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 7. Test root prefix "/" preserves root without falling back to /api/graphrag/v1
        let root_only_app = create_router_with_prefix("/").with_state(state.clone());
        let resp_root = root_only_app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/hello")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_root.status(), StatusCode::OK);

        let root_only_app_2 = create_router_with_prefix("/").with_state(state.clone());
        let resp_unmounted = root_only_app_2
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/graphrag/v1/hello")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp_unmounted.status(), StatusCode::NOT_FOUND);

        // 8. Test unknown steward action fails deserialization with 422 Unprocessable Entity
        let steward_app = create_router().with_state(state);
        let invalid_steward_resp = steward_app
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ontology/steward-edge")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        r#"{"left_dataset":"a","left_field":"id","right_dataset":"b","right_field":"id","action":"bogus_action","steward_id":"alice"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            invalid_steward_resp.status(),
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }

    #[tokio::test]
    async fn test_ontology_subgraph_http_endpoint_and_error_codes() {
        let state = mock_app_state();

        // Sync a dataset first via HTTP
        let sync_body = serde_json::json!({
            "dataset_name": "sales_orders",
            "row_count": 100,
            "fields": [
                {
                    "field_name": "order_id",
                    "arrow_data_type": "Int64",
                    "null_ratio": 0.0,
                    "uniqueness_ratio": 1.0,
                    "inferred_semantic_domain": "identifier"
                }
            ]
        });
        let sync_resp = create_router()
            .with_state(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/graphrag/v1/ontology/sync-dataset")
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&sync_body).unwrap()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sync_resp.status(), StatusCode::OK);

        // 1. Valid GET /api/graphrag/v1/ontology/subgraph
        let ok_resp = create_router()
            .with_state(state.clone())
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/graphrag/v1/ontology/subgraph?focus_node_id=sales_orders&hops=1&layers=0,1")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), StatusCode::OK);
        let bytes = ok_resp.into_body().collect().await.unwrap().to_bytes();
        let sg: crate::ontology::OntologySubgraphResponse = serde_json::from_slice(&bytes).unwrap();
        assert!(
            sg.nodes
                .iter()
                .any(|n| n.id == "sales_orders" && n.layer == 1)
        );
        assert!(
            sg.nodes
                .iter()
                .any(|n| n.id == "sales_orders_order_id" && n.layer == 0)
        );

        // 2. Unknown focus node -> 404 Not Found
        let not_found = create_router()
            .with_state(state.clone())
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/graphrag/v1/ontology/subgraph?focus_node_id=does_not_exist")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(not_found.status(), StatusCode::NOT_FOUND);

        // 3. Invalid layer -> 400 Bad Request
        let bad_req = create_router()
            .with_state(state)
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/graphrag/v1/ontology/subgraph?layers=9")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_req.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_mcp_disabled_does_not_mount_mcp_routes() {
        let mut state = mock_app_state();
        Arc::get_mut(&mut state.config).unwrap().mcp.enabled = false;

        for uri in ["/mcp", "/api/graphrag/v1/mcp", "/api/v1/mcp"] {
            let app = create_router_with_config(&state.config).with_state(state.clone());
            let resp = app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri(uri)
                        .header("content-type", "application/json")
                        .body(Body::from(r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::NOT_FOUND,
                "Expected 404 Not Found for {} when mcp.enabled = false",
                uri
            );
        }

        // Core non-MCP routes should still be mounted
        let app = create_router_with_config(&state.config).with_state(state);
        let resp = app
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri("/api/graphrag/v1/hello")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn test_mcp_notification_without_id_returns_204_no_content() {
        let state = mock_app_state();

        for body in [
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
            r#"{"jsonrpc":"2.0","method":"ping"}"#,
        ] {
            let app = create_router_with_config(&state.config).with_state(state.clone());
            let resp = app
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/graphrag/v1/mcp")
                        .header("content-type", "application/json")
                        .body(Body::from(body))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::NO_CONTENT);
            let resp_bytes = resp.into_body().collect().await.unwrap().to_bytes();
            assert!(resp_bytes.is_empty());
        }
    }

    #[test]
    fn test_map_graph_error_to_status() {
        assert_eq!(
            map_graph_error_to_status(&GraphRagError::EmptyFilename),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            map_graph_error_to_status(&GraphRagError::EmptyMarkdownContent),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            map_graph_error_to_status(&GraphRagError::EmptyQuestion),
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            map_graph_error_to_status(&GraphRagError::DocumentNotFound("doc.md".to_string())),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            map_graph_error_to_status(&GraphRagError::Database(sqlx::Error::PoolTimedOut)),
            StatusCode::INTERNAL_SERVER_ERROR
        );
        assert_eq!(
            map_graph_error_to_status(&GraphRagError::Llm(
                crate::llm_tools::LlmError::CompletionFailed(
                    rig_core::completion::CompletionError::ProviderError(
                        "upstream timeout".to_string()
                    )
                )
            )),
            StatusCode::INTERNAL_SERVER_ERROR
        );
    }

    #[tokio::test]
    async fn test_ingest_and_query_error_status_mapping() {
        let state = mock_app_state();

        // Empty filename -> 400 Bad Request
        let ingest_empty_filename = serde_json::to_vec(&IngestRequest {
            filename: "   ".to_string(),
            content: "# Valid content".to_string(),
        })
        .unwrap();
        let resp = create_router()
            .with_state(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ingest")
                    .header("content-type", "application/json")
                    .body(Body::from(ingest_empty_filename))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // Empty content -> 400 Bad Request
        let ingest_empty_content = serde_json::to_vec(&IngestRequest {
            filename: "doc.md".to_string(),
            content: "   ".to_string(),
        })
        .unwrap();
        let resp = create_router()
            .with_state(state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/ingest")
                    .header("content-type", "application/json")
                    .body(Body::from(ingest_empty_content))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // Empty question -> 400 Bad Request
        let empty_query = serde_json::to_vec(&QueryRequest {
            question: "   ".to_string(),
        })
        .unwrap();
        let resp = create_router()
            .with_state(state)
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/query")
                    .header("content-type", "application/json")
                    .body(Body::from(empty_query))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn test_auth_middleware_enforces_401_403_and_200_by_role() {
        use base64::Engine;
        use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, jwk::JwkSet};
        use rsa::pkcs8::EncodePrivateKey;
        use rsa::traits::PublicKeyParts;
        use rsa::{RsaPrivateKey, RsaPublicKey};
        use std::time::{SystemTime, UNIX_EPOCH};

        let mut rng = rand::thread_rng();
        let priv_key = RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let pub_key = RsaPublicKey::from(&priv_key);
        let pem = priv_key.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF).unwrap();
        let enc_key = EncodingKey::from_rsa_pem(pem.as_bytes()).unwrap();
        let jwks: JwkSet = serde_json::from_value(serde_json::json!({
            "keys": [{
                "kty": "RSA",
                "kid": "route-test-kid",
                "use": "sig",
                "alg": "RS256",
                "n": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pub_key.n().to_bytes_be()),
                "e": base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pub_key.e().to_bytes_be()),
            }]
        }))
        .unwrap();

        let state = mock_app_state();
        let verifier = Arc::new(crate::auth::JwksVerifier::with_static_jwks(
            state.config.auth.clone(),
            jwks,
        ));
        let router = create_router_with_auth(&state.config, verifier).with_state(state);

        let sign = |roles: &[&str]| {
            let exp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_secs()
                + 300;
            let claims = serde_json::json!({
                "sub": "u-1",
                "iss": "http://keycloak.k8s/auth/realms/dev",
                "aud": ["graphrag-api"],
                "exp": exp,
                "resource_access": { "graphrag-api": { "roles": roles } }
            });
            let mut h = Header::new(Algorithm::RS256);
            h.kid = Some("route-test-kid".to_string());
            encode(&h, &claims, &enc_key).unwrap()
        };

        // 1. Public /hello works without auth
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/graphrag/v1/hello")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 2. Protected /query without token -> 401
        let query_body = serde_json::to_vec(&QueryRequest {
            question: "What is Apollo?".to_string(),
        })
        .unwrap();
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/graphrag/v1/query")
                    .header("content-type", "application/json")
                    .body(Body::from(query_body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

        // 3. Valid graph:read token succeeds on /query -> 200
        let read_token = sign(&["graph:read"]);
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/graphrag/v1/query")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {read_token}"))
                    .body(Body::from(query_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 4. graph:read token rejected on write route POST /ingest -> 403
        let ingest_body = serde_json::to_vec(&IngestRequest {
            filename: "doc.md".to_string(),
            content: "# Test\nHello World".to_string(),
        })
        .unwrap();
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/graphrag/v1/ingest")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {read_token}"))
                    .body(Body::from(ingest_body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);

        // 5. graph:write token succeeds on POST /ingest -> 200, but rejected on DELETE /nodes/x -> 403
        let write_token = sign(&["graph:write"]);
        let resp = router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/graphrag/v1/ingest")
                    .header("content-type", "application/json")
                    .header("authorization", format!("Bearer {write_token}"))
                    .body(Body::from(ingest_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = router
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri("/api/graphrag/v1/nodes/some_node")
                    .header("authorization", format!("Bearer {write_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    }
}
