use async_trait::async_trait;
use axum::http::StatusCode;
use tracing::info;

use super::models::{AnthropicChatCompletionRequest, AnthropicChatCompletionResponse};
use super::transport_compat::AnthropicHttp;
use crate::config::models::{ModelConfig, Provider as ProviderConfig};
use crate::models::chat::{ChatCompletionRequest, ChatCompletionResponse};
use crate::models::completion::{CompletionRequest, CompletionResponse};
use crate::models::embeddings::{EmbeddingsRequest, EmbeddingsResponse};
use crate::providers::provider::Provider;
use crate::types::ProviderType;

pub struct AnthropicProvider {
    api_key: String,
    config: ProviderConfig,
    http_client: AnthropicHttp,
}

#[async_trait]
impl Provider for AnthropicProvider {
    fn new(config: &ProviderConfig) -> Self {
        Self {
            api_key: config.api_key.clone(),
            config: config.clone(),
            http_client: AnthropicHttp::new(config.api_key.clone()),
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
                eprintln!("Anthropic API request error: {e}");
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
            eprintln!(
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
