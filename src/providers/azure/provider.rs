use async_trait::async_trait;
use axum::http::StatusCode;
use reqwest_streams::JsonStreamResponse;
use serde::{Deserialize, Serialize};

use super::transport_compat::AzureHttp;

use crate::config::constants::stream_buffer_size_bytes;
use crate::config::models::{ModelConfig, Provider as ProviderConfig};
use crate::models::chat::{ChatCompletionRequest, ChatCompletionResponse};
use crate::models::completion::{CompletionRequest, CompletionResponse};
use crate::models::embeddings::{EmbeddingsRequest, EmbeddingsResponse};
use crate::models::streaming::ChatCompletionChunk;
use crate::providers::provider::Provider;
use crate::types::ProviderType;
use reqwest::Client;
use tracing::{info, warn};

#[derive(Serialize, Deserialize, Clone)]
struct AzureChatCompletionRequest {
    #[serde(flatten)]
    base: ChatCompletionRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<String>,
}

impl From<ChatCompletionRequest> for AzureChatCompletionRequest {
    fn from(mut base: ChatCompletionRequest) -> Self {
        let reasoning_effort = base
            .reasoning_effort
            .take()
            .or_else(|| base.reasoning.as_ref().and_then(|r| r.to_openai_effort()));

        // Remove reasoning field from base request since Azure uses reasoning_effort
        base.reasoning = None;

        Self {
            base,
            reasoning_effort,
        }
    }
}

pub struct AzureProvider {
    config: ProviderConfig,
    /// Feature-gated backend swap (see `transport_compat`). Only the JSON
    /// endpoints route through this; streaming chat stays on `stream_client`
    /// because `reqwest_streams::JsonArrayStream` is reqwest-specific.
    http_client: AzureHttp,
    stream_client: Client,
}

impl AzureProvider {
    fn endpoint(&self) -> String {
        if let Some(base_url) = self.config.params.get("base_url") {
            base_url.clone()
        } else {
            format!(
                "https://{}.openai.azure.com/openai/deployments",
                self.config.params.get("resource_name").unwrap(),
            )
        }
    }
    fn api_version(&self) -> String {
        self.config.params.get("api_version").unwrap().clone()
    }
    /// Build the URL closure used by `AzureHttp`. Each endpoint calls
    /// `url_for("/chat/completions")` etc. and gets back a fully-qualified
    /// `https://<endpoint>/<deployment>/<path>?api-version=<v>` URL.
    fn url_for(&self) -> std::sync::Arc<dyn Fn(&str) -> String + Send + Sync> {
        let endpoint = self.endpoint();
        let api_version = self.api_version();
        std::sync::Arc::new(move |path: &str| {
            // Path is "/chat/completions" etc. — caller passes deployment later.
            // The current Azure provider builds URL per-handler, so url_for is
            // expected to be called with deployment embedded in the path. The
            // closure keeps `endpoint` and `api_version` captured; provider
            // builds the path with deployment as part of the string.
            format!("{endpoint}{path}?api-version={api_version}")
        })
    }
}

#[async_trait]
impl Provider for AzureProvider {
    fn new(config: &ProviderConfig) -> Self {
        let api_key = config.api_key.clone();
        // url_for closure requires `endpoint()` and `api_version()` which depend
        // on `config`. We precompute the endpoint + version strings here and
        // store the closure with those captured. The provider's three endpoint
        // handlers embed the deployment in the path string they pass to url_for.
        let endpoint = if let Some(base_url) = config.params.get("base_url") {
            base_url.clone()
        } else {
            format!(
                "https://{}.openai.azure.com/openai/deployments",
                config.params.get("resource_name").unwrap(),
            )
        };
        let api_version = config.params.get("api_version").unwrap().clone();
        let url_for_closure: std::sync::Arc<dyn Fn(&str) -> String + Send + Sync> =
            std::sync::Arc::new(move |path: &str| {
                format!("{endpoint}{path}?api-version={api_version}")
            });
        Self {
            config: config.clone(),
            http_client: AzureHttp::new(api_key, {
                let url_for_closure = url_for_closure.clone();
                move |path| (url_for_closure)(path)
            }),
            stream_client: Client::new(),
        }
    }

    fn key(&self) -> String {
        self.config.key.clone()
    }

