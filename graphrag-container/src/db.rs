use serde::{Deserialize, Deserializer, Serialize};
use sqlx::{
    Connection, PgConnection, PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::str::FromStr;
use std::time::Duration;
use url::Url;

#[derive(Debug, thiserror::Error)]
pub enum DatabaseError {
    #[error("database.url must not be empty")]
    EmptyUrl,
    #[error("database.url is not a valid URL: {0}")]
    InvalidUrl(#[from] url::ParseError),
    #[error("failed to set database username on database.url")]
    SetUsernameFailed,
    #[error("failed to set database password on database.url")]
    SetPasswordFailed,
    #[error("database.role must not be empty when specified")]
    EmptyRole,
    #[error("database.pool_size must be greater than 0")]
    ZeroPoolSize,
    #[error("database.min_connections ({min}) must not exceed database.pool_size ({max})")]
    InvalidMinConnections { min: u32, max: u32 },
    #[error("database.timeout_seconds must be greater than 0")]
    ZeroTimeout,
    #[error("database.idle_timeout_seconds must be greater than 0")]
    ZeroIdleTimeout,
    #[error("database.max_lifetime_seconds must be greater than 0")]
    ZeroMaxLifetime,
    #[error("Failed to parse PostgreSQL connect options: {0}")]
    InvalidConnectOptions(#[source] sqlx::Error),
    #[error("Database connection probe timed out after {0}s")]
    ProbeTimeout(u64),
    #[error("Database connection probe failed: {0}")]
    ProbeFailed(#[source] sqlx::Error),
    #[error("Failed to connect to database: {0}")]
    ConnectionFailed(#[source] sqlx::Error),
    #[error("Failed to query pg_extension: {0}")]
    ExtensionQueryFailed(#[source] sqlx::Error),
    #[error(
        "pgvector extension is not enabled in the database. Please ensure 'CREATE EXTENSION vector;' has been run."
    )]
    PgVectorNotEnabled,
    #[error("Failed to run database migrations: {0}")]
    MigrationFailed(#[from] sqlx::migrate::MigrateError),
}

/// A structured database URL configuration supporting file-based secret resolution.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct DatabaseUrlConfig {
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum DatabaseUrlHelper {
    Structured {
        url: String,
        username: Option<String>,
        password: Option<String>,
    },
    Simple(String),
}

impl<'de> Deserialize<'de> for DatabaseUrlConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let helper = DatabaseUrlHelper::deserialize(deserializer)?;
        match helper {
            DatabaseUrlHelper::Structured {
                url,
                username,
                password,
            } => Ok(Self {
                url,
                username,
                password,
            }),
            DatabaseUrlHelper::Simple(url) => Ok(Self {
                url,
                username: None,
                password: None,
            }),
        }
    }
}

impl DatabaseUrlConfig {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            username: None,
            password: None,
        }
    }

    /// Assembles and parses the final connection URL, trimming whitespace from file-backed
    /// username and password values before injecting them.
    pub fn connection_url(&self) -> Result<Url, DatabaseError> {
        let trimmed = self.url.trim();
        if trimmed.is_empty() {
            return Err(DatabaseError::EmptyUrl);
        }

        let mut parsed = Url::parse(trimmed)?;
        if let Some(user) = &self.username {
            parsed
                .set_username(user.trim())
                .map_err(|()| DatabaseError::SetUsernameFailed)?;
        }
        if let Some(pass) = &self.password {
            parsed
                .set_password(Some(pass.trim()))
                .map_err(|()| DatabaseError::SetPasswordFailed)?;
        }
        Ok(parsed)
    }
}

#[derive(Debug, Deserialize, PartialEq, Clone)]
pub struct DatabaseConfig {
    pub url: DatabaseUrlConfig,
    /// Optional PostgreSQL owner group role assumed via `SET ROLE` on connection startup
    /// (enables dual-slot `_a`/`_b` login roles without fragmenting migration object ownership).
    pub role: Option<String>,
    pub pool_size: u32,
    pub min_connections: u32,
    pub timeout_seconds: u64,
    pub idle_timeout_seconds: u64,
    pub max_lifetime_seconds: u64,
}

impl DatabaseConfig {
    pub fn validate(&self) -> Result<(), DatabaseError> {
        self.url.connection_url()?;
        if let Some(role) = &self.role
            && role.trim().is_empty()
        {
            return Err(DatabaseError::EmptyRole);
        }
        if self.pool_size == 0 {
            return Err(DatabaseError::ZeroPoolSize);
        }
        if self.min_connections > self.pool_size {
            return Err(DatabaseError::InvalidMinConnections {
                min: self.min_connections,
                max: self.pool_size,
            });
        }
        if self.timeout_seconds == 0 {
            return Err(DatabaseError::ZeroTimeout);
        }
        if self.idle_timeout_seconds == 0 {
            return Err(DatabaseError::ZeroIdleTimeout);
        }
        if self.max_lifetime_seconds == 0 {
            return Err(DatabaseError::ZeroMaxLifetime);
        }
        Ok(())
    }

    /// Builds strongly typed [`PgConnectOptions`] from the validated URL and optional group `role`.
    pub fn connect_options(&self) -> Result<PgConnectOptions, DatabaseError> {
        self.validate()?;
        let conn_url = self.url.connection_url()?;
        let mut opts = PgConnectOptions::from_str(conn_url.as_str())
            .map_err(DatabaseError::InvalidConnectOptions)?;
        if let Some(role) = &self.role {
            opts = opts.options([("role", role.trim())]);
        }
        Ok(opts)
    }
}

/// Probes a candidate [`PgConnectOptions`] by opening a single connection, running `SELECT 1`,
/// and closing it cleanly within `timeout`. Used prior to calling `PgPool::set_connect_options`.
pub async fn probe_connect_options(
    opts: &PgConnectOptions,
    timeout: Duration,
) -> Result<(), DatabaseError> {
    let timeout_secs = timeout.as_secs();
    let probe_fut = async {
        let mut conn = PgConnection::connect_with(opts)
            .await
            .map_err(DatabaseError::ProbeFailed)?;
        sqlx::query("SELECT 1")
            .execute(&mut conn)
            .await
            .map_err(DatabaseError::ProbeFailed)?;
        conn.close().await.map_err(DatabaseError::ProbeFailed)?;
        Ok(())
    };

    tokio::time::timeout(timeout, probe_fut)
        .await
        .map_err(|_| DatabaseError::ProbeTimeout(timeout_secs))?
}

pub async fn init_db(config: &DatabaseConfig) -> Result<PgPool, DatabaseError> {
    let connect_opts = config.connect_options()?;
    let pool_options = PgPoolOptions::new()
        .max_connections(config.pool_size)
        .min_connections(config.min_connections)
        .acquire_timeout(Duration::from_secs(config.timeout_seconds))
        .idle_timeout(Duration::from_secs(config.idle_timeout_seconds))
        .max_lifetime(Duration::from_secs(config.max_lifetime_seconds));

    let pool = pool_options
        .connect_with(connect_opts)
        .await
        .map_err(DatabaseError::ConnectionFailed)?;

    // Verify pgvector is enabled
    let pgvector_check: Option<(i32,)> =
        sqlx::query_as("SELECT 1 FROM pg_extension WHERE extname = 'vector'")
            .fetch_optional(&pool)
            .await
            .map_err(DatabaseError::ExtensionQueryFailed)?;

    if pgvector_check.is_none() {
        return Err(DatabaseError::PgVectorNotEnabled);
    }

    // Run migrations
    sqlx::migrate!("./migrations")
        .run(&pool)
        .await
        .map_err(DatabaseError::MigrationFailed)?;

    Ok(pool)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn valid_database_config() -> DatabaseConfig {
        DatabaseConfig {
            url: DatabaseUrlConfig::new("postgres://localhost:5432/test"),
            role: None,
            pool_size: 10,
            min_connections: 1,
            timeout_seconds: 30,
            idle_timeout_seconds: 300,
            max_lifetime_seconds: 1800,
        }
    }

    #[test]
    fn test_database_config_validate_success() {
        let config = valid_database_config();
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_database_url_config_connection_url_simple() {
        let url_config = DatabaseUrlConfig::new("postgres://localhost:5432/test");
        assert_eq!(
            url_config.connection_url().unwrap().as_str(),
            "postgres://localhost:5432/test"
        );
    }

    #[test]
    fn test_database_url_config_connection_url_with_credentials_and_trimming() {
        let url_config = DatabaseUrlConfig {
            url: "postgres://localhost:5432/test".to_string(),
            username: Some("myuser\n".to_string()),
            password: Some("mypass\r\n".to_string()),
        };
        assert_eq!(
            url_config.connection_url().unwrap().as_str(),
            "postgres://myuser:mypass@localhost:5432/test"
        );
    }

    #[test]
    fn test_database_config_connect_options_with_role() {
        let mut config = valid_database_config();
        config.role = Some(" db0_graphrag \n".to_string());
        let opts = config.connect_options().unwrap();
        assert_eq!(opts.get_database(), Some("test"));
    }

    #[test]
    fn test_database_config_validate_rejects_empty_role() {
        let mut config = valid_database_config();
        config.role = Some("   ".to_string());
        assert!(matches!(config.validate(), Err(DatabaseError::EmptyRole)));
    }

    #[test]
    fn test_database_config_validate_pool_lifecycle_bounds() {
        let mut bad_min = valid_database_config();
        bad_min.min_connections = 11;
        assert!(matches!(
            bad_min.validate(),
            Err(DatabaseError::InvalidMinConnections { min: 11, max: 10 })
        ));

        let mut zero_idle = valid_database_config();
        zero_idle.idle_timeout_seconds = 0;
        assert!(matches!(
            zero_idle.validate(),
            Err(DatabaseError::ZeroIdleTimeout)
        ));

        let mut zero_lifetime = valid_database_config();
        zero_lifetime.max_lifetime_seconds = 0;
        assert!(matches!(
            zero_lifetime.validate(),
            Err(DatabaseError::ZeroMaxLifetime)
        ));
    }

    #[test]
    fn test_database_url_config_rejects_invalid_url_and_cannot_be_a_base_credentials() {
        let bad = DatabaseUrlConfig::new("not a url");
        assert!(matches!(
            bad.connection_url(),
            Err(DatabaseError::InvalidUrl(_))
        ));

        let cannot_set_creds = DatabaseUrlConfig {
            url: "mailto:someone@example.com".to_string(),
            username: Some("user".to_string()),
            password: Some("pass".to_string()),
        };
        assert!(matches!(
            cannot_set_creds.connection_url(),
            Err(DatabaseError::SetUsernameFailed)
        ));
    }

    #[rstest]
    #[case("")]
    #[case(" ")]
    #[case("  ")]
    #[case("\t")]
    #[case("\n")]
    #[case(" \t\n ")]
    fn test_database_config_validate_empty_url(#[case] url: &str) {
        let mut config = valid_database_config();
        config.url = DatabaseUrlConfig::new(url);

        let result = config.validate();
        assert!(matches!(result, Err(DatabaseError::EmptyUrl)));
        assert_eq!(
            result.unwrap_err().to_string(),
            "database.url must not be empty"
        );
    }

    #[test]
    fn test_database_config_validate_zero_pool_size() {
        let mut config = valid_database_config();
        config.pool_size = 0;

        let result = config.validate();
        assert!(matches!(result, Err(DatabaseError::ZeroPoolSize)));
        assert_eq!(
            result.unwrap_err().to_string(),
            "database.pool_size must be greater than 0"
        );
    }

    #[test]
    fn test_database_config_validate_zero_timeout() {
        let mut config = valid_database_config();
        config.timeout_seconds = 0;

        let result = config.validate();
        assert!(matches!(result, Err(DatabaseError::ZeroTimeout)));
        assert_eq!(
            result.unwrap_err().to_string(),
            "database.timeout_seconds must be greater than 0"
        );
    }
}
