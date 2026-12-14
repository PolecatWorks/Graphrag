use arc_swap::ArcSwap;
use rig_core::client::CompletionClient;
use rig_core::completion::{AssistantContent, CompletionError, CompletionModel};
use rig_core::providers::openai::Client;
use serde::Deserialize;
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use url::Url;

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("llm.provider must not be empty")]
    EmptyProvider,
    #[error("llm.base_url must be an HTTP(S) URL with a host: {0}")]
    InvalidBaseUrl(String),
    #[error("llm.model must not be empty")]
    EmptyModel,
    #[error("llm.timeout_seconds must be greater than 0")]
    ZeroTimeout,
    #[error("LLM request timed out after {0}s")]
    RequestTimeout(u64),
    #[error(transparent)]
    ClientInit(#[from] rig_core::http_client::Error),
    #[error(transparent)]
    CompletionFailed(#[from] CompletionError),
}

#[derive(Debug, Deserialize, PartialEq, Clone)]
pub struct LlmConfig {
    pub provider: String,
    pub base_url: Url,
    pub api_key: Option<String>,
    pub model: String,
    pub timeout_seconds: u64,
}

impl LlmConfig {
    pub fn validate(&self) -> Result<(), LlmError> {
        if self.provider.trim().is_empty() {
            return Err(LlmError::EmptyProvider);
        }
        if !matches!(self.base_url.scheme(), "http" | "https") || self.base_url.host_str().is_none()
        {
            return Err(LlmError::InvalidBaseUrl(self.base_url.to_string()));
        }
        if self.model.trim().is_empty() {
            return Err(LlmError::EmptyModel);
        }
        if self.timeout_seconds == 0 {
            return Err(LlmError::ZeroTimeout);
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
struct LlmClientInner {
    client: Client,
    model_name: String,
    timeout: Duration,
}

impl LlmClientInner {
    fn build(config: &LlmConfig) -> Result<Self, LlmError> {
        config.validate()?;

        let api_key = config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .unwrap_or("sk-no-key-required");
        let rig_client = rig_core::providers::openai::Client::builder()
            .api_key(api_key)
            .base_url(config.base_url.as_str())
            .build()?;

        Ok(Self {
            client: rig_client,
            model_name: config.model.clone(),
            timeout: Duration::from_secs(config.timeout_seconds),
        })
    }
}

#[derive(Clone, Debug)]
pub struct LlmClient {
    inner: Arc<ArcSwap<LlmClientInner>>,
}

impl LlmClient {
    pub fn new(config: &LlmConfig) -> Result<Self, LlmError> {
        let inner = LlmClientInner::build(config)?;
        Ok(Self {
            inner: Arc::new(ArcSwap::from_pointee(inner)),
        })
    }

    /// Atomically replaces the underlying LLM HTTP client, model name, and timeout after
    /// validating the new configuration.
    pub fn reload(&self, config: &LlmConfig) -> Result<(), LlmError> {
        let next = LlmClientInner::build(config)?;
        self.inner.store(Arc::new(next));
        Ok(())
    }

    pub fn model_name(&self) -> String {
        self.inner.load().model_name.clone()
    }

    pub fn timeout(&self) -> Duration {
        self.inner.load().timeout
    }

    pub async fn prompt(&self, preamble: &str, user_prompt: &str) -> Result<String, LlmError> {
        let snapshot = self.inner.load_full();
        let model = snapshot.client.completion_model(&snapshot.model_name);
        let request = model
            .completion_request(user_prompt)
            .preamble(preamble.to_string())
            .build();
        let timeout_secs = snapshot.timeout.as_secs();
        let response = tokio::time::timeout(snapshot.timeout, model.completion(request))
            .await
            .map_err(|_| LlmError::RequestTimeout(timeout_secs))??;
        let text = response
            .choice
            .iter()
            .filter_map(|item| match item {
                AssistantContent::Text(t) => Some(t.text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn valid_llm_config() -> LlmConfig {
        LlmConfig {
            provider: "ollama".to_string(),
            base_url: Url::parse("http://localhost:11434/v1").unwrap(),
            api_key: Some("test-key\n".to_string()),
            model: "llama3".to_string(),
            timeout_seconds: 60,
        }
    }

    #[test]
    fn test_llm_client_initialization() {
        let mut config = valid_llm_config();
        config.api_key = None;

        let client = LlmClient::new(&config).unwrap();
        assert_eq!(client.model_name(), "llama3");
        assert_eq!(client.timeout(), Duration::from_secs(60));
    }

    #[test]
    fn test_llm_client_atomic_reload_updates_model_and_timeout() {
        let client = LlmClient::new(&valid_llm_config()).unwrap();
        assert_eq!(client.model_name(), "llama3");
        assert_eq!(client.timeout(), Duration::from_secs(60));

        let rotated = LlmConfig {
            provider: "openai".to_string(),
            base_url: Url::parse("https://api.openai.com/v1").unwrap(),
            api_key: Some("  sk-rotated-key\r\n".to_string()),
            model: "gpt-4o-mini".to_string(),
            timeout_seconds: 90,
        };
        client.reload(&rotated).unwrap();
        assert_eq!(client.model_name(), "gpt-4o-mini");
        assert_eq!(client.timeout(), Duration::from_secs(90));
    }

    #[test]
    fn test_llm_config_validate_success() {
        let config = valid_llm_config();
        assert!(config.validate().is_ok());
    }

    #[rstest]
    #[case("")]
    #[case(" ")]
    #[case("  ")]
    #[case("\t")]
    #[case("\n")]
    #[case(" \t\n ")]
    fn test_llm_config_validate_empty_provider(#[case] provider: &str) {
        let mut config = valid_llm_config();
        config.provider = provider.to_string();

        let result = config.validate();
        assert!(matches!(result, Err(LlmError::EmptyProvider)));
        assert_eq!(
            result.unwrap_err().to_string(),
            "llm.provider must not be empty"
        );
    }

    #[test]
    fn test_llm_config_validate_invalid_base_url_scheme() {
        let mut config = valid_llm_config();
        config.base_url = Url::parse("ftp://localhost:11434/v1").unwrap();

        let result = config.validate();
        assert!(matches!(result, Err(LlmError::InvalidBaseUrl(_))));
    }

    #[rstest]
    #[case("")]
    #[case(" ")]
    #[case("  ")]
    #[case("\t")]
    #[case("\n")]
    #[case(" \t\n ")]
    fn test_llm_config_validate_empty_model(#[case] model: &str) {
        let mut config = valid_llm_config();
        config.model = model.to_string();

        let result = config.validate();
        assert!(matches!(result, Err(LlmError::EmptyModel)));
        assert_eq!(
            result.unwrap_err().to_string(),
            "llm.model must not be empty"
        );
    }

    #[test]
    fn test_llm_config_validate_zero_timeout() {
        let mut config = valid_llm_config();
        config.timeout_seconds = 0;

        let result = config.validate();
        assert!(matches!(result, Err(LlmError::ZeroTimeout)));
        assert_eq!(
            result.unwrap_err().to_string(),
            "llm.timeout_seconds must be greater than 0"
        );
    }
}