    fn r#type(&self) -> ProviderType {
        ProviderType::Azure
    }

    async fn chat_completions(
        &self,
        payload: ChatCompletionRequest,
        model_config: &ModelConfig,
    ) -> Result<ChatCompletionResponse, StatusCode> {
        // Validate legacy `reasoning` only when top-level `reasoning_effort` isn't set,
        // mirroring the construction precedence in AzureChatCompletionRequest::from.
        if payload.reasoning_effort.is_none() {
            if let Some(reasoning) = &payload.reasoning {
                if let Err(e) = reasoning.validate() {
                    tracing::error!("Invalid reasoning config: {}", e);
                    return Err(StatusCode::BAD_REQUEST);
                }

                if let Some(max_tokens) = reasoning.max_tokens {
                    info!(
                        "✅ Azure reasoning with max_tokens: {} (note: Azure uses effort levels, max_tokens ignored)",
                        max_tokens
                    );
                } else if let Some(effort) = reasoning.to_openai_effort() {
                    info!(
                        "✅ Azure reasoning enabled with effort level: \"{}\"",
                        effort
                    );
                } else {
                    tracing::debug!(
                        "ℹ️ Azure reasoning config present but no valid parameters (effort: {:?}, max_tokens: {:?})",
                        reasoning.effort,
                        reasoning.max_tokens
                    );
                }
            }
        }

        let deployment = model_config.params.get("deployment").unwrap();
        let api_version = self.api_version();
        let url = format!(
            "{}/{}/chat/completions?api-version={}",
            self.endpoint(),
            deployment,
            api_version
        );

        // Convert to Azure-specific request format
        let azure_request = AzureChatCompletionRequest::from(payload.clone());

        let path = format!("/{}/chat/completions", deployment);
        if payload.stream.unwrap_or(false) {
            // Streaming path stays on reqwest (reqwest_streams is reqwest-specific).
            // Phase 4.2 slice 2/2 ships with this dual path; the streaming
            // transport migration is a follow-up slice.
            let url = (self.url_for())(&path);
            let response = self
                .stream_client
                .post(&url)
                .header("api-key", &self.config.api_key)
                .json(&azure_request)
                .send()
                .await
                .map_err(|e| {
                    eprintln!("Azure OpenAI API request error: {e}");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?;
            let status = response.status();
            if status.is_success() {
                let stream =
                    response.json_array_stream::<ChatCompletionChunk>(stream_buffer_size_bytes());
                Ok(ChatCompletionResponse::Stream(stream))
            } else {
                warn!(
                    "Azure OpenAI API request error: {}",
                    response.text().await.unwrap()
                );
                Err(StatusCode::from_u16(status.as_u16())
                    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
            }
        } else {
            let reply = self
                .http_client
                .post(&path, &azure_request)
                .await
                .map_err(|e| {
                    eprintln!("Azure OpenAI API request error: {e}");
                    StatusCode::INTERNAL_SERVER_ERROR
                })?;
            let status = reply.status;
            if (200..300).contains(&status) {
                let chat: crate::models::chat::ChatCompletion =
                    serde_json::from_slice(&reply.body).map_err(|e| {
                        eprintln!("Azure OpenAI API response error: {e}");
                        StatusCode::INTERNAL_SERVER_ERROR
                    })?;
                Ok(ChatCompletionResponse::NonStream(chat))
            } else {
                warn!(
                    "Azure OpenAI API request error: {}",
                    String::from_utf8_lossy(&reply.body)
                );
                Err(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
            }
        }
    }

    async fn completions(
        &self,
        payload: CompletionRequest,
        model_config: &ModelConfig,
    ) -> Result<CompletionResponse, StatusCode> {
        let deployment = model_config.params.get("deployment").unwrap();
        let path = format!("/{}/completions", deployment);
        let reply = self
            .http_client
            .post(&path, &payload)
            .await
            .map_err(|e| {
                eprintln!("Azure OpenAI API request error: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
        let status = reply.status;
        if (200..300).contains(&status) {
            serde_json::from_slice(&reply.body).map_err(|e| {
                eprintln!("Azure OpenAI API response error: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            })
        } else {
            eprintln!(
                "Azure OpenAI API request error: {}",
                String::from_utf8_lossy(&reply.body)
            );
            Err(StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR))
        }
    }

    async fn embeddings(
        &self,
        payload: EmbeddingsRequest,
        model_config: &ModelConfig,
    ) -> Result<EmbeddingsResponse, StatusCode> {
        let deployment = model_config.params.get("deployment").unwrap();
        let path = format!("/{}/embeddings", deployment);
        let reply = self
            .http_client
            .post(&path, &payload)
            .await
            .map_err(|e| {
                eprintln!("Azure OpenAI API request error: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            })?;
        let status = reply.status;
        if (200..300).contains(&status) {
            serde_json::from_slice(&reply.body).map_err(|e| {
                eprintln!("Azure OpenAI Embeddings API response error: {e}");
                StatusCode::INTERNAL_SERVER_ERROR
            })
        } else {
            eprintln!(
                "Azure OpenAI Embeddings API request error: {}",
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
            model: "gpt-4o".to_string(),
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

        let converted = AzureChatCompletionRequest::from(req);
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

        let converted = AzureChatCompletionRequest::from(req);
        assert_eq!(converted.reasoning_effort, Some("low".to_string()));
        assert!(converted.base.reasoning.is_none());
    }

    #[test]
    fn uses_top_level_when_only_top_level_set() {
        let mut req = base_request();
        req.reasoning_effort = Some("none".to_string());

        let converted = AzureChatCompletionRequest::from(req);
        assert_eq!(converted.reasoning_effort, Some("none".to_string()));
    }

    #[test]
    fn omits_effort_when_neither_set() {
        let converted = AzureChatCompletionRequest::from(base_request());
        assert_eq!(converted.reasoning_effort, None);
    }
}
