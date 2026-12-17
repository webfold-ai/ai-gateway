use crate::config::constants::stream_buffer_size_bytes;
use crate::config::models::{ModelConfig, Provider as ProviderConfig};
use crate::models::chat::{ChatCompletion, ChatCompletionRequest, ChatCompletionResponse};
use crate::models::completion::{CompletionRequest, CompletionResponse};
use crate::models::embeddings::{EmbeddingsRequest, EmbeddingsResponse};
use crate::models::streaming::ChatCompletionChunk;
use crate::providers::provider::Provider;
use crate::types::ProviderType;
use async_trait::async_trait;
use axum::http::StatusCode;
use reqwest::Client;
use reqwest_streams::*;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::transport_compat::OpenAIHttp;

#[derive(Serialize, Deserialize, Clone)]
struct OpenAIChatCompletionRequest {
    #[serde(flatten)]
    base: ChatCompletionRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<String>,
}

impl From<ChatCompletionRequest> for OpenAIChatCompletionRequest {
    fn from(mut base: ChatCompletionRequest) -> Self {
        let reasoning_effort = base
            .reasoning_effort
            .take()
            .or_else(|| base.reasoning.as_ref().and_then(|r| r.to_openai_effort()));

        // Handle max_completion_tokens logic - use max_completion_tokens if provided and > 0,
        // otherwise fall back to max_tokens
        base.max_completion_tokens = match (base.max_completion_tokens, base.max_tokens) {
            (Some(v), _) if v > 0 => Some(v),
            (_, Some(v)) if v > 0 => Some(v),
            _ => None,
        };

        base.max_tokens = None;

        // Remove reasoning field from base request since OpenAI uses reasoning_effort
        base.reasoning = None;

        Self {
            base,
            reasoning_effort,
        }
    }
}

pub struct OpenAIProvider {
    config: ProviderConfig,
    http_client: OpenAIHttp,
    /// Streaming chat path keeps a separate reqwest client because
    /// `reqwest_streams::JsonArrayStream` is reqwest-specific. When the
    /// transport feature is on, every JSON endpoint goes through
    /// OpenAIHttp; streaming stays on reqwest. Phase 4.2 slice 2/2 ships
    /// this dual path — the streaming migration is a follow-up slice.
    stream_client: Client,
}

impl OpenAIProvider {
    fn base_url(&self) -> String {
        self.config
            .params
            .get("base_url")
            .unwrap_or(&String::from("https://api.openai.com/v1"))
            .to_string()
    }
}

#[async_trait]
impl Provider for OpenAIProvider {
    fn new(config: &ProviderConfig) -> Self {
        let base_url = config
            .params
            .get("base_url")
            .cloned()
            .unwrap_or_else(|| "https://api.openai.com/v1".into());
        Self {
            config: config.clone(),
            http_client: OpenAIHttp::new(config.api_key.clone(), base_url),
            stream_client: Client::new(),
        }
    }

    fn key(&self) -> String {
        self.config.key.clone()
    }

