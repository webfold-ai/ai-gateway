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

/// Map the existing caller limit onto exactly one provider-specific wire field.
fn chat_token_limits(
    max_completion_tokens: Option<u32>,
    max_tokens: Option<u32>,
    field: Option<&str>,
) -> Result<(Option<u32>, Option<u32>), ()> {
    let limit = max_completion_tokens.filter(|v| *v > 0).or(max_tokens.filter(|v| *v > 0));
    match field {
        None | Some("max_completion_tokens") => Ok((limit, None)),
        Some("max_tokens") => Ok((None, limit)),
        Some(_) => Err(()),
    }
}

impl From<ChatCompletionRequest> for OpenAIChatCompletionRequest {
    fn from(base: ChatCompletionRequest) -> Self {
        Self::for_provider(base, None).expect("default token limit field")
    }
}

impl OpenAIChatCompletionRequest {
    fn for_provider(mut base: ChatCompletionRequest, field: Option<&str>) -> Result<Self, ()> {
        let reasoning_effort = base
            .reasoning_effort
            .take()
            .or_else(|| base.reasoning.as_ref().and_then(|r| r.to_openai_effort()));
        (base.max_completion_tokens, base.max_tokens) =
            chat_token_limits(base.max_completion_tokens, base.max_tokens, field)?;
        // Remove reasoning field from base request since OpenAI uses reasoning_effort.
        base.reasoning = None;
        Ok(Self {
            base,
            reasoning_effort,
        })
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
        let field = self.config.params.get("chat_token_limit_field").map(String::as_str);
        let openai_request = OpenAIChatCompletionRequest::for_provider(payload.clone(), field)
            .map_err(|_| {
                warn!("unsupported configured OpenAI-compatible token limit field");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;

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
                // Upstream bodies may echo customer inputs or provider credentials.
                warn!(status = status.as_u16(), "OpenAI-compatible upstream refused request");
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
                warn!(status, "OpenAI-compatible upstream refused request");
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
            warn!(status, "OpenAI-compatible upstream refused request");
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
            warn!(status, "OpenAI-compatible upstream refused request");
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
    fn compatible_token_limit_is_bounded_and_explicit() {
        assert_eq!(chat_token_limits(Some(64), Some(128), None), Ok((Some(64), None)));
        assert_eq!(
            chat_token_limits(Some(64), Some(128), Some("max_tokens")),
            Ok((None, Some(64)))
        );
        assert_eq!(chat_token_limits(Some(0), Some(128), Some("max_tokens")), Ok((None, Some(128))));
        assert_eq!(chat_token_limits(None, Some(0), Some("max_tokens")), Ok((None, None)));
        assert_eq!(chat_token_limits(Some(64), None, Some("typo")), Err(()));
    }

    #[test]
    fn xinference_wire_limit_keeps_openai_default_and_is_exactly_one_field() {
        let mut req = base_request();
        req.max_completion_tokens = Some(64);
        req.max_tokens = Some(128);
        let default = serde_json::to_value(OpenAIChatCompletionRequest::from(req.clone())).unwrap();
        assert_eq!(default["max_completion_tokens"], 64);
        assert!(!default.as_object().unwrap().contains_key("max_tokens"));
        let compatible = serde_json::to_value(
            OpenAIChatCompletionRequest::for_provider(req, Some("max_tokens")).unwrap(),
        ).unwrap();
        assert_eq!(compatible["max_tokens"], 64);
        assert!(!compatible.as_object().unwrap().contains_key("max_completion_tokens"));
    }

    // This fixture is a private loopback server with a synthetic reply, never an inference
    // provider or a live account. Run in the complete gateway build.
    #[tokio::test]
    async fn xinference_compatible_origin_receives_exact_limit_and_reports_usage() {
        use std::collections::HashMap;
        use wiremock::{Mock, MockServer, ResponseTemplate, matchers::{method, path}};
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "id":"synthetic", "model":"local-model", "choices":[{
                    "index":0,"message":{"role":"assistant","content":"yes"},"finish_reason":"stop"
                }], "usage":{"prompt_tokens":7,"completion_tokens":1,"total_tokens":8}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let provider = OpenAIProvider::new(&ProviderConfig {
            key: "local-fixture".into(), r#type: ProviderType::OpenAI,
            api_key: "synthetic-fixture-only".into(),
            params: HashMap::from([
                ("base_url".into(), format!("{}/v1", server.uri())),
                ("chat_token_limit_field".into(), "max_tokens".into())
            ]),
        });
        let model = ModelConfig {
            key: "local-model".into(), r#type: "local-model".into(),
            provider: "local-fixture".into(), params: HashMap::new(),
        };
        let mut req = base_request();
        req.model = "local-model".into();
        req.max_completion_tokens = Some(16);
        match provider.chat_completions(req, &model).await.unwrap() {
            ChatCompletionResponse::NonStream(reply) => {
                assert_eq!(reply.usage.total_tokens, 8);
                assert_eq!(reply.usage.completion_tokens, 1);
            }
            _ => panic!("unexpected streaming reply"),
        }
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(body["model"], "local-model");
        assert_eq!(body["max_tokens"], 16);
        assert!(!body.as_object().unwrap().contains_key("max_completion_tokens"));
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
