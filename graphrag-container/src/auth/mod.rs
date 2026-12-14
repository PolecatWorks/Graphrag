use arc_swap::ArcSwap;
use axum::{
    Json,
    extract::{Request, State},
    http::{StatusCode, header::AUTHORIZATION},
    middleware::Next,
    response::{IntoResponse, Response},
};
use jsonwebtoken::{
    Algorithm, DecodingKey, Validation, decode, decode_header,
    jwk::{Jwk, JwkSet},
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::RwLock;
use url::Url;

#[derive(Debug, Error)]
pub enum AuthConfigError {
    #[error("auth.issuer_url must use http or https scheme: {0}")]
    InvalidIssuerScheme(String),
    #[error("auth.jwks_url must use http or https scheme: {0}")]
    InvalidJwksScheme(String),
    #[error("auth.expected_audience cannot be empty")]
    EmptyExpectedAudience,
    #[error("auth.client_id cannot be empty")]
    EmptyClientId,
    #[error("auth.jwks_cache_ttl_seconds must be greater than 0")]
    ZeroCacheTtl,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AuthConfig {
    pub issuer_url: Url,
    pub jwks_url: Url,
    pub expected_audience: String,
    pub client_id: String,
    pub jwks_cache_ttl_seconds: u64,
}

impl AuthConfig {
    pub fn validate(&self) -> Result<(), AuthConfigError> {
        if !matches!(self.issuer_url.scheme(), "http" | "https") {
            return Err(AuthConfigError::InvalidIssuerScheme(
                self.issuer_url.to_string(),
            ));
        }
        if !matches!(self.jwks_url.scheme(), "http" | "https") {
            return Err(AuthConfigError::InvalidJwksScheme(
                self.jwks_url.to_string(),
            ));
        }
        if self.expected_audience.trim().is_empty() {
            return Err(AuthConfigError::EmptyExpectedAudience);
        }
        if self.client_id.trim().is_empty() {
            return Err(AuthConfigError::EmptyClientId);
        }
        if self.jwks_cache_ttl_seconds == 0 {
            return Err(AuthConfigError::ZeroCacheTtl);
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum AuthError {
    #[error("Missing or malformed Authorization Bearer token")]
    MissingBearerToken,
    #[error("Invalid or expired JWT token: {0}")]
    InvalidToken(String),
    #[error("Failed to fetch JWKS from identity provider: {0}")]
    JwksFetchFailed(String),
    #[error("Insufficient role: required '{required}'")]
    InsufficientRole { required: String },
    #[error("Failed to acquire M2M token: {0}")]
    M2mTokenFailed(String),
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let status = match &self {
            AuthError::MissingBearerToken | AuthError::InvalidToken(_) => StatusCode::UNAUTHORIZED,
            AuthError::InsufficientRole { .. } => StatusCode::FORBIDDEN,
            AuthError::JwksFetchFailed(_) | AuthError::M2mTokenFailed(_) => {
                StatusCode::SERVICE_UNAVAILABLE
            }
        };
        (
            status,
            Json(serde_json::json!({ "error": self.to_string() })),
        )
            .into_response()
    }
}

/// RFC 7519 `aud` claim can be either a single string or an array of strings.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum Audience {
    Single(String),
    Multiple(Vec<String>),
}

impl Audience {
    pub fn contains(&self, expected: &str) -> bool {
        match self {
            Audience::Single(s) => s == expected,
            Audience::Multiple(list) => list.iter().any(|item| item == expected),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct ClientRoles {
    #[serde(default)]
    pub roles: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AuthClaims {
    pub sub: String,
    pub iss: String,
    pub aud: Audience,
    #[serde(default)]
    pub preferred_username: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub resource_access: HashMap<String, ClientRoles>,
}

impl AuthClaims {
    pub fn has_client_role(&self, client_id: &str, role: &str) -> bool {
        self.resource_access
            .get(client_id)
            .is_some_and(|cr| cr.roles.iter().any(|r| r == role))
    }

    pub fn require_client_role(&self, client_id: &str, role: &str) -> Result<(), AuthError> {
        if self.has_client_role(client_id, role) {
            Ok(())
        } else {
            Err(AuthError::InsufficientRole {
                required: role.to_string(),
            })
        }
    }

    pub fn require_any_client_role(
        &self,
        client_id: &str,
        roles: &[&str],
    ) -> Result<(), AuthError> {
        if roles
            .iter()
            .any(|role| self.has_client_role(client_id, role))
        {
            Ok(())
        } else {
            Err(AuthError::InsufficientRole {
                required: roles.join(" | "),
            })
        }
    }
}

#[derive(Debug)]
struct CachedJwks {
    keys: JwkSet,
    fetched_at: Instant,
    static_override: bool,
}

#[derive(Debug, Clone)]
pub struct JwksVerifier {
    config: AuthConfig,
    http: reqwest::Client,
    cache: Arc<RwLock<Option<CachedJwks>>>,
}

impl JwksVerifier {
    pub fn new(config: AuthConfig) -> Result<Self, AuthError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| AuthError::JwksFetchFailed(e.to_string()))?;

        Ok(Self {
            config,
            http,
            cache: Arc::new(RwLock::new(None)),
        })
    }

    /// Creates a verifier backed by a static in-memory JWKS (for deterministic unit/integration tests).
    #[allow(dead_code)]
    pub fn with_static_jwks(config: AuthConfig, keys: JwkSet) -> Self {
        Self {
            config,
            http: reqwest::Client::new(),
            cache: Arc::new(RwLock::new(Some(CachedJwks {
                keys,
                fetched_at: Instant::now(),
                static_override: true,
            }))),
        }
    }

    pub fn client_id(&self) -> &str {
        &self.config.client_id
    }

    pub async fn verify_token(&self, token: &str) -> Result<AuthClaims, AuthError> {
        let header = decode_header(token)
            .map_err(|e| AuthError::InvalidToken(format!("Invalid JWT header: {e}")))?;

        let alg = header.alg;
        if !matches!(
            alg,
            Algorithm::RS256
                | Algorithm::RS384
                | Algorithm::RS512
                | Algorithm::ES256
                | Algorithm::ES384
        ) {
            return Err(AuthError::InvalidToken(format!(
                "Unsupported JWT signing algorithm: {alg:?}"
            )));
        }

        let jwk = self.resolve_jwk(header.kid.as_deref()).await?;
        let decoding_key = DecodingKey::from_jwk(&jwk)
            .map_err(|e| AuthError::InvalidToken(format!("Invalid JWK key material: {e}")))?;

        let mut validation = Validation::new(alg);
        validation.set_issuer(&[self.config.issuer_url.as_str().trim_end_matches('/')]);
        validation.set_audience(&[self.config.expected_audience.as_str()]);
        validation.validate_exp = true;

        let token_data = decode::<AuthClaims>(token, &decoding_key, &validation)
            .map_err(|e| AuthError::InvalidToken(e.to_string()))?;

        Ok(token_data.claims)
    }

    async fn resolve_jwk(&self, kid: Option<&str>) -> Result<Jwk, AuthError> {
        let ttl = Duration::from_secs(self.config.jwks_cache_ttl_seconds);

        {
            let guard = self.cache.read().await;
            if let Some(cached) = guard.as_ref() {
                let fresh = cached.static_override || cached.fetched_at.elapsed() < ttl;
                if fresh {
                    if let Some(jwk) = select_jwk(&cached.keys, kid) {
                        return Ok(jwk);
                    }
                    if cached.static_override {
                        return Err(AuthError::InvalidToken(
                            "No matching JWK key found for token kid".to_string(),
                        ));
                    }
                }
            }
        }

        let refreshed = self.fetch_jwks().await?;
        let selected = select_jwk(&refreshed, kid).ok_or_else(|| {
            AuthError::InvalidToken("No matching JWK key found after JWKS refresh".to_string())
        })?;

        let mut guard = self.cache.write().await;
        *guard = Some(CachedJwks {
            keys: refreshed,
            fetched_at: Instant::now(),
            static_override: false,
        });

        Ok(selected)
    }

    async fn fetch_jwks(&self) -> Result<JwkSet, AuthError> {
        let resp = self
            .http
            .get(self.config.jwks_url.clone())
            .send()
            .await
            .map_err(|e| AuthError::JwksFetchFailed(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(AuthError::JwksFetchFailed(format!(
                "JWKS endpoint returned HTTP {}",
                resp.status()
            )));
        }

        resp.json::<JwkSet>()
            .await
            .map_err(|e| AuthError::JwksFetchFailed(format!("Invalid JWKS JSON: {e}")))
    }
}

fn select_jwk(jwks: &JwkSet, kid: Option<&str>) -> Option<Jwk> {
    if let Some(kid_val) = kid {
        jwks.find(kid_val).cloned()
    } else if jwks.keys.len() == 1 {
        jwks.keys.first().cloned()
    } else {
        None
    }
}

pub fn extract_bearer_token(req: &Request) -> Result<&str, AuthError> {
    let header_val = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .ok_or(AuthError::MissingBearerToken)?;

    let token = header_val
        .strip_prefix("Bearer ")
        .or_else(|| header_val.strip_prefix("bearer "))
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .ok_or(AuthError::MissingBearerToken)?;

    Ok(token)
}

/// Axum middleware that verifies the Bearer JWT via JWKS and inserts `AuthClaims` into request extensions.
pub async fn require_auth_middleware(
    State(verifier): State<Arc<JwksVerifier>>,
    mut req: Request,
    next: Next,
) -> Result<Response, AuthError> {
    let token = extract_bearer_token(&req)?;
    let claims = verifier.verify_token(token).await?;
    req.extensions_mut().insert(claims);
    Ok(next.run(req).await)
}

/// Axum middleware that enforces at least one required client role on the authenticated `AuthClaims`.
pub async fn require_any_role_middleware(
    State((verifier, allowed_roles)): State<(Arc<JwksVerifier>, &'static [&'static str])>,
    req: Request,
    next: Next,
) -> Result<Response, AuthError> {
    let claims = req
        .extensions()
        .get::<AuthClaims>()
        .ok_or(AuthError::MissingBearerToken)?;

    claims.require_any_client_role(verifier.client_id(), allowed_roles)?;
    Ok(next.run(req).await)
}

/// Reusable OAuth2 `client_credentials` token client for M2M service accounts (`*-sa`).
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub struct M2mTokenClient {
    token_url: Url,
    client_id: String,
    client_secret: Arc<ArcSwap<String>>,
    scope: Option<String>,
    http: reqwest::Client,
    cached: Arc<RwLock<Option<(String, Instant)>>>,
}

#[derive(Debug, Deserialize)]
struct TokenEndpointResponse {
    access_token: String,
    expires_in: u64,
}

#[allow(dead_code)]
impl M2mTokenClient {
    pub fn new(
        token_url: Url,
        client_id: String,
        client_secret: String,
        scope: Option<String>,
    ) -> Result<Self, AuthError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|e| AuthError::M2mTokenFailed(e.to_string()))?;

        Ok(Self {
            token_url,
            client_id,
            client_secret: Arc::new(ArcSwap::from_pointee(client_secret.trim().to_string())),
            scope,
            http,
            cached: Arc::new(RwLock::new(None)),
        })
    }

    /// Atomically rotates the OAuth2 `client_secret` (trimming surrounding whitespace) and
    /// invalidates any cached bearer token so the next request authenticates with the new secret.
    pub async fn update_client_secret(&self, new_secret: String) {
        self.client_secret
            .store(Arc::new(new_secret.trim().to_string()));
        *self.cached.write().await = None;
    }

    pub async fn get_token(&self) -> Result<String, AuthError> {
        {
            let guard = self.cached.read().await;
            if let Some((token, expires_at)) = guard.as_ref()
                && Instant::now() < *expires_at
            {
                return Ok(token.clone());
            }
        }

        let current_secret = self.client_secret.load().as_ref().clone();
        let mut form = vec![
            ("grant_type", "client_credentials".to_string()),
            ("client_id", self.client_id.clone()),
            ("client_secret", current_secret),
        ];
        if let Some(scope) = &self.scope {
            form.push(("scope", scope.clone()));
        }

        let resp = self
            .http
            .post(self.token_url.clone())
            .form(&form)
            .send()
            .await
            .map_err(|e| AuthError::M2mTokenFailed(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(AuthError::M2mTokenFailed(format!(
                "Token endpoint returned HTTP {}",
                resp.status()
            )));
        }

        let payload = resp
            .json::<TokenEndpointResponse>()
            .await
            .map_err(|e| AuthError::M2mTokenFailed(e.to_string()))?;

        let refresh_margin = payload.expires_in.saturating_sub(30).max(1);
        let expires_at = Instant::now() + Duration::from_secs(refresh_margin);

        let mut guard = self.cached.write().await;
        *guard = Some((payload.access_token.clone(), expires_at));

        Ok(payload.access_token)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{EncodingKey, Header, encode};
    use rsa::pkcs8::EncodePrivateKey;
    use rsa::traits::PublicKeyParts;
    use rsa::{RsaPrivateKey, RsaPublicKey};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_auth_config() -> AuthConfig {
        AuthConfig {
            issuer_url: Url::parse("http://keycloak.k8s/auth/realms/dev").unwrap(),
            jwks_url: Url::parse(
                "http://keycloak.k8s/auth/realms/dev/protocol/openid-connect/certs",
            )
            .unwrap(),
            expected_audience: "graphrag-api".to_string(),
            client_id: "graphrag-api".to_string(),
            jwks_cache_ttl_seconds: 300,
        }
    }

    fn generate_test_rsa_keypair(kid: &str) -> (EncodingKey, JwkSet) {
        use base64::Engine;
        let mut rng = rand::thread_rng();
        let priv_key = RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let pub_key = RsaPublicKey::from(&priv_key);
        let pem = priv_key.to_pkcs8_pem(rsa::pkcs8::LineEnding::LF).unwrap();
        let encoding_key = EncodingKey::from_rsa_pem(pem.as_bytes()).unwrap();

        let n = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pub_key.n().to_bytes_be());
        let e = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pub_key.e().to_bytes_be());

        let jwks_json = serde_json::json!({
            "keys": [{
                "kty": "RSA",
                "kid": kid,
                "use": "sig",
                "alg": "RS256",
                "n": n,
                "e": e
            }]
        });
        let jwks: JwkSet = serde_json::from_value(jwks_json).unwrap();
        (encoding_key, jwks)
    }

    fn sign_test_token(
        key: &EncodingKey,
        kid: &str,
        iss: &str,
        aud: &[&str],
        roles: &[&str],
        exp_offset_secs: i64,
    ) -> String {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let claims = serde_json::json!({
            "sub": "user-123",
            "iss": iss,
            "aud": aud,
            "exp": now + exp_offset_secs,
            "preferred_username": "alice",
            "email": "alice@example.com",
            "groups": ["DataAgentAdmins"],
            "resource_access": {
                "graphrag-api": { "roles": roles }
            }
        });
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some(kid.to_string());
        encode(&header, &claims, key).unwrap()
    }

    #[test]
    fn test_auth_config_validation() {
        let cfg = test_auth_config();
        assert!(cfg.validate().is_ok());

        let mut bad_scheme = cfg.clone();
        bad_scheme.issuer_url = Url::parse("ftp://keycloak.k8s/realm").unwrap();
        assert!(matches!(
            bad_scheme.validate(),
            Err(AuthConfigError::InvalidIssuerScheme(_))
        ));

        let mut empty_aud = cfg.clone();
        empty_aud.expected_audience = "   ".to_string();
        assert!(matches!(
            empty_aud.validate(),
            Err(AuthConfigError::EmptyExpectedAudience)
        ));

        let mut zero_ttl = cfg;
        zero_ttl.jwks_cache_ttl_seconds = 0;
        assert!(matches!(
            zero_ttl.validate(),
            Err(AuthConfigError::ZeroCacheTtl)
        ));
    }

    #[tokio::test]
    async fn test_jwks_verifier_valid_expired_wrong_aud_and_roles() {
        let cfg = test_auth_config();
        let (key, jwks) = generate_test_rsa_keypair("test-kid-1");
        let verifier = JwksVerifier::with_static_jwks(cfg, jwks);

        let valid_jwt = sign_test_token(
            &key,
            "test-kid-1",
            "http://keycloak.k8s/auth/realms/dev",
            &["graphrag-api", "account"],
            &["graph:read", "graph:write"],
            300,
        );
        let claims = verifier.verify_token(&valid_jwt).await.unwrap();
        assert_eq!(claims.sub, "user-123");
        assert!(claims.has_client_role("graphrag-api", "graph:read"));
        assert!(claims.has_client_role("graphrag-api", "graph:write"));
        assert!(!claims.has_client_role("graphrag-api", "graph:admin"));
        assert!(matches!(
            claims.require_client_role("graphrag-api", "graph:admin"),
            Err(AuthError::InsufficientRole { .. })
        ));

        let expired_jwt = sign_test_token(
            &key,
            "test-kid-1",
            "http://keycloak.k8s/auth/realms/dev",
            &["graphrag-api"],
            &["graph:read"],
            -120,
        );
        assert!(matches!(
            verifier.verify_token(&expired_jwt).await,
            Err(AuthError::InvalidToken(_))
        ));

        let wrong_aud_jwt = sign_test_token(
            &key,
            "test-kid-1",
            "http://keycloak.k8s/auth/realms/dev",
            &["other-api"],
            &["graph:read"],
            300,
        );
        assert!(matches!(
            verifier.verify_token(&wrong_aud_jwt).await,
            Err(AuthError::InvalidToken(_))
        ));
    }

    #[tokio::test]
    async fn test_m2m_token_client_rotates_secret_and_invalidates_cache() {
        use axum::{Form, Router, routing::post};
        use std::collections::HashMap;
        use tokio::net::TcpListener;

        let app = Router::new().route(
            "/token",
            post(|Form(params): Form<HashMap<String, String>>| async move {
                let secret = params.get("client_secret").cloned().unwrap_or_default();
                Json(serde_json::json!({
                    "access_token": format!("tok-{secret}"),
                    "expires_in": 300
                }))
            }),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let client = M2mTokenClient::new(
            Url::parse(&format!("http://{addr}/token")).unwrap(),
            "graphrag-sa".to_string(),
            "old-secret\n".to_string(),
            None,
        )
        .unwrap();

        assert_eq!(client.get_token().await.unwrap(), "tok-old-secret");
        // Cached token stays active until secret rotates
        assert_eq!(client.get_token().await.unwrap(), "tok-old-secret");

        client
            .update_client_secret("  new-secret\r\n".to_string())
            .await;
        assert_eq!(client.get_token().await.unwrap(), "tok-new-secret");

        server.abort();
    }
}