    fn r#type(&self) -> ProviderType {
        ProviderType::OpenAI
    }

    async fn chat_completions(
        &self,
        payload: ChatCompletionRequest,
        _model_config: &ModelConfig,
    ) -> Result<ChatCompletionResponse, StatusCode> {
        // Validate legacy `reasoning` only when top-level `reasoning_effort` isn't set,
        // mirroring the construction precedence in OpenAIChatCompletionRequest::from.
        if payload.reasoning_effort.is_none()
            && let Some(reasoning) = &payload.reasoning
            && let Err(e) = reasoning.validate()
        {
            tracing::error!("Invalid reasoning config: {}", e);
            return Err(StatusCode::BAD_REQUEST);
        }

        // Convert to OpenAI-specific request format
        let openai_request = OpenAIChatCompletionRequest::from(payload.clone());

        if payload.stream.unwrap_or(false) {
            // Streaming chat path — reqwest + reqwest_streams for SSE chunking.
            // The transport feature does not switch this path because
            // `reqwest_streams::JsonArrayStream` is reqwest-specific;
            // streaming migration is a follow-up slice.
            let response = self
                .stream_client
                .post(format!("{}/chat/completions", self.base_url()))
                .header("Authorization", format!("Bearer {}", self.config.api_key))
                .json(&openai_request)
                .send()
                .await
                .map_err(|e| {
                    crate::log_stderr!("OpenAI API request error: {e}");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?;
            let status = response.status();
            if status.is_success() {
                let stream =
                    response.json_array_stream::<ChatCompletionChunk>(stream_buffer_size_bytes());
                Ok(ChatCompletionResponse::Stream(stream))
            } else {
                warn!(
                    "OpenAI API request error: {}",
                    response.text().await.unwrap()
                );
                Err(StatusCode::from_u16(status.as_u16())
                    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
            }
        } else {
            // Non-streaming chat path — feature-gated backend swap.
            let reply = self
                .http_client
                .post_chat_completions(&openai_request)
                .await
                .map_err(|e| {
                    crate::log_stderr!("OpenAI API request error: {e}");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?;
            let status = reply.status;
            if (200..300).contains(&status) {
                let chat: ChatCompletion = serde_json::from_slice(&reply.body).map_err(|e| {
                    crate::log_stderr!("OpenAI API response error: {e}");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?;
                Ok(ChatCompletionResponse::NonStream(chat))
            } else {
                warn!(
                    "OpenAI API request error: {}",
                    String::from_utf8_lossy(&reply.body)
                );
                Err(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
            }
        }
    }

    async fn completions(
        &self,
        payload: CompletionRequest,
        _model_config: &ModelConfig,
    ) -> Result<CompletionResponse, StatusCode> {
        let reply = self
            .http_client
            .post_completions(&payload)
            .await
            .map_err(|e| {
                crate::log_stderr!("OpenAI API request error: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
        let status = reply.status;
        if (200..300).contains(&status) {
            serde_json::from_slice(&reply.body).map_err(|e| {
                crate::log_stderr!("OpenAI API response error: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            })
        } else {
            crate::log_stderr!(
                "OpenAI API request error: {}",
                String::from_utf8_lossy(&reply.body)
            );
            Err(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        }
    }

    async fn embeddings(
        &self,
        payload: EmbeddingsRequest,
        _model_config: &ModelConfig,
    ) -> Result<EmbeddingsResponse, StatusCode> {
        let reply = self
            .http_client
            .post_embeddings(&payload)
            .await
            .map_err(|e| {
                crate::log_stderr!("OpenAI API request error: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
        let status = reply.status;
        if (200..300).contains(&status) {
            serde_json::from_slice(&reply.body).map_err(|e| {
                crate::log_stderr!("OpenAI API response error: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            })
        } else {
            crate::log_stderr!(
                "OpenAI API request error: {}",
                String::from_utf8_lossy(&reply.body)
            );
            Err(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        }
    }
}

#[cfg(test)]
mod reasoning_effort_precedence_tests {
    use super::*;
    use crate::models::chat::ReasoningConfig;
    use crate::models::content::{ChatCompletionMessage, ChatMessageContent};

    fn base_request() -> ChatCompletionRequest {
        ChatCompletionRequest {
            model: "gpt-5-nano".to_string(),
            messages: vec![ChatCompletionMessage {
                role: "user".to_string(),
                content: Some(ChatMessageContent::String("hi".to_string())),
                name: None,
                tool_calls: None,
                tool_call_id: None,
                refusal: None,
            }],
            temperature: None,
            top_p: None,
            n: None,
            stream: None,
            stop: None,
            max_tokens: None,
            max_completion_tokens: None,
            parallel_tool_calls: None,
            presence_penalty: None,
            frequency_penalty: None,
            logit_bias: None,
            tool_choice: None,
            tools: None,
            user: None,
            logprobs: None,
            top_logprobs: None,
            response_format: None,
            reasoning: None,
            reasoning_effort: None,
        }
    }

    #[test]
    fn top_level_reasoning_effort_wins_when_both_present() {
        let mut req = base_request();
        req.reasoning_effort = Some("minimal".to_string());
        req.reasoning = Some(ReasoningConfig {
            effort: Some("high".to_string()),
            max_tokens: None,
            exclude: None,
        });

        let converted = OpenAIChatCompletionRequest::from(req);
        assert_eq!(converted.reasoning_effort, Some("minimal".to_string()));
        assert!(converted.base.reasoning.is_none());
        assert!(converted.base.reasoning_effort.is_none());
    }

    #[test]
    fn falls_back_to_nested_reasoning_when_top_level_absent() {
        let mut req = base_request();
        req.reasoning = Some(ReasoningConfig {
            effort: Some("low".to_string()),
            max_tokens: None,
            exclude: None,
        });

        let converted = OpenAIChatCompletionRequest::from(req);
        assert_eq!(converted.reasoning_effort, Some("low".to_string()));
        assert!(converted.base.reasoning.is_none());
    }

    #[test]
    fn uses_top_level_when_only_top_level_set() {
        let mut req = base_request();
        req.reasoning_effort = Some("none".to_string());

        let converted = OpenAIChatCompletionRequest::from(req);
        assert_eq!(converted.reasoning_effort, Some("none".to_string()));
    }

    #[test]
    fn omits_effort_when_neither_set() {
        let converted = OpenAIChatCompletionRequest::from(base_request());
        assert_eq!(converted.reasoning_effort, None);
    }
}
