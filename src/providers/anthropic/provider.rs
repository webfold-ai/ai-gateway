use async_trait::async_trait;
use axum::http::StatusCode;
use std::collections::HashMap;
use tracing::info;

use super::models::{AnthropicChatCompletionRequest, AnthropicChatCompletionResponse};
use super::transport_compat::AnthropicHttp;
use crate::config::models::{ModelConfig, Provider as ProviderConfig};
use crate::models::chat::{ChatCompletionRequest, ChatCompletionResponse};
use crate::models::completion::{CompletionRequest, CompletionResponse};
use crate::models::embeddings::{EmbeddingsRequest, EmbeddingsResponse};
use crate::providers::provider::Provider;
use crate::types::ProviderType;

/// The public Anthropic endpoint. A configured `base_url` replaces it: a regional
/// endpoint, a compliance proxy, or our own gateway in front of the provider.
pub(crate) const DEFAULT_BASE_URL: &str = "https://api.anthropic.com/v1";

/// Resolve and shape-check the Anthropic base URL from the provider params.
///
/// The value is a deployment choice, not free text: it must be an absolute http(s)
/// URL with a host, or the request is sent somewhere that is not a server at all.
/// An invalid value is refused loudly and the default kept, so a typo cannot
/// silently redirect model traffic elsewhere.
fn base_url(params: &HashMap<String, String>) -> String {
    let Some(raw) = params.get("base_url") else {
        return DEFAULT_BASE_URL.to_string();
    };
    let trimmed = raw.trim().trim_end_matches('/');
    match reqwest::Url::parse(trimmed) {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.host_str().is_some() => {
            trimmed.to_string()
        }
        _ => {
            tracing::error!(
                configured = %raw,
                default = DEFAULT_BASE_URL,
                "anthropic base_url is not an absolute http(s) URL; using the default"
            );
            DEFAULT_BASE_URL.to_string()
        }
    }
}

pub struct AnthropicProvider {
    config: ProviderConfig,
    http_client: AnthropicHttp,
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn new(config: &ProviderConfig) -> Self {
        Self {
            config: config.clone(),
            http_client: AnthropicHttp::new(config.api_key.clone(), base_url(&config.params)),
        }
    }

    fn key(&self) -> String {
        self.config.key.clone()
    }

    fn r#type(&self) -> ProviderType {
        ProviderType::Anthropic
    }

    async fn chat_completions(
        &self,
        payload: ChatCompletionRequest,
        _model_config: &ModelConfig,
    ) -> Result<ChatCompletionResponse, StatusCode> {
        // Validate reasoning config if present
        if let Some(reasoning) = &payload.reasoning {
            if let Err(e) = reasoning.validate() {
                tracing::error!("Invalid reasoning config: {}", e);
                return Err(StatusCode::BAD_REQUEST);
            }

            if let Some(max_tokens) = reasoning.max_tokens {
                info!(
                    "✅ Anthropic reasoning enabled with max_tokens: {}",
                    max_tokens
                );
            } else if let Some(thinking_prompt) = reasoning.to_thinking_prompt() {
                info!(
                    "✅ Anthropic reasoning enabled with effort level: {:?} -> prompt: \"{}\"",
                    reasoning.effort,
                    thinking_prompt.chars().take(50).collect::<String>() + "..."
                );
            } else {
                tracing::debug!(
                    "ℹ️ Anthropic reasoning config present but no valid parameters (effort: {:?}, max_tokens: {:?})",
                    reasoning.effort,
                    reasoning.max_tokens
                );
            }
        }

        let request = AnthropicChatCompletionRequest::from(payload);
        let reply = self
            .http_client
            .post_messages(&request)
            .await
            .map_err(|e| {
                crate::log_stderr!("Anthropic API request error: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;

        let status = reply.status;
        if (200..300).contains(&status) {
            if request.stream.unwrap_or(false) {
                unimplemented!()
            } else {
                let anthropic_response: AnthropicChatCompletionResponse =
                    serde_json::from_slice(&reply.body)
                        .expect("Failed to parse Anthropic response");
                Ok(ChatCompletionResponse::NonStream(anthropic_response.into()))
            }
        } else {
            crate::log_stderr!(
                "Anthropic API request error: {}",
                String::from_utf8_lossy(&reply.body)
            );
            Err(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        }
    }

    async fn completions(
        &self,
        _payload: CompletionRequest,
        _model_config: &ModelConfig,
    ) -> Result<CompletionResponse, StatusCode> {
        unimplemented!()
    }

    async fn embeddings(
        &self,
        _payload: EmbeddingsRequest,
        _model_config: &ModelConfig,
    ) -> Result<EmbeddingsResponse, StatusCode> {
        unimplemented!()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(params: HashMap<String, String>) -> ProviderConfig {
        ProviderConfig {
            key: "anthropic".to_string(),
            r#type: ProviderType::Anthropic,
            api_key: "test-key".to_string(),
            params,
        }
    }

    #[test]
    fn the_default_base_url_is_the_public_endpoint() {
        let provider = AnthropicProvider::new(&config(HashMap::new()));
        assert_eq!(provider.http_client.base_url, DEFAULT_BASE_URL);
    }

    #[test]
    fn a_configured_base_url_is_used() {
        let params = HashMap::from([(
            "base_url".to_string(),
            "https://anthropic.example/v1/".to_string(),
        )]);
        let provider = AnthropicProvider::new(&config(params));
        // whitespace and the trailing slash are normalised away, the value is kept
        assert_eq!(
            provider.http_client.base_url,
            "https://anthropic.example/v1"
        );
    }

    #[test]
    fn an_invalid_base_url_falls_back_to_the_default() {
        for invalid in [
            "not a url",
            "ftp://anthropic.example/v1",
            "anthropic.example",
        ] {
            let params = HashMap::from([("base_url".to_string(), invalid.to_string())]);
            let provider = AnthropicProvider::new(&config(params));
            assert_eq!(
                provider.http_client.base_url, DEFAULT_BASE_URL,
                "{invalid:?} must not become the connection target"
            );
        }
    }
}
